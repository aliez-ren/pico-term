//! PicoCalc STM32F103 southbridge I2C1 keyboard & backlight driver.
//!
//! Hardware pinout:
//! - SDA : GP6 (I2C1)
//! - SCL : GP7 (I2C1)
//! - I2C Address : 0x1F (7-bit) @ 10 kHz

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use embassy_rp::i2c::{Async, Config as I2cConfig, I2c};
use embassy_rp::peripherals::I2C1;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};
use heapless::Deque;
use pico_term_core::key::Key;
use pico_term_core::ui::Battery;
use pico_term_vt::num::to_u8;

use crate::display;

/// The keyboard has room for 31 more, and for those that are let go.
const KEYS_MAX: usize = 28;
/// What was pressed and the app did not take yet.
static KEYS: Mutex<CriticalSectionRawMutex, RefCell<Deque<Key, KEYS_MAX>>> =
    Mutex::new(RefCell::new(Deque::new()));
/// There are more of them.
static PRESSED: Signal<CriticalSectionRawMutex, ()> = Signal::new();
/// The app took some of them.
static TAKEN: Signal<CriticalSectionRawMutex, ()> = Signal::new();
/// Cached battery percentage (`0..=100`), or `0xFF` if not yet read.
static BATTERY_PCT: AtomicU8 = AtomicU8::new(0xFF);
static CHARGING: AtomicBool = AtomicBool::new(false);
/// Whether Caps Lock is on, as the keyboard said last.
static CAPS_LOCK: AtomicBool = AtomicBool::new(false);
/// Brightness of the screen and the keys to set, from 0 to 255.
static LIGHTS: [AtomicU8; 2] = [AtomicU8::new(178), AtomicU8::new(51)];
/// Whether the lights are off, by the on/off key or as no key was pressed for long.
static STANDBY: AtomicBool = AtomicBool::new(false);
/// Minutes without a key until that, or 0 for never.
static STANDBY_AFTER: AtomicU8 = AtomicU8::new(0);

/// How often a key that is held down is pressed again, and for how long at most: if the keyboard
/// loses the event that ends it, it should not go on forever.
const REPEAT_EVERY: Duration = Duration::from_millis(25);
const REPEAT_MAX: Duration = Duration::from_secs(15);

/// The pause before the keyboard is asked for keys again, which takes 5 ms, and that in standby.
const POLL_EVERY: Duration = Duration::from_millis(5);
const STANDBY_POLL_EVERY: Duration = Duration::from_millis(100);

/// Sets the brightness in percent.
pub fn set_lights(screen: u8, keys: u8) {
    for (light, percent) in LIGHTS.iter().zip([screen, keys]) {
        light.store(to_u8(usize::from(percent.min(100)) * 255 / 100), Ordering::Relaxed);
    }
}

/// Sets after how many minutes without a key the lights go off. They never do with 0.
pub fn set_standby_after(minutes: u8) {
    STANDBY_AFTER.store(minutes, Ordering::Relaxed);
}

fn with_keys<R>(work: impl FnOnce(&mut Deque<Key, KEYS_MAX>) -> R) -> R {
    KEYS.lock(|keys| work(&mut keys.borrow_mut()))
}

/// Instant non-blocking key dequeue (0 us vs ~5 ms for a 10 kHz I2C poll).
#[inline]
pub fn try_poll_key() -> Option<Key> {
    take_key(|_| true)
}

/// The next key, if it is `wanted`. Otherwise it stays the next one.
pub fn take_key(wanted: impl FnOnce(Key) -> bool) -> Option<Key> {
    let key = with_keys(|keys| {
        keys.front().copied().filter(|&key| wanted(key))?;
        keys.pop_front()
    });
    if key.is_some() {
        TAKEN.signal(());
    }
    key
}

/// Waits until one of those that the app did not take yet is `wanted`. Only the app may do this.
pub async fn pressed(wanted: fn(Key) -> bool) {
    while !with_keys(|keys| keys.iter().any(|&key| wanted(key))) {
        PRESSED.wait().await;
    }
}

