//! PicoCalc 320x320 SPI1 LCD driver (ILI9488 / ST7365P).
//!
//! `push_strip` skips a strip that is on the screen already, by a 32-bit hash of each. Otherwise it
//! copies the strip, has the DMA send it at the full **75 MHz**, and returns, so that the next one
//! is drawn meanwhile. Where a line of text ends, and what was there before did as well, nothing is sent.
//! All of a line takes about as long to send as to draw. Whichever core has the
//! display may do this: Core 1 for the terminal (see [`core1`](crate::core1)), Core 0 for the rest.
//!
//! Hardware pinout (ClockworkPi v2.0 mainboard):
//! - SCK  : GP10 (SPI1)
//! - MOSI : GP11 (SPI1)
//! - CS   : GP13
//! - DC   : GP14
//! - RST  : GP15

use core::sync::atomic::{AtomicBool, Ordering, compiler_fence};

use embassy_rp::Peri;
use embassy_rp::gpio::{Level, Output};
use embassy_rp::pac;
use embassy_rp::pac::dma::regs::CtrlTrig;
use embassy_rp::pac::dma::vals::{DataSize, TreqSel};
use embassy_rp::peripherals::{DMA_CH1, PIN_10, PIN_11, PIN_13, PIN_14, PIN_15, SPI1};
use embassy_rp::spi::{Blocking, Config as SpiConfig, Spi};
use embassy_time::{Duration, Instant, Timer, block_for};
use pico_term_core::font::{FontSize, MAX_LINE_H};
use pico_term_core::renderer::{DisplaySink, SCREEN_W};
use pico_term_vt::num::{to_u8, to_u16, to_u32};
use static_cell::ConstStaticCell;

/// Conservative SPI clock for panel register initialization commands.
const LCD_INIT_FREQ_HZ: u32 = 25_000_000;
/// High-speed TX-only SPI clock for pixel data on RP2350 (150 MHz / 2 = 75 MHz).
const LCD_DATA_FREQ_HZ: u32 = 75_000_000;

/// The registers of SPI1, which is only for the display.
const SPI: pac::spi::Spi = pac::SPI1;
/// What `dss` in them says for so many bits at a time.
pub const DSS_8BIT: u8 = 0b0111;
pub const DSS_16BIT: u8 = 0b1111;

/// DMA channel 1, only for the display. Channels 0 and 2 are those of the Wi-Fi.
pub const DMA_CHANNEL: usize = 1;

const MAX_ROWS: usize = FontSize::Px8.screen_rows();

/// What the display needs after it was told to sleep or to wake up, before the next command.
const SLEEP_PAUSE: Duration = Duration::from_millis(5);
/// How long it takes to wake up, before which it may not go to sleep again.
pub const WAKE_TIME: Duration = Duration::from_millis(120);

static IS_ASLEEP: AtomicBool = AtomicBool::new(false);

/// Whether the display shows nothing, see [`PicoCalcDisplay::sleep`].
pub fn is_asleep() -> bool {
    IS_ASLEEP.load(Ordering::Relaxed)
}

type Strip = [u16; SCREEN_W * MAX_LINE_H];

pub struct PicoCalcDisplay {
    spi: Spi<'static, SPI1, Blocking>,
    cs: Output<'static>,
    dc: Output<'static>,
    rst: Output<'static>,
    _dma: Peri<'static, DMA_CH1>,
    /// The DMA reads it while `sending`.
    strip: &'static mut Strip,
    sending: bool,
    /// When it went to sleep or woke up last.
    turned: Instant,
    hashes: [u32; MAX_ROWS],
    /// A bit for each row that has its hash.
    valid: u64,
    ends: [End; MAX_ROWS],
    /// Height of the rows in `hashes` and `ends`.
    height: u16,
}

/// Where a strip on the screen ends: after so many `pairs` of pixels, each line only has this `color`.
/// There is little memory left, so this takes no more than it has to.
#[derive(Clone, Copy)]
#[repr(Rust, packed)]
struct End {
    pairs: u8,
    color: u16,
}

impl End {
    /// Of a strip that nothing is known about.
    const UNKNOWN: Self = Self { pairs: to_u8(SCREEN_W / 2), color: 0 };

    fn of(pixels: &[u16]) -> Self {
        let Some(&color) = pixels.last() else {
            return Self::UNKNOWN;
        };
        let mut x = 0;
        for line in pixels.as_chunks::<SCREEN_W>().0 {
            let mut rest = &line[x..];
            // Many lines are empty for a long way.
            while let Some((before, last)) = rest.split_last_chunk::<4>()
                && *last == [color; 4]
            {
                rest = before;
            }
            while let Some((last, before)) = rest.split_last()
                && *last == color
            {
                rest = before;
            }
            x += rest.len();
        }
        Self { pairs: to_u8(x.div_ceil(2)), color }
    }
}

