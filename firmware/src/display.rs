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

use embassy_rp::gpio::{Level, Output};
use embassy_rp::peripherals::SPI1;
use embassy_rp::spi::{Blocking, Config as SpiConfig, Spi};
use embassy_time::{Duration, Timer};
use pico_rex_core::renderer::{DisplaySink, SCREEN_W};

pub struct PicoCalcDisplay<'a> {
    spi: Spi<'a, SPI1, Blocking>,
    cs: Output<'a>,
    dc: Output<'a>,
    rst: Output<'a>,
    /// Single 320-pixel scanline byte-swapped buffer (640 bytes) for SPI TX.
    line_buf: [u8; SCREEN_W * 2],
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
        cfg.frequency = 40_000_000;
        let spi = Spi::new_blocking_txonly(spi1, sck, mosi, cfg);
        let cs = Output::new(cs_pin, Level::High);
        let dc = Output::new(dc_pin, Level::High);
        let rst = Output::new(rst_pin, Level::High);
        Self {
            spi,
            cs,
            dc,
            rst,
            line_buf: [0u8; SCREEN_W * 2],
        }
    }

    fn write_cmd(&mut self, cmd: u8) {
        self.dc.set_low();
        self.cs.set_low();
        let _ = self.spi.blocking_write(&[cmd]);
        self.cs.set_high();
    }

    fn write_data(&mut self, data: &[u8]) {
        self.dc.set_high();
        self.cs.set_low();
        let _ = self.spi.blocking_write(data);
        self.cs.set_high();
    }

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
        // Frame rate control
        self.cmd_with_data(0xB1, &[0xA0]);
        // Display inversion ON (required by PicoCalc IPS panel)
        self.write_cmd(0x21);
        // Display function control
        self.cmd_with_data(0xB6, &[0x02, 0x02, 0x3B]);

        // Sleep Out + Display On
        self.write_cmd(0x11);
        Timer::after(Duration::from_millis(120)).await;
        self.write_cmd(0x29);
        Timer::after(Duration::from_millis(50)).await;
    }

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
}

impl DisplaySink for PicoCalcDisplay<'_> {
    fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
        if height == 0 {
            return;
        }
        let y_end = y.saturating_add(height).saturating_sub(1);
        self.set_window(0, y, (SCREEN_W - 1) as u16, y_end);

        self.write_cmd(0x2C);
        self.dc.set_high();
        self.cs.set_low();

        for row in 0..(height as usize) {
            let src = &rgb565[row * SCREEN_W..(row + 1) * SCREEN_W];
            for (i, &px) in src.iter().enumerate() {
                let be = px.to_be_bytes();
                self.line_buf[i * 2] = be[0];
                self.line_buf[i * 2 + 1] = be[1];
            }
            let _ = self.spi.blocking_write(&self.line_buf);
        }

        self.cs.set_high();
    }
}
