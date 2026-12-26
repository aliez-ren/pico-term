//! PicoCalc STM32F103 southbridge I2C1 keyboard & backlight driver.
//!
//! Hardware pinout:
//! - SDA : GP6 (I2C1)
//! - SCL : GP7 (I2C1)
//! - I2C Address : 0x1F (7-bit) @ 10 kHz

use core::sync::atomic::{AtomicU8, Ordering};

use embassy_rp::i2c::{Async, Config as I2cConfig, I2c};
use embassy_rp::peripherals::I2C1;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_time::{Duration, Instant, Timer};
use pico_rex_core::key::Key;

static KEY_CH: Channel<CriticalSectionRawMutex, Key, 16> = Channel::new();
/// Cached battery percentage (`0..=100`), or `0xFF` if not yet read.
static BATTERY_PCT: AtomicU8 = AtomicU8::new(0xFF);

/// Instant non-blocking key dequeue (0 us vs ~5 ms for a 10 kHz I2C poll).
#[inline]
pub fn try_poll_key() -> Option<Key> {
    KEY_CH.try_receive().ok()
}

/// Instant non-blocking cached battery percentage read (refreshed every 10s by `kbd_task`).
#[inline]
pub fn cached_battery_pct() -> Option<u8> {
    let v = BATTERY_PCT.load(Ordering::Relaxed);
    if v <= 100 { Some(v) } else { None }
}

/// Background I2C1 keyboard & battery poller so 10 kHz I2C transactions never stall
/// terminal rendering or SSH/WS packet draining.
#[embassy_executor::task]
pub async fn kbd_task(mut kbd: PicoCalcKeyboard<'static>) -> ! {
    if let Some(pct) = kbd.battery_pct().await {
        BATTERY_PCT.store(pct.min(100), Ordering::Relaxed);
    }
    let mut last_bat = Instant::now();

    loop {
        if let Some((state, code)) = kbd.poll_event().await {
            if let Some(key) = kbd.key(state, code) {
                let _ = KEY_CH.try_send(key);
            }
            // Keep draining immediately while there is something in the STM32 FIFO: after Shift, or
            // a key that was let go, comes the one that was just pressed.
            continue;
        }
        if last_bat.elapsed() >= Duration::from_secs(10) {
            if let Some(pct) = kbd.battery_pct().await {
                BATTERY_PCT.store(pct.min(100), Ordering::Relaxed);
            }
            last_bat = Instant::now();
        }
        Timer::after(Duration::from_millis(16)).await;
    }
}

const KBD_ADDR: u8 = 0x1F;
const REG_ID_BKL: u8 = 0x05;
const REG_ID_FIF: u8 = 0x09;
const REG_ID_BK2: u8 = 0x0A;
const REG_ID_BAT: u8 = 0x0B;
const REG_WRITE: u8 = 1 << 7;

const STATE_PRESSED: u8 = 1;
const STATE_HOLD: u8 = 2;
const STATE_RELEASED: u8 = 3;

const MOD_ALT: u8 = 0xA1;
const MOD_LSHIFT: u8 = 0xA2;
const MOD_RSHIFT: u8 = 0xA3;
const MOD_SYM: u8 = 0xA4;
const MOD_CTRL: u8 = 0xA5;

pub struct PicoCalcKeyboard<'a> {
    i2c: I2c<'a, I2C1, Async>,
    ctrl: bool,
    alt: bool,
    shift: bool,
    last_raw: (u8, u8),
}

impl<'a> PicoCalcKeyboard<'a> {
    pub fn new(i2c: I2c<'a, I2C1, Async>) -> Self {
        Self {
            i2c,
            ctrl: false,
            alt: false,
            shift: false,
            last_raw: (0, 0),
        }
    }

    pub fn i2c_config() -> I2cConfig {
        let mut cfg = I2cConfig::default();
        cfg.frequency = 10_000;
        cfg
    }