/// Halfwords from memory to SPI1 whenever it has room, chained to itself, which is to none.
#[expect(clippy::inline_always, reason = "code in RAM uses it")]
#[inline(always)]
pub fn pixel_transfer(ctrl: &mut CtrlTrig, incr_read: bool) {
    ctrl.set_en(true);
    ctrl.set_data_size(DataSize::SIZE_HALFWORD);
    ctrl.set_incr_read(incr_read);
    ctrl.set_chain_to(1);
    ctrl.set_treq_sel(TreqSel::SPI1_TX);
    ctrl.set_irq_quiet(true);
}

impl PicoCalcDisplay {
    /// To be called once.
    pub fn new(
        spi1: Peri<'static, SPI1>,
        dma: Peri<'static, DMA_CH1>,
        sck: Peri<'static, PIN_10>,
        mosi: Peri<'static, PIN_11>,
        cs_pin: Peri<'static, PIN_13>,
        dc_pin: Peri<'static, PIN_14>,
        rst_pin: Peri<'static, PIN_15>,
    ) -> Self {
        static STRIP: ConstStaticCell<Strip> = ConstStaticCell::new([0; SCREEN_W * MAX_LINE_H]);

        let mut cfg = SpiConfig::default();
        cfg.frequency = LCD_INIT_FREQ_HZ;
        let spi = Spi::new_blocking_txonly(spi1, sck, mosi, cfg);
        let cs = Output::new(cs_pin, Level::High);
        let dc = Output::new(dc_pin, Level::High);
        let rst = Output::new(rst_pin, Level::High);
        Self {
            spi,
            cs,
            dc,
            rst,
            _dma: dma,
            strip: STRIP.take(),
            sending: false,
            turned: Instant::MIN,
            hashes: [0; MAX_ROWS],
            valid: 0,
            ends: [End::UNKNOWN; MAX_ROWS],
            height: 0,
        }
    }

    #[expect(clippy::unused_self, reason = "only the display writes to its registers")]
    #[inline]
    fn set_word_bits(&mut self, dss: u8) {
        while SPI.sr().read().bsy() {}
        SPI.cr1().modify(|cr1| cr1.set_sse(false));
        SPI.cr0().modify(|cr0| cr0.set_dss(dss));
        SPI.cr1().modify(|cr1| cr1.set_sse(true));
    }

    #[expect(clippy::unused_self, reason = "only the display writes to its registers")]
    #[inline]
    fn write_bytes_fifo(&mut self, data: &[u8]) {
        for &byte in data {
            while !SPI.sr().read().tnf() {}
            SPI.dr().write(|dr| dr.set_data(byte.into()));
            if SPI.sr().read().rne() {
                SPI.dr().read();
            }
        }
        while SPI.sr().read().bsy() {}
        while SPI.sr().read().rne() {
            SPI.dr().read();
        }
    }

    /// Starts to send the first `len` pixels of `strip`, which ends with [`Self::finish`].
    fn send_strip(&mut self, len: usize) {
        self.dc.set_high();
        self.cs.set_low();
        self.set_word_bits(DSS_16BIT);
        self.sending = true;
        // The pixels have to be in memory first.
        compiler_fence(Ordering::Release);
        cortex_m::asm::dsb();
        let dma = pac::DMA.ch(DMA_CHANNEL);
        dma.read_addr().write_value(to_u32(self.strip.as_ptr().addr()));
        dma.write_addr().write_value(to_u32(SPI.dr().as_ptr().addr()));
        dma.trans_count().write(|count| count.set_count(to_u32(len)));
        dma.ctrl_trig().write(|ctrl| pixel_transfer(ctrl, true));
    }

    /// Replaces the pixels in `strip` with the first `width` of each line, each as soon as the DMA is done
    /// with it: the display would wait if that came after [`Self::finish`].
    fn copy_behind_dma(&mut self, pixels: &[u16], width: usize) {
        const PIECE: usize = 160;
        // What the DMA read may still be on its way.
        const MARGIN: usize = 16;

        let dma = pac::DMA.ch(DMA_CHANNEL);
        let start = self.strip.as_ptr().addr() + MARGIN;
        let mut at = 0;
        for from in pixels.chunks(SCREEN_W).flat_map(|line| line[..width].chunks(PIECE)) {
            let to = at..at + from.len();
            at = to.end;
            let end = to_u32(start + at * size_of::<u16>());
            while self.sending && dma.ctrl_trig().read().busy() && dma.read_addr().read() < end {}
            compiler_fence(Ordering::Acquire);
            self.strip[to].copy_from_slice(from);
        }
    }

