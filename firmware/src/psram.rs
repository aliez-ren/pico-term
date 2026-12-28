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
//! (caching `GHOSTSNP` snapshots and scrollback outside SRAM).

use embassy_rp::gpio::Drive;
use embassy_rp::pac;
use embassy_rp::peripherals::{self, PIN_2, PIN_3, PIN_20, PIN_21};
use embassy_rp::pio::program::pio_asm;
use embassy_rp::pio::{Config, Direction, Pio, ShiftDirection, StateMachine};
use fixed::FixedU32;
use fixed::types::extra::U8;
use pico_term_core::psram::{PICOCALC_PSRAM_BYTES, PsramStore};
use pico_term_vt::num::to_u32;

const CMD_READ_ID: u8 = 0x9F;
const CMD_RSTEN: u8 = 0x66;
const CMD_RST: u8 = 0x99;
const CMD_WRITE: u8 = 0x02;
const CMD_FAST_READ: u8 = 0x0B;
const KGD_PASS: u8 = 0x5D;

pub struct PioPsram<'a> {
    _sm: StateMachine<'a, peripherals::PIO1, 0>,
    detected_bytes: usize,
}

impl<'a> PioPsram<'a> {
    pub fn init(
        mut pio: Pio<'a, peripherals::PIO1>,
        sclk: embassy_rp::Peri<'a, PIN_21>,
        mosi: embassy_rp::Peri<'a, PIN_2>,
        miso: embassy_rp::Peri<'a, PIN_3>,
        cs: embassy_rp::Peri<'a, PIN_20>,
    ) -> Self {
        // Side-set: CS, then SCLK above it. A transfer is in whole words: the bits to send and those
        // to receive, 8 bits each, then what to send. `pull` skips the rest of the last word, so
        // there has to be one: without, the state machine may already have the next word. A bit
        // arrives 4 cycles after the falling edge that asks for it, so the reading starts a clock
        // late. The delays are for CS, which stays low for 20 ns after the last clock and high for
        // 50 ns between transfers.
        let p = pio_asm!(
            r#"
.side_set 2
begin:
    pull                side 0b01
    out x, 8            side 0b01
    out y, 8            side 0b01
    jmp x--, writeloop  side 0b01
writeloop:
    out pins, 1         side 0b00
    jmp x--, writeloop  side 0b10
    jmp !y, done        side 0b00 [1]
    nop                 side 0b10
    jmp readloop_mid    side 0b00
readloop:
    in pins, 1          side 0b00
readloop_mid:
    jmp y--, readloop   side 0b10
done:
    nop                 side 0b11 [3]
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
        // Its two cycles would be a clock, see above.
        miso_pin.set_input_sync_bypass(true);

        cfg.use_program(&prog, &[&cs_pin, &sclk_pin]);
        cfg.set_out_pins(&[&mosi_pin]);
        cfg.set_in_pins(&[&miso_pin]);
        cfg.shift_out.direction = ShiftDirection::Left;
        cfg.shift_out.auto_fill = true;
        cfg.shift_out.threshold = 32;
        cfg.shift_in.direction = ShiftDirection::Left;
        cfg.shift_in.auto_fill = true;
        cfg.shift_in.threshold = 32;

        // SCLK is half of that, 75 MHz. The chip can do 84, and `tools/psramprobe` of picocalc-sim
        // found that a PicoCalc reads and writes right like this.
        cfg.clock_divider = FixedU32::<U8>::from_num(1);

        let mut sm = pio.sm0;
        sm.set_config(&cfg);
        sm.set_pin_dirs(Direction::Out, &[&cs_pin, &sclk_pin, &mosi_pin]);
        sm.set_pin_dirs(Direction::In, &[&miso_pin]);
        sm.set_enable(true);

        let mut dev = Self { _sm: sm, detected_bytes: 0 };

        // Reset sequence: 0x66 then 0x99
        send(command(8, 0, CMD_RSTEN, 0));
        send(command(8, 0, CMD_RST, 0));

        send(command(32, 32, CMD_READ_ID, 0));
        send(0);
        let [_, kgd, ..] = receive().to_be_bytes();
        if kgd == KGD_PASS {
            dev.detected_bytes = PICOCALC_PSRAM_BYTES;
        }
        dev
    }
}

/// The first word of a transfer: how many bits to send after the first 16, and to receive, then the
/// command and the upper byte of the address.
const fn command(send_bits: usize, receive_bits: usize, command: u8, addr: usize) -> u32 {
    to_u32(send_bits << 24 | receive_bits << 16 | (command as usize) << 8 | addr >> 16)
}

/// The registers of the state machine that `PioPsram` has, for functions that may not call
/// `embassy-rp`, see below.
const PIO: pac::pio::Pio = pac::PIO1;

#[inline(always)]
#[expect(clippy::inline_always, reason = "code in RAM uses it")]
fn send(word: u32) {
    while PIO.fstat().read().txfull() & 1 != 0 {}
    PIO.txf(0).write_value(word);
}

#[inline(always)]
#[expect(clippy::inline_always, reason = "code in RAM uses it")]
fn receive() -> u32 {
    while PIO.fstat().read().rxempty() & 1 != 0 {}
    PIO.rxf(0).read()
}

/// The most that [`ram_psram_read`] reads: what the FIFO has room for.
pub const READ_CHUNK: usize = 16;
/// The most that [`ram_psram_write`] writes: eight words with the command.
const WRITE_CHUNK: usize = 24;

// The chip waits with CS low while the FIFO is empty in the middle of a transfer, which may only take
// 8 us. So nothing interrupts these two until they sent everything, and they do not wait for the flash
// either: `scripts/build-uf2.sh` checks that they need nothing from there.

/// Reads 1 to [`READ_CHUNK`] bytes.
#[expect(
    unsafe_code,
    reason = "in RAM and with a name for `scripts/build-uf2.sh`, which checks it"
)]
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
pub extern "Rust" fn ram_psram_read(addr: usize, to: &mut [u8]) {
    cortex_m::interrupt::free(|_| {
        send(command(40, ((to.len() + 3) & !3) * 8, CMD_FAST_READ, addr));
        // The byte after the address is for the chip to wait.
        send(to_u32(addr << 16));
    });
    // All parts alike, as the compiler would write out a loop for whole words, in RAM that is scarce.
    for part in to.chunks_mut(4) {
        for (to, byte) in part.iter_mut().zip(receive().to_be_bytes()) {
            *to = byte;
        }
    }
}

