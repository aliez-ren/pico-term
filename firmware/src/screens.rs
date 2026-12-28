//! What is on the screen outside of the app: the start, a crash, choosing a network, and updating.

use core::cell::RefCell;
use core::pin::{Pin, pin};

use embassy_futures::select::{Either, select};
use embassy_net::Stack;
use embassy_time::{Duration, Instant, Ticker, Timer, with_timeout};
use pico_term_core::app::PicoTermApp;
use pico_term_core::fixed::Line;
use pico_term_core::key::Key;
use pico_term_core::renderer::StripRenderer;
use pico_term_core::update::SECTOR;
use pico_term_core::{splash, text};

use crate::display::PicoCalcDisplay;
use crate::hal::{MultiServerHal, ToConnect};
use crate::hw::{FirmwareDictSource, HwCtx};
use crate::keyboard::PicoCalcKeyboard;
use crate::net::Dialer;
use crate::server_pool::ServerPool;
use crate::{crash, keyboard, update};

/// Without a key for this long, the network that could not be joined is tried again.
const WIFI_RETRY: Duration = Duration::from_secs(20);

/// Runs the Wi-Fi page until there is a network to join, or it is time to try the last one again.
pub(crate) async fn run_wifi_page(
    app: &mut PicoTermApp<FirmwareDictSource>,
    hw: &mut HwCtx,
    (stack, pool): (Stack<'static>, &'static ServerPool),
    message: &str,
    retry: bool,
) {
    let opened = Instant::now();
    let mut hal = MultiServerHal::new(hw, stack, pool, ToConnect::new());
    let wrong_password = !retry && hal.hw.cfg.has_wifi();
    app.init_wifi_config(&mut hal, message, wrong_password);
    while app.step(&mut hal).await {
        if retry && hal.hw.last_activity.max(opened).elapsed() >= WIFI_RETRY {
            break;
        }
    }
}

/// Less may not last until the end of an update.
const UPDATE_MIN_BATTERY: u8 = 20;

/// Gets a new firmware and installs it, which does not return, or says why not.
pub(crate) async fn run_update(
    app: &mut PicoTermApp<FirmwareDictSource>,
    hw: &mut HwCtx,
    dialer: Dialer,
    buffers: &mut update::Buffers,
) {
    hw.mark_active().await;
    let message = match get_update(app, hw, dialer, buffers).await {
        Ok(true) => {
            let version = &buffers.firmware.version;
            app.draw_splash(&mut hw.display, &text::installing(version), splash::STILL);
            app.draw_status_bar(&mut hw.display, text::DO_NOT_SWITCH_OFF.get(), "");
            let _ = with_timeout(Duration::from_secs(2), hw.wifi_ctrl.leave()).await;
            update::install(buffers, &mut hw.display)
        }
        Ok(false) => return,
        Err(message) => message,
    };
    app.draw_splash(&mut hw.display, &message, splash::STILL);
    app.draw_status_bar(&mut hw.display, text::ANY_KEY.get(), "");
    next_key().await;
}

/// The key that is pressed next.
async fn next_key() -> Key {
    while keyboard::try_poll_key().is_some() {}
    loop {
        if let Some(key) = keyboard::try_poll_key() {
            return key;
        }
        Timer::after(Duration::from_millis(10)).await;
    }
}

