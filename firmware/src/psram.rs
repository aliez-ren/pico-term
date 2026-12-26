//! PicoCalc 8 MB APS6404L external PSRAM driver over PIO1 (SPI mode).
//!
//! Hardware pinout (ClockworkPi v2.0 mainboard):
//! - CS   : GP20
//! - SCLK : GP21
//! - MOSI : GP2 (SIO0)
//! - MISO : GP3 (SIO1)
//!
//! Note: Because Pico 2 W does not expose QMI on the 40-pin header, this 8 MB
//! PSRAM is accessed via explicit `PsramStore::read/write` block operations
//! (caching `GHOSTSNP` snapshots, CJK font glyphs, and scrollback outside SRAM).

use embassy_rp::gpio::Drive;
use embassy_rp::peripherals::{PIN_2, PIN_3, PIN_20, PIN_21, PIO1};
use embassy_rp::pio::program::pio_asm;
use embassy_rp::pio::{Config, Direction, Pio, ShiftDirection, StateMachine};
use fixed::FixedU32;
use fixed::types::extra::U8;
use pico_rex_core::psram::{PICOCALC_PSRAM_BYTES, PsramStore};

const CMD_READ_ID: u8 = 0x9F;
const CMD_RSTEN: u8 = 0x66;
const CMD_RST: u8 = 0x99;
const CMD_WRITE: u8 = 0x02;
const CMD_FAST_READ: u8 = 0x0B;
const KGD_PASS: u8 = 0x5D;

pub struct PioPsram<'a> {
    sm: StateMachine<'a, PIO1, 0>,
    detected_bytes: usize,
}

impl<'a> PioPsram<'a> {
    pub fn init(
        mut pio: Pio<'a, PIO1>,
        sclk: embassy_rp::Peri<'a, PIN_21>,
        mosi: embassy_rp::Peri<'a, PIN_2>,
        miso: embassy_rp::Peri<'a, PIN_3>,
        cs: embassy_rp::Peri<'a, PIN_20>,
    ) -> Self {
        let p = pio_asm!(
            r#"
.side_set 2
begin:
    out x, 8            side 0b01
    out y, 8            side 0b01
    jmp x--, writeloop  side 0b01
writeloop:
    out pins, 1         side 0b00
    jmp x--, writeloop  side 0b10
    jmp !y, done        side 0b00
    nop                 side 0b10
    jmp readloop_mid    side 0b00
readloop:
    in pins, 1          side 0b00
readloop_mid:
    jmp y--, readloop   side 0b10
done:
    nop                 side 0b11
            "#
        );

        let prog = pio.common.load_program(&p.program);
        let mut cfg = Config::default();

        let mut cs_pin = pio.common.make_pio_pin(cs);
        let mut sclk_pin = pio.common.make_pio_pin(sclk);
        let mut mosi_pin = pio.common.make_pio_pin(mosi);
        let mut miso_pin = pio.common.make_pio_pin(miso);

        cs_pin.set_drive_strength(Drive::_4mA);
        sclk_pin.set_drive_strength(Drive::_4mA);
        mosi_pin.set_drive_strength(Drive::_4mA);
        miso_pin.set_drive_strength(Drive::_4mA);

        cfg.use_program(&prog, &[&cs_pin, &sclk_pin]);
        cfg.set_out_pins(&[&mosi_pin]);
        cfg.set_in_pins(&[&miso_pin]);
        cfg.shift_out.direction = ShiftDirection::Left;
        cfg.shift_out.auto_fill = true;
        cfg.shift_out.threshold = 8;
        cfg.shift_in.direction = ShiftDirection::Left;
        cfg.shift_in.auto_fill = true;
        cfg.shift_in.threshold = 8;

        // Safe ~37.5 MHz PIO clock at 150 MHz sysclk (divider = 2.0)
        cfg.clock_divider = FixedU32::<U8>::from_num(2);

        let mut sm = pio.sm0;
        sm.set_config(&cfg);
        sm.set_pin_dirs(Direction::Out, &[&cs_pin, &sclk_pin, &mosi_pin]);
        sm.set_pin_dirs(Direction::In, &[&miso_pin]);
        sm.set_enable(true);

        let mut dev = Self {
            sm,
            detected_bytes: 0,
        };

        // Reset sequence: 0x66 then 0x99
        dev.transfer(&[8, 0, CMD_RSTEN], &mut []);
        dev.transfer(&[8, 0, CMD_RST], &mut []);

        let mut id = [0u8; 3];
        dev.transfer(&[32, 24, CMD_READ_ID, 0, 0, 0], &mut id);
        if id[1] == KGD_PASS {
            dev.detected_bytes = PICOCALC_PSRAM_BYTES;
        }
        dev
    }

    fn transfer(&mut self, tx_bytes: &[u8], rx_bytes: &mut [u8]) {
        let (rx, tx) = self.sm.rx_tx();
        for &b in tx_bytes {
            while tx.full() {}
            // Left-shifted 8-bit threshold expects byte in top 8 bits of 32-bit FIFO word
            tx.push(u32::from(b) << 24);
        }
        for slot in rx_bytes.iter_mut() {
            while rx.empty() {}
            *slot = (rx.pull() & 0xFF) as u8;
        }
    }
}

impl PsramStore for PioPsram<'_> {
    fn capacity(&self) -> usize {
        self.detected_bytes
    }

    fn read(&mut self, mut addr: usize, mut dst: &mut [u8]) -> bool {
        // 4-byte chunked fast-read matches verified PicoCalc PIO timing reliability
        const MAX_CHUNK: usize = 4;
        if addr.saturating_add(dst.len()) > self.detected_bytes {
            return false;
        }
        while !dst.is_empty() {
            let n = dst.len().min(MAX_CHUNK);
            let cmd = [
                40,
                (n as u8) * 8,
                CMD_FAST_READ,
                ((addr >> 16) & 0xFF) as u8,
                ((addr >> 8) & 0xFF) as u8,
                (addr & 0xFF) as u8,
                0, // 8 dummy clock cycles
            ];
            self.transfer(&cmd, &mut dst[..n]);
            addr += n;
            dst = &mut dst[n..];
        }
        true
    }

    fn write(&mut self, mut addr: usize, mut src: &[u8]) -> bool {
        const MAX_CHUNK: usize = 24;
        if addr.saturating_add(src.len()) > self.detected_bytes {
            return false;
        }
        while !src.is_empty() {
            let n = src.len().min(MAX_CHUNK);
            let mut cmd = [0u8; 6 + MAX_CHUNK];
            cmd[0] = 32 + (n as u8) * 8;
            cmd[1] = 0;
            cmd[2] = CMD_WRITE;
            cmd[3] = ((addr >> 16) & 0xFF) as u8;
            cmd[4] = ((addr >> 8) & 0xFF) as u8;
            cmd[5] = (addr & 0xFF) as u8;
            cmd[6..6 + n].copy_from_slice(&src[..n]);
            self.transfer(&cmd[..6 + n], &mut []);
            addr += n;
            src = &src[n..];
        }
        true
    }
}
