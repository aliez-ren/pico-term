//! What is on the screen outside of the app: the start, a crash, choosing a network, and updating.

use core::cell::RefCell;
use core::pin::{Pin, pin};

use embassy_futures::select::{Either, select};
use embassy_futures::yield_now;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use pico_term_core::app::PicoTermApp;
use pico_term_core::fixed::{Line, cut};
use pico_term_core::i18n::Text;
use pico_term_core::ime::DictFile;
use pico_term_core::key::Key;
use pico_term_core::renderer::StripRenderer;
use pico_term_core::update::SECTOR;
use pico_term_core::{splash, text};

use crate::display::PicoCalcDisplay;
use crate::hal::{MultiServerHal, ToConnect};
use crate::hw::{Download, FirmwareDictSource, HwCtx};
use crate::keyboard::PicoCalcKeyboard;
use crate::net::Dialer;
use crate::radio::Chip;
use crate::server_pool::ServerPool;
use crate::{core1, crash, keyboard, update};

/// Without a key for this long, the network that could not be joined is tried again.
const WIFI_RETRY: Duration = Duration::from_secs(20);

/// Runs the app with its servers until it needs another network, or has something to download.
pub(crate) async fn run_app(
    app: &mut PicoTermApp<FirmwareDictSource>,
    hw: &mut HwCtx,
    pool: &'static ServerPool,
    to_connect: ToConnect,
) {
    let mut hal = MultiServerHal::new(hw, pool, to_connect);
    app.init(&mut hal);
    while app.step(&mut hal).await {}
    if hal.link_down_since.is_some() {
        // Nobody answers any more, so do not wait for that.
        pool.disconnect_all();
    }
    app.shutdown(&mut hal).await;
}

