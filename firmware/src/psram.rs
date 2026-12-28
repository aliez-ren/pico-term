//! PicoCalc 8 MB APS6404L external PSRAM driver over PIO1.
//!
//! Hardware pinout (ClockworkPi v2.0 mainboard):
//! - CS   : GP20
//! - SCLK : GP21
//! - SIO0 : GP2 (MOSI)
//! - SIO1 : GP3 (MISO)
//! - SIO2 : GP4
//! - SIO3 : GP5
//!
//! It gets and gives four bits per clock, if that works when it starts, and one otherwise. The chip
//! itself stays in SPI mode, so whatever runs after a restart finds it as usual.
//!
//! Note: Because Pico 2 W does not expose QMI on the 40-pin header, this 8 MB
//! PSRAM is accessed via explicit `PsramStore::read/write` block operations
//! (caching `GHOSTSNP` snapshots and scrollback outside SRAM).

use core::sync::atomic::{AtomicBool, Ordering::Relaxed, Ordering::SeqCst, compiler_fence};

use embassy_rp::Peri;
use embassy_rp::gpio::Drive;
use embassy_rp::pac;
use embassy_rp::pac::dma::vals::{DataSize, TreqSel};
use embassy_rp::peripherals::{self, DMA_CH3, PIN_2, PIN_3, PIN_4, PIN_5, PIN_20, PIN_21};
use embassy_rp::pio::program::pio_asm;
use embassy_rp::pio::{self, Config, Direction, Pio, ShiftDirection, StateMachine};
use fixed::FixedU32;
use fixed::types::extra::U8;
use pico_term_core::psram::{PICOCALC_PSRAM_BYTES, PsramStore};
use pico_term_vt::num::to_u32;

const CMD_READ_ID: u8 = 0x9F;
const CMD_RSTEN: u8 = 0x66;
const CMD_RST: u8 = 0x99;
const CMD_WRITE: u8 = 0x02;
const CMD_FAST_READ: u8 = 0x0B;
/// The two for four bits per clock, as eight nibbles. The command itself has one bit per clock, on SIO0,
/// and the others are high, as `scripts/build-uf2.sh` takes 0x10... for the flash.
const CMD_QUAD_WRITE: u32 = 0xEEFF_FEEE; // 0x38
const CMD_QUAD_READ: u32 = 0xFFFE_FEFF; // 0xEB
const KGD_PASS: u8 = 0x5D;

/// DMA channel 3, only for this. Channels 0 and 2 are those of the Wi-Fi, and 1 that of the display.
const DMA_CHANNEL: usize = 3;

/// Whether the state machine has the program for four bits per clock. Not in `PioPsram`, as an update
/// reads without it.
static QUAD: AtomicBool = AtomicBool::new(false);

pub struct PioPsram<'a> {
    sm: StateMachine<'a, peripherals::PIO1, 0>,
    _dma: Peri<'a, DMA_CH3>,
    detected_bytes: usize,
}