/// The first key that is `wanted`, if there is one. Those before it are gone, too.
pub fn take_through(wanted: fn(Key) -> bool) -> Option<Key> {
    let key = with_keys(|keys| {
        let at = keys.iter().position(|&key| wanted(key))?;
        (0..=at).filter_map(|_| keys.pop_front()).last()
    });
    TAKEN.signal(());
    key
}

/// Hands the key to the app. As long as there is no room for it, this waits, and those after it stay in
/// the keyboard, which has some room, too.
async fn press(key: Key) {
    while with_keys(|keys| keys.push_back(key)).is_err() {
        TAKEN.wait().await;
    }
    PRESSED.signal(());
}

/// Instant non-blocking cached battery read (refreshed every 10s by `kbd_task`).
#[inline]
pub fn cached_battery() -> Option<Battery> {
    let percent = BATTERY_PCT.load(Ordering::Relaxed);
    (percent <= 100).then(|| Battery { percent, charging: CHARGING.load(Ordering::Relaxed) })
}

/// Whether the battery has more than `percent`, or is being charged.
pub fn battery_lasts(percent: u8) -> bool {
    cached_battery().is_none_or(|battery| battery.charging || battery.percent > percent)
}

/// Whether the lights are off, and nobody looks at the screen.
pub fn is_standby() -> bool {
    STANDBY.load(Ordering::Relaxed)
}

/// Whether Caps Lock is on.
pub fn caps_lock() -> bool {
    CAPS_LOCK.load(Ordering::Relaxed)
}

/// When standby begins by itself, and which keys end it.
struct Standby {
    /// When a key was used last.
    used: Instant,
    /// Whether standby began by itself. Then any key ends it, as the on/off key needs BIOS 1.4. After the
    /// on/off key the others do nothing, as they may be pressed in a bag.
    any_key_wakes: bool,
    /// Code of the key that ended it, which does nothing else until it is let go.
    woke: Option<u8>,
}

impl Standby {
    fn set(&mut self, on: bool, any_key_wakes: bool) {
        STANDBY.store(on, Ordering::Relaxed);
        self.any_key_wakes = any_key_wakes;
        self.used = Instant::now();
    }

    /// Whether no key was used for as long as the user set.
    fn is_due(&self) -> bool {
        let minutes = STANDBY_AFTER.load(Ordering::Relaxed);
        minutes > 0
            && !is_standby()
            && self.used.elapsed() >= Duration::from_secs(60 * u64::from(minutes))
    }

    /// Returns whether the key is not for the app.
    fn takes(&mut self, state: u8, code: u8) -> bool {
        self.used = Instant::now();
        if is_standby() {
            if self.any_key_wakes && state == STATE_PRESSED {
                self.set(false, false);
                self.woke = Some(code);
            }
            return true;
        }
        let is_it = self.woke == Some(code);
        if is_it && state == STATE_RELEASED {
            self.woke = None;
        }
        is_it
    }
}