/// Writes 1 to [`WRITE_CHUNK`] bytes, but not two more than a multiple of four: that would fill the
/// last word, see the program.
#[expect(
    unsafe_code,
    reason = "in RAM and with a name for `scripts/build-uf2.sh`, which checks it"
)]
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
extern "Rust" fn ram_psram_write(addr: usize, from: &[u8]) {
    let byte = |bytes: &[u8], i: usize| bytes.get(i).map_or(0, |&byte| u32::from(byte));
    cortex_m::interrupt::free(|_| {
        send(command(32 + from.len() * 8, 0, CMD_WRITE, addr));
        // With the lower half of the address there is room for two bytes.
        send(to_u32(addr << 16) | byte(from, 0) << 8 | byte(from, 1));
        for part in from.get(2..).unwrap_or_default().chunks(4) {
            let (high, low) = (byte(part, 0) << 24 | byte(part, 1) << 16, byte(part, 2) << 8);
            send(high | low | byte(part, 3));
        }
    });
}

impl PsramStore for PioPsram<'_> {
    fn capacity(&self) -> usize {
        self.detected_bytes
    }

    fn read(&mut self, mut addr: usize, dst: &mut [u8]) -> bool {
        if addr.saturating_add(dst.len()) > self.detected_bytes {
            return false;
        }
        for chunk in dst.chunks_mut(READ_CHUNK) {
            ram_psram_read(addr, chunk);
            addr += chunk.len();
        }
        true
    }

    fn write(&mut self, mut addr: usize, src: &[u8]) -> bool {
        if addr.saturating_add(src.len()) > self.detected_bytes {
            return false;
        }
        let mut left = src;
        while !left.is_empty() {
            let len = left.len().min(WRITE_CHUNK);
            let (chunk, after) = left.split_at(if len % 4 == 2 { len - 1 } else { len });
            ram_psram_write(addr, chunk);
            addr += chunk.len();
            left = after;
        }
        true
    }
}