impl<'a> PioPsram<'a> {
    pub fn init(
        mut pio: Pio<'a, peripherals::PIO1>,
        dma: Peri<'a, DMA_CH3>,
        sclk: Peri<'a, PIN_21>,
        cs: Peri<'a, PIN_20>,
        sio: (Peri<'a, PIN_2>, Peri<'a, PIN_3>, Peri<'a, PIN_4>, Peri<'a, PIN_5>),
    ) -> Self {
        // Side-set: CS, then SCLK above it. A transfer is in whole words: the bits to send and those
        // to receive, 8 bits each, then what to send. `pull` skips the rest of the last word, so
        // there has to be one: without, the state machine may already have the next word. A bit
        // arrives 4 cycles after the falling edge that asks for it, so the reading starts a clock
        // late. The delays are for CS, which stays low for 20 ns after the last clock and high for
        // 50 ns between transfers.
        let serial = pio_asm!(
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

        // The same with four bits, which are nibbles: X is one less than those to send, and Y one less
        // than those to receive, or 0 for none. The chip needs six clocks before it answers, and the
        // pins are its own by then.
        let quad = pio_asm!(
            r#"
.side_set 2
begin:
    pull                side 0b01
    set pindirs, 0b1111 side 0b01
    out x, 8            side 0b01
    out y, 8            side 0b01
writeloop:
    out pins, 4         side 0b00
    jmp x--, writeloop  side 0b10
    jmp !y, done        side 0b00 [1]
    set pindirs, 0      side 0b10
    set x, 5            side 0b00
waitloop:
    nop                 side 0b10
    jmp x--, waitloop   side 0b00
    nop                 side 0b10
readloop:
    in pins, 4          side 0b00
    jmp y--, readloop   side 0b10
done:
    nop                 side 0b11 [3]
            "#
        );

        let serial = pio.common.load_program(&serial.program);
        let quad = pio.common.load_program(&quad.program);

        let common = &mut pio.common;
        let (cs_pin, sclk_pin) = (weak(common.make_pio_pin(cs)), weak(common.make_pio_pin(sclk)));
        let mut sio_pins = [
            weak(common.make_pio_pin(sio.0)),
            weak(common.make_pio_pin(sio.1)),
            weak(common.make_pio_pin(sio.2)),
            weak(common.make_pio_pin(sio.3)),
        ];
        // Its two cycles would be a clock, see above.
        for pin in &mut sio_pins {
            pin.set_input_sync_bypass(true);
        }
        let [mosi, miso, sio2, sio3] = &sio_pins;

        let mut cfg = whole_words();
        let mut quad_cfg = cfg;
        quad_cfg.use_program(&quad, &[&cs_pin, &sclk_pin]);
        quad_cfg.set_out_pins(&[mosi, miso, sio2, sio3]);
        quad_cfg.set_set_pins(&[mosi, miso, sio2, sio3]);
        quad_cfg.set_in_pins(&[mosi, miso, sio2, sio3]);
        cfg.use_program(&serial, &[&cs_pin, &sclk_pin]);
        cfg.set_out_pins(&[mosi]);
        cfg.set_in_pins(&[miso]);

        let mut dev = Self { sm: pio.sm0, _dma: dma, detected_bytes: 0 };
        dev.sm.set_pin_dirs(Direction::Out, &[&cs_pin, &sclk_pin]);
        // The program for four bits says itself which way those go.
        let start = |dev: &mut Self, quad: bool| {
            dev.sm.set_enable(false);
            dev.sm.clear_fifos();
            dev.sm.restart();
            dev.sm.set_config(if quad { &quad_cfg } else { &cfg });
            dev.sm.set_pin_dirs(Direction::Out, &[mosi]);
            dev.sm.set_pin_dirs(Direction::In, &[miso, sio2, sio3]);
            QUAD.store(quad, Relaxed);
            dev.sm.set_enable(true);
        };
        start(&mut dev, false);

        // Reset sequence: 0x66 then 0x99
        send(command(8, 0, CMD_RSTEN, 0));
        send(command(8, 0, CMD_RST, 0));

        send(command(32, 32, CMD_READ_ID, 0));
        send(0);
        let [_, kgd, ..] = receive().to_be_bytes();
        if kgd == KGD_PASS {
            dev.detected_bytes = PICOCALC_PSRAM_BYTES;
            // Nobody has measured four bits per clock on a PicoCalc, so each one has to show that it
            // can. First it reads what came with one bit per clock, and then what it wrote itself.
            // The reading before `start` also waits until all is written.
            if dev.write_samples(1) && dev.has_samples(1) {
                start(&mut dev, true);
                if !(dev.has_samples(1) && dev.write_samples(2) && dev.has_samples(2)) {
                    start(&mut dev, false);
                }
            }
        }
        dev
    }

    /// Whether it gets and gives four bits per clock, not one.
    #[expect(clippy::unused_self, reason = "there is only one")]
    pub fn is_quad(&self) -> bool {
        QUAD.load(Relaxed)
    }

    fn write_samples(&mut self, seed: u32) -> bool {
        (0..SAMPLES).all(|nth| self.write(nth * SAMPLE_STEP, &sample(nth, seed)))
    }

    fn has_samples(&mut self, seed: u32) -> bool {
        (0..SAMPLES).all(|nth| {
            let mut found = [0; SAMPLE_LEN];
            self.read(nth * SAMPLE_STEP, &mut found) && found == sample(nth, seed)
        })
    }
}

/// What both programs have in common.
fn whole_words<'a>() -> Config<'a, peripherals::PIO1> {
    let mut cfg = Config::default();
    cfg.shift_out.direction = ShiftDirection::Left;
    cfg.shift_out.auto_fill = true;
    cfg.shift_out.threshold = 32;
    cfg.shift_in.direction = ShiftDirection::Left;
    cfg.shift_in.auto_fill = true;
    cfg.shift_in.threshold = 32;
    // SCLK is half of that, 75 MHz. The chip can do 84, and `tools/psramprobe` of picocalc-sim
    // found that a PicoCalc reads and writes right like this, one bit per clock.
    cfg.clock_divider = FixedU32::<U8>::from_num(1);
    cfg
}

fn weak(mut pin: pio::Pin<'_, peripherals::PIO1>) -> pio::Pin<'_, peripherals::PIO1> {
    pin.set_drive_strength(Drive::_4mA);
    pin
}

/// Long enough for the DMA, with a rest that is not for it.
const SAMPLE_LEN: usize = 150;
const SAMPLES: usize = 32;
/// All over the chip, so that each bit of the address counts.
const SAMPLE_STEP: usize = 0x3_A5A7;

fn sample(nth: usize, seed: u32) -> [u8; SAMPLE_LEN] {
    let mut random = to_u32(nth) << 8 | seed;
    core::array::from_fn(|_| {
        random = random.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F);
        random.to_be_bytes()[0]
    })
}

/// The first word of a transfer: how many bits to send after the first 16, and to receive, then the
/// command and the upper byte of the address.
const fn command(send_bits: usize, receive_bits: usize, command: u8, addr: usize) -> u32 {
    to_u32(send_bits << 24 | receive_bits << 16 | (command as usize) << 8 | addr >> 16)
}

/// The first word of a transfer with four bits per clock: how many nibbles to send, with the eight of the
/// command and the six of the address, and how many to receive, each less one, then half of the command.
const fn quad_command(send_nibbles: usize, receive_nibbles: usize, command: u32) -> u32 {
    to_u32((send_nibbles - 1) << 24 | (receive_nibbles - 1) << 16) | command >> 16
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
/// The most that [`ram_psram_write`] writes: eight or nine words with the command.
const WRITE_CHUNK: usize = 24;
/// The most that the DMA reads at once, as Y has eight bits. That takes 4 us.
const LONG_READ: usize = 128;
/// The most that [`ram_psram_write_long`] writes, as X has eight bits. That takes 4 us, too.
const LONG_WRITE: usize = 120;
/// It takes longer to start the DMA than to read or write less than that.
const LONG: usize = 32;

// The chip waits with CS low while the FIFO is empty in the middle of a transfer, which may only take
// 8 us. So nothing interrupts these until they sent everything, and they do not wait for the flash
// either: `scripts/build-uf2.sh` checks that they need nothing from there.

/// Sends the first words of a transfer, once the FIFO has room for all of them.
#[inline(always)]
#[expect(clippy::inline_always, reason = "code in RAM uses it")]
fn begin<const N: usize>(words: [u32; N]) {
    const { assert!(N <= 4) };
    while PIO.fstat().read().txempty() & 1 == 0 {}
    for word in words {
        PIO.txf(0).write_value(word);
    }
}

/// Asks for so many bytes, a multiple of four, which are to be taken from the FIFO.
#[expect(
    unsafe_code,
    reason = "in RAM and with a name for `scripts/build-uf2.sh`, which checks it"
)]
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
extern "Rust" fn ram_psram_ask(addr: usize, bytes: usize) {
    cortex_m::interrupt::free(|_| {
        if QUAD.load(Relaxed) {
            begin([
                quad_command(14, bytes * 2, CMD_QUAD_READ),
                CMD_QUAD_READ << 16 | to_u32(addr >> 8),
                to_u32(addr << 24),
            ]);
        } else {
            // The byte after the address is for the chip to wait.
            begin([command(40, bytes * 8, CMD_FAST_READ, addr), to_u32(addr << 16)]);
        }
    });
}