    pub async fn set_lcd_backlight(&mut self, level: u8) {
        let _ = self
            .i2c
            .write_async(KBD_ADDR, [REG_ID_BKL | REG_WRITE, level])
            .await;
    }

    pub async fn set_kbd_backlight(&mut self, level: u8) {
        let _ = self
            .i2c
            .write_async(KBD_ADDR, [REG_ID_BK2 | REG_WRITE, level])
            .await;
    }

    pub async fn battery_pct(&mut self) -> Option<u8> {
        let mut buf = [0u8; 2];
        self.i2c
            .write_read_async(KBD_ADDR, [REG_ID_BAT], &mut buf)
            .await
            .ok()?;
        Some(buf[1] & 0x7F)
    }

    /// Polls one entry from the STM32 keyboard FIFO and translates it to `pico_rex_core::key::Key`.
    pub async fn poll_key(&mut self) -> Option<Key> {
        let (state, code) = self.poll_event().await?;
        self.key(state, code)
    }

    /// State and code of the next entry in the STM32 keyboard FIFO.
    async fn poll_event(&mut self) -> Option<(u8, u8)> {
        let mut buf = [0u8; 2];
        self.i2c
            .write_read_async(KBD_ADDR, [REG_ID_FIF], &mut buf)
            .await
            .ok()?;

        let (state, code) = (buf[0], buf[1]);
        if state == 0 && code == 0 {
            self.last_raw = (0, 0);
            return None;
        }
        if (state, code) == self.last_raw && state != STATE_HOLD {
            return None;
        }
        self.last_raw = (state, code);
        Some((state, code))
    }

    fn key(&mut self, state: u8, code: u8) -> Option<Key> {
        match code {
            MOD_CTRL => {
                self.ctrl = state == STATE_PRESSED || state == STATE_HOLD;
                return None;
            }
            MOD_ALT => {
                self.alt = state == STATE_PRESSED || state == STATE_HOLD;
                return None;
            }
            MOD_LSHIFT | MOD_RSHIFT => {
                self.shift = state == STATE_PRESSED || state == STATE_HOLD;
                return None;
            }
            MOD_SYM => return None,
            _ => {}
        }

        if state != STATE_PRESSED && state != STATE_HOLD {
            return None;
        }
        if state == STATE_RELEASED {
            return None;
        }

        match code {
            0x08 => Some(Key::Backspace),
            0x09 => Some(Key::Tab),
            0x0A => Some(Key::Enter),
            0xB1 => Some(Key::Esc),
            0xB4 => Some(Key::Left),
            0xB5 => Some(Key::Up),
            0xB6 => Some(Key::Down),
            0xB7 => Some(Key::Right),
            0xD2 => Some(Key::Home),
            0xD4 => Some(Key::Delete),
            0xD5 => Some(Key::End),
            0xD6 => Some(Key::PageUp),
            0xD7 => Some(Key::PageDown),
            0xC1 => Some(Key::CapsLock),
            0x81 => Some(Key::F(1)),
            0x82 => Some(Key::F(2)),
            0x83 => Some(Key::F(3)),
            0x84 => Some(Key::F(4)),
            0x85 => Some(Key::F(5)),
            0x86 => Some(Key::F(6)),
            0x87 => Some(Key::F(7)),
            0x88 => Some(Key::F(8)),
            0x89 => Some(Key::F(9)),
            0x90 => Some(Key::F(10)),
            0x20..=0x7E => {
                let mut ch = code as char;
                if self.ctrl {
                    return Some(Key::Ctrl(ch));
                }
                if self.alt {
                    return Some(Key::Alt(ch));
                }
                if self.shift && ch == ' ' {
                    return Some(Key::ShiftSpace);
                }
                if self.shift && ch.is_ascii_lowercase() {
                    ch = ch.to_ascii_uppercase();
                } else if !self.shift && ch.is_ascii_uppercase() {
                    // CapsLock is dedicated to IME toggling; only Shift produces uppercase.
                    ch = ch.to_ascii_lowercase();
                }
                Some(Key::Char(ch))
            }
            _ => None,
        }
    }
}