    /// Waits until everything is on the screen.
    pub fn finish(&mut self) {
        if !self.sending {
            return;
        }
        while pac::DMA.ch(DMA_CHANNEL).ctrl_trig().read().busy() {}
        while SPI.sr().read().bsy() {}
        // What came in meanwhile means nothing.
        while SPI.sr().read().rne() {
            SPI.dr().read();
        }
        compiler_fence(Ordering::Acquire);
        self.set_word_bits(DSS_8BIT);
        self.deselect();
        self.sending = false;
    }

    /// Ends a transfer. The ST7365P needs 40 ns, or 6 cycles, before the next one, and loses it
    /// otherwise. How long the code around this takes depends on how it is compiled.
    #[inline]
    fn deselect(&mut self) {
        self.cs.set_high();
        cortex_m::asm::delay(10);
    }

    #[inline]
    fn write_cmd(&mut self, cmd: u8) {
        self.dc.set_low();
        self.cs.set_low();
        self.write_bytes_fifo(&[cmd]);
        self.deselect();
    }

    #[inline]
    fn write_data(&mut self, data: &[u8]) {
        self.dc.set_high();
        self.cs.set_low();
        self.write_bytes_fifo(data);
        self.deselect();
    }

    #[inline]
    fn cmd_with_data(&mut self, cmd: u8, data: &[u8]) {
        self.write_cmd(cmd);
        if !data.is_empty() {
            self.write_data(data);
        }
    }

    /// Initializes the ClockworkPi PicoCalc ILI9488 / ST7365P panel in 320x320 RGB565 mode.
    pub async fn init(&mut self) {
        self.rst.set_high();
        Timer::after(Duration::from_millis(10)).await;
        self.rst.set_low();
        Timer::after(Duration::from_millis(20)).await;
        self.rst.set_high();
        Timer::after(Duration::from_millis(120)).await;

        // Positive gamma control
        self.cmd_with_data(
            0xE0,
            &[
                0x00, 0x03, 0x09, 0x08, 0x16, 0x0A, 0x3F, 0x78, 0x4C, 0x09, 0x0A, 0x08, 0x16, 0x1A,
                0x0F,
            ],
        );
        // Negative gamma control
        self.cmd_with_data(
            0xE1,
            &[
                0x00, 0x16, 0x19, 0x03, 0x0F, 0x05, 0x32, 0x45, 0x46, 0x04, 0x0E, 0x0D, 0x35, 0x37,
                0x0F,
            ],
        );
        // Power control 1 & 2, VCOM
        self.cmd_with_data(0xC0, &[0x17, 0x15]);
        self.cmd_with_data(0xC1, &[0x41]);
        self.cmd_with_data(0xC5, &[0x00, 0x12, 0x80]);

        // MADCTL: MX (0x40) | BGR (0x08) for ClockworkPi PicoCalc orientation
        self.cmd_with_data(0x36, &[0x48]);
        // Pixel format: 16-bit RGB565 (0x55)
        self.cmd_with_data(0x3A, &[0x55]);
        // Frame rate control (~68-70 Hz)
        self.cmd_with_data(0xB1, &[0xB0]);
        // Display inversion ON (required by PicoCalc IPS panel)
        self.write_cmd(0x21);
        // Display function control
        self.cmd_with_data(0xB6, &[0x02, 0x02, 0x3B]);

        // Sleep Out + Display On
        self.write_cmd(0x11);
        Timer::after(Duration::from_millis(120)).await;
        self.write_cmd(0x29);
        Timer::after(Duration::from_millis(50)).await;

        // Column inversion: with the default 1-dot inversion, the background of a row darkens
        // when the row has many black pixels. The ST7365P ignores B0h and up until F0h unlocks
        // them. Unlock them for this alone: the values above are the ILI9488's, and C5h would
        // set the ST7365P's VCOM to 0.3 V.
        self.cmd_with_data(0xF0, &[0xC3]);
        self.cmd_with_data(0xF0, &[0x96]);
        self.cmd_with_data(0xB4, &[0x00]);
        self.cmd_with_data(0xF0, &[0x3C]);
        self.cmd_with_data(0xF0, &[0x69]);

        // Ramp SPI1 up to 75 MHz (150 MHz / 2) now that panel init is complete.
        self.spi.set_frequency(LCD_DATA_FREQ_HZ);
    }