/// Background I2C1 keyboard & battery poller so 10 kHz I2C transactions never stall
/// terminal rendering or SSH/WS packet draining.
#[embassy_executor::task]
pub async fn kbd_task(mut kbd: PicoCalcKeyboard<'static>) -> ! {
    if let Some(pct) = kbd.battery_pct().await {
        BATTERY_PCT.store(pct.min(100), Ordering::Relaxed);
    }
    let mut last_bat = Instant::now();
    let mut lights = [None; 2];
    // Whether a key may have changed Caps Lock since it was read. It may be on from before a restart.
    let mut caps_stale = true;
    // Code and key that is held down, since when, and when it was sent last.
    let mut held: Option<(u8, Key, Instant, Instant)> = None;
    // Code of the key that was pressed last, until it is let go.
    let mut down = None;
    // When the display was seen asleep last.
    let mut asleep = Instant::MIN;
    let mut standby = Standby { used: Instant::now(), any_key_wakes: false, woke: None };

    loop {
        if let Some((state, code)) = kbd.poll_event().await {
            caps_stale = true;
            if code == POWER {
                if state == STATE_PRESSED {
                    standby.set(!is_standby(), false);
                    held = None;
                }
                continue;
            }
            // Also in standby, to know which of Shift, Ctrl and Alt are down after it.
            let key = kbd.key(state, code);
            // The keyboard says every 120 ms that a key is still down: of letters, digits and arrows that
            // they were pressed, and of the others that they are held.
            let is_again = state == STATE_HOLD || (state == STATE_PRESSED && down == Some(code));
            if state == STATE_PRESSED && key.is_some() {
                down = Some(code);
            } else if state == STATE_RELEASED && down == Some(code) {
                down = None;
            }
            if standby.takes(state, code) {
                continue;
            }
            match key {
                // It is pressed again below, and faster than that.
                Some(_) if is_again && held.is_some_and(|held| held.0 == code) => {}
                Some(key) if is_again && key.repeats() => {
                    press(key).await;
                    let now = Instant::now();
                    held = Some((code, key, now, now));
                }
                // Those that do not repeat, and Shift, Ctrl and Alt.
                _ if state == STATE_HOLD => {}
                Some(key) => {
                    press(key).await;
                    held = None;
                }
                // Another key that is let go changes nothing, unless it is Shift, Ctrl or Alt.
                None if held.is_some_and(|held| held.0 != code)
                    && !(MOD_ALT..=MOD_CTRL).contains(&code) => {}
                None => held = None,
            }
            // Keep draining immediately while there is something in the STM32 FIFO: after Shift, or
            // a key that was let go, comes the one that was just pressed.
            continue;
        }
        if standby.is_due() {
            standby.set(true, true);
            held = None;
        }
        if caps_stale && let Some(on) = kbd.caps_lock().await {
            CAPS_LOCK.store(on, Ordering::Relaxed);
            caps_stale = false;
        }
        if let Some((_, key, since, sent)) = &mut held {
            if since.elapsed() >= REPEAT_MAX {
                held = None;
            } else if sent.elapsed() >= REPEAT_EVERY && with_keys(|keys| keys.is_empty()) {
                // Only as fast as the app keeps up, so that it stops when the key does.
                press(*key).await;
                // Asking for keys takes a part of that time, which does not add up.
                *sent = (*sent + REPEAT_EVERY).max(Instant::now() - REPEAT_EVERY);
            }
        }
        if display::is_asleep() {
            asleep = Instant::now();
        }
        for (at, light) in lights.iter_mut().enumerate() {
            // There is nothing to see until the display is awake.
            let is_dark = is_standby() || at == 0 && asleep.elapsed() < display::WAKE_TIME;
            let level = if is_dark { 0 } else { LIGHTS[at].load(Ordering::Relaxed) };
            if *light != Some(level) {
                *light = Some(level);
                if at == 0 {
                    kbd.set_lcd_backlight(level).await;
                } else {
                    kbd.set_kbd_backlight(level).await;
                }
            }
        }
        if last_bat.elapsed() >= Duration::from_secs(10) {
            if let Some(pct) = kbd.battery_pct().await {
                BATTERY_PCT.store(pct.min(100), Ordering::Relaxed);
            }
            last_bat = Instant::now();
        }
        Timer::after(if is_standby() { STANDBY_POLL_EVERY } else { POLL_EVERY }).await;
    }
}

const KBD_ADDR: u8 = 0x1F;
const REG_ID_KEY: u8 = 0x04;
const REG_ID_BKL: u8 = 0x05;
const REG_ID_FIF: u8 = 0x09;
const REG_ID_BK2: u8 = 0x0A;
const REG_ID_BAT: u8 = 0x0B;
const REG_WRITE: u8 = 1 << 7;
/// In `REG_ID_KEY`, next to the number of entries in the FIFO.
const KEY_CAPSLOCK: u8 = 1 << 5;

const STATE_PRESSED: u8 = 1;
const STATE_HOLD: u8 = 2;
const STATE_RELEASED: u8 = 3;

