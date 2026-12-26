//! Non-blocking ClockworkPi PicoCalc stereo speaker driver (`PWM_SLICE5`: `GP26` L + `GP27` R).
//!
//! Plays a soft, zero-pop 880 Hz terminal BEL (`0x07`) tone in a background Embassy task
//! whenever [`trigger_beep`] is signaled, keeping LCD rendering and SSH/WS I/O completely
//! unblocked and coalescing rapid BEL bursts cleanly.

use embassy_rp::Peri;
use embassy_rp::peripherals::{PIN_26, PIN_27, PWM_SLICE5};
use embassy_rp::pwm::{Config as PwmConfig, Pwm};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer};
use fixed::traits::ToFixed;

static BEEP_SIGNAL: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// Signals the background speaker task to play one short terminal beep (non-blocking).
#[inline]
pub fn trigger_beep() {
    BEEP_SIGNAL.signal(());
}

/// RP2350 `clk_sys` (150 MHz) / (divider 16 * (top 10653 + 1)) = 880.0 Hz (A5).
const BEEP_DIVIDER: u16 = 16;
const BEEP_TOP: u16 = 10_653;

#[embassy_executor::task]
pub async fn audio_task(
    slice: Peri<'static, PWM_SLICE5>,
    pin_l: Peri<'static, PIN_26>,
    pin_r: Peri<'static, PIN_27>,
) -> ! {
    let mut cfg = PwmConfig::default();
    cfg.divider = BEEP_DIVIDER.to_fixed();
    cfg.top = BEEP_TOP;
    cfg.compare_a = 0;
    cfg.compare_b = 0;
    cfg.enable = true;

    let mut pwm = Pwm::new_output_ab(slice, pin_l, pin_r, cfg.clone());

    // Soft attack / sustain / release envelope (duty in % of BEEP_TOP) to avoid DC clicks
    // and keep PicoCalc's amplified speakers crisp without clipping.
    const ENVELOPE: &[(u16, u64)] = &[
        (BEEP_TOP / 50, 2),  // 2%  attack
        (BEEP_TOP / 20, 2),  // 5%  attack
        (BEEP_TOP / 10, 50), // 10% sustain (~50 ms)
        (BEEP_TOP / 16, 3),  // 6%  release
        (BEEP_TOP / 33, 3),  // 3%  release
        (BEEP_TOP / 100, 3), // 1%  release
    ];

    loop {
        BEEP_SIGNAL.wait().await;

        for &(duty, ms) in ENVELOPE {
            cfg.compare_a = duty;
            cfg.compare_b = duty;
            pwm.set_config(&cfg);
            Timer::after(Duration::from_millis(ms)).await;
        }

        cfg.compare_a = 0;
        cfg.compare_b = 0;
        pwm.set_config(&cfg);

        // Short refractory period so a burst of BEL bytes produces one clean beep.
        Timer::after(Duration::from_millis(30)).await;
        BEEP_SIGNAL.reset();
    }
}
