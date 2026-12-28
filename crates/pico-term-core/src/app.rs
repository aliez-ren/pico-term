//! Unified `#![no_std]` PicoCalc Rex application state machine (`PicoTermApp`).
//!
//! The RP2350 firmware (`firmware/`) is a thin HAL adapter implementing [`PlatformHal`] over
//! this application core, which keeps the features, keybindings, tree picker, input methods,
//! status bar, and terminal lifecycle testable on the host.

mod hal;
mod pages;
mod panes;
mod picker;
mod servers;
mod terminal;
#[cfg(feature = "selftest")]
pub mod tests;

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::agents::AgentList;
use crate::config::{PicoConfig, RexServerProfile, ThemeMode};
use crate::events::RexNotification;
use crate::font::FontSize;
use crate::i18n::Language;
use crate::ime::{DictSource, Ime};
use crate::open_pane::OpenPane;
use crate::pages::{LanguagePage, ServerForm, WifiPage};
use crate::prediction::Prediction;
use crate::renderer::{DisplaySink, StripRenderer};
use crate::tailscale::TailscalePage;
use crate::tree::TreePickerState;
use crate::ui::{Battery, Hint, Tone, wifi_icon};
use crate::{backend, i18n, text};

use pages::Page;
use picker::Closing;

pub use hal::{DataPoll, HalServerInfo, PlatformHal};

/// Platform memory limits for `PicoTermApp` (defaults match PicoCalc hardware constraints).
#[derive(Debug, Clone, Copy)]
pub struct AppConfig {
    /// Maximum snapshot buffer size accepted by `SnapshotAssembler`.
    pub max_snapshot_bytes: usize,
    /// Number of scrollback history pages decoded by `libghostty-vt` (`Some(0)` = viewport only).
    pub max_history_pages: Option<usize>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self { max_snapshot_bytes: 4 * 1024 * 1024, max_history_pages: Some(0) }
    }
}

impl AppConfig {
    #[must_use]
    pub const fn rp2350() -> Self {
        Self {
            // Applies only to the up-to-READY active viewport prefix; history records
            // after TAG_READY are streamed & skipped with 0 bytes of SRAM.
            max_snapshot_bytes: 160 * 1024,
            max_history_pages: Some(0),
        }
    }
}

/// How long the app says what it did, and what is new in another pane.
const TOAST_US: u64 = 4_000_000;
const NOTICE_US: u64 = 8_000_000;

#[expect(clippy::large_enum_variant, reason = "there is only one, in the app")]
enum AppMode {
    /// The list of panes, or that of agents.
    Picker,
    /// The last one is visible, and returns to the one before.
    Pages(Vec<Page>),
    Terminal(OpenPane),
}

/// What a notice says, and about which pane.
fn notice_text(tree: &TreePickerState, notice: &RexNotification) -> String {
    match tree.find_pane(&notice.server_id, &notice.block_id) {
        Some(pane) if notice.summary.is_empty() => pane.title.clone(),
        Some(pane) => format!("{}: {}", pane.title, notice.summary),
        None => notice.summary.clone(),
    }
}

/// Single shared `#![no_std]` application core for PicoCalc `pico-term`.
#[expect(clippy::struct_excessive_bools, reason = "independent facts about the app")]
pub struct PicoTermApp<D: DictSource> {
    renderer: StripRenderer,
    theme: ThemeMode,
    /// Whether there is any sound.
    sound: bool,
    /// What another pane just reported, and until when to say so.
    notice: Option<(RexNotification, u64)>,
    /// What the app did, and until when to say so.
    toast: Option<(String, Tone, u64)>,
    closing: Option<Box<Closing>>,
    /// Server and block of the pane that was opened last, and of the one before.
    last_pane: Option<(String, String)>,
    previous_pane: Option<(String, String)>,
    /// A server that was just found to have a new key.
    new_key: Option<String>,
    /// The pane that a lost network closed.
    resume: Option<(String, String)>,
    /// Servers whose sessions changed since they were read.
    stale_servers: Vec<String>,
    next_refresh_us: u64,
    /// Attempts to read a server that connected.
    bootstraps: usize,
    last_key_us: u64,
    ime: Ime<D>,
    tree: TreePickerState,
    agents: AgentList,
    /// Whether [`AppMode::Picker`] has the list of agents instead of that of all panes.
    shows_agents: bool,
    bootstrapped_servers: Vec<String>,
    mode: AppMode,
    cfg: AppConfig,
    need_full_redraw: bool,
    prediction: Prediction,
    /// New output is not drawn before this time ([`PlatformHal::now_us`]).
    next_live_draw_us: u64,
    /// Since when the program is in the middle of a frame.
    frame_since_us: Option<u64>,
    last_output_us: u64,
    ime_bar_dirty: bool,
    last_battery: Option<Battery>,
    /// For the strength of the signal.
    wifi_icon: Option<char>,
    caps_lock: bool,
    /// Nothing is drawn in standby, see [`PlatformHal::is_standby`].
    standby: bool,
}