/// Reads 1 to [`READ_CHUNK`] bytes.
#[expect(
    unsafe_code,
    reason = "in RAM and with a name for `scripts/build-uf2.sh`, which checks it"
)]
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
pub extern "Rust" fn ram_psram_read(addr: usize, to: &mut [u8]) {
    ram_psram_ask(addr, (to.len() + 3) & !3);
    // All parts alike, as the compiler would write out a loop for whole words, in RAM that is scarce.
    for part in to.chunks_mut(4) {
        for (to, byte) in part.iter_mut().zip(receive().to_be_bytes()) {
            *to = byte;
        }
    }
}

/// How many bytes are in the same word as the end of the address.
fn bytes_with_address() -> usize {
    if QUAD.load(Relaxed) { 3 } else { 2 }
}

/// Writes 1 to [`WRITE_CHUNK`] bytes, but not [`bytes_with_address`] more than a multiple of four: that
/// would fill the last word, see the program.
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
        let sent = if QUAD.load(Relaxed) {
            begin([
                quad_command(14 + from.len() * 2, 1, CMD_QUAD_WRITE),
                CMD_QUAD_WRITE << 16 | to_u32(addr >> 8),
                to_u32(addr << 24) | byte(from, 0) << 16 | byte(from, 1) << 8 | byte(from, 2),
            ]);
            3
        } else {
            // With the lower half of the address there is room for two bytes.
            begin([
                command(32 + from.len() * 8, 0, CMD_WRITE, addr),
                to_u32(addr << 16) | byte(from, 0) << 8 | byte(from, 1),
            ]);
            2
        };
        for part in from.get(sent..).unwrap_or_default().chunks(4) {
            let (high, low) = (byte(part, 0) << 24 | byte(part, 1) << 16, byte(part, 2) << 8);
            send(high | low | byte(part, 3));
        }
    });
}

