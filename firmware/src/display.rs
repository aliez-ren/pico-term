//! PicoCalc 320x320 SPI1 LCD driver (ILI9488 / ST7365P) implementing
//! `pico_rex_core::renderer::DisplaySink` with zero full-screen framebuffer.
//!
//! Hardware pinout (ClockworkPi v2.0 mainboard):
//! - SCK  : GP10 (SPI1)
//! - MOSI : GP11 (SPI1)
//! - MISO : GP12 (SPI1)
//! - CS   : GP13
//! - DC   : GP14
//! - RST  : GP15

use core::ptr::{read_volatile, write_volatile};

use embassy_rp::gpio::{Level, Output};
use embassy_rp::peripherals::SPI1;
use embassy_rp::spi::{Blocking, Config as SpiConfig, Spi};
use embassy_time::{Duration, Timer};
use pico_rex_core::renderer::{DisplaySink, LINE_H, SCREEN_ROWS, SCREEN_W};

/// Conservative SPI clock for panel register initialization commands.
const LCD_INIT_FREQ_HZ: u32 = 25_000_000;
/// High-speed TX-only SPI clock for pixel data on RP2350 (150 MHz / 2 = 75 MHz).
const LCD_DATA_FREQ_HZ: u32 = 75_000_000;

/// RP2350 PL022 SPI1 hardware registers (exclusively owned by `PicoCalcDisplay`).
const SPI1_BASE: usize = 0x4008_8000;
const SPI_CR0: *mut u32 = (SPI1_BASE + 0x00) as *mut u32;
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

pub struct PicoCalcDisplay<'a> {
    spi: Spi<'a, SPI1, Blocking>,
    cs: Output<'a>,
    dc: Output<'a>,
    rst: Output<'a>,
    /// Per-row 64-bit content hash cache to skip unchanged strips over SPI.
    row_hashes: [u64; SCREEN_ROWS],
    /// Bitmask of valid entries in `row_hashes`.
    row_valid: u64,
}

impl<'a> PicoCalcDisplay<'a> {
    pub fn new(
        spi1: embassy_rp::Peri<'a, SPI1>,
        sck: embassy_rp::Peri<'a, embassy_rp::peripherals::PIN_10>,
        mosi: embassy_rp::Peri<'a, embassy_rp::peripherals::PIN_11>,
        cs_pin: embassy_rp::Peri<'a, embassy_rp::peripherals::PIN_13>,
        dc_pin: embassy_rp::Peri<'a, embassy_rp::peripherals::PIN_14>,
        rst_pin: embassy_rp::Peri<'a, embassy_rp::peripherals::PIN_15>,
    ) -> Self {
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
            row_hashes: [0u64; SCREEN_ROWS],
            row_valid: 0,
        }
    }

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

    #[inline]
    fn write_bytes_fifo(&mut self, data: &[u8]) {
        unsafe {
            for &b in data {
                while (read_volatile(SPI_SR) & SR_TNF) == 0 {}
                write_volatile(SPI_DR, b as u32);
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

    /// Streams native RGB565 `u16` pixels directly through PL022's 16-bit TX FIFO
    /// (MSB-first on the wire -> zero byte-swapping and zero inter-pixel stalls).
    #[inline]
    fn write_pixels_16bit_fifo(&mut self, pixels: &[u16]) {
        self.set_word_bits(CR0_DSS_16BIT);
        unsafe {
            for &px in pixels {
                while (read_volatile(SPI_SR) & SR_TNF) == 0 {}
                write_volatile(SPI_DR, px as u32);
                if (read_volatile(SPI_SR) & SR_RNE) != 0 {
                    let _ = read_volatile(SPI_DR);
                }
            }
            while (read_volatile(SPI_SR) & SR_BSY) != 0 {}
            while (read_volatile(SPI_SR) & SR_RNE) != 0 {
                let _ = read_volatile(SPI_DR);
            }
        }
        self.set_word_bits(CR0_DSS_8BIT);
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

        // Ramp SPI1 up to 75 MHz (150 MHz / 2) now that panel init is complete.
        self.spi.set_frequency(LCD_DATA_FREQ_HZ);
        self.row_valid = 0;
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
        let mut chunks = pixels.chunks_exact(4);
        for c in chunks.by_ref() {
            let word = (c[0] as u64)
                | ((c[1] as u64) << 16)
                | ((c[2] as u64) << 32)
                | ((c[3] as u64) << 48);
            h ^= word;
            h = h.wrapping_mul(0x1000_0000_01b3);
        }
        for &px in chunks.remainder() {
            h ^= px as u64;
            h = h.wrapping_mul(0x1000_0000_01b3);
        }
        h ^ (h >> 33)
    }
}

impl DisplaySink for PicoCalcDisplay<'_> {
    fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
        if height == 0 {
            return;
        }
        let px_count = (height as usize) * SCREEN_W;
        if px_count > rgb565.len() {
            return;
        }
        let pixels = &rgb565[..px_count];

        // Skip pushing strips whose pixel contents match what is already on the panel.
        if height as usize == LINE_H && (y as usize) % LINE_H == 0 {
            let row_idx = (y as usize) / LINE_H;
            if row_idx < SCREEN_ROWS {
                let h = Self::hash_strip(pixels);
                let bit = 1u64 << row_idx;
                if (self.row_valid & bit) != 0 && self.row_hashes[row_idx] == h {
                    return;
                }
                self.row_hashes[row_idx] = h;
                self.row_valid |= bit;
            }
        } else {
            self.row_valid = 0;
        }

        let y_end = y.saturating_add(height).saturating_sub(1);
        self.set_window(0, y, (SCREEN_W - 1) as u16, y_end);

        self.write_cmd(0x2C);
        self.dc.set_high();
        self.cs.set_low();
        self.write_pixels_16bit_fifo(pixels);
        self.cs.set_high();
    }
}