/// Runs the Wi-Fi page until there is a network to join, or it is time to try the last one again.
pub(crate) async fn run_wifi_page(
    app: &mut PicoTermApp<FirmwareDictSource>,
    hw: &mut HwCtx,
    pool: &'static ServerPool,
    message: &str,
    retry: bool,
) {
    let opened = Instant::now();
    let mut hal = MultiServerHal::new(hw, pool, ToConnect::new());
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

/// Gets it, or says why not. Does not return with a new firmware.
pub(crate) async fn run_download(
    what: Download,
    app: &mut PicoTermApp<FirmwareDictSource>,
    hw: &mut HwCtx,
    chip: &mut Chip,
    dialer: Dialer,
    buffers: &mut update::Buffers,
) {
    chip.wake().await;
    let result = match what {
        Download::Firmware => get_update(app, hw, dialer, buffers).await,
        Download::Dictionary(file) => get_dictionary(file, app, hw, dialer, buffers).await,
    };
    let message = match result {
        Ok(true) => {
            let version = &buffers.firmware.version;
            app.draw_splash(&mut hw.display, &text::installing(version), now_ms());
            app.draw_status_bar(&mut hw.display, text::DO_NOT_SWITCH_OFF.get(), "");
            let leave = with_timeout(Duration::from_secs(2), chip.control.leave());
            let _ = while_waving(pin!(leave), app.renderer(), &mut hw.display).await;
            let turn = core1::last_turn().await;
            update::install(buffers, app.renderer(), &mut hw.display, turn)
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

/// What a download has to say, for whichever core draws it next.
struct News {
    /// Below the name.
    message: Option<Line>,
    /// In the status bar.
    status: Option<Line>,
    /// So much of the bar is full, once there is one.
    bar: Option<usize>,
}

impl News {
    const NONE: Self = Self { message: None, status: None, bar: None };
}

static NEWS: Mutex<CriticalSectionRawMutex, RefCell<News>> = Mutex::new(RefCell::new(News::NONE));

/// Has [`NEWS`] only while there is a download.
struct Progress {
    /// So many bytes were there when it said so last.
    shown: usize,
}

impl Progress {
    fn start(
        app: &mut PicoTermApp<FirmwareDictSource>,
        display: &mut PicoCalcDisplay,
        what: Text,
    ) -> Self {
        app.draw_splash(display, what.get(), now_ms());
        app.draw_status_bar(display, text::CONNECTING.get(), text::ESC_STOP.get());
        Self { shown: 0 }
    }

    fn step(&mut self, step: &update::Step<'_>) {
        let (message, status, bar) = match *step {
            update::Step::Found(version) => {
                (Some(text::getting(version)), cut(text::CONNECTING.get()), None)
            }
            // Not for each packet.
            update::Step::Got(done, total) if done >= self.shown + 16 * 1024 || done == total => {
                self.shown = done;
                let status = text::progress(done / 1024, total / 1024);
                // In KB, as this would be too much for 32 bits.
                (None, status, Some(splash::BAR_W * (done / 1024) / (total / 1024).max(1)))
            }
            update::Step::Got(..) => return,
        };
        NEWS.lock(|news| {
            let mut news = news.borrow_mut();
            if message.is_some() {
                news.message = message;
            }
            news.status = Some(status);
            news.bar = bar;
        });
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        NEWS.lock(|news| news.replace(News::NONE));
    }
}

/// Puts the dictionary on the SD card. Returns `false`, as there is nothing to install.
async fn get_dictionary(
    file: DictFile,
    app: &mut PicoTermApp<FirmwareDictSource>,
    hw: &mut HwCtx,
    dialer: Dialer,
    buffers: &mut update::Buffers,
) -> Result<bool, Line> {
    let sd = hw.sd.ok_or(text::DICTIONARY_NEEDS_CARD)?;
    let start = Instant::now();
    let is_there = {
        let mut screen = Progress::start(app, &mut hw.display, text::GETTING_DICTIONARY);
        let progress = &mut |step: &update::Step<'_>| screen.step(step);
        let work = update::download_dictionary(dialer, sd, file, hw.cfg.web, buffers, progress);
        while_waving(pin!(work), app.renderer(), &mut hw.display).await?
    };
    if is_there {
        app.downloaded(start.elapsed().as_secs(), sd.borrow().waited().as_secs());
    }
    Ok(false)
}

/// Puts the firmware into the PSRAM. The `buffers` say what of it is new. Returns whether the user wants it.
async fn get_update(
    app: &mut PicoTermApp<FirmwareDictSource>,
    hw: &mut HwCtx,
    dialer: Dialer,
    buffers: &mut update::Buffers,
) -> Result<bool, Line> {
    {
        let mut screen = Progress::start(app, &mut hw.display, text::LOOKING_FOR_UPDATE);
        let progress = &mut |step: &update::Step<'_>| screen.step(step);
        let work = update::download(dialer, &mut hw.psram, buffers, progress);
        while_waving(pin!(work), app.renderer(), &mut hw.display).await?;
    }
    let count = async {
        // Until the name moves.
        yield_now().await;
        buffers.leave_out(&mut hw.flash)
    };
    let sectors = while_waving(pin!(count), app.renderer(), &mut hw.display).await;
    let version = &buffers.firmware.version;
    if sectors == 0 {
        return Err(text::runs_already(version));
    }
    let kb = sectors * SECTOR / 1024;
    let message = text::ask_install(version, update::VERSION);
    app.draw_splash(&mut hw.display, &message, now_ms());
    app.draw_status_bar(&mut hw.display, &text::enter_installs(kb), text::ESC_NOT_NOW.get());
    loop {
        match while_waving(pin!(next_key()), app.renderer(), &mut hw.display).await {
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

/// The time for the name on the start screen. That it starts over after 49 days is not a problem.
pub(crate) fn now_ms() -> u32 {
    (Instant::now().as_millis() & 0xFFFF_FFFF) as u32
}

/// Does `work` while the name on the start screen moves. Core 1 draws it by itself, so nothing that
/// keeps this core busy stops it. Only while something else needs Core 1, this one draws.
/// By reference, as each future would be in the static memory twice otherwise.
#[expect(unsafe_code, reason = "Core 1 borrows what the future does")]
pub(crate) async fn while_waving<T>(
    work: Pin<&mut impl Future<Output = T>>,
    renderer: &mut StripRenderer,
    display: &mut PicoCalcDisplay,
) -> T {
    let play = async {
        loop {
            if keyboard::is_standby() {
                Timer::after(STANDBY_PAUSE).await;
            } else if core1::is_free() {
                let work = || {
                    let mut next = Instant::now();
                    while !core1::is_wanted() && !keyboard::is_standby() {
                        if Instant::now() < next {
                            core::hint::spin_loop();
                            continue;
                        }
                        // One that is late does not delay the others, unless it is very late.
                        next = (next + FRAME).max(Instant::now());
                        draw_moving(renderer, display);
                    }
                };
                // SAFETY: nobody forgets this future, which `select` drops at the latest.
                unsafe { core1::run_aside(work) }.await;
            } else {
                let next = Instant::now() + FRAME;
                draw_moving(renderer, display);
                Timer::at(next).await;
            }
        }
    };
    match select(work, pin!(play)).await {
        Either::First(done) => done,
        Either::Second(never) => never,
    }
}

/// From one picture of the name to the next.
const FRAME: Duration = Duration::from_micros(splash::FRAME_US as u64);
/// How often to see if the screen is on again.
const STANDBY_PAUSE: Duration = Duration::from_millis(100);

/// Draws the name as it is now, and the [`NEWS`].
fn draw_moving(renderer: &mut StripRenderer, display: &mut PicoCalcDisplay) {
    let ms = now_ms();
    let (message, status, bar) = NEWS.lock(|news| {
        let mut news = news.borrow_mut();
        (news.message.take(), news.status.take(), news.bar)
    });
    match message {
        Some(message) => renderer.draw_splash(display, &message, ms),
        None => renderer.draw_splash_name(display, ms),
    }
    if let Some(done) = bar {
        renderer.draw_splash_bar(display, done);
    }
    if let Some(status) = status {
        renderer.draw_status_bar(display, &status, text::ESC_STOP.get());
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
    kbd.light_up().await;
    display.turn_on();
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
