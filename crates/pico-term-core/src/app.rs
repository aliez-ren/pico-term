//! Unified `#![no_std]` PicoCalc Rex application state machine (`PicoTermApp`).
//!
//! The RP2350 firmware (`firmware/`) is a thin HAL adapter implementing [`PlatformHal`] over
//! this application core, which keeps the features, keybindings, tree picker, input methods,
//! status bar, and terminal lifecycle testable without the PicoCalc: `scripts/test.sh` runs the
//! tests in an emulator, with servers that are made up.

mod hal;
mod pages;
mod panes;
mod picker;
mod servers;
mod terminal;
#[cfg(feature = "selftest")]
pub mod tests;

use pico_term_vt::memory::OnPage;

use crate::agents::AgentList;
use crate::config::{MAX_SERVERS, PicoConfig, RexServerProfile, ServerId, ThemeMode};
use crate::events::RexNotification;
use crate::fixed::{Line, Words, cut};
use crate::font::FontSize;
use crate::i18n::Language;
use crate::ime::{DictSource, Ime};
use crate::key::Key;
use crate::open_pane::OpenPane;
use crate::pages::{InputsNews, LanguagePage, ServerForm, SettingsPage, WifiPage};
use crate::prediction::Prediction;
use crate::reading::Reading;
use crate::renderer::{DisplaySink, Frame, StripRenderer};
use crate::tailscale::TailscalePage;
use crate::tree::{RowId, TreePickerState};
use crate::ui::{Battery, Tone, wifi_icon};
use crate::{apart, backend, i18n, text, words};

use pages::{Page, PageStack};
use picker::Closing;

pub use hal::{
    DataPoll, GiveUp, HalServerInfo, InputPath, LiveFrame, MAX_SCANNED, PlatformHal, frame_end,
};

/// How long the app says what it did, and what is new in another pane.
const TOAST_US: u64 = 4_000_000;
const NOTICE_US: u64 = 8_000_000;

/// The words that were chosen are saved when no key was pressed for this long, as nothing else happens
/// while the card is busy.
const SAVE_WORDS_IDLE_US: u64 = 3_000_000;

/// How long servers have to hear that the user left a pane, or that the app ends. Nothing more is sent to
/// one that did not answer before that.
const LEAVE_US: u64 = 1_000_000;
const SHUTDOWN_US: u64 = 3_000_000;

/// The keys with which the user does not wait for a pane to open, or for something else that takes a while.
const fn is_way_out(key: Key) -> bool {
    matches!(key, Key::Esc | Key::F(1 | 2))
}

/// The same in a pane, whose program gets the others.
const fn leaves_pane(key: Key) -> bool {
    matches!(key, Key::F(1 | 2))
}

#[expect(clippy::large_enum_variant, reason = "there is only one, in the app")]
enum AppMode {
    /// The list of panes, or that of agents.
    Picker,
    /// The last one is visible, and returns to the one before.
    Pages(PageStack),
    Terminal(OpenPane),
}

impl AppMode {
    fn pages(page: Page) -> Self {
        Self::Pages([page].into_iter().collect())
    }
}