impl<D: DictSource> PicoTermApp<D> {
    #[must_use]
    pub fn new(ime: Ime<D>, cfg: AppConfig) -> Self {
        Self {
            renderer: StripRenderer::new(),
            theme: ThemeMode::Dark,
            sound: true,
            notice: None,
            toast: None,
            closing: None,
            last_pane: None,
            previous_pane: None,
            new_key: None,
            resume: None,
            stale_servers: Vec::new(),
            next_refresh_us: 0,
            bootstraps: 0,
            last_key_us: 0,
            ime,
            tree: TreePickerState::new(),
            agents: AgentList::default(),
            shows_agents: false,
            bootstrapped_servers: Vec::new(),
            mode: AppMode::Picker,
            cfg,
            need_full_redraw: true,
            prediction: Prediction::default(),
            next_live_draw_us: 0,
            frame_since_us: None,
            last_output_us: 0,
            ime_bar_dirty: false,
            last_battery: None,
            wifi_icon: None,
            caps_lock: false,
            standby: false,
        }
    }

    pub fn set_theme(&mut self, theme: ThemeMode) {
        self.theme = theme;
        self.renderer.set_theme(theme);
    }

    /// Only while no pane is open, as panes have the size of the screen in one font.
    pub fn set_font(&mut self, font: FontSize) {
        self.renderer.set_font(font);
        self.ime.set_font(font);
    }

    /// Reuses the app's single `StripRenderer` for the start screen
    /// (avoiding a duplicate 6.25 KiB strip buffer in firmware `main`).
    pub fn draw_splash<S: DisplaySink>(&mut self, display: &mut S, message: &str, ms: u64) {
        self.renderer.draw_splash(display, message, ms);
    }

    /// Draws only the name on the start screen again, as it is at `ms`.
    pub fn draw_splash_name<S: DisplaySink>(&mut self, display: &mut S, ms: u64) {
        self.renderer.draw_splash_name(display, ms);
    }

    /// Reuses the app's single `StripRenderer` to draw the bottom status bar.
    pub fn draw_status_bar<S: DisplaySink>(&mut self, display: &mut S, left: &str, right: &str) {
        self.renderer.draw_status_bar(display, left, right);
    }

    /// Immediately drops any active `Terminal`, `SnapshotAssembler`,
    /// and `PsramScrollback` so `libghostty-vt` live RAM drops back to 0 bytes before
    /// opening another pane or switching servers.
    fn release_terminal_resources(&mut self) {
        if matches!(self.mode, AppMode::Terminal(_)) {
            self.mode = AppMode::Picker;
        }
    }

    pub fn apply_config(&mut self, cfg: &PicoConfig) {
        i18n::set_language(cfg.language.unwrap_or_default());
        // This makes the rows again, some of which say what can be added.
        self.tree.set_tags(cfg.tags.clone());
        self.set_theme(cfg.theme);
        self.set_font(cfg.font);
        self.sound = cfg.sound;
        self.ime.set_methods(cfg.input_methods());
    }

