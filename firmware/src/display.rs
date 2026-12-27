//! PicoCalc 320x320 SPI1 LCD driver (ILI9488 / ST7365P).
//!
//! `push_strip` skips a strip that is on the screen already, by a 64-bit hash of each. Otherwise it
//! copies the strip, has the DMA send it at the full **75 MHz**, and returns, so that the next one
//! is drawn meanwhile. A line of text takes about as long to send as to draw. Whichever core has the
//! display may do this: Core 1 for the terminal (see [`core1`](crate::core1)), Core 0 for the rest.
//!
//! Hardware pinout (ClockworkPi v2.0 mainboard):
//! - SCK  : GP10 (SPI1)
//! - MOSI : GP11 (SPI1)
//! - CS   : GP13
//! - DC   : GP14
//! - RST  : GP15

use core::ops::Range;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{Ordering, compiler_fence};

use embassy_rp::Peri;
use embassy_rp::gpio::{Level, Output};
use embassy_rp::peripherals::{DMA_CH1, PIN_10, PIN_11, PIN_13, PIN_14, PIN_15, SPI1};
use embassy_rp::spi::{Blocking, Config as SpiConfig, Spi};
use embassy_time::{Duration, Timer};
use pico_term_core::font::{FontSize, MAX_LINE_H};
use pico_term_core::renderer::{DisplaySink, PartSink, SCREEN_W};
use static_cell::ConstStaticCell;

/// Conservative SPI clock for panel register initialization commands.
const LCD_INIT_FREQ_HZ: u32 = 25_000_000;
/// High-speed TX-only SPI clock for pixel data on RP2350 (150 MHz / 2 = 75 MHz).
const LCD_DATA_FREQ_HZ: u32 = 75_000_000;

/// RP2350 PL022 SPI1 hardware registers (only for the display).
const SPI1_BASE: usize = 0x4008_8000;
const SPI_CR0: *mut u32 = SPI1_BASE as *mut u32;
const SPI_CR1: *mut u32 = (SPI1_BASE + 0x04) as *mut u32;
const SPI_DR: *mut u32 = (SPI1_BASE + 0x08) as *mut u32;
const SPI_SR: *const u32 = (SPI1_BASE + 0x0C) as *const u32;

const CR0_DSS_MASK: u32 = 0x0F;
const CR0_DSS_8BIT: u32 = 0b0111;
const CR0_DSS_16BIT: u32 = 0b1111;
const CR1_SSE: u32 = 1 << 1;
const SR_TNF: u32 = 1 << 1;
const SR_RNE: u32 = 1 << 2;
const SR_BSY: u32 = 1 << 4;

/// DMA channel 1, only for the display. Channels 0 and 2 are those of the Wi-Fi.
const DMA_CH1_BASE: usize = 0x5000_0040;
const DMA_READ_ADDR: *mut u32 = DMA_CH1_BASE as *mut u32;
const DMA_WRITE_ADDR: *mut u32 = (DMA_CH1_BASE + 0x04) as *mut u32;
const DMA_TRANS_COUNT: *mut u32 = (DMA_CH1_BASE + 0x08) as *mut u32;
const DMA_CTRL_TRIG: *mut u32 = (DMA_CH1_BASE + 0x0C) as *mut u32;

const DMA_BUSY: u32 = 1 << 26;
/// Halfwords from memory to `SPI_DR` whenever it has room, chained to itself, which is to none.
const DMA_SEND: u32 = {
    const EN: u32 = 1;
    const HALFWORDS: u32 = 1 << 2;
    const INCR_READ: u32 = 1 << 4;
    const CHAIN_TO_CH1: u32 = 1 << 13;
    const TREQ_SPI1_TX: u32 = 26 << 17;
    const IRQ_QUIET: u32 = 1 << 23;
    EN | HALFWORDS | INCR_READ | CHAIN_TO_CH1 | TREQ_SPI1_TX | IRQ_QUIET
};