/// What a notice says, and about which pane.
fn notice_text(tree: &TreePickerState, notice: &RexNotification) -> Line {
    match tree.find_pane(notice.server_id, &notice.block_id) {
        Some(pane) if notice.summary.is_empty() => cut(pane.title()),
        Some(pane) => words!("{}: {}", pane.title(), notice.summary),
        None => cut(&notice.summary),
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
    toast: Option<(Line, Tone, u64)>,
    closing: Option<Closing>,
    /// The pane that was opened last, and of the one before.
    last_pane: Option<RowId>,
    previous_pane: Option<RowId>,
    /// A server that was just found to have a new key.
    new_key: Option<ServerId>,
    /// The pane that a lost network closed.
    resume: Option<RowId>,
    /// Servers whose sessions changed since they were read.
    stale_servers: heapless::Vec<ServerId, MAX_SERVERS>,
    next_refresh_us: u64,
    /// The server that is being read. It has memory of the terminals.
    reading: Option<OnPage<Reading>>,
    /// Attempts to read a server that connected.
    bootstraps: usize,
    last_key_us: u64,
    ime: Ime<D>,
    /// Words were chosen since they were last saved, or since that failed.
    has_new_words: bool,
    /// If the app stopped for a dictionary, it goes on at this place of the page of the input methods.
    returns_to_inputs: Option<usize>,
    /// How that went.
    inputs_news: Option<InputsNews>,
    tree: TreePickerState,
    agents: AgentList,
    /// Whether [`AppMode::Picker`] has the list of agents instead of that of all panes.
    shows_agents: bool,
    bootstrapped_servers: heapless::Vec<ServerId, MAX_SERVERS>,
    mode: AppMode,
    need_full_redraw: bool,
    prediction: Prediction,
    /// What of the terminal is being drawn.
    frame: Frame,
    /// What was typed and not sent yet.
    typed: terminal::Input,
    /// The program rang the bell while a frame was drawn.
    bell_rang: bool,
    /// Keys were lost while a frame was drawn, with the connection.
    lost_keys: bool,
    /// New output is not drawn before this time ([`PlatformHal::now_us`]).
    next_live_draw_us: u64,
    /// When to look again at whether the last line of the terminal is still right, if it `may_differ`.
    next_bar_us: u64,
    bar_may_differ: bool,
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
    pub fn new(ime: Ime<D>) -> Self {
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
            stale_servers: heapless::Vec::new(),
            next_refresh_us: 0,
            reading: None,
            bootstraps: 0,
            last_key_us: 0,
            ime,
            has_new_words: false,
            returns_to_inputs: None,
            inputs_news: None,
            tree: TreePickerState::new(),
            agents: AgentList::default(),
            shows_agents: false,
            bootstrapped_servers: heapless::Vec::new(),
            mode: AppMode::Picker,
            need_full_redraw: true,
            prediction: Prediction::default(),
            frame: Frame::new(),
            typed: terminal::Input::new(),
            bell_rang: false,
            lost_keys: false,
            next_live_draw_us: 0,
            next_bar_us: 0,
            bar_may_differ: false,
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
    pub fn draw_splash<S: DisplaySink>(&mut self, display: &mut S, message: &str, ms: u32) {
        self.renderer.draw_splash(display, message, ms);
    }

    /// For the start screen while it moves.
    pub const fn renderer(&mut self) -> &mut StripRenderer {
        &mut self.renderer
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
        // It was for that pane.
        self.typed.clear();
        self.lost_keys = false;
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
        message: &str,
        wrong_password: bool,
    ) {
        self.release_terminal_resources();
        self.ime.clear();
        self.ime_bar_dirty = false;
        let cfg = hal.config();
        self.apply_config(cfg);
        let page = if cfg.language.is_none() && !cfg.has_wifi() {
            Page::Language(LanguagePage::default())
        } else {
            let mut page = WifiPage::new(cfg, message, true);
            if wrong_password {
                page.correct_password();
            }
            Page::Wifi(page)
        };
        self.mode = AppMode::pages(page);
        self.need_full_redraw = true;
    }

    /// Initializes the app on the list of panes. Servers show up in it as they connect.
    pub fn init<H: PlatformHal>(&mut self, hal: &mut H) {
        self.release_terminal_resources();
        self.stop_reading(hal);
        self.bootstrapped_servers.clear();
        self.stale_servers.clear();
        self.notice = None;
        self.ime.clear();
        self.ime_bar_dirty = false;
        let cfg = hal.config();
        self.apply_config(cfg);
        self.mode = if cfg.servers.is_empty() && cfg.web {
            // They are all in the Tailscale network.
            AppMode::pages(Page::Tailscale(TailscalePage::new(cfg.tailscale)))
        } else if cfg.servers.is_empty() {
            // Without one there is nothing else to do.
            let form = ServerForm::new(None, RexServerProfile::default());
            AppMode::pages(Page::Server(form))
        } else {
            AppMode::Picker
        };
        self.sync_servers(hal);
        // There may be a new one.
        self.ime.look_for_dictionaries();
        if let Some(at) = self.returns_to_inputs.take() {
            self.open_page(Page::Settings(SettingsPage::for_inputs(hal.about())));
            self.open_inputs(hal, at);
        }
        self.need_full_redraw = true;
    }

    /// The dictionary came in so many seconds, and so many of them were for the card.
    pub fn downloaded(&mut self, all: u64, card: u64) {
        self.inputs_news = Some(InputsNews::Downloaded(all, card));
    }

    /// Cleanly closes any open data stream and returns block ownership to Rex before exit.
    pub async fn shutdown<H: PlatformHal>(&mut self, hal: &mut H) {
        // Servers that do not answer do not hold up what comes next.
        self.stop_reading(hal);
        hal.give_up(Some(GiveUp::AfterUs(SHUTDOWN_US)));
        self.close_terminal(hal).await;
        hal.settle().await;
        hal.give_up(None);
        self.save_words(hal);
        self.bootstrapped_servers.clear();
        self.tree.set_filter(None);
        self.tree.sync_servers([], None);
    }

    /// Saves which words were chosen, as they come first the next time.
    fn save_words<H: PlatformHal>(&mut self, hal: &mut H) {
        // Without a card, the next word is soon enough to try again.
        if core::mem::take(&mut self.has_new_words) && hal.save_userdb(self.ime.userdb()) {
            self.ime.userdb_mut().clear_dirty();
        }
    }

    /// Says what was done, for a while.
    fn say<'a, H: PlatformHal>(&mut self, hal: &H, text: impl Into<Words<'a>>, tone: Tone) {
        self.toast = Some((text.into().into_line(), tone, hal.now_us() + TOAST_US));
        self.redraw_toast();
    }

    /// Says at once what is being done, before something that takes a while.
    async fn say_now<'a, H: PlatformHal>(&mut self, hal: &mut H, text: impl Into<Words<'a>>) {
        self.say(hal, text, Tone::Dim);
        self.draw_list(hal).await;
    }

    /// Has the list of panes or the last line of the terminal drawn again, which show how things are.
    fn redraw_status(&mut self) {
        self.need_full_redraw |= matches!(self.mode, AppMode::Picker);
        self.ime_bar_dirty = true;
    }

    /// Has all but the terminal drawn again, and its last line: a toast changed.
    fn redraw_toast(&mut self) {
        self.need_full_redraw |= !matches!(self.mode, AppMode::Terminal(_));
        self.ime_bar_dirty = true;
    }

    fn ingest_notifications<H: PlatformHal>(&mut self, hal: &mut H) {
        let mut is_any = false;
        while let Some(notice) = hal.next_notification() {
            is_any = true;
            // What is on the screen is no news.
            if !matches!(&self.mode, AppMode::Terminal(open) if notice.is_about(open.pane())) {
                self.notice = Some((notice, hal.now_us() + NOTICE_US));
            }
        }
        if !is_any {
            return;
        }
        if self.sound {
            hal.notify_sound();
        }
        self.redraw_status();
    }

    /// Draws the list of panes, or the page that is open.
    async fn draw_list<H: PlatformHal>(&mut self, hal: &mut H) {
        self.need_full_redraw = false;
        if let AppMode::Pages(_) = self.mode {
            apart!(self.draw_page(hal));
        } else {
            apart!(self.draw_picker(hal));
        }
    }

    fn toggle_font<H: PlatformHal>(&mut self, hal: &mut H) {
        let next = self.renderer.font().toggle();
        self.set_font(next);
        hal.config_mut().font = next;
        let _ = hal.save_config();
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
        hal.config_mut().theme = next;
        let _ = hal.save_config();

        if self.tree.panes().next().is_none() {
            self.say(hal, text::theme(next.label()), Tone::Dim);
            return;
        }
        self.say_now(hal, text::theme_syncing(next.label())).await;
        self.stop_reading(hal);
        hal.give_up(Some(GiveUp::OnKey(is_way_out)));
        let mut apps = 0;
        for server_id in self.bootstrapped_servers.clone() {
            apps += backend::switch_app_themes(hal, server_id, next).await;
        }
        let mut synced = 0;
        for pane in self.tree.panes() {
            let (server, session, block) = (pane.server_id(), pane.session_id(), pane.block_id());
            synced += usize::from(backend::set_pane_theme(hal, server, session, block, next).await);
        }
        hal.give_up(None);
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
                self.resume = Some(open.pane().id());
            }
            return false;
        }
        self.ingest_notifications(hal);
        while let Some(change) = hal.next_status() {
            if self.tree.set_status(&change) {
                self.redraw_status();
            }
            if let Some(reading) = &mut self.reading {
                reading.note_status(&change);
            }
        }
        while let Some(change) = hal.next_size() {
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
            self.redraw_status();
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
            self.redraw_status();
        }
        let caps_lock = hal.caps_lock();
        if caps_lock != self.caps_lock {
            self.caps_lock = caps_lock;
            self.ime_bar_dirty = true;
        }
        if self.toast.as_ref().is_some_and(|toast| now >= toast.2) {
            self.toast = None;
            self.redraw_toast();
        }
        if !standby && self.notice.as_ref().is_some_and(|notice| now >= notice.1) {
            self.notice = None;
            self.redraw_status();
        }
        if self.has_new_words && now >= self.last_key_us + SAVE_WORDS_IDLE_US {
            self.save_words(hal);
        }
        hal.decodes(matches!(&self.mode, AppMode::Terminal(open) if open.is_loading())).await;
        match &self.mode {
            AppMode::Picker => apart!(self.step_picker(hal)),
            AppMode::Pages(_) => return apart!(self.step_pages(hal)),
            AppMode::Terminal(_) => self.step_terminal(hal).await,
        }
        true
    }
}
