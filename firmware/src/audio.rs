//! Non-blocking ClockworkPi PicoCalc stereo speaker driver (`PWM_SLICE5`: `GP26` L + `GP27` R).
//!
//! Plays two distinct sounds in a background Embassy task without blocking LCD rendering or SSH:
//! - [`trigger_beep`]: single crisp **880 Hz (A5)** terminal BEL (`0x07`) tone (~63 ms)
//! - [`trigger_notify`]: distinct ascending two-tone **C6 -> E6** chime (1046 Hz -> 1318 Hz)
//!   for Rex server task completion / desktop notifications

use embassy_rp::Peri;
use embassy_rp::peripherals::{PIN_26, PIN_27, PWM_SLICE5};
use embassy_rp::pwm::{Config as PwmConfig, Pwm};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer};
use fixed::traits::ToFixed;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SoundKind {
    Beep,
    Notify,
}

static AUDIO_SIGNAL: Signal<CriticalSectionRawMutex, SoundKind> = Signal::new();

/// Signals the background speaker task to play one short terminal BEL beep (non-blocking).
#[inline]
pub fn trigger_beep() {
    AUDIO_SIGNAL.signal(SoundKind::Beep);
}

/// Signals the background speaker task to play the distinct Rex notification chime (non-blocking).
#[inline]
pub fn trigger_notify() {
    AUDIO_SIGNAL.signal(SoundKind::Notify);
}

/// RP2350 `clk_sys` = 150 MHz with PWM divider = 16 -> 9.375 MHz tick clock:
/// - A5 (880.0 Hz):  top = `10_653`
/// - C6 (1046.5 Hz): top = `8_957`
/// - E6 (1318.5 Hz): top = `7_109`
const PWM_DIVIDER: u16 = 16;
const TOP_A5: u16 = 10_653;
const TOP_C6: u16 = 8_957;
const TOP_E6: u16 = 7_109;

async fn play_tone(pwm: &mut Pwm<'_>, cfg: &mut PwmConfig, top: u16, sustain_ms: u64) {
    cfg.top = top;
    // Soft attack / sustain / release envelope to avoid DC clicks on PicoCalc's amplifier.
    let envelope = [
        (top / 50, 2),
        (top / 20, 2),
        (top / 10, sustain_ms),
        (top / 16, 3),
        (top / 33, 3),
        (top / 100, 3),
    ];
    for (duty, ms) in envelope {
        cfg.compare_a = duty;
        cfg.compare_b = duty;
        pwm.set_config(cfg);
        Timer::after(Duration::from_millis(ms)).await;
    }
    cfg.compare_a = 0;
    cfg.compare_b = 0;
    pwm.set_config(cfg);
}

#[embassy_executor::task]
pub async fn audio_task(
    slice: Peri<'static, PWM_SLICE5>,
    pin_l: Peri<'static, PIN_26>,
    pin_r: Peri<'static, PIN_27>,
) -> ! {
    let mut cfg = PwmConfig::default();
    cfg.divider = PWM_DIVIDER.to_fixed();
    cfg.top = TOP_A5;
    cfg.compare_a = 0;
    cfg.compare_b = 0;
    cfg.enable = true;

    let mut pwm = Pwm::new_output_ab(slice, pin_l, pin_r, cfg.clone());

    loop {
        match AUDIO_SIGNAL.wait().await {
            SoundKind::Beep => {
                play_tone(&mut pwm, &mut cfg, TOP_A5, 50).await;
                Timer::after(Duration::from_millis(30)).await;
                AUDIO_SIGNAL.reset();
            }
            SoundKind::Notify => {
                // Ascending two-note chime (C6 -> E6), clearly distinct from single A5 beep.
                play_tone(&mut pwm, &mut cfg, TOP_C6, 55).await;
                Timer::after(Duration::from_millis(25)).await;
                play_tone(&mut pwm, &mut cfg, TOP_E6, 95).await;
                Timer::after(Duration::from_millis(40)).await;
                AUDIO_SIGNAL.reset();
            }
        }
    }
}