/// Writes a multiple of four bytes, 8 to [`LONG_WRITE`], with four bits per clock. The DMA has all but
/// the first three, after which they are aligned, and the last one, so that the last word is not full.
#[expect(
    unsafe_code,
    reason = "in RAM and with a name for `scripts/build-uf2.sh`, which checks it"
)]
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
extern "Rust" fn ram_psram_write_long(addr: usize, from: &[u8]) {
    let [a, b, c, words @ .., last] = from else { return };
    cortex_m::interrupt::free(|_| {
        begin([
            quad_command(14 + from.len() * 2, 1, CMD_QUAD_WRITE),
            CMD_QUAD_WRITE << 16 | to_u32(addr >> 8),
            to_u32(addr << 24) | u32::from(*a) << 16 | u32::from(*b) << 8 | u32::from(*c),
        ]);
        start_dma(words.as_ptr().addr(), PIO.txf(0).as_ptr().addr(), words.len() / 4, false);
        finish_dma();
        send(u32::from(*last) << 24);
    });
}

/// Has the DMA copy words between memory and the FIFO. They have to be aligned.
#[inline(always)]
#[expect(clippy::inline_always, reason = "code in RAM uses it")]
fn start_dma(from: usize, to: usize, words: usize, receive: bool) {
    let dma = pac::DMA.ch(DMA_CHANNEL);
    dma.read_addr().write_value(to_u32(from));
    dma.write_addr().write_value(to_u32(to));
    dma.trans_count().write(|count| count.set_count(to_u32(words)));
    // What it sends has to be in memory first.
    compiler_fence(SeqCst);
    cortex_m::asm::dsb();
    dma.ctrl_trig().write(|ctrl| {
        ctrl.set_en(true);
        // The FIFO has room for less than half a microsecond.
        ctrl.set_high_priority(true);
        ctrl.set_data_size(DataSize::SIZE_WORD);
        ctrl.set_incr_read(!receive);
        ctrl.set_incr_write(receive);
        // The first byte is the upper one.
        ctrl.set_bswap(true);
        // To itself, which is to none.
        ctrl.set_chain_to(3);
        ctrl.set_treq_sel(if receive { TreqSel::PIO1_RX0 } else { TreqSel::PIO1_TX0 });
        ctrl.set_irq_quiet(true);
    });
}