const MOD_ALT: u8 = 0xA1;
const MOD_LSHIFT: u8 = 0xA2;
const MOD_RSHIFT: u8 = 0xA3;
const MOD_SYM: u8 = 0xA4;
const MOD_CTRL: u8 = 0xA5;

/// The on/off key after a short press, from BIOS 1.4 on. Nothing says that it was let go. The
/// keyboard switches off by itself after a long one.
const POWER: u8 = 0x91;

pub struct PicoCalcKeyboard<'a> {
    i2c: I2c<'a, I2C1, Async>,
    ctrl: bool,
    alt: bool,
    shift: bool,
    last_raw: (u8, u8),
}

impl<'a> PicoCalcKeyboard<'a> {
    pub fn new(i2c: I2c<'a, I2C1, Async>) -> Self {
        Self { i2c, ctrl: false, alt: false, shift: false, last_raw: (0, 0) }
    }

    pub fn i2c_config() -> I2cConfig {
        let mut cfg = I2cConfig::default();
        cfg.frequency = 10_000;
        cfg
    }

    /// Turns both lights on as [`set_lights`] said last. Later [`kbd_task`] does this.
    pub async fn light_up(&mut self) {
        let [screen, keys] = LIGHTS.each_ref().map(|light| light.load(Ordering::Relaxed));
        self.set_lcd_backlight(screen).await;
        self.set_kbd_backlight(keys).await;
    }

    pub async fn set_lcd_backlight(&mut self, level: u8) {
        let _ = self.i2c.write_async(KBD_ADDR, [REG_ID_BKL | REG_WRITE, level]).await;
    }

    pub async fn set_kbd_backlight(&mut self, level: u8) {
        let _ = self.i2c.write_async(KBD_ADDR, [REG_ID_BK2 | REG_WRITE, level]).await;
    }

    pub async fn battery_pct(&mut self) -> Option<u8> {
        let mut buf = [0u8; 2];
        self.i2c.write_read_async(KBD_ADDR, [REG_ID_BAT], &mut buf).await.ok()?;
        CHARGING.store(buf[1] & 0x80 != 0, Ordering::Relaxed);
        Some(buf[1] & 0x7F)
    }

    /// Whether Caps Lock is on, which the keyboard keeps track of itself.
    async fn caps_lock(&mut self) -> Option<bool> {
        let mut buf = [0u8; 2];
        self.i2c.write_read_async(KBD_ADDR, [REG_ID_KEY], &mut buf).await.ok()?;
        Some(buf[0] & KEY_CAPSLOCK != 0)
    }

    /// Polls one entry from the STM32 keyboard FIFO and translates it to `pico_term_core::key::Key`.
    pub async fn poll_key(&mut self) -> Option<Key> {
        let (state, code) = self.poll_event().await?;
        self.key(state, code)
    }

    /// State and code of the next entry in the STM32 keyboard FIFO.
    async fn poll_event(&mut self) -> Option<(u8, u8)> {
        let mut buf = [0u8; 2];
        self.i2c.write_read_async(KBD_ADDR, [REG_ID_FIF], &mut buf).await.ok()?;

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

        let key = match code {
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
            // Shift with Enter. That with Esc is 0xD0.
            0xD1 => Some(Key::ShiftEnter),
            0x20..=0x7E => {
                let mut ch = code as char;
                if self.shift && ch.is_ascii_lowercase() {
                    ch = ch.to_ascii_uppercase();
                } else if !self.shift && (self.ctrl || self.alt) {
                    // The keyboard applies Caps Lock itself. It changes text, but no shortcuts.
                    ch = ch.to_ascii_lowercase();
                }
                if self.ctrl {
                    return Some(Key::Ctrl(ch));
                }
                if self.alt {
                    return Some(Key::Alt(ch));
                }
                Some(Key::Char(ch))
            }
            _ => None,
        };
        key.map(|key| key.held_with(self.ctrl, self.alt))
    }
}