    /// Turns off all of the display but its memory, unless it only just woke up. Then this has to be called
    /// again.
    pub fn sleep(&mut self) {
        if is_asleep() || self.turned.elapsed() < WAKE_TIME {
            return;
        }
        self.finish();
        self.write_cmd(0x10);
        self.turned = Instant::now();
        IS_ASLEEP.store(true, Ordering::Relaxed);
    }

    /// Ends that. All that draws does so as well.
    pub fn wake(&mut self) {
        if !is_asleep() {
            return;
        }
        block_for(SLEEP_PAUSE.checked_sub(self.turned.elapsed()).unwrap_or(Duration::MIN));
        self.write_cmd(0x11);
        self.turned = Instant::now();
        block_for(SLEEP_PAUSE);
        IS_ASLEEP.store(false, Ordering::Relaxed);
    }

    #[inline]
    fn set_window(&mut self, x0: u16, y0: u16, x1: u16, y1: u16) {
        self.cmd_with_data(
            0x2A,
            &[(x0 >> 8) as u8, (x0 & 0xFF) as u8, (x1 >> 8) as u8, (x1 & 0xFF) as u8],
        );
        self.cmd_with_data(
            0x2B,
            &[(y0 >> 8) as u8, (y0 & 0xFF) as u8, (y1 >> 8) as u8, (y1 & 0xFF) as u8],
        );
    }

    /// Which row the strip is, if the others have its height. Otherwise nothing is known about any of them.
    fn row(&mut self, y: u16, height: u16) -> Option<usize> {
        let row = usize::from(y / height);
        let is_row = y.is_multiple_of(height) && row < MAX_ROWS;
        if height != self.height || !is_row {
            self.height = height;
            self.valid = 0;
            self.ends = [End::UNKNOWN; MAX_ROWS];
        }
        is_row.then_some(row)
    }

    /// Starts to send what is new of the strip, once the one before is on the screen.
    fn show_strip(&mut self, row: Option<usize>, y: u16, height: u16, pixels: &[u16]) {
        let mut width = SCREEN_W;
        if let Some(row) = row {
            let end = End::of(pixels);
            let before = core::mem::replace(&mut self.ends[row], end);
            if { before.color } == { end.color } {
                width = 2 * usize::from(before.pairs.max(end.pairs));
            }
        }
        if width == 0 {
            return;
        }
        self.copy_behind_dma(pixels, width);
        self.finish();
        self.set_window(0, y, to_u16(width - 1), y + height - 1);
        self.write_cmd(0x2C);
        self.send_strip(width * usize::from(height));
    }

    #[inline]
    fn hash_strip(pixels: &[u16]) -> u32 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let (chunks, rest) = pixels.as_chunks::<4>();
        for c in chunks {
            let word = u64::from(c[0])
                | (u64::from(c[1]) << 16)
                | (u64::from(c[2]) << 32)
                | (u64::from(c[3]) << 48);
            h ^= word;
            h = h.wrapping_mul(0x1000_0000_01b3);
        }
        for &px in rest {
            h ^= u64::from(px);
            h = h.wrapping_mul(0x1000_0000_01b3);
        }
        // The upper half depends on all of them.
        (h >> 32) as u32
    }
}

impl DisplaySink for PicoCalcDisplay {
    fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
        self.wake();
        if height == 0 || (height as usize) > MAX_LINE_H {
            return;
        }
        let px_count = (height as usize) * SCREEN_W;
        if px_count > rgb565.len() {
            return;
        }
        let pixels = &rgb565[..px_count];

        // Skip unchanged strips without copying.
        let row = self.row(y, height);
        if let Some(row) = row {
            let h = Self::hash_strip(pixels);
            let bit = 1u64 << row;
            if (self.valid & bit) != 0 && self.hashes[row] == h {
                return;
            }
            self.hashes[row] = h;
            self.valid |= bit;
        }

        self.show_strip(row, y, height, pixels);
    }

    fn push_new_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
        self.wake();
        let Some(pixels) = rgb565.get(..usize::from(height) * SCREEN_W) else {
            return;
        };
        if height == 0 || usize::from(height) > MAX_LINE_H {
            return;
        }
        let row = self.row(y, height);
        if let Some(row) = row {
            // Another strip that comes here later is a new one, too.
            self.valid &= !(1 << row);
        }
        self.show_strip(row, y, height, pixels);
    }
}