const MAX_ROWS: usize = FontSize::Px8.screen_rows();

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
    hashes: [u64; MAX_ROWS],
    /// A bit for each row that has its hash.
    valid: u64,
    /// Height of the rows in `hashes`.
    height: u16,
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
            hashes: [0; MAX_ROWS],
            valid: 0,
            height: 0,
        }
    }

    // `&mut self`: only the display writes to its registers.
    #[allow(clippy::unused_self)]
    #[inline]
    fn set_word_bits(&mut self, dss: u32) {
        unsafe {
            while (read_volatile(SPI_SR) & SR_BSY) != 0 {}
            let cr1 = read_volatile(SPI_CR1);
            write_volatile(SPI_CR1, cr1 & !CR1_SSE);
            let cr0 = read_volatile(SPI_CR0);
            write_volatile(SPI_CR0, (cr0 & !CR0_DSS_MASK) | dss);
            write_volatile(SPI_CR1, cr1 | CR1_SSE);
        }
    }

    #[allow(clippy::unused_self)]
    #[inline]
    fn write_bytes_fifo(&mut self, data: &[u8]) {
        unsafe {
            for &b in data {
                while (read_volatile(SPI_SR) & SR_TNF) == 0 {}
                write_volatile(SPI_DR, u32::from(b));
                if (read_volatile(SPI_SR) & SR_RNE) != 0 {
                    let _ = read_volatile(SPI_DR);
                }
            }
            while (read_volatile(SPI_SR) & SR_BSY) != 0 {}
            while (read_volatile(SPI_SR) & SR_RNE) != 0 {
                let _ = read_volatile(SPI_DR);
            }
        }
    }

    /// Starts to send the first `len` pixels of `strip`, which ends with [`Self::finish`].
    fn send_strip(&mut self, len: usize) {
        self.dc.set_high();
        self.cs.set_low();
        self.set_word_bits(CR0_DSS_16BIT);
        self.sending = true;
        // The pixels have to be in memory first.
        compiler_fence(Ordering::Release);
        cortex_m::asm::dsb();
        unsafe {
            write_volatile(DMA_READ_ADDR, self.strip.as_ptr().addr() as u32);
            write_volatile(DMA_WRITE_ADDR, SPI_DR.addr() as u32);
            write_volatile(DMA_TRANS_COUNT, len as u32);
            write_volatile(DMA_CTRL_TRIG, DMA_SEND);
        }
    }

    /// Waits until everything is on the screen.
    pub fn finish(&mut self) {
        if !self.sending {
            return;
        }
        unsafe {
            while read_volatile(DMA_CTRL_TRIG) & DMA_BUSY != 0 {}
            while read_volatile(SPI_SR) & SR_BSY != 0 {}
            // What came in meanwhile means nothing.
            while read_volatile(SPI_SR) & SR_RNE != 0 {
                let _ = read_volatile(SPI_DR);
            }
        }
        compiler_fence(Ordering::Acquire);
        self.set_word_bits(CR0_DSS_8BIT);
        self.cs.set_high();
        self.sending = false;
    }

    #[inline]
    fn write_cmd(&mut self, cmd: u8) {
        self.dc.set_low();
        self.cs.set_low();
        self.write_bytes_fifo(&[cmd]);
        self.cs.set_high();
    }

    #[inline]
    fn write_data(&mut self, data: &[u8]) {
        self.dc.set_high();
        self.cs.set_low();
        self.write_bytes_fifo(data);
        self.cs.set_high();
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
                0x00, 0x03, 0x09, 0x08, 0x16, 0x0A, 0x3F, 0x78, 0x4C, 0x09, 0x0A, 0x08, 0x16,
                0x1A, 0x0F,
            ],
        );
        // Negative gamma control
        self.cmd_with_data(
            0xE1,
            &[
                0x00, 0x16, 0x19, 0x03, 0x0F, 0x05, 0x32, 0x45, 0x46, 0x04, 0x0E, 0x0D, 0x35,
                0x37, 0x0F,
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

    #[inline]
    fn set_window(&mut self, x0: u16, y0: u16, x1: u16, y1: u16) {
        self.cmd_with_data(
            0x2A,
            &[
                (x0 >> 8) as u8,
                (x0 & 0xFF) as u8,
                (x1 >> 8) as u8,
                (x1 & 0xFF) as u8,
            ],
        );
        self.cmd_with_data(
            0x2B,
            &[
                (y0 >> 8) as u8,
                (y0 & 0xFF) as u8,
                (y1 >> 8) as u8,
                (y1 & 0xFF) as u8,
            ],
        );
    }

    #[inline]
    fn hash_strip(pixels: &[u16]) -> u64 {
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
        h ^ (h >> 33)
    }
}

impl DisplaySink for PicoCalcDisplay {
    fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
        if height == 0 || (height as usize) > MAX_LINE_H {
            return;
        }
        let px_count = (height as usize) * SCREEN_W;
        if px_count > rgb565.len() {
            return;
        }
        let pixels = &rgb565[..px_count];

        // Skip unchanged strips without copying.
        if height != self.height {
            self.height = height;
            self.valid = 0;
        }
        if y.is_multiple_of(height) {
            let row_idx = usize::from(y / height);
            if row_idx < MAX_ROWS {
                let h = Self::hash_strip(pixels);
                let bit = 1u64 << row_idx;
                if (self.valid & bit) != 0 && self.hashes[row_idx] == h {
                    return;
                }
                self.hashes[row_idx] = h;
                self.valid |= bit;
            }
        } else {
            self.valid = 0;
        }

        self.finish();
        self.strip[..px_count].copy_from_slice(pixels);
        self.set_window(0, y, (SCREEN_W - 1) as u16, y + height - 1);
        self.write_cmd(0x2C);
        self.send_strip(px_count);
    }
}

impl PartSink for PicoCalcDisplay {
    fn push_part(&mut self, y: u16, height: u16, xs: Range<usize>, rgb565: &[u16]) {
        // The hashes are for whole strips.
        if height == self.height && y.is_multiple_of(height) && usize::from(y / height) < MAX_ROWS {
            self.valid &= !(1 << (y / height));
        } else {
            self.valid = 0;
        }

        self.finish();
        let rows = rgb565.as_chunks::<SCREEN_W>().0.iter().take(usize::from(height));
        let mut len = 0;
        for (to, row) in self.strip.chunks_exact_mut(xs.len()).zip(rows) {
            to.copy_from_slice(&row[xs.clone()]);
            len += to.len();
        }
        self.set_window(xs.start as u16, y, xs.end as u16 - 1, y + height - 1);
        self.write_cmd(0x2C);
        self.send_strip(len);
    }
}
