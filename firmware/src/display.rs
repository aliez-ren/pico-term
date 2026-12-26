//! PicoCalc 320x320 SPI1 LCD driver (ILI9488 / ST7365P) offloaded to **RP2350 Core 1**
//! with **75 MHz 16-bit Hardware DMA (`DMA_CH1`)** and a lock-free double-buffered strip ring.
//!
//! - **Core 0** (`PicoCalcDisplay` implementing `DisplaySink`): checks per-row 64-bit strip
//!   hashes to skip unchanged strips in ~15 us, copies changed strips into the 2-slot lock-free
//!   ring, and immediately returns to continue rendering / Wi-Fi / TCP / SSH in parallel.
//! - **Core 1** (`display_core1_loop`): exclusively owns `SPI1` + `DMA_CH1`, sets the panel
//!   window, switches PL022 `SPI1` to 16-bit mode, and blasts native RGB565 halfwords straight
//!   from the strip ring to `SPI1_DR` via `DMA_CH1` (`DREQ_SPI1_TX = 0x1A`) at 75 MHz.
//!
//! Hardware pinout (ClockworkPi v2.0 mainboard):
//! - SCK  : GP10 (SPI1)
//! - MOSI : GP11 (SPI1)
//! - CS   : GP13
//! - DC   : GP14
//! - RST  : GP15

use core::cell::UnsafeCell;
use core::ptr::{addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{AtomicUsize, Ordering};

use embassy_rp::Peri;
use embassy_rp::gpio::{Level, Output};
use embassy_rp::multicore::{Stack, spawn_core1};
use embassy_rp::peripherals::{CORE1, DMA_CH1, PIN_10, PIN_11, PIN_13, PIN_14, PIN_15, SPI1};
use embassy_rp::spi::{Blocking, Config as SpiConfig, Spi};
use embassy_time::{Duration, Timer};
use pico_rex_core::renderer::{DisplaySink, LINE_H, SCREEN_ROWS, SCREEN_W};

/// Conservative SPI clock for panel register initialization commands.
const LCD_INIT_FREQ_HZ: u32 = 25_000_000;
/// High-speed TX-only SPI clock for pixel data on RP2350 (150 MHz / 2 = 75 MHz).
const LCD_DATA_FREQ_HZ: u32 = 75_000_000;

/// RP2350 PL022 SPI1 hardware registers (exclusively owned by Core 1 after init).
const SPI1_BASE: usize = 0x4008_8000;
const SPI_CR0: *mut u32 = (SPI1_BASE + 0x00) as *mut u32;
const SPI_CR1: *mut u32 = (SPI1_BASE + 0x04) as *mut u32;
const SPI_DR: *mut u32 = (SPI1_BASE + 0x08) as *mut u32;
const SPI_SR: *const u32 = (SPI1_BASE + 0x0C) as *const u32;
const SPI_ICR: *mut u32 = (SPI1_BASE + 0x20) as *mut u32;
const SPI_DMACR: *mut u32 = (SPI1_BASE + 0x24) as *mut u32;

const CR0_DSS_MASK: u32 = 0x0F;
const CR0_DSS_8BIT: u32 = 0b0111;
const CR0_DSS_16BIT: u32 = 0b1111;
const CR1_SSE: u32 = 1 << 1;
const SR_TNF: u32 = 1 << 1;
const SR_RNE: u32 = 1 << 2;
const SR_BSY: u32 = 1 << 4;
const DMACR_TXDMAE: u32 = 1 << 1;

/// RP2350 DMA Channel 1 registers (`DMA` base `0x5000_0000`, stride `0x40` bytes).
/// Bit fields verified against `rp-pac-7.0.0/src/rp235x/dma/regs.rs` & `vals.rs`:
/// - `EN` = bit 0
/// - `DATA_SIZE` = bits 2..3 (`1` = 16-bit HALFWORD)
/// - `INCR_READ` = bit 4
/// - `CHAIN_TO` = bits 13..16 (`1` = self, disables chaining)
/// - `TREQ_SEL` = bits 17..22 (`0x1A` = `DREQ_SPI1_TX`)
/// - `IRQ_QUIET` = bit 23 (no DMA IRQ generated on Core 0)
/// - `BUSY` = bit 26
const DMA_CH1_BASE: usize = 0x5000_0000 + 0x40;
const DMA_CH1_READ_ADDR: *mut u32 = (DMA_CH1_BASE + 0x00) as *mut u32;
const DMA_CH1_WRITE_ADDR: *mut u32 = (DMA_CH1_BASE + 0x04) as *mut u32;
const DMA_CH1_TRANS_COUNT: *mut u32 = (DMA_CH1_BASE + 0x08) as *mut u32;
const DMA_CH1_CTRL_TRIG: *mut u32 = (DMA_CH1_BASE + 0x0C) as *mut u32;

const DMA_CTRL_SPI1_16BIT_TX: u32 = (1 << 0) // EN
    | (1 << 2) // DATA_SIZE = SIZE_HALFWORD (16-bit RGB565)
    | (1 << 4) // INCR_READ
    | (1 << 13) // CHAIN_TO = 1 (self, no chaining)
    | (0x1A << 17) // TREQ_SEL = SPI1_TX (0x1A on RP2350)
    | (1 << 23); // IRQ_QUIET (do not assert Core 0 DMA IRQ0)
const DMA_CTRL_BUSY: u32 = 1 << 26;

/// Lock-free single-producer (Core 0) / single-consumer (Core 1) 2-slot strip ring.
const RING_SLOTS: usize = 2;

struct StripRing {
    pixels: [UnsafeCell<[u16; SCREEN_W * LINE_H]>; RING_SLOTS],
    meta: [UnsafeCell<(u16, u16)>; RING_SLOTS],
    head: AtomicUsize,
    tail: AtomicUsize,
}

// Safety: Core 0 writes slot `head & 1` only when `head - tail < RING_SLOTS` and publishes via
// `head.store(..., Release)`; Core 1 reads slot `tail & 1` only after `head.load(Acquire)` sees
// `tail != head` and releases via `tail.store(..., Release)`.
unsafe impl Sync for StripRing {}

static STRIP_RING: StripRing = StripRing {
    pixels: [
        UnsafeCell::new([0u16; SCREEN_W * LINE_H]),
        UnsafeCell::new([0u16; SCREEN_W * LINE_H]),
    ],
    meta: [UnsafeCell::new((0, 0)), UnsafeCell::new((0, 0))],
    head: AtomicUsize::new(0),
    tail: AtomicUsize::new(0),
};

static mut CORE1_STACK: Stack<2048> = Stack::new();

/// Low-level SPI1 + DMA_CH1 panel driver initialized on Core 0 and moved onto Core 1.
pub struct PicoCalcDisplayHw<'a> {
    spi: Spi<'a, SPI1, Blocking>,
    _dma_ch1: Peri<'a, DMA_CH1>,
    cs: Output<'a>,
    dc: Output<'a>,
    rst: Output<'a>,
}