#[inline(always)]
#[expect(clippy::inline_always, reason = "code in RAM uses it")]
fn finish_dma() {
    while pac::DMA.ch(DMA_CHANNEL).ctrl_trig().read().busy() {}
    compiler_fence(SeqCst);
}

fn read_short(mut addr: usize, to: &mut [u8]) {
    for chunk in to.chunks_mut(READ_CHUNK) {
        ram_psram_read(addr, chunk);
        addr += chunk.len();
    }
}

fn write_short(mut addr: usize, mut from: &[u8]) {
    while !from.is_empty() {
        let len = from.len().min(WRITE_CHUNK);
        let is_full = len % 4 == bytes_with_address();
        let (chunk, after) = from.split_at(if is_full { len - 1 } else { len });
        ram_psram_write(addr, chunk);
        addr += chunk.len();
        from = after;
    }
}

/// How many bytes come before the DMA's, which start where `at` is aligned, and how many those are.
fn aligned(at: *const u8, len: usize) -> (usize, usize) {
    let before = at.addr().wrapping_neg() % 4;
    (before, (len - before) & !3)
}

impl PsramStore for PioPsram<'_> {
    fn capacity(&self) -> usize {
        self.detected_bytes
    }

    fn read(&mut self, mut addr: usize, dst: &mut [u8]) -> bool {
        if addr.saturating_add(dst.len()) > self.detected_bytes {
            return false;
        }
        if dst.len() < LONG || !self.is_quad() {
            read_short(addr, dst);
            return true;
        }
        let (before, long) = aligned(dst.as_ptr(), dst.len());
        let (first, rest) = dst.split_at_mut(before);
        let (words, last) = rest.split_at_mut(long);
        read_short(addr, first);
        addr += before;
        for chunk in words.chunks_mut(LONG_READ) {
            start_dma(PIO.rxf(0).as_ptr().addr(), chunk.as_mut_ptr().addr(), chunk.len() / 4, true);
            ram_psram_ask(addr, chunk.len());
            finish_dma();
            addr += chunk.len();
        }
        read_short(addr, last);
        true
    }

    fn write(&mut self, mut addr: usize, src: &[u8]) -> bool {
        if addr.saturating_add(src.len()) > self.detected_bytes {
            return false;
        }
        if src.len() < LONG || !self.is_quad() {
            write_short(addr, src);
            return true;
        }
        let (before, long) = aligned(src.as_ptr().wrapping_add(3), src.len());
        let (first, rest) = src.split_at(before);
        let (words, last) = rest.split_at(long);
        write_short(addr, first);
        addr += before;
        for chunk in words.chunks(LONG_WRITE) {
            if chunk.len() < 8 {
                write_short(addr, chunk);
            } else {
                ram_psram_write_long(addr, chunk);
            }
            addr += chunk.len();
        }
        write_short(addr, last);
        true
    }
}