    /// Initializes the app on the Wi-Fi page, which it leaves only to join a network. On the first
    /// start, the page for the language comes before it.
    pub fn init_wifi_config<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        message: impl Into<String>,
        wrong_password: bool,
    ) {
        self.release_terminal_resources();
        self.ime.clear();
        self.ime_bar_dirty = false;
        let cfg = hal.load_config();
        self.apply_config(&cfg);
        let page = if cfg.language.is_none() && !cfg.has_wifi() {
            Page::Language(LanguagePage::default())
        } else {
            let mut page = WifiPage::new(cfg, message, true);
            if wrong_password {
                page.correct_password();
            }
            Page::Wifi(page)
        };
        self.mode = AppMode::Pages(alloc::vec![page]);
        self.need_full_redraw = true;
    }

    /// Initializes the app on the list of panes. Servers show up in it as they connect.
    pub fn init<H: PlatformHal>(&mut self, hal: &mut H) {
        self.release_terminal_resources();
        self.bootstrapped_servers.clear();
        self.stale_servers.clear();
        self.notice = None;
        self.ime.clear();
        self.ime_bar_dirty = false;
        let cfg = hal.load_config();
        self.apply_config(&cfg);
        self.mode = if cfg.servers.is_empty() && cfg.web {
            // They are all in the Tailscale network.
            AppMode::Pages(alloc::vec![Page::Tailscale(TailscalePage::new(cfg.tailscale))])
        } else if cfg.servers.is_empty() {
            // Without one there is nothing else to do.
            let form = ServerForm::new(None, RexServerProfile::default());
            AppMode::Pages(alloc::vec![Page::Server(form)])
        } else {
            AppMode::Picker
        };
        self.sync_servers(hal);
        self.need_full_redraw = true;
    }

    /// Cleanly closes any open data stream and returns block ownership to Rex before exit.
    pub async fn shutdown<H: PlatformHal>(&mut self, hal: &mut H) {
        self.close_terminal(hal).await;
        self.bootstrapped_servers.clear();
        self.tree.set_filter(None);
        self.tree.sync_servers(Vec::new(), None);
    }

    /// Says what was done, for a while.
    fn say<H: PlatformHal>(&mut self, hal: &H, text: impl Into<String>, tone: Tone) {
        self.toast = Some((text.into(), tone, hal.now_us() + TOAST_US));
        self.need_full_redraw |= !matches!(self.mode, AppMode::Terminal(_));
        self.ime_bar_dirty = true;
    }

    /// Says at once what is being done, before something that takes a while.
    fn say_now<H: PlatformHal>(&mut self, hal: &mut H, text: impl Into<String>) {
        self.say(hal, text, Tone::Dim);
        self.draw_list(hal);
    }

    fn ingest_notifications<H: PlatformHal>(&mut self, hal: &mut H, new: Vec<RexNotification>) {
        if new.is_empty() {
            return;
        }
        if self.sound {
            hal.notify_sound();
        }
        // What is on the screen is no news.
        let open = match &self.mode {
            AppMode::Terminal(open) => Some(open.pane()),
            _ => None,
        };
        let is_news = |notice: &RexNotification| !open.is_some_and(|pane| notice.is_about(pane));
        if let Some(notice) = new.into_iter().rfind(is_news) {
            self.notice = Some((notice, hal.now_us() + NOTICE_US));
        }
        self.need_full_redraw |= matches!(self.mode, AppMode::Picker);
        self.ime_bar_dirty = true;
    }

    /// Draws the list of panes, or the page that is open.
    fn draw_list<H: PlatformHal>(&mut self, hal: &mut H) {
        self.need_full_redraw = false;
        let toast = self.toast.as_ref().map(|(text, tone, _)| (text.as_str(), *tone));
        let joined = hal.joined_wifi();
        let page = match &mut self.mode {
            AppMode::Pages(pages) => pages.last_mut(),
            _ => None,
        };
        let Some(page) = page else {
            self.draw_picker(hal, joined);
            return;
        };
        if let Page::Tailscale(page) = page
            && let Some((qr, url)) = page.login()
        {
            let header = (text::TAILSCALE.get(), text::TS_SCAN_THIS.get());
            let hints: &[Hint<'_>] = &[("X", text::TURN_OFF), ("Esc", text::BACK_WHILE_IT_GOES_ON)];
            self.renderer.draw_qr(hal.display_mut(), header, (qr, url), hints);
            return;
        }
        let mut top = *page.top();
        let servers = &self.tree.servers;
        let state =
            |idx| servers.iter().find(|s| s.config_idx == Some(idx)).map(|s| s.state.clone());
        let mut view = match &*page {
            Page::Language(page) => page.view(),
            Page::Settings(page) => page.view(),
            Page::Wifi(page) => page.view(joined.as_deref()),
            Page::Servers(page) => page.view(state),
            Page::Server(page) => page.view(),
            Page::Tailscale(page) => page.view(),
            Page::HostKey(page) => page.view(),
            Page::Help(page) => page.view(),
        };
        // Questions and mistakes are more important.
        if let Some((text, tone)) = toast
            && view.info_tone != Tone::Warn
        {
            (view.info, view.info_tone) = (Cow::Borrowed(text), tone);
        }
        self.renderer.draw_view(hal.display_mut(), &view, &mut top);
        drop(view);
        *page.top() = top;
    }

    fn toggle_font<H: PlatformHal>(&mut self, hal: &mut H) {
        let next = self.renderer.font().toggle();
        self.set_font(next);
        let mut cfg = hal.load_config();
        cfg.font = next;
        let _ = hal.save_config(&cfg);
        let text = text::text_size(next.label(), next.cols(), next.rows());
        self.say(hal, text, Tone::Dim);
    }

    /// Toggles Dark/Light mode locally (UI + persisted config) and syncs the new scheme
    /// to every connected Rex server:
    /// 1. Connected desktop/mobile Rex app clients via `client.perform("client.appearance.switch_mode")`
    /// 2. Every terminal block on each server via `com.superlogical.terminal.set_theme`
    async fn toggle_theme_and_sync<H: PlatformHal>(&mut self, hal: &mut H) {
        let next = self.theme.toggle();
        self.set_theme(next);

        // Persist theme preference to SD card / host config.
        let mut cfg = hal.load_config();
        cfg.theme = next;
        let _ = hal.save_config(&cfg);

        let panes = self.tree.ordered_panes.clone();
        if panes.is_empty() {
            self.say(hal, text::theme(next.label()), Tone::Dim);
            return;
        }
        self.say_now(hal, text::theme_syncing(next.label()));
        let mut apps = 0;
        for server_id in self.bootstrapped_servers.clone() {
            apps += backend::switch_app_themes(hal, &server_id, next).await;
        }
        let mut synced = 0;
        for pane in &panes {
            let (server, session, block) = (&pane.server_id, &pane.session_id, &pane.block_id);
            synced += usize::from(backend::set_pane_theme(hal, server, session, block, next).await);
        }
        let text = match (synced, apps) {
            (0, 0) => text::theme(next.label()),
            (_, 0) => text::theme_panes(next.label(), synced),
            _ => text::theme_panes_apps(next.label(), synced, apps),
        };
        self.say(hal, text, Tone::Dim);
    }

    fn change_language(&mut self, language: Language) {
        i18n::set_language(language);
        self.tree.rebuild_rows(None);
        // The numbers of tabs are part of what was read.
        self.read_all_again();
        self.need_full_redraw = true;
    }

    /// Executes one frame/tick of the application loop.
    /// Returns `true` to continue running, or `false` if the network is lost, another one is to be
    /// joined, or a new firmware is to be installed.
    pub async fn step<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        if !matches!(self.mode, AppMode::Pages(_)) && hal.is_network_lost() {
            if let AppMode::Terminal(open) = &self.mode {
                self.resume = Some((open.pane().server_id.clone(), open.pane().block_id.clone()));
            }
            return false;
        }
        let notices = hal.poll_notifications();
        self.ingest_notifications(hal, notices);
        for change in hal.poll_statuses() {
            let is_news = self.tree.set_status(&change);
            self.need_full_redraw |= is_news && matches!(self.mode, AppMode::Picker);
            self.ime_bar_dirty |= is_news;
        }
        for change in hal.poll_sizes() {
            if let AppMode::Terminal(open) = &mut self.mode {
                self.ime_bar_dirty |= open.note_size(&change);
            }
        }
        let now = hal.now_us();
        let standby = hal.is_standby();
        if self.standby && !standby {
            self.need_full_redraw = true;
            // The user has heard it, but not seen it yet.
            if let Some(notice) = &mut self.notice {
                notice.1 = now + NOTICE_US;
            }
        }
        self.standby = standby;
        let battery = hal.battery().await;
        if battery != self.last_battery {
            let was_fine = self.last_battery.is_none_or(|b| !b.is_low());
            self.last_battery = battery;
            self.need_full_redraw |= matches!(self.mode, AppMode::Picker);
            self.ime_bar_dirty = true;
            if let Some(battery) = battery.filter(|b| b.is_low() && was_fine) {
                self.say(hal, text::battery_low(battery.percent), Tone::Warn);
                if self.sound {
                    hal.beep();
                }
            }
        }
        let wifi_icon = hal.wifi_rssi().await.map(wifi_icon);
        if wifi_icon != self.wifi_icon {
            self.wifi_icon = wifi_icon;
            self.need_full_redraw |= matches!(self.mode, AppMode::Picker);
            self.ime_bar_dirty = true;
        }
        let caps_lock = hal.caps_lock();
        if caps_lock != self.caps_lock {
            self.caps_lock = caps_lock;
            self.ime_bar_dirty = true;
        }
        if self.toast.as_ref().is_some_and(|toast| now >= toast.2) {
            self.toast = None;
            self.need_full_redraw |= !matches!(self.mode, AppMode::Terminal(_));
            self.ime_bar_dirty = true;
        }
        if !standby && self.notice.as_ref().is_some_and(|notice| now >= notice.1) {
            self.notice = None;
            self.need_full_redraw |= matches!(self.mode, AppMode::Picker);
            self.ime_bar_dirty = true;
        }
        match &self.mode {
            AppMode::Picker => self.step_picker(hal).await,
            AppMode::Pages(_) => return self.step_pages(hal).await,
            AppMode::Terminal(_) => return self.step_terminal(hal).await,
        }
        true
    }
}