impl<'a> PicoCalcDisplayHw<'a> {
    pub fn new(
        spi1: Peri<'a, SPI1>,
        dma_ch1: Peri<'a, DMA_CH1>,
        sck: Peri<'a, PIN_10>,
        mosi: Peri<'a, PIN_11>,
        cs_pin: Peri<'a, PIN_13>,
        dc_pin: Peri<'a, PIN_14>,
        rst_pin: Peri<'a, PIN_15>,
    ) -> Self {
        let mut cfg = SpiConfig::default();
        cfg.frequency = LCD_INIT_FREQ_HZ;
        let spi = Spi::new_blocking_txonly(spi1, sck, mosi, cfg);
        let cs = Output::new(cs_pin, Level::High);
        let dc = Output::new(dc_pin, Level::High);
        let rst = Output::new(rst_pin, Level::High);
        Self {
            spi,
            _dma_ch1: dma_ch1,
            cs,
            dc,
            rst,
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

    /// Streams native RGB565 `u16` pixels at full 75 MHz wire rate via `DMA_CH1` -> `SPI1_DR`.
    #[inline]
    fn write_pixels_16bit_dma(&mut self, pixels: &[u16]) {
        self.set_word_bits(CR0_DSS_16BIT);
        unsafe {
            write_volatile(SPI_DMACR, DMACR_TXDMAE);
            write_volatile(DMA_CH1_READ_ADDR, pixels.as_ptr() as u32);
            write_volatile(DMA_CH1_WRITE_ADDR, SPI_DR as u32);
            write_volatile(DMA_CH1_TRANS_COUNT, pixels.len() as u32);
            cortex_m::asm::dsb();
            write_volatile(DMA_CH1_CTRL_TRIG, DMA_CTRL_SPI1_16BIT_TX);

            while (read_volatile(DMA_CH1_CTRL_TRIG) & DMA_CTRL_BUSY) != 0 {}
            while (read_volatile(SPI_SR) & SR_BSY) != 0 {}

            write_volatile(SPI_DMACR, 0);
            while (read_volatile(SPI_SR) & SR_RNE) != 0 {
                let _ = read_volatile(SPI_DR);
            }
            write_volatile(SPI_ICR, 1); // clear RORIC (RX overrun from TX-only DMA)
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
    fn blit_strip_dma(&mut self, y: u16, height: u16, pixels: &[u16]) {
        let y_end = y.saturating_add(height).saturating_sub(1);
        self.set_window(0, y, (SCREEN_W - 1) as u16, y_end);

        self.write_cmd(0x2C);
        self.dc.set_high();
        self.cs.set_low();
        self.write_pixels_16bit_dma(pixels);
        self.cs.set_high();
    }
}

/// Core 0 handle to the Core 1 DMA display engine.
/// Owns the per-row 64-bit hash cache so unchanged strips are skipped on Core 0 without copying.
pub struct PicoCalcDisplay {
    row_hashes: [u64; SCREEN_ROWS],
    row_valid: u64,
}

impl PicoCalcDisplay {
    /// Spawns the dedicated SPI1 + DMA_CH1 display blitter on RP2350 Core 1 and returns
    /// the Core 0 `DisplaySink` proxy.
    pub fn spawn_on_core1(
        core1: Peri<'static, CORE1>,
        mut hw: PicoCalcDisplayHw<'static>,
    ) -> Self {
        spawn_core1(core1, unsafe { &mut *addr_of_mut!(CORE1_STACK) }, move || {
            loop {
                let tail = STRIP_RING.tail.load(Ordering::Relaxed);
                let head = STRIP_RING.head.load(Ordering::Acquire);
                if tail == head {
                    cortex_m::asm::wfe();
                    continue;
                }
                let slot = tail & (RING_SLOTS - 1);
                let (y, height) = unsafe { *STRIP_RING.meta[slot].get() };
                let px_count = (height as usize) * SCREEN_W;
                let pixels = unsafe {
                    core::slice::from_raw_parts(
                        STRIP_RING.pixels[slot].get().cast::<u16>(),
                        px_count,
                    )
                };
                hw.blit_strip_dma(y, height, pixels);
                STRIP_RING.tail.store(tail.wrapping_add(1), Ordering::Release);
                cortex_m::asm::sev();
            }
        });

        Self {
            row_hashes: [0u64; SCREEN_ROWS],
            row_valid: 0,
        }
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

impl DisplaySink for PicoCalcDisplay {
    fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
        if height == 0 || (height as usize) > LINE_H {
            return;
        }
        let px_count = (height as usize) * SCREEN_W;
        if px_count > rgb565.len() {
            return;
        }
        let pixels = &rgb565[..px_count];

        // Skip unchanged strips right on Core 0 without copying or waking Core 1.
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

        // Wait only if both ring slots are still being DMA'd by Core 1.
        let head = STRIP_RING.head.load(Ordering::Relaxed);
        while head.wrapping_sub(STRIP_RING.tail.load(Ordering::Acquire)) >= RING_SLOTS {
            cortex_m::asm::wfe();
        }
        let slot = head & (RING_SLOTS - 1);
        unsafe {
            core::ptr::copy_nonoverlapping(
                pixels.as_ptr(),
                STRIP_RING.pixels[slot].get().cast::<u16>(),
                px_count,
            );
            *STRIP_RING.meta[slot].get() = (y, height);
        }
        STRIP_RING.head.store(head.wrapping_add(1), Ordering::Release);
        cortex_m::asm::sev();
    }
}