/// Puts the firmware into the PSRAM. The `buffers` say what of it is new. Returns whether the user wants it.
async fn get_update(
    app: &mut PicoTermApp<FirmwareDictSource>,
    hw: &mut HwCtx,
    dialer: Dialer,
    buffers: &mut update::Buffers,
) -> Result<bool, Line> {
    app.draw_splash(&mut hw.display, text::LOOKING_FOR_UPDATE.get(), now_ms());
    app.draw_status_bar(&mut hw.display, text::CONNECTING.get(), text::ESC_STOP.get());
    let mut shown = 0;
    // For the progress and the name, which take turns.
    let screen = RefCell::new((&mut *app, &mut hw.display));
    let psram = &mut hw.psram;
    let progress = |step: update::Step<'_>| {
        let (app, display) = &mut *screen.borrow_mut();
        match step {
            update::Step::Found(version) => {
                app.draw_splash(*display, &text::getting(version), now_ms());
                app.draw_status_bar(*display, text::CONNECTING.get(), text::ESC_STOP.get());
            }
            // Not for each packet.
            update::Step::Got(done, total) if done >= shown + 64 * 1024 || done == total => {
                shown = done;
                let text = text::progress(done / 1024, total / 1024);
                app.draw_status_bar(*display, &text, text::ESC_STOP.get());
            }
            update::Step::Got(..) => {}
        }
    };
    // Not each frame, as drawing takes a quarter of the time then.
    let mut drawn = 0;
    let wave = |ms| {
        if ms >= drawn + 4 * splash::FRAME_MS {
            drawn = ms;
            let (app, display) = &mut *screen.borrow_mut();
            app.draw_splash_name(*display, ms);
        }
    };
    while_waving(pin!(update::download(dialer, psram, buffers, progress)), wave).await?;
    let sectors = buffers.leave_out(&mut hw.flash);
    let version = &buffers.firmware.version;
    if sectors == 0 {
        return Err(text::runs_already(version));
    }
    let kb = sectors * SECTOR / 1024;
    let message = text::ask_install(version, update::VERSION);
    app.draw_splash(&mut hw.display, &message, splash::STILL);
    app.draw_status_bar(&mut hw.display, &text::enter_installs(kb), text::ESC_NOT_NOW.get());
    loop {
        match next_key().await {
            Key::Enter if keyboard::battery_lasts(UPDATE_MIN_BATTERY) => return Ok(true),
            Key::Enter => {
                app.draw_status_bar(
                    &mut hw.display,
                    text::PLUG_IT_IN.get(),
                    text::ESC_NOT_NOW.get(),
                );
            }
            Key::Esc | Key::F(1) => return Ok(false),
            _ => {}
        }
    }
}

/// The time for the name on the start screen.
pub(crate) fn now_ms() -> u64 {
    Instant::now().as_millis()
}

/// Does `work` while a wave runs through the name on the start screen, which `draw` draws as it is
/// at a time.
/// By reference, as each future would be in the static memory twice otherwise.
pub(crate) async fn while_waving<T>(
    mut work: Pin<&mut impl Future<Output = T>>,
    mut draw: impl FnMut(u64),
) -> T {
    let mut frames = Ticker::every(Duration::from_millis(splash::FRAME_MS));
    loop {
        match select(work.as_mut(), frames.next()).await {
            Either::First(done) => return done,
            Either::Second(()) if keyboard::is_standby() => {}
            Either::Second(()) => draw(now_ms()),
        }
    }
}

/// Draws the initial hardware boot splash using a temporary `StripRenderer` in its own
/// non-inlined stack frame so those 6.4 KiB are popped immediately and never bloat `main`'s
/// async `poll()` stack during terminal snapshot decoding.
#[inline(never)]
pub(crate) fn draw_boot_splash(display: &mut PicoCalcDisplay) {
    let mut boot_renderer = StripRenderer::new();
    boot_renderer.draw_splash(display, "Starting…", splash::STILL);
    boot_renderer.draw_status_bar(display, "", "");
}

/// Shows why the last run ended, if it crashed, until a key is pressed.
pub(crate) async fn show_crash(display: &mut PicoCalcDisplay, kbd: &mut PicoCalcKeyboard<'_>) {
    let Some(report) = crash::unread() else {
        return;
    };
    draw_crash(display, report);
    // Keys from before the restart do not count.
    let start = Instant::now();
    while kbd.poll_key().await.is_none() || start.elapsed() < Duration::from_secs(1) {
        Timer::after(Duration::from_millis(10)).await;
    }
    crash::mark_read();
    draw_boot_splash(display);
}

#[inline(never)]
fn draw_crash(display: &mut PicoCalcDisplay, report: &str) {
    let mut renderer = StripRenderer::new();
    renderer.draw_status_screen(display, "PICO TERM crashed and started again", report);
    renderer.draw_status_bar(display, text::ANY_KEY.get(), "");
}
