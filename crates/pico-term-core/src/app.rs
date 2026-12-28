//! Unified `#![no_std]` PicoCalc Rex application state machine (`PicoTermApp`).
//!
//! The RP2350 firmware (`firmware/`) is a thin HAL adapter implementing [`PlatformHal`] over
//! this application core, which keeps the features, keybindings, tree picker, input methods,
//! status bar, and terminal lifecycle testable on the host.

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use pico_term_vt::num::to_u32;
use pico_term_vt::{Rgb, Terminal, VtError, memory_stats};
use serde_json::Value;

use crate::agents::{AgentList, pane_tone};
use crate::backend;
use crate::config::{PicoConfig, RexServerProfile, ServerKind, ThemeMode, WifiAp};
use crate::font::FontSize;
use crate::herdr::FirstPaint;
use crate::i18n::{self, Language, Text};
use crate::ime::{DictSource, Ime, ImeAction, InputMethod};
use crate::key::Key;
use crate::pages::{
    FormAction, HelpPage, HostKeyAction, HostKeyPage, LanguageAction, LanguagePage, ServerForm,
    ServersAction, ServersPage, SettingsAction, SettingsPage, WifiAction, WifiPage, server_look,
};
use crate::prediction::Prediction;
use crate::protocol::{
    New, PaneEntry, PickerRow, PickerRowKind, RexNotification, ServerConnState, ServerNode,
    SizeChange, StatusChange, TreePickerState,
};
use crate::psram::{PARKED_PSRAM_AREA, PsramStore, SNAPSHOT_PSRAM_AREA};
use crate::renderer::{DisplaySink, StripRenderer, scroll_thumb};
use crate::scrollback::{LineView, Scroll, Scrollback, position_label};
use crate::snapshot_stream::{SnapshotAssembler, SnapshotError, SnapshotEvent};
use crate::tailscale::{TailscaleAction, TailscalePage, TailscaleRequest, TailscaleView};
use crate::text;
use crate::ui::{Bar, Battery, Hint, Logo, Row, Tone, View, view_rows, wifi_icon};

/// Result of a non-blocking (or short-timeout) poll on `/api/data`.
pub enum DataPoll {
    None,
    Chunk(Vec<u8>),
    /// There was no room for some output, so nothing more comes until the stream is opened again.
    Lost,
    Closed,
}

/// Snapshot of one managed Rex server slot reported by the HAL to `PicoTermApp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HalServerInfo {
    pub server_id: String,
    pub label: String,
    pub config_idx: Option<usize>,
    pub state: ServerConnState,
}

/// Platform Hardware Abstraction Layer (implemented by the RP2350 Embassy HAL and by the tests).
#[expect(async_fn_in_trait, reason = "nothing here asks for `Send` futures")]
pub trait PlatformHal {
    type Display: DisplaySink;
    type Psram: PsramStore;

    fn display_mut(&mut self) -> &mut Self::Display;
    fn psram_mut(&mut self) -> &mut Self::Psram;

    /// Draws something that takes long, on another core if there is one. The network and the keyboard
    /// go on meanwhile, but nothing else of the app. That core has a small stack: `Terminal::vt_write`
    /// needs far more.
    async fn draw<R: Send>(&mut self, work: impl FnOnce(&mut Self::Display) -> R + Send) -> R {
        work(self.display_mut())
    }

    /// Ordered list of all managed / saved Rex servers and their live connection states.
    fn servers(&self) -> Vec<HalServerInfo>;

    /// Monotonic clock in microseconds.
    fn now_us(&self) -> u64;

    /// Polls the next keyboard input event (non-blocking).
    async fn poll_key(&mut self) -> Option<Key>;

    /// Lets the keyboard and the network work while there is nothing to do on a page that does
    /// not wait for anything else.
    async fn idle(&mut self) {}

    /// The battery, if there is one that can be read.
    async fn battery(&mut self) -> Option<Battery> {
        None
    }

    /// How strong the signal of the Wi-Fi network that we are in is, in dBm.
    async fn wifi_rssi(&mut self) -> Option<i16> {
        None
    }

    /// Whether Caps Lock is on.
    fn caps_lock(&self) -> bool {
        false
    }

    /// Whether the user turned the lights off: nobody sees the screen, but wants to hear the news.
    fn is_standby(&self) -> bool {
        false
    }

    /// Plays a short, non-blocking terminal BEL (`0x07`) audio beep (PicoCalc PWM speaker / host alert).
    fn beep(&mut self) {}

    /// Plays a distinct non-blocking chime for Rex server task/desktop notifications.
    fn notify_sound(&mut self) {}

    /// Drains any newly arrived Rex server notifications across all connected servers (non-blocking).
    fn poll_notifications(&mut self) -> Vec<RexNotification> {
        Vec::new()
    }

    /// Drains what programs said that they are doing since the last call, on all servers. Only the
    /// last of each pane matters.
    fn poll_statuses(&mut self) -> Vec<StatusChange> {
        Vec::new()
    }

    /// Drains the sizes that terminals got since the last call, on all servers. Only the last of each
    /// pane matters.
    fn poll_sizes(&mut self) -> Vec<SizeChange> {
        Vec::new()
    }

    /// Calls a `rex.control.v1` JSON RPC method on `server_id` and awaits its response payload.
    async fn control_rpc_raw(
        &mut self,
        server_id: &str,
        method: &str,
        payload: &Value,
    ) -> Result<Value, ()>;

    /// Polls all connected servers for incoming `rex.control.v1` events or connection state
    /// transitions (e.g. background server finished connecting or disconnected).
    /// Returns the list of `server_id`s that need tree/session refresh.
    async fn poll_control_events(&mut self) -> Vec<String>;

    /// Calls a JSON-RPC method of herdr-core and returns the message that answers it.
    async fn json_rpc(
        &mut self,
        _server_id: &str,
        _method: &str,
        _params: &Value,
    ) -> Result<Vec<u8>, ()> {
        Err(())
    }

    /// Opens the terminal stream on `server_id`. `request` is the single-use ticket for the
    /// `/api/data` stream of Rex, or the JSON parameters of herdr-core's `terminal.attach`.
    async fn open_data_stream(&mut self, server_id: &str, request: &str) -> Result<(), ()>;

    /// Bytes of history in the terminal stream that were dropped without giving them to the app.
    fn dropped_history(&mut self) -> usize {
        0
    }

    /// Sends input to the program on the terminal stream (herdr-core only).
    async fn write_data_stream(&mut self, _input: &[u8]) -> Result<(), ()> {
        Err(())
    }

    /// Immediately closes the active `/api/data` stream (WS Close + socket/channel teardown).
    async fn close_data_stream(&mut self);

    /// Polls the next binary chunk (or close notification) from `/api/data`.
    /// When `wait` is `false`, returns immediately if no chunk is already buffered
    /// (avoiding artificial trailing timeouts after a burst before rendering).
    async fn poll_data_chunk(&mut self, wait: bool) -> Result<DataPoll, ()>;

    /// Requests connecting an additional (or disconnected) saved server `config_idx` into the
    /// multi-server pool without tearing down already-connected servers.
    async fn connect_server(&mut self, _config_idx: usize) -> Result<(), String> {
        Err(text::NOT_CONNECTED.into())
    }

    /// Persists updated `UserDb` binary bytes to SD card / host storage.
    fn save_userdb(&mut self, bytes: &[u8]) -> bool;

    /// Loads saved Wi-Fi & Rex connection configuration from SD card / host disk.
    fn load_config(&mut self) -> PicoConfig {
        PicoConfig::default()
    }

    /// Saves Wi-Fi & Rex connection configuration to SD card / host disk.
    fn save_config(&mut self, _cfg: &PicoConfig) -> bool {
        false
    }

    /// The Wi-Fi network that we are in.
    fn joined_wifi(&self) -> Option<String> {
        None
    }

    /// Facts about the device for the settings page.
    fn about(&self) -> Vec<(Text, String)> {
        Vec::new()
    }

    /// Sets the brightness of the screen and the keys, in percent. `save_config` does, too.
    fn set_lights(&mut self, _screen: u8, _keys: u8) {}

    /// Scans nearby Wi-Fi networks (CYW43439 on RP2350).
    async fn scan_wifi(&mut self) -> Vec<WifiAp> {
        Vec::new()
    }

    /// Returns `true` if the underlying Wi-Fi / network link has dropped and the
    /// outer firmware loop should automatically rejoin Wi-Fi and reconnect servers.
    fn is_network_lost(&mut self) -> bool {
        false
    }

    /// Notes that the network in `cfg` is the one to join, once the app stops for it. It is worth
    /// saving only after that worked.
    fn join_wifi(&mut self, _cfg: &PicoConfig) {}

    /// Changes whenever [`Self::tailscale_view`] does. `save_config` turns Tailscale on and off.
    fn tailscale_revision(&self) -> u32 {
        0
    }

    fn tailscale_view(&self) -> TailscaleView {
        TailscaleView::default()
    }

    fn tailscale_request(&mut self, _request: TailscaleRequest) {}

    /// Notes to get the newest firmware, once the app stops for it.
    fn update_firmware(&mut self) {}
}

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

/// Longest pause between two frames of the live screen (usually as long as drawing took).
const LIVE_DRAW_PAUSE_MAX_US: u64 = 100_000;
/// How long to wait for the end of a frame ([`Terminal::is_mid_frame`]) without any output, in case
/// the program does not get there.
const FRAME_SILENCE_US: u64 = 1_000_000;
/// And how long with output. To change what is no longer on the screen, some programs, such as pi,
/// print all of a long conversation again in one frame.
const FRAME_MAX_US: u64 = 10_000_000;

/// How long the app says what it did, and what is new in another pane.
const TOAST_US: u64 = 4_000_000;
const NOTICE_US: u64 = 8_000_000;
/// How often [`Preview`] is read again.
const PREVIEW_PAUSE_US: u64 = 1_000_000;
/// Time for the program to answer what was typed.
const PREVIEW_ECHO_US: u64 = 50_000;
/// The list is read again only when no key was pressed for this long, as that takes a while, and
/// not more often than that.
const REFRESH_IDLE_US: u64 = 400_000;
const REFRESH_PAUSE_US: u64 = 1_500_000;

enum Page {
    Language(LanguagePage),
    Settings(SettingsPage),
    Wifi(WifiPage),
    Servers(ServersPage),
    Server(ServerForm),
    Tailscale(TailscalePage),
    HostKey(HostKeyPage),
    Help(HelpPage),
}

impl Page {
    /// The first visible row.
    fn top(&mut self) -> &mut usize {
        match self {
            Self::Language(page) => &mut page.selection.top,
            Self::Settings(page) => &mut page.selection.top,
            Self::Wifi(page) => &mut page.selection.top,
            Self::Servers(page) => &mut page.selection.top,
            Self::Server(page) => &mut page.selection.top,
            Self::Tailscale(page) => &mut page.selection.top,
            Self::HostKey(page) => &mut page.top,
            Self::Help(page) => &mut page.top,
        }
    }
}

#[expect(clippy::large_enum_variant, reason = "there is only one, in the app")]
enum AppMode {
    /// The list of panes, or that of agents.
    Picker,
    /// The last one is visible, and returns to the one before.
    Pages(Vec<Page>),
    Terminal {
        pane: PaneEntry,
        assembler: Option<SnapshotAssembler>,
        term: Option<Terminal>,
        /// For a terminal that keeps its history. The stream starts with it.
        first_paint: Option<FirstPaint>,
        scrollback: Option<Scrollback>,
        loading_idle_ticks: u16,
        sync_skipped_bytes: usize,
        preview: Preview,
    },
}

/// While the pane's history is still arriving, its output has to wait, and the user would not see
/// what they type. So what is on its screen is read now and then.
#[derive(Default)]
struct Preview {
    /// Whether `term` shows that instead of the snapshot, which the output needs. There is no
    /// memory for both.
    shown: bool,
    /// When to read it again.
    next_us: u64,
}

/// Decodes the snapshot that [`Preview`] took the place of. `term` is what shows that.
fn restore_snapshot<H: PlatformHal>(
    hal: &mut H,
    asm: &SnapshotAssembler,
    term: &mut Option<Terminal>,
    font: FontSize,
) -> Result<(), SnapshotError> {
    *term = None;
    let mut terminal = asm.decode_again(hal.psram_mut())?;
    fit_to_screen(hal, &mut terminal, font);
    terminal.enable_bell();
    *term = Some(terminal);
    Ok(())
}

/// The renderer only draws our actual screen dims.
fn fit_to_screen<H: PlatformHal>(hal: &mut H, term: &mut Terminal, font: FontSize) {
    let size = (font.cols(), font.rows());
    let cell = (to_u32(font.cell_w()), to_u32(font.line_h()));
    let _ = term.resize(hal.psram_mut(), PARKED_PSRAM_AREA, size, cell);
}

/// Draws a part of the terminal's history. Returns which lines, and how many there are.
async fn draw_lines<H: PlatformHal>(
    hal: &mut H,
    renderer: &mut StripRenderer,
    term: &mut Terminal,
    view: LineView,
) -> Result<(Range<usize>, usize), VtError> {
    let font = renderer.font();
    let lines = term.lines();
    let top = view.top(&lines, font);
    let end = lines.end.min(top + u32::from(font.rows()));
    let first = (top - lines.start) as usize;
    let thumb = scroll_thumb(first, lines.len(), font.rows().into());
    let mut line = top;
    while line < end {
        let page = term.load_history(hal.psram_mut(), line)?;
        let part = line..page.as_ref().map_or(end, |page| page.rows().end.min(end));
        let row = (line - top) as usize;
        line = part.end;
        let (renderer, term, thumb) = (&mut *renderer, &mut *term, &thumb);
        hal.draw(move |display| {
            renderer.draw_lines(display, term, page.as_ref(), part, row, thumb)
        })
        .await?;
    }
    Ok((first..(end - lines.start) as usize, lines.len()))
}

/// Why the pane cannot be shown.
fn snapshot_problem(err: SnapshotError) -> String {
    let (live, peak) = memory_stats();
    match err {
        SnapshotError::TooLarge => text::SCREEN_TOO_LARGE.into(),
        SnapshotError::InvalidEnvelope => text::SCREEN_DAMAGED.into(),
        SnapshotError::Vt(VtError::OutOfMemory) => text::out_of_memory(live / 1024, peak / 1024),
        SnapshotError::Vt(other) => text::cannot_show(&format!("{other:?}")),
    }
}

/// What a notice says, and about which pane.
fn notice_text(tree: &TreePickerState, notice: &RexNotification) -> String {
    match tree.find_pane(&notice.server_id, &notice.block_id) {
        Some(pane) if notice.summary.is_empty() => pane.title.clone(),
        Some(pane) => format!("{}: {}", pane.title, notice.summary),
        None => notice.summary.clone(),
    }
}

/// What to close if this is confirmed.
enum Closing {
    Pane(PaneEntry),
    Session { server_id: String, session_id: String, label: String },
}

/// What the list of panes shows.
struct Picker<'a> {
    tree: &'a TreePickerState,
    /// Shown instead of the tree, if any.
    agents: Option<&'a AgentList>,
    /// Servers whose sessions were read.
    known: &'a [String],
    notice: Option<&'a RexNotification>,
    closing: Option<&'a Closing>,
    toast: Option<&'a (String, Tone, u64)>,
}

impl<'a> Picker<'a> {
    fn row(&self, row: &'a PickerRow) -> Row<'a> {
        let mut out = Row::new(row.label.as_str()).detail(row.detail.as_str());
        out.tree = (row.depth > 0).then_some((row.ancestor_cont.as_slice(), row.is_last));
        out.goes_on =
            (row.kind == PickerRowKind::Session).then_some(row.has_children && !row.collapsed);
        if let Some(tab) = &row.tab {
            out.goes_on = Some(tab.goes_on);
            out.note = tab.label.as_str().into();
        }
        match &row.kind {
            PickerRowKind::Server { state, .. } => {
                let (_, tone) = server_look(state);
                out.logo = Some(Logo::Server(ServerKind::of_server_id(&row.server_id), tone));
                let is_connected = *state == ServerConnState::Connected;
                let is_known = self.known.contains(&row.server_id);
                let badge =
                    if is_connected && !is_known { text::LOADING.get() } else { &row.badge };
                out.tone(Tone::Group).badge(badge, if is_connected { Tone::Dim } else { tone })
            }
            PickerRowKind::Session => out.tone(Tone::Group).badge(row.badge.as_str(), Tone::Dim),
            PickerRowKind::Pane(pane) => {
                out.logo = Some(Logo::of_pane(pane.agent));
                out.tone(pane_tone(pane)).badge(row.badge.as_str(), Tone::Good)
            }
            PickerRowKind::AddServer => out.icon('＋', Tone::Good).tone(Tone::Good),
            PickerRowKind::Block(_) => out.tone(Tone::Dim).badge(row.badge.as_str(), Tone::Dim),
        }
    }

    fn hints(&self) -> Vec<Hint<'static>> {
        const MORE: [Hint<'_>; 3] = [("/", text::FIND), ("S", text::SETTINGS), ("?", text::HELP)];
        if self.closing.is_some() {
            return alloc::vec![("↲", text::CLOSE_IT), ("Esc", text::KEEP)];
        }
        if let Some(agents) = self.agents {
            let mut hints = Vec::with_capacity(4);
            if agents.selected(&self.tree.ordered_panes).is_some() {
                hints.extend([("↲", text::OPEN), ("X", text::CLOSE)]);
            }
            hints.extend([("S", text::SETTINGS), ("?", text::HELP)]);
            return hints;
        }
        if self.tree.filter.is_some() {
            return alloc::vec![("↲", text::OPEN), ("↑↓", text::MOVE), ("Esc", text::SHOW_ALL)];
        }
        let Some(row) = self.tree.selected_row() else {
            return MORE.to_vec();
        };
        let is_session = |id: &String| {
            row.kind == PickerRowKind::Session && backend::is_session(&row.server_id, id)
        };
        let can_close = matches!(row.kind, PickerRowKind::Pane(_))
            || row.session_id.as_ref().is_some_and(is_session);
        let enter = match &row.kind {
            PickerRowKind::Pane(_) => Some(text::OPEN),
            // The server connects to its machines by itself.
            PickerRowKind::Server {
                state: ServerConnState::Disconnected | ServerConnState::Error(_),
                config_idx: Some(_),
            } => Some(text::CONNECT),
            PickerRowKind::Server { state: ServerConnState::NewKey(_), config_idx: Some(_) } => {
                Some(text::CHECK_KEY)
            }
            _ if row.has_children => Some(if row.collapsed { text::UNFOLD } else { text::FOLD }),
            PickerRowKind::AddServer => Some(text::NEW_SERVER),
            _ => None,
        };
        let mut hints = Vec::with_capacity(6);
        hints.extend(enter.map(|does| ("↲", does)));
        if row.kind != PickerRowKind::AddServer {
            hints.extend(self.tree.new_here().map(|new| ("N", new.label())));
        }
        hints.extend(can_close.then_some(("X", text::CLOSE)));
        hints.extend(MORE);
        hints
    }

    fn info(&self) -> (Cow<'a, str>, Tone) {
        if let Some(closing) = self.closing {
            let text = match closing {
                Closing::Pane(pane) => text::ask_close_pane(&pane.title),
                Closing::Session { label, .. } => text::ask_close_session(label),
            };
            return (Cow::Owned(text), Tone::Warn);
        }
        if let Some(query) = self.tree.filter.as_ref().filter(|_| self.agents.is_none()) {
            return (Cow::Owned(text::find(query)), Tone::Text);
        }
        if let Some((text, tone, _)) = self.toast {
            return (Cow::Borrowed(text), *tone);
        }
        if let Some(PickerRowKind::Server { state: ServerConnState::Error(error), .. }) =
            self.tree.selected_row().filter(|_| self.agents.is_none()).map(|row| &row.kind)
        {
            return (Cow::Borrowed(error), Tone::Warn);
        }
        if let Some(notice) = self.notice {
            let text = notice_text(self.tree, notice);
            return (Cow::Owned(format!("F5  {text}")), Tone::Warn);
        }
        (Cow::Borrowed(""), Tone::Dim)
    }

    fn view(&self, status: String, battery: Option<Battery>, hints: &'a [Hint<'a>]) -> View<'a> {
        let tree = self.tree;
        let (title, (rows, selected)) = if let Some(agents) = self.agents {
            (text::AGENTS.into(), agents.rows(tree))
        } else if tree.rows.is_empty() {
            let nothing = Row::new(text::NO_PANE_FOUND).tone(Tone::Dim);
            (text::PANES.into(), (alloc::vec![nothing], None))
        } else {
            let rows = tree.rows.iter().map(|row| self.row(row)).collect();
            (text::PANES.into(), (rows, Some(tree.selected)))
        };
        let (info, info_tone) = self.info();
        View {
            title,
            status: Cow::Owned(status),
            status_tone: Tone::Dim,
            battery,
            rows,
            selected,
            info,
            info_tone,
            hints,
        }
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
    /// Another client gave the open terminal its own size, so its output does not fit our screen.
    foreign_size: bool,
    /// The output fits again, but the screen that it goes on from does not.
    size_returned: bool,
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
            foreign_size: false,
            size_returned: false,
            ime_bar_dirty: false,
            last_battery: None,
            wifi_icon: None,
            caps_lock: false,
            standby: false,
        }
    }

    pub fn into_ime(self) -> Ime<D> {
        self.ime
    }

    pub fn ime(&self) -> &Ime<D> {
        &self.ime
    }

    pub fn is_ime_enabled(&self) -> bool {
        self.ime.is_enabled()
    }

    pub fn set_theme(&mut self, theme: ThemeMode) {
        self.theme = theme;
        self.renderer.set_theme(theme);
    }

    pub const fn theme(&self) -> ThemeMode {
        self.theme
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
        if matches!(self.mode, AppMode::Terminal { .. }) {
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
        self.need_full_redraw |= !matches!(self.mode, AppMode::Terminal { .. });
        self.ime_bar_dirty = true;
    }

    /// Says at once what is being done, before something that takes a while.
    fn say_now<H: PlatformHal>(&mut self, hal: &mut H, text: impl Into<String>) {
        self.say(hal, text, Tone::Dim);
        self.draw_list(hal);
    }

    /// Takes over the servers and their connection states from the HAL. Returns whether anything
    /// changed.
    fn sync_servers<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        let infos = hal.servers();
        let is_same = infos.len() == self.tree.servers.len()
            && infos.iter().zip(&self.tree.servers).all(|(new, old)| {
                new.server_id == old.server_id
                    && new.label == old.label
                    && new.config_idx == old.config_idx
                    && new.state == old.state
            });
        if is_same {
            return false;
        }
        let is_connected = |id: &String| {
            infos.iter().any(|i| i.server_id == *id && i.state == ServerConnState::Connected)
        };
        // Those that connect again are read again.
        self.bootstrapped_servers.retain(is_connected);
        self.stale_servers.retain(is_connected);
        let mut failed = None;
        for new in &infos {
            let old = self.tree.servers.iter().find(|old| old.server_id == new.server_id);
            if old.is_none_or(|old| old.state == new.state) {
                continue;
            }
            match &new.state {
                ServerConnState::Error(error) if failed.is_none() => {
                    let name = new.label.split(" · ").next().unwrap_or_default();
                    failed = Some(format!("{name}: {error}"));
                }
                ServerConnState::NewKey(_) => self.new_key = Some(new.server_id.clone()),
                _ => {}
            }
        }
        let specs = infos.into_iter().map(|i| (i.server_id, i.label, i.config_idx, i.state));
        self.tree.sync_servers(specs.collect(), None);
        if let Some(failed) = failed {
            self.say(hal, failed, Tone::Warn);
        }
        true
    }

    fn is_connected(&self, server_id: &str) -> bool {
        self.tree
            .servers
            .iter()
            .any(|s| s.server_id == server_id && s.state == ServerConnState::Connected)
    }

    fn mark_stale(&mut self, server_id: &str) {
        if !self.stale_servers.iter().any(|id| id == server_id) {
            self.stale_servers.push(String::from(server_id));
        }
    }

    /// Reads the sessions of one server that just connected or changed, unless the user is busy.
    /// Keys wait meanwhile.
    async fn refresh_one_server<H: PlatformHal>(&mut self, hal: &mut H) {
        let new: Vec<&str> = self
            .tree
            .servers
            .iter()
            .filter(|s| s.state == ServerConnState::Connected)
            .map(|s| s.server_id.as_str())
            .filter(|id| !self.bootstrapped_servers.iter().any(|known| known == id))
            .collect();
        let (server_id, is_new) = if new.is_empty() {
            if self.stale_servers.is_empty() {
                return;
            }
            (self.stale_servers.remove(0), false)
        } else {
            // One that does not answer does not keep the others waiting.
            self.bootstraps = self.bootstraps.wrapping_add(1);
            (String::from(new[self.bootstraps % new.len()]), true)
        };
        if is_new && backend::bootstrap(hal, &server_id).await.is_err() {
            self.next_refresh_us = hal.now_us() + REFRESH_PAUSE_US;
            return;
        }
        let read = self.read_server(hal, &server_id).await;
        if is_new && read {
            self.bootstrapped_servers.push(server_id);
        }
        // The next one that connected does not have to wait.
        if !(is_new && read) {
            self.next_refresh_us = hal.now_us() + REFRESH_PAUSE_US;
        }
    }

    /// Has the sessions of all servers read again.
    fn read_all_again(&mut self) {
        let connected = |s: &&ServerNode| s.state == ServerConnState::Connected;
        let servers = self.tree.servers.iter().filter(connected);
        self.stale_servers = servers.map(|s| s.server_id.clone()).collect();
        self.next_refresh_us = 0;
    }

    async fn read_server<H: PlatformHal>(&mut self, hal: &mut H, server_id: &str) -> bool {
        self.stale_servers.retain(|id| id != server_id);
        // What came before the server connected again may be out of date.
        let is_known = self.bootstrapped_servers.iter().any(|id| id == server_id);
        let server = self.tree.servers.iter().find(|s| is_known && s.server_id == server_id);
        let known = server.map_or(&[][..], |s| &s.sessions);
        let Ok((sessions, machines)) = backend::fetch_sessions(hal, server_id, known).await else {
            return false;
        };
        self.tree.set_server_machines(server_id, machines);
        self.tree.set_server_sessions(server_id, sessions, None);
        self.need_full_redraw = true;
        true
    }

    // ------------------------------------------------------------------------
    // Opening and leaving panes
    // ------------------------------------------------------------------------

    /// Closes the terminal, if there is one, and gives its pane back.
    async fn close_terminal<H: PlatformHal>(&mut self, hal: &mut H) {
        let AppMode::Terminal { pane, .. } = &self.mode else {
            return;
        };
        let pane = pane.clone();
        // Free its memory before the RPC.
        self.release_terminal_resources();
        self.ime.clear();
        self.ime_bar_dirty = false;
        hal.close_data_stream().await;
        backend::release_pane(hal, &pane).await;
    }

    /// Opens the pane instead of what is there now, or says why that failed.
    async fn enter_pane<H: PlatformHal>(&mut self, hal: &mut H, pane: PaneEntry) {
        self.close_terminal(hal).await;
        self.mode = AppMode::Picker;
        self.closing = None;
        self.resume = None;
        self.tree.set_filter(None);
        self.tree.select_pane(&pane);
        let (server_id, title) = (pane.server_id.clone(), pane.title.clone());
        if self.open_pane(hal, pane).await.is_err() {
            self.mode = AppMode::Picker;
            self.say(hal, text::could_not_open(&title), Tone::Warn);
            self.mark_stale(&server_id);
            self.next_refresh_us = 0;
        }
    }

    async fn open_pane<H: PlatformHal>(&mut self, hal: &mut H, pane: PaneEntry) -> Result<(), ()> {
        self.notice = self.notice.take().filter(|(notice, _)| !notice.is_about(&pane));
        self.toast = None;
        self.foreign_size = false;
        self.draw_opening_bar(hal, &pane);
        backend::claim_pane(hal, &pane, self.theme, self.renderer.font()).await;
        let id = Some((pane.server_id.clone(), pane.block_id.clone()));
        self.open_stream(hal, pane, FirstPaint::FIRST_LINES).await?;
        if self.last_pane != id {
            self.previous_pane = core::mem::replace(&mut self.last_pane, id);
        }
        self.ime.clear();
        self.ime_bar_dirty = false;
        Ok(())
    }

    /// Takes the size back that another client gave the open pane.
    async fn take_size<H: PlatformHal>(&mut self, hal: &mut H, pane: PaneEntry) {
        if self.open_pane(hal, pane.clone()).await.is_err() {
            self.leave_pane(hal, pane, Some(text::CLOSED.get())).await;
        }
    }

    fn note_size(&mut self, change: &SizeChange) {
        let AppMode::Terminal { pane, .. } = &self.mode else {
            return;
        };
        if change.server_id != pane.server_id || change.block_id != pane.block_id {
            return;
        }
        let font = self.renderer.font();
        let is_foreign = (change.cols, change.rows) != (font.cols(), font.rows());
        if self.foreign_size != is_foreign {
            self.foreign_size = is_foreign;
            self.size_returned = !is_foreign;
            self.ime_bar_dirty = true;
        }
    }

    /// Opens the pane's output, which starts with what is on its screen. `history` is how many lines
    /// from before that the terminal should get, if it keeps them.
    async fn open_stream<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        pane: PaneEntry,
        history: usize,
    ) -> Result<(), ()> {
        self.release_terminal_resources();
        self.prediction.reset();
        self.foreign_size &= !backend::opening_takes_size(&pane.server_id);
        self.size_returned = false;
        let font = self.renderer.font();
        let (term, first_paint) =
            backend::open_stream(hal, &pane, self.theme, font, history).await?.unzip();
        self.mode = AppMode::Terminal {
            pane,
            assembler: term.is_none().then(|| {
                SnapshotAssembler::new(
                    self.cfg.max_snapshot_bytes,
                    self.cfg.max_history_pages,
                    SNAPSHOT_PSRAM_AREA,
                )
            }),
            term,
            first_paint,
            scrollback: None,
            loading_idle_ticks: 0,
            sync_skipped_bytes: 0,
            preview: Preview::default(),
        };
        self.need_full_redraw = true;
        Ok(())
    }

    /// Returns to the list, which is there at once and up to date a bit later. `problem` is why, if
    /// it was not the user.
    async fn leave_pane<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        pane: PaneEntry,
        problem: Option<&str>,
    ) {
        self.release_terminal_resources();
        self.ime.clear();
        self.ime_bar_dirty = false;
        self.toast = None;
        if self.tree.find_pane(&pane.server_id, &pane.block_id).is_some() {
            self.tree.select_pane(&pane);
        }
        if self
            .tree
            .find_pane(&pane.server_id, &pane.block_id)
            .is_some_and(|pane| pane.agent.is_some())
        {
            self.agents.select(&pane);
        }
        if let Some(problem) = problem {
            self.say(hal, format!("{}: {problem}", pane.title), Tone::Warn);
        }
        self.sync_servers(hal);
        self.draw_list(hal);
        hal.close_data_stream().await;
        backend::release_pane(hal, &pane).await;
        self.mark_stale(&pane.server_id);
        self.next_refresh_us = 0;
    }

    fn pane_by_id(&self, (server_id, block_id): &(String, String)) -> Option<PaneEntry> {
        self.tree.find_pane(server_id, block_id).cloned()
    }

    /// Gives the selected pane the key `F6` to `F10`, or takes it away if the pane has it.
    fn tag_selected<H: PlatformHal>(&mut self, hal: &mut H, key: u8) {
        let pane = match self.tree.selected_row().map(|row| &row.kind) {
            _ if self.shows_agents => self.agents.selected(&self.tree.ordered_panes),
            Some(PickerRowKind::Pane(pane)) => Some(pane),
            _ => None,
        };
        let Some(pane) = pane else {
            self.say(hal, text::SELECT_TO_TAG, Tone::Dim);
            return;
        };
        let mut cfg = hal.load_config();
        let is_tagged = cfg.toggle_tag(key, &pane.server_id, &pane.block_id);
        let text = if is_tagged { text::tagged(key, &pane.title) } else { text::untagged(key) };
        let _ = hal.save_config(&cfg);
        self.tree.set_tags(cfg.tags);
        self.say(hal, text, Tone::Dim);
    }

    /// Opens the pane before or after this one in the list, as that was when it was last on the
    /// screen.
    async fn open_beside<H: PlatformHal>(&mut self, hal: &mut H, pane: &PaneEntry, after: bool) {
        match self.tree.pane_beside(&pane.server_id, &pane.block_id, after).cloned() {
            Some(pane) => self.enter_pane(hal, pane).await,
            None => self.say(hal, text::NO_OTHER_PANE, Tone::Dim),
        }
    }

    /// Opens the pane that has the key `F6` to `F10`.
    async fn open_hotkey<H: PlatformHal>(&mut self, hal: &mut H, key: u8) {
        let Some(pane) = self.tree.pane_for_hotkey(key).cloned() else {
            self.say(hal, text::no_pane_for(key), Tone::Dim);
            return;
        };
        if let AppMode::Terminal { pane: current, scrollback, .. } = &mut self.mode
            && (&current.server_id, &current.block_id) == (&pane.server_id, &pane.block_id)
        {
            // Already there: back to the live screen.
            self.need_full_redraw |= scrollback.take().is_some();
            return;
        }
        self.enter_pane(hal, pane).await;
    }

    /// Opens the pane that a notice is about or else the next one that waits for the user, or goes
    /// back and forth between the last two.
    async fn open_next<H: PlatformHal>(&mut self, hal: &mut H) {
        let open = match &self.mode {
            AppMode::Terminal { pane, .. } => Some(pane),
            _ => None,
        };
        let pane = if let Some((notice, _)) = &self.notice {
            let known = self.tree.find_pane(&notice.server_id, &notice.block_id).cloned();
            // The list may not have it yet.
            Some(known.unwrap_or_else(|| PaneEntry {
                server_id: notice.server_id.clone(),
                session_id: notice.session_id.clone(),
                session_label: String::new(),
                window_id: String::new(),
                window_label: String::new(),
                block_id: notice.block_id.clone(),
                creator_name: String::new(),
                title: notice.summary.clone(),
                folder_len: 0,
                agent: None,
                status: None,
                focused: true,
            }))
        } else if let Some(waiting) = self.tree.next_waiting(open) {
            Some(waiting.clone())
        } else {
            let id = if open.is_some() { &self.previous_pane } else { &self.last_pane };
            id.as_ref().and_then(|id| self.pane_by_id(id))
        };
        match pane {
            Some(pane) => self.enter_pane(hal, pane).await,
            None => self.say(hal, text::NO_OTHER_PANE, Tone::Dim),
        }
    }

    /// Makes it, and opens its pane, or the form for a server.
    async fn make<H: PlatformHal>(&mut self, hal: &mut H, new: New) {
        let (New::Session { server_id, .. }
        | New::Tab { server_id, .. }
        | New::Pane { server_id, .. }) = &new
        else {
            self.open_page(Page::Server(ServerForm::new(None, RexServerProfile::default())));
            return;
        };
        // A session has a folder of its own.
        let is_new_session = matches!(new, New::Session { .. });
        let has_folder = |row: &&PickerRow| match row.kind {
            PickerRowKind::Server { .. } => false,
            PickerRowKind::Session => !is_new_session,
            _ => true,
        };
        let near =
            self.tree.selected_row().filter(has_folder).and_then(|_| self.tree.selected_pane());
        let near = near.map(|pane| pane.block_id.clone());
        let what = new.name();
        self.say_now(hal, text::starting(what));
        let font = self.renderer.font();
        let made = backend::create_shell_pane(hal, &new, near.as_deref(), self.theme, font).await;
        self.mark_stale(server_id);
        let Ok(pane) = made else {
            self.say(hal, text::could_not_start(what), Tone::Warn);
            return;
        };
        self.tree.insert_pane(&pane);
        self.enter_pane(hal, pane).await;
    }

    async fn close<H: PlatformHal>(&mut self, hal: &mut H, closing: &Closing) {
        let (server_id, name) = match closing {
            Closing::Pane(pane) => (&pane.server_id, &pane.title),
            Closing::Session { server_id, label, .. } => (server_id, label),
        };
        self.say_now(hal, text::closing(name));
        let closed = match closing {
            Closing::Pane(pane) => backend::close_pane(hal, pane).await,
            Closing::Session { session_id, .. } => {
                backend::close_session(hal, server_id, session_id).await
            }
        };
        if closed.is_ok() {
            match closing {
                Closing::Pane(pane) => self.tree.remove_pane(server_id, &pane.block_id),
                Closing::Session { session_id, .. } => {
                    self.tree.remove_session(server_id, session_id);
                }
            }
            self.say(hal, text::closed(name), Tone::Dim);
        } else {
            self.say(hal, text::could_not_close(name), Tone::Warn);
        }
        self.mark_stale(server_id);
    }

    // ------------------------------------------------------------------------
    // Notifications
    // ------------------------------------------------------------------------

    fn ingest_notifications<H: PlatformHal>(&mut self, hal: &mut H, new: Vec<RexNotification>) {
        if new.is_empty() {
            return;
        }
        if self.sound {
            hal.notify_sound();
        }
        // What is on the screen is no news.
        let open = match &self.mode {
            AppMode::Terminal { pane, .. } => Some(pane),
            _ => None,
        };
        let is_news = |notice: &RexNotification| !open.is_some_and(|pane| notice.is_about(pane));
        if let Some(notice) = new.into_iter().rfind(is_news) {
            self.notice = Some((notice, hal.now_us() + NOTICE_US));
        }
        self.need_full_redraw |= matches!(self.mode, AppMode::Picker);
        self.ime_bar_dirty = true;
    }

    // ------------------------------------------------------------------------
    // Drawing
    // ------------------------------------------------------------------------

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

    fn draw_picker<H: PlatformHal>(&mut self, hal: &mut H, joined: Option<String>) {
        let mut status = match (joined, self.wifi_icon) {
            (Some(joined), Some(icon)) => format!("{icon}  {joined}"),
            (joined, _) => joined.unwrap_or_default(),
        };
        if let Some(method) = self.ime.method().filter(|_| self.is_finding()) {
            status = format!("{}  {status}", method.mark());
        }
        self.agents.settle(&self.tree.ordered_panes);
        let picker = Picker {
            tree: &self.tree,
            agents: self.shows_agents.then_some(&self.agents),
            known: &self.bootstrapped_servers,
            notice: self.notice.as_ref().map(|(notice, _)| notice),
            closing: self.closing.as_deref(),
            toast: self.toast.as_ref(),
        };
        let hints = picker.hints();
        let view = picker.view(status, self.last_battery, &hints);
        let mut top = if self.shows_agents { self.agents.top } else { self.tree.top };
        self.renderer.draw_view(hal.display_mut(), &view, &mut top);
        drop(view);
        *(if self.shows_agents { &mut self.agents.top } else { &mut self.tree.top }) = top;
        self.draw_find_bar(hal);
    }

    /// Whether what is typed says which pane to find.
    fn is_finding(&self) -> bool {
        matches!(self.mode, AppMode::Picker) && self.tree.filter.is_some() && !self.shows_agents
    }

    /// Draws what is being written with an input method, if anything, over the last line.
    fn draw_find_bar<H: PlatformHal>(&mut self, hal: &mut H) {
        if self.is_finding()
            && let Some(view) = self.ime.bar_view()
        {
            self.renderer.draw_ime_status_bar(hal.display_mut(), &view);
        }
    }

    /// The key of the pane, if it has one.
    fn pane_chip(&self, server_id: &str, block_id: &str) -> String {
        let hotkey = self.tree.hotkey_for_pane(server_id, block_id);
        hotkey.map_or_else(String::new, |f| format!("F{f}"))
    }

    fn draw_opening_bar<H: PlatformHal>(&mut self, hal: &mut H, pane: &PaneEntry) {
        let chip = self.pane_chip(&pane.server_id, &pane.block_id);
        let text = text::opening(&pane.title);
        let bar = Bar { chip: &chip, chip_tone: Tone::Session, text: &text, right: &[] };
        self.renderer.draw_bar(hal.display_mut(), &bar);
    }

    fn draw_term_bar<H: PlatformHal>(&mut self, hal: &mut H, pane: &PaneEntry) {
        if let Some(view) = self.ime.bar_view() {
            self.renderer.draw_ime_status_bar(hal.display_mut(), &view);
            return;
        }
        let mut loading = String::new();
        if let AppMode::Terminal { assembler: Some(_), term, sync_skipped_bytes, .. } = &self.mode {
            if term.is_none() {
                self.draw_opening_bar(hal, pane);
                return;
            }
            loading = format!("{} KB", *sync_skipped_bytes / 1024);
        }
        // The list of panes has the network and the percentage, too.
        let icon = |icon: Option<char>| icon.map_or_else(String::new, |icon| format!("{icon} "));
        let (wifi, battery) = (icon(self.wifi_icon), icon(self.last_battery.map(Battery::icon)));
        let battery_tone = self.last_battery.map_or(Tone::Dim, Battery::tone);
        let (wifi, battery) =
            ((None, wifi.as_str(), Tone::Dim), (None, battery.as_str(), battery_tone));
        let caps_lock = (None, if self.caps_lock { "⇪" } else { "" }, Tone::Dim);
        let input = (None, self.ime.method().map_or("", InputMethod::mark), Tone::Dim);
        let own_chip = self.pane_chip(&pane.server_id, &pane.block_id);
        if let Some((notice, _)) = &self.notice {
            let bar = Bar {
                chip: &format!("!{}", self.pane_chip(&notice.server_id, &notice.block_id)),
                chip_tone: Tone::Warn,
                text: &notice_text(&self.tree, notice),
                right: &[(None, text::BAR_GO.get(), Tone::Dim), caps_lock, input],
            };
            self.renderer.draw_bar(hal.display_mut(), &bar);
            return;
        }
        if self.foreign_size {
            let bar = Bar {
                chip: &own_chip,
                chip_tone: Tone::Warn,
                text: text::FOREIGN_SIZE.get(),
                right: &[],
            };
            self.renderer.draw_bar(hal.display_mut(), &bar);
            return;
        }
        // Another pane waits for the user.
        let waiting = self.tree.next_waiting(Some(pane));
        let key = waiting
            .map_or_else(String::new, |pane| self.pane_chip(&pane.server_id, &pane.block_id));
        let waiting = (waiting.map(|pane| Logo::of_pane(pane.agent)), key.as_str(), Tone::Warn);
        let bar = Bar {
            chip: &own_chip,
            chip_tone: Tone::Session,
            text: self.toast.as_ref().map_or(&pane.title, |toast| &toast.0),
            right: &[battery, wifi, caps_lock, input, waiting, (None, &loading, Tone::Dim)],
        };
        self.renderer.draw_bar(hal.display_mut(), &bar);
    }

    // ------------------------------------------------------------------------
    // Settings that have a key of their own
    // ------------------------------------------------------------------------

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

    // ------------------------------------------------------------------------
    // Steps
    // ------------------------------------------------------------------------

    /// Executes one frame/tick of the application loop.
    /// Returns `true` to continue running, or `false` if the network is lost, another one is to be
    /// joined, or a new firmware is to be installed.
    pub async fn step<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        if !matches!(self.mode, AppMode::Pages(_)) && hal.is_network_lost() {
            if let AppMode::Terminal { pane, .. } = &self.mode {
                self.resume = Some((pane.server_id.clone(), pane.block_id.clone()));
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
            self.note_size(&change);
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
            self.need_full_redraw |= !matches!(self.mode, AppMode::Terminal { .. });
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
            AppMode::Terminal { .. } => return self.step_terminal(hal).await,
        }
        true
    }

    async fn step_picker<H: PlatformHal>(&mut self, hal: &mut H) {
        while let Some(key) = hal.poll_key().await {
            self.last_key_us = hal.now_us();
            self.resume = None;
            // On the heap, as the memory for these is only needed now and then.
            Box::pin(self.picker_key(hal, key)).await;
            if !matches!(self.mode, AppMode::Picker) {
                return;
            }
        }
        for server_id in hal.poll_control_events().await {
            self.mark_stale(&server_id);
        }
        self.need_full_redraw |= self.sync_servers(hal);
        if let Some(server_id) = self.new_key.take()
            && self.ask_about_key(&server_id)
        {
            return;
        }
        let bar_dirty = core::mem::take(&mut self.ime_bar_dirty);
        if self.need_full_redraw && !self.standby {
            self.draw_list(hal);
        } else if bar_dirty && !self.standby {
            self.draw_find_bar(hal);
        }
        if hal.now_us() >= self.next_refresh_us.max(self.last_key_us + REFRESH_IDLE_US) {
            Box::pin(self.refresh_one_server(hal)).await;
        }
        if let Some(pane) = self.resume.as_ref().and_then(|id| self.pane_by_id(id)) {
            Box::pin(self.enter_pane(hal, pane)).await;
        }
    }

    async fn picker_key<H: PlatformHal>(&mut self, hal: &mut H, key: Key) {
        self.need_full_redraw |= self.toast.take().is_some();
        if let Some(closing) = self.closing.take() {
            self.need_full_redraw = true;
            if matches!(key, Key::Enter | Key::Char('y' | 'Y')) {
                self.close(hal, &closing).await;
            }
            return;
        }
        if self.shows_agents {
            self.agents_key(hal, key).await;
            return;
        }
        if self.is_finding() && !matches!(key, Key::F(_)) {
            match self.ime.handle_key(key) {
                ImeAction::PassThrough => {}
                ImeAction::Consumed => {
                    self.ime_bar_dirty = true;
                    // The last line is as before, but for the input method.
                    self.need_full_redraw |= !self.ime.is_composing();
                    return;
                }
                ImeAction::Commit(text) => {
                    self.save_words(hal);
                    self.find_more(&text);
                    self.need_full_redraw = true;
                    return;
                }
            }
        }
        let page = view_rows(self.renderer.font()).cast_signed() - 1;
        let moved = match key {
            Key::Up => self.tree.move_around(false),
            Key::Down | Key::Tab => self.tree.move_around(true),
            Key::PageUp => self.tree.move_by(-page),
            Key::PageDown => self.tree.move_by(page),
            Key::Home => self.tree.move_by(isize::MIN),
            Key::End => self.tree.move_by(isize::MAX),
            Key::Left => self.tree.handle_left(),
            Key::Right => self.tree.handle_right(),
            Key::Enter => {
                self.open_selected(hal).await;
                false
            }
            Key::F(1) => {
                self.open_last(hal).await;
                false
            }
            Key::F(2) => {
                self.ime.clear();
                self.shows_agents = true;
                true
            }
            Key::F(key @ 6..=10) => {
                self.tag_selected(hal, key);
                false
            }
            Key::F(5) => {
                self.open_next(hal).await;
                false
            }
            _ if self.tree.filter.is_some() => self.filter_key(key),
            Key::Char(c) => {
                self.picker_command(hal, c.to_ascii_lowercase()).await;
                false
            }
            _ => false,
        };
        self.need_full_redraw |= moved;
    }

    async fn agents_key<H: PlatformHal>(&mut self, hal: &mut H, key: Key) {
        let visible = view_rows(self.renderer.font());
        match key {
            Key::Enter => {
                if let Some(pane) = self.agents.selected(&self.tree.ordered_panes).cloned() {
                    self.enter_pane(hal, pane).await;
                }
            }
            Key::F(1) | Key::Esc => {
                self.shows_agents = false;
                self.need_full_redraw = true;
            }
            Key::F(2) => self.open_last(hal).await,
            Key::F(key @ 6..=10) => self.tag_selected(hal, key),
            Key::F(5) => self.open_next(hal).await,
            // These are about the tree.
            Key::Char('/' | 'n' | 'N') => {}
            Key::Char(c) => self.picker_command(hal, c.to_ascii_lowercase()).await,
            _ => {
                let moved = self.agents.handle_key(key, &self.tree.ordered_panes, visible);
                self.need_full_redraw |= moved;
            }
        }
    }

    /// Goes back to the pane that was opened last.
    async fn open_last<H: PlatformHal>(&mut self, hal: &mut H) {
        match self.last_pane.as_ref().and_then(|id| self.pane_by_id(id)) {
            Some(pane) => self.enter_pane(hal, pane).await,
            None => self.say(hal, text::NO_PANE_YET, Tone::Dim),
        }
    }

    /// Changes what to find. Returns whether the key did.
    fn filter_key(&mut self, key: Key) -> bool {
        let mut query = self.tree.filter.clone().unwrap_or_default();
        let next = match key {
            Key::Esc => None,
            Key::Backspace if query.is_empty() => None,
            Key::Backspace => {
                query.pop();
                Some(query)
            }
            Key::Ctrl('u' | 'U') => Some(String::new()),
            Key::Char(c) => return self.find_more(c.encode_utf8(&mut [0; 4])),
            _ => return false,
        };
        self.tree.set_filter(next);
        true
    }

    /// Adds to what to find, if there is room for it. Returns whether there was.
    fn find_more(&mut self, text: &str) -> bool {
        const MAX_CELLS: usize = 32;
        let query = self.tree.filter.as_deref().unwrap_or_default();
        let query = [query, text].concat();
        let fits = self.renderer.font().text_cells(&query) <= MAX_CELLS;
        if fits {
            self.tree.set_filter(Some(query));
        }
        fits
    }

    /// Saves which words were chosen, as they come first the next time.
    fn save_words<H: PlatformHal>(&mut self, hal: &mut H) {
        if self.ime.userdb().is_dirty() && hal.save_userdb(&self.ime.userdb().to_bytes()) {
            self.ime.userdb_mut().clear_dirty();
        }
    }

    async fn picker_command<H: PlatformHal>(&mut self, hal: &mut H, command: char) {
        match command {
            '/' => {
                self.tree.set_filter(Some(String::new()));
                self.need_full_redraw = true;
            }
            'n' => match self.tree.new_here() {
                Some(new) => self.make(hal, new).await,
                None => self.say(hal, text::NOT_CONNECTED, Tone::Dim),
            },
            'x' => self.ask_to_close(hal),
            'r' => {
                self.read_all_again();
                self.say(hal, text::READING_AGAIN, Tone::Dim);
            }
            's' => {
                let page = SettingsPage::new(hal.load_config(), hal.about());
                self.open_page(Page::Settings(page));
            }
            'w' => self.open_page(Page::Wifi(WifiPage::new(hal.load_config(), "", false))),
            '?' | 'h' => self.open_page(Page::Help(HelpPage { top: 0 })),
            't' => self.toggle_theme_and_sync(hal).await,
            'f' => self.toggle_font(hal),
            _ => {}
        }
    }

    /// Asks whether to close the selected pane or session.
    fn ask_to_close<H: PlatformHal>(&mut self, hal: &mut H) {
        let row = self.tree.selected_row();
        let agent = self.agents.selected(&self.tree.ordered_panes).filter(|_| self.shows_agents);
        let closing = match row.map(|row| (row, &row.kind, &row.session_id)) {
            _ if let Some(pane) = agent => Closing::Pane(pane.clone()),
            _ if self.shows_agents => return,
            Some((_, PickerRowKind::Pane(pane), _)) => Closing::Pane(pane.clone()),
            Some((row, PickerRowKind::Session, Some(session_id))) => {
                if !backend::is_session(&row.server_id, session_id) {
                    self.say(hal, text::CLOSE_ONE_BY_ONE, Tone::Dim);
                    return;
                }
                Closing::Session {
                    server_id: row.server_id.clone(),
                    session_id: session_id.clone(),
                    label: row.label.clone(),
                }
            }
            _ => {
                self.say(hal, text::SELECT_TO_CLOSE, Tone::Dim);
                return;
            }
        };
        self.closing = Some(Box::new(closing));
        self.need_full_redraw = true;
    }

    async fn open_selected<H: PlatformHal>(&mut self, hal: &mut H) {
        let Some(row) = self.tree.selected_row() else {
            return;
        };
        match &row.kind {
            PickerRowKind::Pane(pane) => {
                let pane = pane.clone();
                self.enter_pane(hal, pane).await;
            }
            PickerRowKind::Server { state: ServerConnState::Connecting, .. } => {
                self.say(hal, text::STILL_CONNECTING, Tone::Dim);
            }
            PickerRowKind::Server {
                state: ServerConnState::Disconnected | ServerConnState::Error(_),
                config_idx: Some(idx),
            } => {
                let idx = *idx;
                self.connect(hal, idx).await;
            }
            PickerRowKind::Server { state: ServerConnState::NewKey(_), .. } => {
                let server_id = row.server_id.clone();
                self.ask_about_key(&server_id);
            }
            PickerRowKind::AddServer => self.make(hal, New::Server).await,
            _ => self.need_full_redraw |= self.tree.toggle_selected_fold(),
        }
    }

    /// Asks whether the server has the right key, if it is the selected one. Returns whether it does.
    /// The row of any other one says that there is something to do.
    fn ask_about_key(&mut self, server_id: &str) -> bool {
        let is_busy = self.shows_agents || self.closing.is_some() || self.tree.filter.is_some();
        let page = match self.tree.selected_row() {
            Some(row) if !is_busy && row.server_id == server_id => match &row.kind {
                PickerRowKind::Server {
                    state: ServerConnState::NewKey(fingerprint),
                    config_idx: Some(_),
                } => HostKeyPage::new(
                    String::from(server_id),
                    row.label.clone(),
                    fingerprint.clone(),
                ),
                _ => return false,
            },
            _ => return false,
        };
        self.open_page(Page::HostKey(page));
        true
    }

    /// Connects to the server again, which has to have this key from now on.
    async fn trust_key<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        server_id: &str,
        fingerprint: String,
    ) {
        let mut cfg = hal.load_config();
        let Some(idx) = cfg.trust_key(server_id, fingerprint) else {
            return;
        };
        let saved = hal.save_config(&cfg);
        self.connect(hal, idx).await;
        if !saved {
            self.say(hal, text::LOST_WITHOUT_CARD, Tone::Warn);
        }
    }

    async fn connect<H: PlatformHal>(&mut self, hal: &mut H, config_idx: usize) {
        if let Err(problem) = hal.connect_server(config_idx).await {
            self.say(hal, problem, Tone::Warn);
        }
        self.need_full_redraw |= self.sync_servers(hal);
    }

    // ------------------------------------------------------------------------
    // Pages
    // ------------------------------------------------------------------------

    /// Shows the page on top of the current one.
    fn open_page(&mut self, page: Page) {
        match &mut self.mode {
            AppMode::Pages(pages) => pages.push(page),
            _ => self.mode = AppMode::Pages(alloc::vec![page]),
        }
        self.toast = None;
        self.need_full_redraw = true;
    }

    fn close_page<H: PlatformHal>(&mut self, hal: &mut H) {
        if let AppMode::Pages(pages) = &mut self.mode {
            pages.pop();
            // What is below may show what was changed.
            match pages.last_mut() {
                Some(Page::Settings(page)) => page.cfg = hal.load_config(),
                Some(Page::Servers(page)) => page.cfg = hal.load_config(),
                Some(_) => {}
                None => self.mode = AppMode::Picker,
            }
        }
        self.need_full_redraw = true;
    }

    /// Leaves all pages for the list, with this server selected.
    fn show_server<H: PlatformHal>(&mut self, hal: &mut H, server_id: &str) {
        self.mode = AppMode::Picker;
        self.shows_agents = false;
        self.sync_servers(hal);
        self.tree.rebuild_rows(Some(server_id));
        self.need_full_redraw = true;
    }

    async fn step_pages<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        // The servers page shows how they are doing.
        self.need_full_redraw |= self.sync_servers(hal);
        while let Some(key) = hal.poll_key().await {
            self.last_key_us = hal.now_us();
            self.need_full_redraw |= self.toast.take().is_some();
            if !Box::pin(self.page_key(hal, key)).await {
                return false;
            }
            if !matches!(self.mode, AppMode::Pages(_)) {
                return true;
            }
        }
        let AppMode::Pages(pages) = &mut self.mode else {
            return true;
        };
        match pages.last_mut() {
            Some(Page::Tailscale(page)) => {
                let revision = hal.tailscale_revision();
                if page.revision != Some(revision) {
                    page.update(hal.tailscale_view(), revision);
                    self.need_full_redraw = true;
                }
            }
            Some(Page::Wifi(page)) if page.scanning => {
                self.draw_list(hal);
                let networks = hal.scan_wifi().await;
                if let AppMode::Pages(pages) = &mut self.mode
                    && let Some(Page::Wifi(page)) = pages.last_mut()
                {
                    page.set_networks(networks);
                }
                self.need_full_redraw = true;
            }
            _ => {}
        }
        if self.need_full_redraw && !self.standby {
            self.draw_list(hal);
        }
        hal.idle().await;
        true
    }

    /// Returns whether to go on, or else to join another network or to update.
    async fn page_key<H: PlatformHal>(&mut self, hal: &mut H, key: Key) -> bool {
        let visible = view_rows(self.renderer.font());
        let AppMode::Pages(pages) = &mut self.mode else {
            return true;
        };
        match pages.last_mut() {
            None => self.mode = AppMode::Picker,
            Some(Page::Help(page)) => match page.handle_key(key, visible) {
                Some(true) => self.close_page(hal),
                Some(false) => self.need_full_redraw = true,
                None => {}
            },
            Some(Page::Language(page)) => match page.handle_key(key) {
                LanguageAction::None => {}
                LanguageAction::Redraw => self.need_full_redraw = true,
                LanguageAction::Choose(language) => {
                    let mut cfg = hal.load_config();
                    cfg.language = Some(language);
                    hal.save_config(&cfg);
                    // `Esc` returns here.
                    let page = WifiPage::new(cfg, text::CHOOSE_THE_NETWORK, false);
                    self.open_page(Page::Wifi(page));
                }
            },
            Some(Page::Settings(page)) => {
                let action = page.handle_key(key);
                if action == SettingsAction::Changed {
                    self.sound = page.cfg.sound;
                    self.ime.set_methods(page.cfg.input_methods());
                    hal.set_lights(page.cfg.screen_light, page.cfg.key_light);
                    self.need_full_redraw = true;
                } else if !matches!(action, SettingsAction::None | SettingsAction::Redraw)
                    && core::mem::take(&mut page.unsaved)
                {
                    // Not for each step of the brightness.
                    hal.save_config(&page.cfg);
                }
                if action == SettingsAction::Update {
                    hal.update_firmware();
                    return false;
                }
                self.settings_action(hal, action).await;
            }
            Some(Page::Wifi(page)) => match page.handle_key(key) {
                WifiAction::None => {}
                // `step_pages` scans.
                WifiAction::Redraw | WifiAction::Scan => self.need_full_redraw = true,
                WifiAction::Back => self.close_page(hal),
                WifiAction::Join => {
                    let mut cfg = hal.load_config();
                    page.apply(&mut cfg);
                    hal.join_wifi(&cfg);
                    return false;
                }
            },
            Some(Page::Servers(page)) => {
                let action = page.handle_key(key);
                self.servers_action(hal, action).await;
            }
            Some(Page::Server(page)) => match page.handle_key(key) {
                FormAction::None => {}
                FormAction::Redraw => self.need_full_redraw = true,
                FormAction::Back => self.close_page(hal),
                FormAction::Save(profile) => {
                    let index = page.index;
                    let mut cfg = hal.load_config();
                    let idx = cfg.upsert_server(index, profile);
                    let saved = hal.save_config(&cfg);
                    self.tree.set_tags(cfg.tags.clone());
                    self.connect_and_show(hal, &cfg, idx).await;
                    if !saved {
                        self.say(hal, text::LOST_WITHOUT_CARD, Tone::Warn);
                    }
                }
            },
            Some(Page::HostKey(page)) => match page.handle_key(key) {
                HostKeyAction::None => {}
                HostKeyAction::Back => self.close_page(hal),
                HostKeyAction::Trust => {
                    let server_id = core::mem::take(&mut page.server_id);
                    let fingerprint = core::mem::take(&mut page.fingerprint);
                    self.close_page(hal);
                    self.trust_key(hal, &server_id, fingerprint).await;
                }
            },
            Some(Page::Tailscale(page)) => {
                let action = page.handle_key(key);
                let on = page.on;
                self.tailscale_action(hal, action, on);
            }
        }
        true
    }

    async fn settings_action<H: PlatformHal>(&mut self, hal: &mut H, action: SettingsAction) {
        match action {
            // The app stops for an update, see `page_key`.
            SettingsAction::None | SettingsAction::Changed | SettingsAction::Update => {}
            SettingsAction::Redraw => self.need_full_redraw = true,
            SettingsAction::Back => self.close_page(hal),
            SettingsAction::Theme | SettingsAction::Font => {
                if action == SettingsAction::Theme {
                    self.toggle_theme_and_sync(hal).await;
                } else {
                    self.toggle_font(hal);
                }
                if let AppMode::Pages(pages) = &mut self.mode
                    && let Some(Page::Settings(page)) = pages.last_mut()
                {
                    page.cfg = hal.load_config();
                }
            }
            SettingsAction::Language => {
                let cfg = hal.load_config();
                self.change_language(cfg.language.unwrap_or_default());
                self.ime.set_methods(cfg.input_methods());
                if let AppMode::Pages(pages) = &mut self.mode
                    && let Some(Page::Settings(page)) = pages.last_mut()
                {
                    page.about = hal.about();
                }
            }
            SettingsAction::Wifi => {
                self.open_page(Page::Wifi(WifiPage::new(hal.load_config(), "", false)));
            }
            SettingsAction::Servers => {
                self.open_page(Page::Servers(ServersPage::new(hal.load_config())));
            }
            SettingsAction::Tailscale => {
                self.open_page(Page::Tailscale(TailscalePage::new(hal.load_config().tailscale)));
            }
            SettingsAction::Help => self.open_page(Page::Help(HelpPage { top: 0 })),
        }
    }

    async fn servers_action<H: PlatformHal>(&mut self, hal: &mut H, action: ServersAction) {
        match action {
            ServersAction::None => {}
            ServersAction::Redraw => self.need_full_redraw = true,
            ServersAction::Back => self.close_page(hal),
            ServersAction::New => self.make(hal, New::Server).await,
            ServersAction::Edit(idx) => self.edit_server(hal, idx),
            ServersAction::Open(idx) => {
                let mut cfg = hal.load_config();
                cfg.active_server = idx;
                hal.save_config(&cfg);
                self.connect_and_show(hal, &cfg, idx).await;
            }
            ServersAction::Delete(idx) => {
                let mut cfg = hal.load_config();
                let Some(server) = cfg.servers.get(idx) else {
                    return;
                };
                let text = text::deleted(server.display_name());
                cfg.remove_server(idx);
                hal.save_config(&cfg);
                self.tree.set_tags(cfg.tags.clone());
                self.sync_servers(hal);
                if let AppMode::Pages(pages) = &mut self.mode
                    && let Some(Page::Servers(page)) = pages.last_mut()
                {
                    page.cfg = cfg;
                }
                self.say(hal, text, Tone::Dim);
            }
        }
    }

    fn edit_server<H: PlatformHal>(&mut self, hal: &mut H, idx: usize) {
        if let Some(server) = hal.load_config().servers.get(idx) {
            self.open_page(Page::Server(ServerForm::new(Some(idx), server.clone())));
        }
    }

    /// Connects to the server, if it is not, and shows it in the list.
    async fn connect_and_show<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        cfg: &PicoConfig,
        idx: usize,
    ) {
        let Some(server_id) = cfg.servers.get(idx).map(RexServerProfile::server_id) else {
            return;
        };
        self.sync_servers(hal);
        if !self.is_connected(&server_id) {
            self.connect(hal, idx).await;
        }
        self.show_server(hal, &server_id);
    }

    fn tailscale_action<H: PlatformHal>(&mut self, hal: &mut H, action: TailscaleAction, on: bool) {
        match action {
            TailscaleAction::None => {}
            TailscaleAction::Redraw => self.need_full_redraw = true,
            TailscaleAction::Back => self.close_page(hal),
            TailscaleAction::Toggle => {
                let mut cfg = hal.load_config();
                cfg.tailscale = on;
                hal.save_config(&cfg);
                self.need_full_redraw = true;
            }
            TailscaleAction::Request(request) => {
                hal.tailscale_request(request);
                self.need_full_redraw = true;
            }
            TailscaleAction::UseDevice(device) => {
                let cfg = hal.load_config();
                let is_it =
                    |server: &RexServerProfile| server.tailscale_address() == Some(device.address);
                if let Some(idx) = cfg.servers.iter().position(is_it) {
                    self.edit_server(hal, idx);
                } else {
                    let form = ServerForm::for_device(&device.name, device.address);
                    self.open_page(Page::Server(form));
                }
            }
        }
    }

    /// Opens the history above the screen. Returns false if the program should get `PageUp` instead:
    /// there is no history, or the program has the whole screen and scrolls by itself.
    async fn open_history<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        pane: &PaneEntry,
    ) -> Result<bool, ()> {
        let AppMode::Terminal { term, first_paint, scrollback, .. } = &mut self.mode else {
            return Ok(false);
        };
        let font = self.renderer.font();
        *scrollback = if let (Some(term), Some(first_paint)) = (&term, first_paint) {
            let has_history = term.lines().len() > usize::from(font.rows());
            let can_scroll = !term.on_alternate_screen() && has_history;
            (first_paint.is_arriving() || can_scroll)
                .then(|| Scrollback::Lines(LineView::above_live(font)))
        } else {
            let colors = term.as_ref().map_or((Rgb::WHITE, Rgb::BLACK), Terminal::default_colors);
            let mut text = backend::open_scrollback(hal, pane, colors, font).await?;
            if let Some(text) = &mut text {
                text.joins_characters = term.as_ref().is_some_and(Terminal::joins_characters);
            }
            text.map(Scrollback::Text)
        };
        self.need_full_redraw |= scrollback.is_some();
        Ok(scrollback.is_some())
    }

    /// Reads the screen again if it is time to, while its output has to wait for the history.
    /// Fails if the screen cannot be shown any more.
    async fn read_preview<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        pane: &PaneEntry,
    ) -> Result<(), SnapshotError> {
        let AppMode::Terminal { assembler: Some(asm), term, preview, .. } = &mut self.mode else {
            return Ok(());
        };
        if term.is_none() || !asm.can_decode_again() || hal.now_us() < preview.next_us {
            return Ok(());
        }
        let font = self.renderer.font();
        let read = backend::read_screen(hal, pane, self.theme, font, term).await;
        preview.shown |= read == Ok(true);
        preview.next_us = match read {
            Ok(false) => u64::MAX,
            Ok(true) | Err(()) => hal.now_us() + PREVIEW_PAUSE_US,
        };
        if term.is_none() {
            restore_snapshot(hal, asm, term, font)?;
            preview.shown = false;
            self.need_full_redraw = true;
        }
        Ok(())
    }

    /// Fetches older history if the user is getting close to it.
    async fn load_scrollback_ahead<H: PlatformHal>(&mut self, hal: &mut H, pane: &PaneEntry) {
        let font = self.renderer.font();
        let AppMode::Terminal { term, first_paint, scrollback: Some(scrollback), .. } =
            &mut self.mode
        else {
            return;
        };
        let sb = match scrollback {
            Scrollback::Text(sb) => sb,
            Scrollback::Lines(view) => {
                let (Some(term), Some(first_paint)) = (term, first_paint) else {
                    return;
                };
                let lines = term.lines();
                let top = view.top(&lines, font);
                if first_paint.is_arriving() || first_paint.has_oldest() || top > lines.start {
                    return;
                }
                let to_oldest = *view == LineView::OLDEST;
                let view = if to_oldest { *view } else { LineView::FromEnd(lines.end - top) };
                let history = first_paint.more_lines(to_oldest);
                if self.open_stream(hal, pane.clone(), history).await.is_err() {
                    self.leave_pane(hal, pane.clone(), Some(text::CLOSED.get())).await;
                } else if let AppMode::Terminal { scrollback, .. } = &mut self.mode {
                    *scrollback = Some(Scrollback::Lines(view));
                }
                return;
            }
        };
        if !sb.wants_older() {
            return;
        }
        if backend::load_older_scrollback(hal, pane, sb).await.is_err() {
            sb.stalled = true;
        }
        if sb.to_oldest {
            sb.top_line = 0;
            sb.to_oldest = !sb.complete && !sb.stalled;
        }
        // The scroll bar and line numbers change for good once everything is loaded.
        if sb.wants_older() {
            let label = sb.position_label();
            self.draw_history_bar(hal, &label);
        } else {
            self.need_full_redraw = true;
        }
    }

    async fn draw_scrollback_screen<H: PlatformHal>(&mut self, hal: &mut H) {
        let AppMode::Terminal { term, first_paint, scrollback: Some(scrollback), .. } =
            &mut self.mode
        else {
            return;
        };
        let renderer = &mut self.renderer;
        let label = match scrollback {
            Scrollback::Text(sb) => {
                let ctx_lines = sb.read_context_lines(hal.psram_mut());
                let lines = sb.read_visible_lines(hal.psram_mut());
                // Older lines still to come push the visible ones down the scroll bar.
                let total = sb.estimated_line_count();
                let top = sb.top_line + (total - sb.line_count());
                let default_colors = sb.default_colors;
                let joins_characters = sb.joins_characters;
                hal.draw(|display| {
                    renderer.draw_scrollback(
                        display,
                        &ctx_lines,
                        &lines,
                        top,
                        total,
                        default_colors,
                        joins_characters,
                    );
                })
                .await;
                sb.position_label()
            }
            Scrollback::Lines(view) => {
                let (Some(term), Some(first_paint)) = (term, first_paint) else {
                    return;
                };
                if first_paint.is_arriving() {
                    // What was there before stays on the screen.
                    text::history_loading(first_paint.percent(term))
                } else {
                    match draw_lines(hal, renderer, term, *view).await {
                        Ok((shown, count)) => {
                            position_label(shown, count, first_paint.has_oldest())
                        }
                        Err(err) => text::cannot_show(&format!("{err:?}")),
                    }
                }
            }
        };
        self.draw_history_bar(hal, &label);
    }

    fn draw_history_bar<H: PlatformHal>(&mut self, hal: &mut H, position: &str) {
        let bar = Bar {
            chip: text::HISTORY.get(),
            chip_tone: Tone::Session,
            text: text::HISTORY_KEYS.get(),
            right: &[(None, position, Tone::Dim)],
        };
        self.renderer.draw_bar(hal.display_mut(), &bar);
    }

    /// Sends what was typed, and leaves the pane and returns false if that fails. All of it is one
    /// request, and the next one waits for the answer: Rex does not keep the order of several.
    async fn send_typed<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        pane: &PaneEntry,
        typed: &mut String,
    ) -> bool {
        if typed.is_empty() {
            return true;
        }
        if !self.need_full_redraw
            && self.prediction.take_changed()
            && let AppMode::Terminal { term: Some(term), first_paint, .. } = &mut self.mode
            && !first_paint.as_ref().is_some_and(FirstPaint::is_arriving)
        {
            let (renderer, prediction) = (&mut self.renderer, &self.prediction);
            // The next frame tells if this fails.
            let _ = hal
                .draw(move |display| renderer.draw_terminal(display, term, prediction, false))
                .await;
        }
        if backend::write_input(hal, pane, &core::mem::take(typed)).await.is_err() {
            self.leave_pane(hal, pane.clone(), Some(text::LOST_CONNECTION.get())).await;
            return false;
        }
        if let AppMode::Terminal { preview, .. } = &mut self.mode {
            // Not if the server cannot do it.
            if preview.next_us != u64::MAX {
                preview.next_us = preview.next_us.min(hal.now_us() + PREVIEW_ECHO_US);
            }
        }
        true
    }

    #[expect(clippy::too_many_lines, reason = "one step, whose parts all need the open pane")]
    async fn step_terminal<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        let pane_clone = match &self.mode {
            AppMode::Terminal { pane, .. } => pane.clone(),
            _ => return true,
        };

        // 1. Drain keyboard events (F1: picker; F2: agents; F3..F10: switch pane; Ctrl+Space: IME;
        //    PageUp: scrollback)
        let mut typed = String::new();
        while let Some(key) = hal.poll_key().await {
            self.last_key_us = hal.now_us();
            if matches!(key, Key::F(_) | Key::PageUp)
                && !self.send_typed(hal, &pane_clone, &mut typed).await
            {
                return true;
            }
            match key {
                Key::F(key @ (1 | 2)) => {
                    self.shows_agents = key == 2;
                    self.leave_pane(hal, pane_clone, None).await;
                    return true;
                }
                Key::F(key @ (3 | 4)) => {
                    Box::pin(self.open_beside(hal, &pane_clone, key == 4)).await;
                    return true;
                }
                Key::F(5) => {
                    Box::pin(self.open_next(hal)).await;
                    return true;
                }
                Key::F(key @ 6..=10) => {
                    Box::pin(self.open_hotkey(hal, key)).await;
                    return true;
                }
                // Programs get it with Alt, as all of them.
                Key::F(_) => continue,
                _ => {}
            }

            // If currently browsing PSRAM scrollback history, handle navigation locally
            let in_scrollback = matches!(self.mode, AppMode::Terminal { scrollback: Some(_), .. });
            if in_scrollback {
                let mut exit_and_forward = false;
                self.need_full_redraw = true;
                if let AppMode::Terminal { scrollback, term, first_paint, .. } = &mut self.mode
                    && let Some(sb) = scrollback.as_mut()
                {
                    let font = self.renderer.font();
                    let scroll = match key {
                        Key::PageUp => Some(Scroll::Up(font.page_step())),
                        Key::Up | Key::Char('k') => Some(Scroll::Up(1)),
                        Key::PageDown => Some(Scroll::Down(font.page_step())),
                        Key::Down | Key::Char('j') => Some(Scroll::Down(1)),
                        Key::Home | Key::Char('g') => Some(Scroll::ToOldest),
                        Key::End | Key::Esc | Key::Char('q' | 'Q' | 'G') => None,
                        _ => {
                            exit_and_forward = true;
                            None
                        }
                    };
                    let goes_on = scroll.is_some_and(|scroll| match sb {
                        Scrollback::Text(sb) => sb.scroll(scroll),
                        Scrollback::Lines(view) => {
                            let is_arriving =
                                first_paint.as_ref().is_some_and(FirstPaint::is_arriving);
                            let lines = term.as_ref().filter(|_| !is_arriving).map(Terminal::lines);
                            view.scroll(scroll, lines, font)
                        }
                    });
                    if !goes_on {
                        *scrollback = None;
                    }
                }
                if !exit_and_forward {
                    continue;
                }
            }

            // The program does not get the key, as nobody can tell from this screen what it would do.
            if self.foreign_size && typed.is_empty() && !self.ime.is_composing() {
                Box::pin(self.take_size(hal, pane_clone)).await;
                return true;
            }

            // PageUp outside IME composition opens the history
            if key == Key::PageUp && !self.ime.is_composing() {
                match self.open_history(hal, &pane_clone).await {
                    Ok(true) => continue,
                    Ok(false) => {}
                    // Stay on the live screen. If the server is gone, its data stream says so.
                    Err(()) => {
                        self.need_full_redraw = true;
                        continue;
                    }
                }
            }

            let to_send: Option<String> = match self.ime.handle_key(key) {
                ImeAction::PassThrough => {
                    let mut app_cursor = false;
                    if let AppMode::Terminal { term: Some(term), .. } = &self.mode {
                        app_cursor = term.app_cursor_keys();
                        if let Key::Char(ch) = key {
                            let cols = self.renderer.font().cols();
                            self.prediction.type_char(term, cols, ch, hal.now_us());
                        } else {
                            self.prediction.reset();
                        }
                    }
                    key.to_vt_string(app_cursor)
                }
                ImeAction::Consumed => {
                    self.ime_bar_dirty = true;
                    None
                }
                ImeAction::Commit(text) => {
                    self.ime_bar_dirty = true;
                    self.prediction.reset();
                    self.save_words(hal);
                    Some(text)
                }
            };
            typed.extend(to_send);
        }
        let was_composed = self.foreign_size && !typed.is_empty();
        if !self.send_typed(hal, &pane_clone, &mut typed).await {
            return true;
        }
        if was_composed {
            Box::pin(self.take_size(hal, pane_clone)).await;
            return true;
        }

        // 2. Drain available `/api/data` binary chunks (even while viewing scrollback!)
        let mut close_reason: Option<String> = None;
        let mut got_chunk = false;
        let mut lost = self.size_returned;
        let mut bell_rang = false;
        let max_chunks =
            if matches!(self.mode, AppMode::Terminal { assembler: Some(_), .. }) { 64 } else { 32 };
        for chunk_idx in 0..max_chunks {
            match hal.poll_data_chunk(chunk_idx == 0).await {
                Ok(DataPoll::None) => break,
                Ok(DataPoll::Lost) => {
                    lost = true;
                    break;
                }
                Ok(DataPoll::Closed) | Err(()) => {
                    close_reason = Some(text::CLOSED.into());
                    self.tree.remove_pane(&pane_clone.server_id, &pane_clone.block_id);
                    break;
                }
                Ok(DataPoll::Chunk(bytes)) => {
                    got_chunk = true;
                    if let AppMode::Terminal {
                        assembler,
                        term,
                        first_paint,
                        scrollback,
                        loading_idle_ticks,
                        sync_skipped_bytes,
                        preview,
                        ..
                    } = &mut self.mode
                    {
                        *loading_idle_ticks = 0;
                        if let Some(asm) = assembler.as_mut() {
                            match asm.push(hal.psram_mut(), &bytes) {
                                Ok(Some(SnapshotEvent::Ready {
                                    mut terminal,
                                    tail_vt,
                                    total_bytes,
                                    history_pending,
                                })) => {
                                    fit_to_screen(hal, &mut terminal, self.renderer.font());
                                    if !tail_vt.is_empty() {
                                        let psram = hal.psram_mut();
                                        terminal.vt_write_with(psram, PARKED_PSRAM_AREA, &tail_vt);
                                    }
                                    // Arm BEL callback only after snapshot + tail catch-up so
                                    // opening a pane never replays stale bells.
                                    terminal.enable_bell();
                                    *term = Some(terminal);
                                    *sync_skipped_bytes = total_bytes;
                                    if history_pending {
                                        preview.next_us = hal.now_us() + PREVIEW_PAUSE_US;
                                    } else {
                                        *assembler = None;
                                    }
                                    if scrollback.is_none() {
                                        self.need_full_redraw = true;
                                    }
                                }
                                Ok(Some(SnapshotEvent::Finished { tail_vt, total_bytes })) => {
                                    if preview.shown {
                                        let font = self.renderer.font();
                                        if let Err(err) = restore_snapshot(hal, asm, term, font) {
                                            close_reason = Some(snapshot_problem(err));
                                            break;
                                        }
                                        self.need_full_redraw = true;
                                    }
                                    if let Some(t) = term.as_mut()
                                        && !tail_vt.is_empty()
                                    {
                                        t.vt_write_with(
                                            hal.psram_mut(),
                                            PARKED_PSRAM_AREA,
                                            &tail_vt,
                                        );
                                        if t.take_bell() {
                                            bell_rang = true;
                                        }
                                    }
                                    *sync_skipped_bytes = total_bytes;
                                    *assembler = None;
                                    *preview = Preview::default();
                                    self.ime_bar_dirty = true;
                                }
                                Ok(None) => {}
                                Err(err) => {
                                    close_reason = Some(snapshot_problem(err));
                                    break;
                                }
                            }
                        } else if let Some(t) = term.as_mut() {
                            let was_mid_frame = t.is_mid_frame();
                            t.vt_write_with(hal.psram_mut(), PARKED_PSRAM_AREA, &bytes);
                            let is_old = first_paint.as_ref().is_some_and(FirstPaint::is_arriving);
                            bell_rang |= t.take_bell() && !is_old;
                            if let Some(paint) = first_paint {
                                self.need_full_redraw |= paint.ends_with(&bytes, t, hal.now_us());
                            }
                            // Draw it before the next one begins.
                            if was_mid_frame && !t.is_mid_frame() {
                                break;
                            }
                        }
                    }
                }
            }
        }

        if got_chunk {
            self.last_output_us = hal.now_us();
        }

        let mut is_arriving = false;
        if let AppMode::Terminal {
            term: Some(term), first_paint: Some(paint), scrollback, ..
        } = &mut self.mode
        {
            self.need_full_redraw |= paint.ends_with(b"", term, hal.now_us());
            is_arriving = paint.is_arriving();
            // The bar says how much there is.
            self.need_full_redraw |= is_arriving && got_chunk && scrollback.is_some();
            if !is_arriving && let Some(Scrollback::Lines(view)) = scrollback {
                view.settle(&term.lines(), self.renderer.font());
            }
        }
        if let AppMode::Terminal {
            term: Some(term),
            assembler: None,
            scrollback: scrollback @ Some(_),
            ..
        } = &mut self.mode
            && !is_arriving
            && term.on_alternate_screen()
        {
            // The program has the whole screen now, and no history.
            *scrollback = None;
            self.need_full_redraw = true;
        }

        // Most of the history does not even get here.
        let dropped = hal.dropped_history();
        if let AppMode::Terminal {
            assembler: Some(asm), term: Some(_), sync_skipped_bytes, ..
        } = &mut self.mode
        {
            let bytes = asm.total_bytes() + dropped;
            if bytes / (32 * 1024) != *sync_skipped_bytes / (32 * 1024) {
                *sync_skipped_bytes = bytes;
                self.ime_bar_dirty = true;
            }
        }

        if bell_rang && self.sound {
            hal.beep();
        }

        // Watchdog: if `/api/data` stays completely silent while waiting for `TAG_READY`,
        // abort back to the picker instead of hanging on "Loading snap..." forever.
        if close_reason.is_none()
            && !got_chunk
            && let AppMode::Terminal { assembler: Some(_), term: None, loading_idle_ticks, .. } =
                &mut self.mode
        {
            *loading_idle_ticks = loading_idle_ticks.saturating_add(1);
            if *loading_idle_ticks >= 2500 {
                close_reason = Some(text::NO_ANSWER.into());
            }
        }

        if let Some(reason) = close_reason {
            self.leave_pane(hal, pane_clone, Some(&reason)).await;
            return true;
        }

        // Start again from a new snapshot, but not before the user is done with the history.
        if lost
            && (is_arriving || !matches!(self.mode, AppMode::Terminal { scrollback: Some(_), .. }))
        {
            let history = FirstPaint::FIRST_LINES;
            if self.open_stream(hal, pane_clone.clone(), history).await.is_err() {
                self.leave_pane(hal, pane_clone, Some(text::CLOSED.get())).await;
            }
            return true;
        }

        // What changed is drawn after standby.
        if self.standby {
            return true;
        }

        // 3. Render either the history or the live terminal + status bar
        if matches!(self.mode, AppMode::Terminal { scrollback: Some(_), .. }) {
            if self.need_full_redraw {
                self.draw_scrollback_screen(hal).await;
                self.need_full_redraw = false;
            } else {
                self.load_scrollback_ahead(hal, &pane_clone).await;
            }
            return true;
        }

        if is_arriving {
            if self.need_full_redraw {
                self.draw_opening_bar(hal, &pane_clone);
                self.need_full_redraw = false;
            }
            return true;
        }

        if let Err(err) = self.read_preview(hal, &pane_clone).await {
            self.leave_pane(hal, pane_clone, Some(&snapshot_problem(err))).await;
            return true;
        }
        if let AppMode::Terminal { term: Some(term), .. } = &self.mode {
            self.prediction.check(term, hal.now_us());
        }

        // Output waits while a frame is drawn, so after each one leave as much time to it: otherwise
        // a burst of output is drawn a few KiB at a time.
        let mut redrew_bar = false;
        let draw_start = hal.now_us();
        let mut draw_error = None;
        if let AppMode::Terminal { term: Some(term), assembler, .. } = &mut self.mode {
            let full = self.need_full_redraw;
            // While the history arrives, `term` does not follow the output.
            let is_mid_frame = assembler.is_none() && term.is_mid_frame();
            self.frame_since_us = is_mid_frame.then(|| self.frame_since_us.unwrap_or(draw_start));
            let waits = self.frame_since_us.is_some_and(|since| {
                draw_start < (since + FRAME_MAX_US).min(self.last_output_us + FRAME_SILENCE_US)
            });
            if full
                || (!waits
                    && draw_start >= self.next_live_draw_us
                    && (term.take_changed() | self.prediction.take_changed()))
            {
                let (renderer, prediction) = (&mut self.renderer, &self.prediction);
                let drawn = hal
                    .draw(move |display| renderer.draw_terminal(display, term, prediction, full))
                    .await;
                match drawn {
                    Ok(rows) => redrew_bar = full || rows > 0,
                    Err(e) => draw_error = Some(text::cannot_show(&format!("{e:?}"))),
                }
            }
        }
        if let Some(msg) = draw_error {
            self.leave_pane(hal, pane_clone, Some(&msg)).await;
            return true;
        }
        if redrew_bar {
            self.draw_term_bar(hal, &pane_clone);
            self.need_full_redraw = false;
            self.ime_bar_dirty = false;
            let now = hal.now_us();
            let pause = (now - draw_start).min(LIVE_DRAW_PAUSE_MAX_US);
            self.next_live_draw_us = now + pause;
        }
        if self.ime_bar_dirty && !redrew_bar {
            self.draw_term_bar(hal, &pane_clone);
            self.ime_bar_dirty = false;
        }

        true
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::agent::Agent;
    use crate::protocol::ProgramStatus;
    use crate::psram::PICOCALC_PSRAM_BYTES;
    use crate::scrollback::{
        PsramScrollback, SCROLLBACK_MAX_LINES, SCROLLBACK_PSRAM_BASE, SCROLLBACK_PSRAM_CAP,
        SCROLLBACK_SEGMENT_BYTES,
    };
    use crate::selftest::{Board, BoardPsram};
    use alloc::collections::VecDeque;
    use alloc::string::ToString;
    use core::fmt::Write;
    use pico_term_vt::num::to_u16;
    use pico_term_vt::{Test, test_list};

    // The tests use this font if they do not say otherwise.
    const ROWS: usize = FontSize::Px8.rows() as usize;
    const PAGE_STEP: usize = FontSize::Px8.page_step();

    pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
        scrollback_holds_the_newest_lines_of_any_history,
        scrollback_opens_with_only_the_newest_text,
        scrollback_segments_may_start_inside_a_character,
        output_bursts_are_drawn_in_few_frames_and_up_to_the_end,
        frames_are_drawn_when_they_are_complete,
        nothing_is_drawn_in_standby_but_the_news_are_heard,
        lost_output_is_replaced_by_a_snapshot,
        screen_stays_current_while_history_arrives,
        old_servers_show_the_snapshot_while_history_arrives,
        preview_stays_within_heap_budget,
        heap_stays_within_budget,
        config_pages_let_other_tasks_run,
        settings_are_saved_when_leaving,
        first_start_asks_for_the_language,
        rows_change_with_the_language,
        panes_are_opened_closed_and_found,
        function_keys_tag_and_switch_panes,
        sessions_are_closed_after_a_question,
        new_host_keys_are_asked_about,
        panes_show_what_programs_do,
        agents_are_listed_by_what_they_do,
        herdr_core_terminals_are_listed_as_in_the_herdr_app,
        herdr_core_sessions_are_made_and_closed_as_in_the_herdr_app,
        herdr_core_pane_shows_output_and_takes_input,
        size_is_taken_back_with_a_key,
        panes_are_alike_on_both_kinds_of_servers,
        herdr_core_history_is_that_of_the_terminal,
        homepage_switches_the_font,
        herdr_core_pane_stays_within_heap_budget,
    ];

    fn to_usize(n: u64) -> usize {
        n.try_into().unwrap()
    }

    /// Keeps a hash of each strip's pixels, at its `y`. Each strip takes 1 ms.
    struct TestDisplay {
        clock_us: u64,
        strips: usize,
        pixels: Vec<u64>,
    }
    impl DisplaySink for TestDisplay {
        fn push_strip(&mut self, y: u16, _height: u16, rgb565: &[u16]) {
            self.pixels[y as usize] = rgb565
                .iter()
                .fold(0, |hash, &pixel| (hash ^ u64::from(pixel)).wrapping_mul(0x100_0000_01B3));
            self.strips += 1;
            self.clock_us += 1000;
        }
    }

    /// Text too large for the heap, in PSRAM that the app uses only for the dictionary, which
    /// these tests have in flash.
    #[derive(Clone)]
    struct Blob {
        psram: BoardPsram,
        len: usize,
    }

    impl Blob {
        const BASE: usize = 5 * 1024 * 1024;

        fn read(&self, offset: usize, len: usize) -> Vec<u8> {
            let mut out = alloc::vec![0; len.min(self.len - offset)];
            assert!(self.psram.clone().read(Self::BASE + offset, &mut out));
            out
        }

        fn is_char_boundary(&self, offset: usize) -> bool {
            self.read(offset, 1).first().is_none_or(|byte| byte & 0xC0 != 0x80)
        }

        /// Start and length of the lines that scrollback must hold once loaded.
        fn newest_lines(&self) -> VecDeque<(usize, usize)> {
            let window = self.len.saturating_sub(SCROLLBACK_PSRAM_CAP);
            let mut lines = VecDeque::new();
            let (mut start, mut last) = (0, 0);
            // Lines at the end without text do not count.
            let (mut newest_text, mut skipped) = (0, 0);
            let mut end_line = |start: usize, end: usize, last: u8| {
                if start < window {
                    return;
                }
                let len = end - start - usize::from(end > start && last == b'\r');
                lines.push_back((start, len));
                if len > 0 {
                    newest_text = skipped + lines.len();
                }
                // Enough for the empty lines that these tests have at the end.
                if lines.len() > SCROLLBACK_MAX_LINES + 8 {
                    lines.pop_front();
                    skipped += 1;
                }
            };
            for offset in (0..self.len).step_by(4096) {
                for (i, byte) in self.read(offset, 4096).into_iter().enumerate() {
                    if byte == b'\n' {
                        end_line(start, offset + i, last);
                        start = offset + i + 1;
                    }
                    last = byte;
                }
            }
            end_line(start, self.len, last);
            lines.truncate(newest_text - skipped);
            lines.split_off(lines.len().saturating_sub(SCROLLBACK_MAX_LINES))
        }
    }

    impl Write for Blob {
        fn write_str(&mut self, text: &str) -> core::fmt::Result {
            let at = Self::BASE + self.len;
            self.len += text.len();
            self.psram.write(at, text.as_bytes()).then_some(()).ok_or(core::fmt::Error)
        }
    }

    fn blob<T: core::fmt::Display>(board: &Board, parts: impl IntoIterator<Item = T>) -> Blob {
        let mut blob = Blob { psram: board.psram(PICOCALC_PSRAM_BYTES), len: 0 };
        let mut buf = String::new();
        for part in parts {
            write!(buf, "{part}").unwrap();
            if buf.len() >= 4096 {
                blob.write_str(&buf).unwrap();
                buf.clear();
            }
        }
        blob.write_str(&buf).unwrap();
        blob
    }

    /// Serves `blob` like Rex server: reads end on a character boundary, but each stray
    /// continuation byte at the start of a read is replaced with U+FFFD.
    #[expect(clippy::struct_excessive_bools, reason = "each is something else that may go wrong")]
    struct BlobHal {
        blob: Blob,
        psram: BoardPsram,
        display: TestDisplay,
        output: VecDeque<Vec<u8>>,
        /// Report `DataPoll::Lost` until the stream is opened, which then sends this.
        snapshot_after_loss: Option<Vec<u8>>,
        /// `(requested offset, starts on a character boundary)` per `blob_read`.
        reads: Vec<(usize, bool)>,
        keys: VecDeque<Key>,
        idles: usize,
        saved: PicoConfig,
        herdr: FakeHerdr,
        servers: Vec<HalServerInfo>,
        rex: FakeRex,
        news: Vec<RexNotification>,
        statuses: Vec<StatusChange>,
        sizes: Vec<SizeChange>,
        chimes: usize,
        standby: bool,
        network_lost: bool,
        /// What the pane got on Rex.
        typed: String,
        beeps: usize,
        /// The next chunk of output is lost.
        loses_output: bool,
        /// The program has ended.
        ended: bool,
        /// No request is answered.
        unreachable: bool,
    }

    /// Id of a Rex server.
    const REX: &str = "10.0.0.6|me|";

    /// Has the session `s`, with a pane in each tab, and the empty ones in `others`. Splits are in
    /// the tab of the block that they name.
    #[derive(Default)]
    struct FakeRex {
        tabs: Vec<String>,
        splits: Vec<(String, &'static str)>,
        others: Vec<&'static str>,
        /// The panes that Claude runs in, what it says there, and how often it was asked.
        agents: Vec<(&'static str, &'static str)>,
        asked: usize,
        /// Sessions that were closed.
        closed: Vec<String>,
        /// What a stream starts with, and how many were opened.
        snapshot: Vec<u8>,
        opened: usize,
        /// The sizes that were set after taking the pane over.
        sizes: Vec<(u64, u64)>,
        owned: bool,
        /// Whether the program has the whole screen.
        on_alternate: bool,
    }

    impl FakeRex {
        fn view(&self) -> Value {
            let windows = self.tabs.iter().map(|tab| {
                let creator = crate::protocol::TERMINAL_CREATOR;
                let splits = self.splits.iter().filter(|(of, _)| of == tab).map(|(_, block)| *block);
                let blocks: Vec<Value> = core::iter::once(tab.as_str())
                    .chain(splits)
                    .map(|id| serde_json::json!({"block_id": id, "title": id, "creator_name": creator}))
                    .collect();
                let layer = serde_json::json!({"kind": "tiled", "blocks": blocks});
                serde_json::json!({"window_id": format!("w-{tab}"), "label": tab, "layers": [layer]})
            });
            let windows: Vec<Value> = windows.collect();
            serde_json::json!({"view": {"session_id": "s", "label": "work", "windows": windows}})
        }
    }

    #[derive(Default)]
    struct FakeHerdr {
        terminals: &'static str,
        /// The spaces of the Herdr app on each machine.
        documents: Vec<(&'static str, &'static str)>,
        /// Terminals that were started, and the addresses of those that were killed.
        started: Vec<Value>,
        killed: Vec<String>,
        /// Parameters of the streams opened.
        attached: Vec<Value>,
        input: Vec<u8>,
        /// Lines of the history and the screen together. The first paint of a stream has them,
        /// unless there are none.
        lines: usize,
    }

    impl FakeHerdr {
        /// What herdr-core sends first.
        fn paint(&self, history: usize) -> String {
            let screen = self.lines.saturating_sub(ROWS);
            let first = screen.saturating_sub(history);
            let mut paint = String::from("\x18\x1b[!p\x1b[H\x1b[2J");
            for i in first..self.lines {
                if i == screen && first < screen {
                    paint += "\x1b[0m\r";
                    paint += &"\n".repeat(ROWS + 1);
                    paint += "\x1b[H\x1b[2J";
                } else if i > first {
                    paint += "\r\n";
                }
                paint += &herdr_line(i);
            }
            paint + "\x1b[39;9H\x1b[?9001l"
        }

        fn answer(&mut self, method: &str, params: &Value) -> Result<Value, ()> {
            let terminal = params["terminal"].as_str().unwrap_or("");
            Ok(match method {
                "terminal.list" => {
                    let mut list: Value = serde_json::from_str(self.terminals).unwrap();
                    let terminals = list["terminals"].as_array_mut().unwrap();
                    terminals.extend(self.started.iter().map(|started| {
                        let cwd = started["cwd"].as_str().unwrap_or("/home/me");
                        serde_json::json!({"address": started["address"], "cwd": cwd, "labels": started["labels"]})
                    }));
                    terminals.retain(|t| {
                        !self.killed.iter().any(|killed| t["address"] == killed.as_str())
                    });
                    list
                }
                "doc.get" => {
                    assert_eq!(params["name"], "herdr-app");
                    let machine = params["on"].as_str().unwrap_or("");
                    let (_, document) =
                        self.documents.iter().find(|(on, _)| *on == machine).ok_or(())?;
                    let document: Value = serde_json::from_str(document).unwrap();
                    serde_json::json!({"value": document, "version": 3})
                }
                "terminal.get" => {
                    serde_json::json!({"address": terminal, "cwd": format!("/of/{terminal}")})
                }
                "terminal.run" if params["cwd"] == "/of/gone" => return Err(()),
                "terminal.run" => {
                    let id = format!("t{}", 90 + self.started.len());
                    let on = params["on"].as_str().map_or(String::new(), |on| format!("{on}/"));
                    let mut terminal = params.clone();
                    terminal["address"] = format!("{on}{id}").into();
                    self.started.push(terminal.clone());
                    terminal
                }
                "terminal.label" => {
                    let started =
                        self.started.iter_mut().find(|t| t["address"] == terminal).unwrap();
                    for (key, value) in params["labels"].as_object().unwrap() {
                        started["labels"][key] = value.clone();
                    }
                    started.clone()
                }
                "terminal.kill" => {
                    self.killed.push(String::from(terminal));
                    serde_json::json!({"address": terminal, "state": "finished"})
                }
                _ => panic!("{method}"),
            })
        }
    }

    impl BlobHal {
        fn read(&self, offset: usize, max_bytes: usize) -> (String, bool) {
            let mut end = (offset + max_bytes).min(self.blob.len);
            while !self.blob.is_char_boundary(end) {
                end -= 1;
            }
            let data = self.blob.read(offset, end - offset);
            (String::from_utf8_lossy(&data).into_owned(), end == self.blob.len)
        }
    }

    #[expect(clippy::unused_async_trait_impl, reason = "the trait is async for those that do wait")]
    impl PlatformHal for BlobHal {
        type Display = TestDisplay;
        type Psram = BoardPsram;

        fn display_mut(&mut self) -> &mut TestDisplay {
            &mut self.display
        }
        fn psram_mut(&mut self) -> &mut BoardPsram {
            &mut self.psram
        }
        fn servers(&self) -> Vec<HalServerInfo> {
            self.servers.clone()
        }
        fn is_network_lost(&mut self) -> bool {
            self.network_lost
        }
        fn poll_notifications(&mut self) -> Vec<RexNotification> {
            core::mem::take(&mut self.news)
        }
        fn poll_statuses(&mut self) -> Vec<StatusChange> {
            core::mem::take(&mut self.statuses)
        }
        fn notify_sound(&mut self) {
            self.chimes += 1;
        }
        fn beep(&mut self) {
            self.beeps += 1;
        }
        fn is_standby(&self) -> bool {
            self.standby
        }
        fn now_us(&self) -> u64 {
            self.display.clock_us
        }
        fn load_config(&mut self) -> PicoConfig {
            self.saved.clone()
        }
        fn save_config(&mut self, cfg: &PicoConfig) -> bool {
            self.saved = cfg.clone();
            true
        }
        async fn poll_key(&mut self) -> Option<Key> {
            self.keys.pop_front()
        }
        async fn idle(&mut self) {
            self.idles += 1;
        }
        async fn json_rpc(
            &mut self,
            _server_id: &str,
            method: &str,
            params: &Value,
        ) -> Result<Vec<u8>, ()> {
            if self.unreachable {
                return Err(());
            }
            let result = self.herdr.answer(method, params)?;
            Ok(serde_json::json!({"id": 1, "result": result}).to_string().into_bytes())
        }
        fn poll_sizes(&mut self) -> Vec<SizeChange> {
            core::mem::take(&mut self.sizes)
        }
        async fn write_data_stream(&mut self, input: &[u8]) -> Result<(), ()> {
            if self.unreachable {
                return Err(());
            }
            self.herdr.input.extend_from_slice(input);
            Ok(())
        }
        async fn control_rpc_raw(
            &mut self,
            _server_id: &str,
            method: &str,
            payload: &Value,
        ) -> Result<Value, ()> {
            if self.unreachable {
                return Err(());
            }
            let max_bytes = payload["args"]["max_bytes"].as_u64().map_or(0, to_usize);
            match method {
                "com.superlogical.terminal.modes" => {
                    let screen = if self.rex.on_alternate { "alternate" } else { "primary" };
                    Ok(serde_json::json!({"screen": screen}))
                }
                "com.superlogical.terminal.format" => {
                    let (content, _) = self.read(0, max_bytes);
                    let total = self.blob.len;
                    Ok(serde_json::json!({"id": 1, "content": content, "total": total}))
                }
                "com.superlogical.terminal.blob_read" => {
                    let offset = to_usize(payload["args"]["offset"].as_u64().unwrap());
                    self.reads.push((offset, self.blob.is_char_boundary(offset)));
                    let (data, eof) = self.read(offset, max_bytes);
                    Ok(serde_json::json!({"data": data, "eof": eof}))
                }
                "com.superlogical.terminal.write" => {
                    self.typed.push_str(payload["args"]["data"].as_str().unwrap());
                    Ok(Value::Null)
                }
                "com.superlogical.terminal.process" => {
                    let agent =
                        self.rex.agents.iter().find(|(block, _)| payload["block_id"] == *block);
                    let name = if agent.is_some() { "claude" } else { "zsh" };
                    Ok(serde_json::json!({"foreground": {"pid": 1, "name": name}}))
                }
                "com.superlogical.terminal.program_status" => {
                    self.rex.asked += 1;
                    let agent =
                        self.rex.agents.iter().find(|(block, _)| payload["block_id"] == *block);
                    let Some((_, state)) = agent else {
                        return Ok(serde_json::json!({"records": []}));
                    };
                    Ok(
                        serde_json::json!({"records": [{"id": "sub", "state": "done"}, {"state": state}]}),
                    )
                }
                "session.own_block" => {
                    self.rex.owned = payload["mode"] == "take";
                    Ok(Value::Null)
                }
                "com.superlogical.terminal.resize" => {
                    assert!(core::mem::take(&mut self.rex.owned));
                    let number = |name| payload["args"][name].as_u64().unwrap();
                    self.rex.sizes.push((number("columns"), number("rows")));
                    Ok(Value::Null)
                }
                "session.bootstrap" => Ok(Value::Null),
                "session.list" => {
                    let ids = core::iter::once("s").chain(self.rex.others.iter().copied());
                    let open = ids.filter(|id| !self.rex.closed.iter().any(|closed| closed == id));
                    let sessions: Vec<Value> =
                        open.map(|id| serde_json::json!({"session_id": id, "label": id})).collect();
                    Ok(serde_json::json!({"sessions": sessions}))
                }
                "session.attach" if payload["session_id"] == "s" => Ok(self.rex.view()),
                "session.attach" => {
                    let id = &payload["session_id"];
                    Ok(serde_json::json!({"view": {"session_id": id, "label": id, "windows": []}}))
                }
                "session.destroy" => {
                    self.rex.closed.push(String::from(payload["session_id"].as_str().unwrap()));
                    Ok(Value::Null)
                }
                "session.new_split" => {
                    assert_eq!(
                        (&payload["session_id"], &payload["side"]),
                        (&"s".into(), &"after".into())
                    );
                    self.rex
                        .splits
                        .push((String::from(payload["anchor_id"].as_str().unwrap()), "split"));
                    Ok(serde_json::json!({"block_ids": ["split"]}))
                }
                "session.new_window" if payload["session_id"] != "s" => Err(()),
                "session.new_window" => {
                    self.rex.tabs.push(String::from("new"));
                    Ok(serde_json::json!({"window_id": "w-new"}))
                }
                "block.close" => {
                    self.rex.tabs.retain(|tab| payload["block_id"] != tab.as_str());
                    self.rex.splits.retain(|(_, block)| payload["block_id"] != *block);
                    Ok(Value::Null)
                }
                "data.connect" => Ok(serde_json::json!({"ticket": "t", "expires_in_ms": 1000})),
                _ => Err(()),
            }
        }
        async fn poll_control_events(&mut self) -> Vec<String> {
            Vec::new()
        }
        async fn open_data_stream(&mut self, server_id: &str, request: &str) -> Result<(), ()> {
            if self.unreachable {
                return Err(());
            }
            if server_id == HERDR {
                let request: Value = serde_json::from_str(request).unwrap();
                self.output.clear();
                if self.herdr.lines > 0 {
                    let paint = self.herdr.paint(to_usize(request["history"].as_u64().unwrap()));
                    self.output.extend(paint.as_bytes().chunks(1000).map(<[u8]>::to_vec));
                }
                self.herdr.attached.push(request);
                return Ok(());
            }
            if server_id == REX {
                self.rex.opened += 1;
                self.output = [self.rex.snapshot.clone()].into();
                self.output.retain(|snapshot| !snapshot.is_empty());
                return Ok(());
            }
            self.output = [self.snapshot_after_loss.take().ok_or(())?].into();
            Ok(())
        }
        async fn close_data_stream(&mut self) {}
        /// A chunk arrives per millisecond, so only one is there at a time.
        async fn poll_data_chunk(&mut self, wait: bool) -> Result<DataPoll, ()> {
            if !wait {
                return Ok(DataPoll::None);
            }
            self.display.clock_us += if self.output.is_empty() { 3000 } else { 1000 };
            if self.snapshot_after_loss.is_some() || core::mem::take(&mut self.loses_output) {
                return Ok(DataPoll::Lost);
            }
            if self.ended {
                return Ok(DataPoll::Closed);
            }
            Ok(self.output.pop_front().map_or(DataPoll::None, DataPoll::Chunk))
        }
        fn save_userdb(&mut self, _bytes: &[u8]) -> bool {
            false
        }
    }

    fn block_on<F: Future>(fut: F) -> F::Output {
        let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
        match core::pin::pin!(fut).poll(&mut cx) {
            core::task::Poll::Ready(out) => out,
            core::task::Poll::Pending => panic!("BlobHal never suspends"),
        }
    }

    type TestApp = PicoTermApp<crate::ime::SliceDictSource>;

    fn test_pane() -> PaneEntry {
        PaneEntry {
            server_id: String::new(),
            session_id: String::new(),
            session_label: String::new(),
            window_id: String::new(),
            window_label: String::new(),
            block_id: String::new(),
            creator_name: String::new(),
            title: String::new(),
            folder_len: 0,
            agent: None,
            status: None,
            focused: true,
        }
    }

    /// Id of a herdr-core server.
    const HERDR: &str = "herdr-core|10.0.0.5|me|";

    /// Line `i` of what the program on a herdr-core server wrote.
    fn herdr_line(i: usize) -> String {
        format!("\x1b[38;5;{}mline {i}\x1b[0m", i % 256)
    }

    fn herdr_pane() -> PaneEntry {
        PaneEntry { server_id: String::from(HERDR), block_id: String::from("t7"), ..test_pane() }
    }

    fn row_text(app: &TestApp, y: u16) -> String {
        let AppMode::Terminal { term: Some(term), .. } = &app.mode else {
            panic!("no terminal");
        };
        let screen = term.screen();
        let mut row = screen.row(y).unwrap();
        let text: String = core::iter::from_fn(|| row.next_cell()).map(|cell| cell.ch).collect();
        String::from(text.trim_end())
    }

    fn test_app() -> TestApp {
        let ime = Ime::new(None, crate::ime::UserDb::new(16));
        PicoTermApp::new(ime, AppConfig::default())
    }

    fn test_hal(blob: Blob) -> BlobHal {
        BlobHal {
            psram: blob.psram.clone(),
            blob,
            display: TestDisplay {
                clock_us: 0,
                strips: 0,
                pixels: alloc::vec![0; crate::renderer::SCREEN_H],
            },
            output: VecDeque::new(),
            snapshot_after_loss: None,
            reads: Vec::new(),
            keys: VecDeque::new(),
            idles: 0,
            saved: PicoConfig::default(),
            herdr: FakeHerdr::default(),
            servers: Vec::new(),
            rex: FakeRex::default(),
            news: Vec::new(),
            statuses: Vec::new(),
            sizes: Vec::new(),
            chimes: 0,
            standby: false,
            network_lost: false,
            typed: String::new(),
            beeps: 0,
            loses_output: false,
            ended: false,
            unreachable: false,
        }
    }

    async fn open_history(hal: &mut BlobHal, app: &TestApp) -> Result<Option<PsramScrollback>, ()> {
        let AppMode::Terminal { term: Some(term), .. } = &app.mode else {
            return backend::open_scrollback(
                hal,
                &test_pane(),
                (Rgb::WHITE, Rgb::BLACK),
                app.renderer.font(),
            )
            .await;
        };
        backend::open_scrollback(hal, &test_pane(), term.default_colors(), app.renderer.font())
            .await
    }

    fn open(blob: Blob) -> (BlobHal, Option<PsramScrollback>) {
        let mut hal = test_hal(blob);
        hal.psram.write(SCROLLBACK_PSRAM_BASE - 4, b"LIVE");
        hal.psram.write(SCROLLBACK_PSRAM_BASE + 1024 * 1024, b"DICT");
        let app = test_app();
        let sb = block_on(open_history(&mut hal, &app)).unwrap();
        (hal, sb)
    }

    fn load_all(hal: &mut BlobHal, sb: &mut PsramScrollback) {
        while !sb.complete {
            block_on(backend::load_older_scrollback(hal, &test_pane(), sb)).unwrap();
        }
        let mut guard = [0u8; 4];
        hal.psram.read(SCROLLBACK_PSRAM_BASE - 4, &mut guard);
        assert_eq!(&guard, b"LIVE");
        hal.psram.read(SCROLLBACK_PSRAM_BASE + 1024 * 1024, &mut guard);
        assert_eq!(&guard, b"DICT");
    }

    /// Returns the number of reads that started inside a character.
    fn assert_holds_newest_lines(blob: Blob) -> usize {
        let (mut hal, sb) = open(blob);
        let mut sb = sb.expect("scrollback available");
        load_all(&mut hal, &mut sb);
        let want = hal.blob.newest_lines();
        assert_eq!(sb.line_count, want.len());
        for (i, (start, len)) in want.into_iter().enumerate() {
            // Only this much of a line can be shown.
            let want = hal.blob.read(start, len.min(4096));
            let got = sb.read_line_range(&mut hal.psram, i, i + 1);
            assert!(got[0].as_bytes() == want, "line {i}: {:?}", got[0]);
        }
        hal.reads.iter().filter(|read| !read.1).count()
    }

    fn scrollback_holds_the_newest_lines_of_any_history(board: &Board) {
        fn numbered(n: usize) -> impl Iterator<Item = String> {
            (1..=n).map(|i| format!("build step {i}\r\n"))
        }
        let text = |text: &str| core::iter::once(String::from(text));
        // Fits in one response, fits the line index, wraps the line index.
        assert_holds_newest_lines(blob(board, (0..45).map(|_| "x\r\n")));
        assert_holds_newest_lines(blob(board, numbered(300)));
        assert_holds_newest_lines(blob(board, numbered(30_000)));
        // Empty lines count, except those after the newest text.
        let gaps = numbered(50).chain(text("\r\n\r\n")).chain(numbered(20)).chain(text("\r\n\r\n"));
        assert_holds_newest_lines(blob(board, gaps));
        // More text than the text area holds, in fewer lines than the index holds.
        assert_holds_newest_lines(blob(board, (0..4000).map(|i| format!("{i:0>398}\r\n"))));
        // A line longer than several segments.
        let long = text(&"ab".repeat(18_000)).chain(text("\r\n"));
        assert_holds_newest_lines(blob(board, numbered(100).chain(long).chain(numbered(100))));
    }

    fn scrollback_opens_with_only_the_newest_text(board: &Board) {
        let blob = blob(board, (0..40_000).map(|i| format!("build step {i}\r\n")));
        let total = blob.len;
        let (mut hal, sb) = open(blob);
        let mut sb = sb.unwrap();
        assert_eq!(hal.reads.len(), 1, "one read covers the first view");
        assert!(hal.reads[0].0 >= total - SCROLLBACK_SEGMENT_BYTES);
        assert_eq!(sb.top_line, sb.max_top_line() - PAGE_STEP);
        let label = sb.position_label();
        assert!(label.starts_with(&format!("-{PAGE_STEP}/")), "{label}");

        // Loading older text leaves the view where it is.
        let before = sb.read_visible_lines(&mut hal.psram);
        load_all(&mut hal, &mut sb);
        assert_eq!(sb.read_visible_lines(&mut hal.psram), before);
        let last = 4096 - PAGE_STEP;
        let first = last + 1 - ROWS;
        assert_eq!(sb.position_label(), format!("L{first}-{last}/4096"));
        // 4096 lines take ~70 KiB, so the rest of the 700 KiB is never read.
        assert!(hal.reads.len() < 12, "{} reads", hal.reads.len());
    }

    fn scrollback_segments_may_start_inside_a_character(board: &Board) {
        let line = "40000 编译输出中文测试😀\r\n";
        // Segments are measured from the end, so grow the tail byte by byte across a whole line
        // to make their starts hit every alignment.
        let mut misaligned = 0;
        for pad in 1..=line.len() {
            let text = (0..1200).map(|i| format!("{i} 编译输出中文测试😀\r\n"));
            misaligned +=
                assert_holds_newest_lines(blob(board, text.chain([String::from("x").repeat(pad)])));
        }
        assert!(misaligned > 0, "test must cover reads that start inside a character");
    }

    fn frames_are_drawn_when_they_are_complete(board: &Board) {
        let mut app = test_app();
        app.mode = AppMode::Terminal {
            pane: test_pane(),
            assembler: None,
            term: Some(Terminal::new(FontSize::Px8.cols(), FontSize::Px8.rows()).unwrap()),
            first_paint: None,
            scrollback: None,
            loading_idle_ticks: 0,
            sync_skipped_bytes: 0,
            preview: Preview::default(),
        };
        app.need_full_redraw = true;
        let mut hal = test_hal(blob(board, [""]));
        // How much is drawn until there is no more output, and for a moment after that.
        let mut run = |hal: &mut BlobHal, output: &[&str]| {
            hal.output.extend(output.iter().map(|part| part.as_bytes().to_vec()));
            let before = hal.display.strips;
            for _ in 0..output.len() + 100 {
                assert!(block_on(app.step(hal)));
            }
            hal.display.strips - before
        };
        assert!(run(&mut hal, &["old"]) > 0);

        // As pi does it: everything once more, from the start.
        assert_eq!(run(&mut hal, &["\x1b[?2026h\x1b[2J\x1b[H\x1b[3J"]), 0);
        assert_eq!(run(&mut hal, &["line\r\n"; 300]), 0);
        let strips = run(&mut hal, &["the end\x1b[?2026l"]);
        assert!((1..=ROWS + 1).contains(&strips), "{strips} strips");

        // One frame right after another does not keep the first one from being drawn.
        hal.display.clock_us += LIVE_DRAW_PAUSE_MAX_US;
        assert!(run(&mut hal, &["\x1b[?2026h", "\r\none\x1b[?2026l", "\x1b[?2026h\r\ntwo"]) > 0);
        // A program that stops in the middle of one does not hide what it said for long.
        hal.display.clock_us += FRAME_SILENCE_US;
        assert!(run(&mut hal, &[]) > 0);
        // Neither does one that never ends it.
        assert_eq!(run(&mut hal, &["\r\nthree"]), 0);
        hal.display.clock_us += FRAME_MAX_US;
        assert!(run(&mut hal, &["\r\nfour"]) > 0);
    }

    fn output_bursts_are_drawn_in_few_frames_and_up_to_the_end(board: &Board) {
        let mut app = test_app();
        app.mode = AppMode::Terminal {
            pane: test_pane(),
            assembler: None,
            term: Some(Terminal::new(FontSize::Px8.cols(), FontSize::Px8.rows()).unwrap()),
            first_paint: None,
            scrollback: None,
            loading_idle_ticks: 0,
            sync_skipped_bytes: 0,
            preview: Preview::default(),
        };
        let mut hal = test_hal(blob(board, [""]));
        let mut step = |hal: &mut BlobHal, full: bool| {
            app.need_full_redraw |= full;
            let before = hal.display.strips;
            assert!(block_on(app.step(hal)));
            hal.display.strips - before
        };
        let frame = step(&mut hal, true);
        assert_eq!(frame, ROWS + 1);

        // 1000 chunks in 1000 ms, half of which goes to frames of one strip per ms.
        hal.output = (0..1000).map(|i| format!("line {i}\r\n").into_bytes()).collect();
        let mut strips = 0;
        while !hal.output.is_empty() {
            strips += step(&mut hal, false);
        }
        assert!((800..1200).contains(&strips), "{strips} strips");

        // The end of the burst shows up without further output.
        for _ in 0..frame {
            step(&mut hal, false);
        }
        assert_eq!(step(&mut hal, false), 0);
        // Without the status bar, whose memory figure may change.
        let screen = |hal: &BlobHal| hal.display.pixels[..ROWS * FontSize::Px8.line_h()].to_vec();
        let shown = screen(&hal);
        assert_eq!(step(&mut hal, true), frame);
        assert!(shown == screen(&hal), "the last frame is out of date");

        // After a quiet moment, output is drawn at once.
        for _ in 0..frame {
            step(&mut hal, false);
        }
        hal.output.push_back(b"x".to_vec());
        assert!(step(&mut hal, false) > 0);
        // A redraw the user asked for does not wait for the pause to end.
        assert_eq!(step(&mut hal, true), frame);
        assert_eq!(step(&mut hal, true), frame);
    }

    fn nothing_is_drawn_in_standby_but_the_news_are_heard(board: &Board) {
        let mut app = test_app();
        app.mode = AppMode::Terminal {
            pane: test_pane(),
            assembler: None,
            term: Some(Terminal::new(FontSize::Px8.cols(), FontSize::Px8.rows()).unwrap()),
            first_paint: None,
            scrollback: None,
            loading_idle_ticks: 0,
            sync_skipped_bytes: 0,
            preview: Preview::default(),
        };
        let mut hal = test_hal(blob(board, [""]));
        assert!(block_on(app.step(&mut hal)));
        let before = hal.display.strips;
        assert!(before > 0);

        hal.standby = true;
        hal.output = (0..100).map(|i| format!("line {i}\r\n").into_bytes()).collect();
        hal.news.push(RexNotification {
            server_id: String::from(REX),
            session_id: String::from("s"),
            block_id: String::from("other"),
            summary: String::from("Done"),
        });
        while !hal.output.is_empty() {
            assert!(block_on(app.step(&mut hal)));
        }
        hal.display.clock_us += 2 * NOTICE_US;
        assert!(block_on(app.step(&mut hal)));
        assert_eq!((hal.display.strips, hal.chimes), (before, 1));

        // Afterwards, everything is drawn at once, with what happened meanwhile.
        hal.standby = false;
        assert!(block_on(app.step(&mut hal)));
        assert_eq!(hal.display.strips, before + ROWS + 1);
        assert_eq!(row_text(&app, to_u16(ROWS) - 2), "line 99");
        assert!(app.notice.is_some());
        wait_us(&mut app, &mut hal, NOTICE_US + 10_000);
        assert!(app.notice.is_none());

        // The same goes for the list.
        app.mode = AppMode::Picker;
        hal.standby = true;
        let before = hal.display.strips;
        app.need_full_redraw = true;
        assert!(block_on(app.step(&mut hal)));
        assert_eq!(hal.display.strips, before);
        hal.standby = false;
        assert!(block_on(app.step(&mut hal)));
        assert!(hal.display.strips > before);
    }

    fn lost_output_is_replaced_by_a_snapshot(board: &Board) {
        let live = |text: &str| {
            let mut term = Terminal::new(FontSize::Px8.cols(), FontSize::Px8.rows()).unwrap();
            term.vt_write(text.as_bytes());
            term
        };
        let first_char = |app: &TestApp| match &app.mode {
            AppMode::Terminal { term: Some(term), .. } => {
                term.screen().row(0).unwrap().next_cell().unwrap().ch
            }
            _ => panic!("no terminal"),
        };
        let history = || (0..200).map(|i| format!("line {i}\r\n"));
        let mut app = test_app();
        let mut hal = test_hal(blob(board, history()));
        let sb = block_on(open_history(&mut hal, &app)).unwrap();
        assert!(sb.is_some());
        app.mode = AppMode::Terminal {
            pane: test_pane(),
            assembler: None,
            term: Some(live("old")),
            first_paint: None,
            scrollback: sb.map(Scrollback::Text),
            loading_idle_ticks: 0,
            sync_skipped_bytes: 0,
            preview: Preview::default(),
        };
        hal.snapshot_after_loss = Some(live("new").encode_snapshot(64 * 1024).unwrap());

        // Browsing the history goes on undisturbed.
        for _ in 0..5 {
            assert!(block_on(app.step(&mut hal)));
        }
        assert!(hal.snapshot_after_loss.is_some());
        assert_eq!(first_char(&app), 'o');

        if let AppMode::Terminal { scrollback, .. } = &mut app.mode {
            *scrollback = None;
        }
        for _ in 0..5 {
            assert!(block_on(app.step(&mut hal)));
        }
        assert!(hal.snapshot_after_loss.is_none());
        assert_eq!(first_char(&app), 'n');
        // Output goes on from there.
        hal.output.push_back(b"\rX".to_vec());
        assert!(block_on(app.step(&mut hal)));
        assert_eq!(first_char(&app), 'X');
    }

    /// Opens a pane with `snapshot` and stops where its history would start. Returns the rest.
    fn open_without_history<'a>(
        app: &mut TestApp,
        hal: &mut BlobHal,
        snapshot: &'a [u8],
    ) -> &'a [u8] {
        app.mode = AppMode::Terminal {
            pane: test_pane(),
            assembler: Some(SnapshotAssembler::new(
                app.cfg.max_snapshot_bytes,
                app.cfg.max_history_pages,
                SNAPSHOT_PSRAM_AREA,
            )),
            term: None,
            first_paint: None,
            scrollback: None,
            loading_idle_ticks: 0,
            sync_skipped_bytes: 0,
            preview: Preview::default(),
        };
        // Records have a tag, a length and a checksum before what they hold. READY is 5.
        let mut end = 10;
        loop {
            let tag = snapshot[end];
            let len = u32::from_le_bytes(snapshot[end + 2..end + 6].try_into().unwrap());
            end += 10 + len as usize;
            if tag == 5 {
                break;
            }
        }
        for chunk in snapshot[..end].chunks(4096) {
            hal.output.push_back(chunk.to_vec());
            assert!(block_on(app.step(hal)));
        }
        assert!(matches!(app.mode, AppMode::Terminal { assembler: Some(_), term: Some(_), .. }));
        &snapshot[end..]
    }

    /// Steps until `us` have passed.
    fn wait_us(app: &mut TestApp, hal: &mut BlobHal, us: u64) {
        let end = hal.now_us() + us;
        while hal.now_us() < end {
            assert!(block_on(app.step(hal)));
        }
    }

    fn snapshot_of(text: &str) -> Vec<u8> {
        let mut term = Terminal::new(FontSize::Px8.cols(), FontSize::Px8.rows()).unwrap();
        term.vt_write(text.as_bytes());
        term.encode_snapshot(64 * 1024).unwrap()
    }

    fn screen_stays_current_while_history_arrives(board: &Board) {
        let mut app = test_app();
        let mut hal = test_hal(blob(board, ["\x1b[?1h$ ls\r\nfile\r\n$ \x1b[3;3H"]));
        let snapshot = snapshot_of("$ ");
        let rest = open_without_history(&mut app, &mut hal, &snapshot);
        assert_eq!(row_text(&app, 0), "$");
        wait_us(&mut app, &mut hal, PREVIEW_PAUSE_US + 10_000);
        assert_eq!([0, 1, 2].map(|y| row_text(&app, y)), ["$ ls", "file", "$"]);
        // On the display too, in the same colors as the terminal's own.
        let shown = hal.display.pixels.clone();
        app.need_full_redraw = true;
        assert!(block_on(app.step(&mut hal)));
        assert!(shown == hal.display.pixels, "the display is out of date");
        let AppMode::Terminal { preview: Preview { shown: true, .. }, term: Some(term), .. } =
            &app.mode
        else {
            panic!("no preview");
        };
        let expected = backend::new_terminal(app.theme, FontSize::Px8).unwrap();
        assert_eq!(term.default_colors(), expected.default_colors());
        drop(expected);

        // What is typed shows up soon, and nothing is left of the screen before. Keys follow the
        // modes that the program has now.
        hal.blob = blob(board, ["$ x\x1b[1;4H"]);
        hal.keys.push_back(Key::Up);
        assert!(block_on(app.step(&mut hal)));
        assert_eq!(hal.typed, "\x1bOA");
        wait_us(&mut app, &mut hal, PREVIEW_ECHO_US + 50_000);
        assert_eq!([0, 1, 2].map(|y| row_text(&app, y)), ["$ x", "", ""]);

        // The output that waited applies to the snapshot, not to what was shown meanwhile.
        hal.output.push_back([rest, b"pwd\r\n/root"].concat());
        wait_us(&mut app, &mut hal, 200_000);
        assert!(matches!(app.mode, AppMode::Terminal { assembler: None, .. }), "still waiting");
        assert_eq!([0, 1].map(|y| row_text(&app, y)), ["$ pwd", "/root"]);
        let shown = hal.display.pixels.clone();
        app.need_full_redraw = true;
        assert!(block_on(app.step(&mut hal)));
        assert!(shown == hal.display.pixels, "the display is out of date");
    }

    fn old_servers_show_the_snapshot_while_history_arrives(board: &Board) {
        let mut app = test_app();
        // They send the history when asked for the screen.
        let mut hal = test_hal(blob(board, (0..3000).map(|i| format!("line {i}\r\n"))));
        let snapshot = snapshot_of("$ ");
        open_without_history(&mut app, &mut hal, &snapshot);
        for _ in 0..3 {
            wait_us(&mut app, &mut hal, PREVIEW_PAUSE_US);
            hal.keys.push_back(Key::Char('x'));
            assert_eq!([0, 1].map(|y| row_text(&app, y)), ["$", ""]);
        }
        assert!(
            matches!(&app.mode, AppMode::Terminal { preview, .. } if preview.next_us == u64::MAX)
        );
        assert_eq!(hal.typed, "xx");
    }

    fn preview_stays_within_heap_budget(board: &Board) {
        let word = |i: usize| format!("\x1b[38;5;{};48;5;{}mwo", i % 256, i % 251);
        let line = |y: usize| {
            let end = if y + 1 < ROWS { "\x1b[0m\r\n" } else { "" };
            (0..25).map(|x| word(x * 11 + y * 7)).collect::<String>() + end
        };
        let parts = core::iter::once(String::from("\x1b[?1049h")).chain((0..ROWS).map(line));
        let mut hal = test_hal(blob(board, parts));
        let mut app = test_app();
        let start = (board.heap_use)().0;
        (board.reset_heap_peak)();
        open_without_history(&mut app, &mut hal, BOTH_SCREENS);
        for _ in 0..3 {
            wait_us(&mut app, &mut hal, PREVIEW_PAUSE_US);
        }
        let peak = (board.heap_use)().1 - start;
        assert!(row_text(&app, to_u16(ROWS) - 1).starts_with("wowowo"));
        assert!(!hal.reads.is_empty(), "it came in one piece");
        assert!(peak <= PANE_HEAP_BUDGET, "{PANE_HEAP_BUDGET} bytes of heap allowed: {peak}");
    }

    /// Most of the firmware's 407 KiB heap that a pane may take. Each server connection needs
    /// about 24 KiB of the rest.
    const PANE_HEAP_BUDGET: usize = 112 * 1024;

    /// Of a computer: 200 rows of history and the alternate screen, colored like `colored` below.
    const BOTH_SCREENS: &[u8] = include_bytes!("../assets/selftest/both-screens.snap");

    fn heap_stays_within_budget(board: &Board) {
        // Each line changes color ten times, like highlighted code.
        let word = |i: usize| format!("\x1b[38;5;{};48;5;{}mword123", i % 256, i % 251);
        let line =
            |y: usize| (0..10).map(|x| word(x * 11 + y * 7)).collect::<String>() + "\x1b[0m\r\n";
        let mut hal = test_hal(blob(board, (0..5000).map(line)));

        let start = (board.heap_use)().0;
        (board.reset_heap_peak)();
        let used = || (board.heap_use)().1 - start;
        let mut app = test_app();
        app.mode = AppMode::Terminal {
            pane: test_pane(),
            assembler: Some(SnapshotAssembler::new(
                app.cfg.max_snapshot_bytes,
                app.cfg.max_history_pages,
                SNAPSHOT_PSRAM_AREA,
            )),
            term: None,
            first_paint: None,
            scrollback: None,
            loading_idle_ticks: 0,
            sync_skipped_bytes: 0,
            preview: Preview::default(),
        };
        let mut feed = |app: &mut TestApp, bytes: &[u8]| {
            hal.output.push_back(bytes.to_vec());
            assert!(block_on(app.step(&mut hal)));
            assert!(!matches!(app.mode, AppMode::Picker), "left the pane: {:?}", app.toast);
        };
        for chunk in BOTH_SCREENS.chunks(4096) {
            feed(&mut app, chunk);
        }
        assert!(matches!(app.mode, AppMode::Terminal { assembler: None, term: Some(_), .. }));
        let opened = used();
        (0..60).for_each(|y| feed(&mut app, line(y).as_bytes()));
        feed(&mut app, b"\x1b[?1049l");
        (0..60).for_each(|y| feed(&mut app, line(y).as_bytes()));
        let running = used();
        let mut sb = block_on(open_history(&mut hal, &app)).unwrap().unwrap();
        while !sb.complete {
            block_on(backend::load_older_scrollback(&mut hal, &test_pane(), &mut sb)).unwrap();
        }
        let peak = used();

        assert!(
            peak <= PANE_HEAP_BUDGET,
            "{PANE_HEAP_BUDGET} bytes of heap allowed: {opened} opening a pane, {running} with output, {peak} with scrollback"
        );
    }

    /// The keyboard is read by another task, so a page that never waits gets no keys.
    fn config_pages_let_other_tasks_run(board: &Board) {
        let mut app = test_app();
        let mut hal = test_hal(blob(board, [""]));
        for command in ['w', 'n', 's', '?'] {
            app.mode = AppMode::Picker;
            for key in [Some(Key::Char(command)), None, Some(Key::Down)] {
                hal.keys.extend(key);
                assert!(block_on(app.step(&mut hal)));
            }
            assert!(matches!(app.mode, AppMode::Pages(_)));
        }
        assert_eq!(hal.idles, 8);
        // Back to where the page was opened.
        app.mode = AppMode::Picker;
        hal.keys = [Key::Char('s'), Key::End, Key::Up, Key::Enter].into();
        (0..2).for_each(|_| assert!(block_on(app.step(&mut hal))));
        assert!(matches!(&app.mode, AppMode::Pages(pages) if pages.len() == 2));
        for left in [Some(1), None] {
            hal.keys.push_back(Key::Esc);
            assert!(block_on(app.step(&mut hal)));
            let pages = match &app.mode {
                AppMode::Pages(pages) => Some(pages.len()),
                _ => None,
            };
            assert_eq!(pages, left);
        }
        // The app stops for an update.
        hal.keys = [Key::Char('s'), Key::End, Key::Enter].into();
        assert!((0..2).any(|_| !block_on(app.step(&mut hal))));
    }

    fn settings_are_saved_when_leaving(board: &Board) {
        let mut app = test_app();
        let mut hal = test_hal(blob(board, [""]));
        app.init(&mut hal);
        // Without a server, it asks for one.
        assert!(
            matches!(&app.mode, AppMode::Pages(pages) if matches!(pages[..], [Page::Server(_)]))
        );
        let typed = "10.0.0.5".chars().map(Key::Char);
        hal.keys = typed.chain([Key::Enter, Key::Char('m'), Key::End]).collect();
        assert!(block_on(app.step(&mut hal)));
        // `End` belongs to the text.
        hal.keys = [Key::Down, Key::Down, Key::Down, Key::Down, Key::Enter].into();
        assert!(block_on(app.step(&mut hal)));
        assert_eq!(hal.saved.servers[0].endpoint_label(), "m@10.0.0.5");
        assert!(matches!(app.mode, AppMode::Picker));

        let light = hal.saved.screen_light;
        hal.keys = [Key::Char('s'), Key::Down, Key::Down, Key::Down, Key::Right, Key::Right].into();
        (0..2).for_each(|_| assert!(block_on(app.step(&mut hal))));
        assert_eq!(hal.saved.screen_light, light);
        hal.keys.push_back(Key::Esc);
        assert!(block_on(app.step(&mut hal)));
        assert_eq!(hal.saved.screen_light, light + 4);

        // The input method is that of the language until others are chosen.
        let next = |app: &mut TestApp| {
            app.ime.handle_key(Key::Ctrl(' '));
            app.ime.method()
        };
        assert_eq!((next(&mut app), next(&mut app)), (Some(InputMethod::Pinyin), None));
        press(&mut app, &mut hal, [Key::Char('s')]);
        press(&mut app, &mut hal, [Key::Down, Key::Down, Key::Right, Key::Right]);
        assert_eq!((next(&mut app), next(&mut app)), (Some(InputMethod::PinyinHant), None));
        assert_eq!(hal.saved.inputs, None);
        press(
            &mut app,
            &mut hal,
            [Key::Down, Key::Down, Key::Down, Key::Down, Key::Enter, Key::Esc],
        );
        assert_eq!(
            hal.saved.inputs,
            Some(alloc::vec![InputMethod::Pinyin, InputMethod::PinyinHant])
        );
        assert_eq!(
            [(); 3].map(|()| next(&mut app)),
            [Some(InputMethod::Pinyin), Some(InputMethod::PinyinHant), None]
        );
        i18n::set_language(Language::En);
    }

    fn first_start_asks_for_the_language(board: &Board) {
        let mut app = test_app();
        let mut hal = test_hal(blob(board, [""]));
        app.init_wifi_config(&mut hal, "", false);
        assert!(
            matches!(&app.mode, AppMode::Pages(pages) if matches!(pages[..], [Page::Language(_)]))
        );
        press(&mut app, &mut hal, [Key::Esc, Key::Down, Key::Down]);
        assert_eq!((i18n::language(), hal.saved.language), (Language::ZhHant, None));
        press(&mut app, &mut hal, [Key::Enter]);
        assert_eq!(hal.saved.language, Some(Language::ZhHant));
        let is_wifi = |app: &TestApp| matches!(&app.mode, AppMode::Pages(pages) if matches!(pages[..], [Page::Language(_), Page::Wifi(_)]));
        assert!(is_wifi(&app));
        // Back to choose another one.
        press(&mut app, &mut hal, [Key::Esc, Key::Down, Key::Enter]);
        assert!(is_wifi(&app));
        assert_eq!((i18n::language(), hal.saved.language), (Language::Ja, Some(Language::Ja)));

        // From then on, the Wi-Fi page comes first, as it does if there was a network already.
        for (language, ssid) in [(Some(Language::En), ""), (None, "Home")] {
            (hal.saved.language, hal.saved.wifi_ssid) = (language, String::from(ssid));
            app.init_wifi_config(&mut hal, "", false);
            assert!(
                matches!(&app.mode, AppMode::Pages(pages) if matches!(pages[..], [Page::Wifi(_)]))
            );
            assert_eq!(i18n::language(), Language::En);
        }
    }

    fn rows_change_with_the_language(board: &Board) {
        let mut app = test_app();
        let mut hal = test_hal(blob(board, [""]));
        app.mode = AppMode::Picker;
        assert_eq!(app.tree.rows[0].label, "Add server");
        press(&mut app, &mut hal, [Key::Char('s'), Key::Down, Key::Down]);
        for (key, language, label) in [
            (Key::Right, Language::ZhHans, "添加服务器"),
            (Key::Left, Language::En, "Add server"),
            (Key::Left, Language::Ja, "サーバーを追加"),
            (Key::Enter, Language::En, "Add server"),
        ] {
            press(&mut app, &mut hal, [key]);
            assert_eq!(
                (hal.saved.language, app.tree.rows[0].label.as_str()),
                (Some(language), label)
            );
        }
        // It is there from the start, too.
        hal.saved.language = Some(Language::Ja);
        app.init(&mut hal);
        assert_eq!(app.tree.rows[0].label, "サーバーを追加");
        i18n::set_language(Language::En);
    }

    /// Steps until nothing is left to read, as long as no key is pressed.
    fn settle(app: &mut TestApp, hal: &mut BlobHal) {
        for _ in 0..4 {
            hal.display.clock_us += REFRESH_PAUSE_US;
            assert!(block_on(app.step(hal)));
        }
    }

    fn press(app: &mut TestApp, hal: &mut BlobHal, keys: impl IntoIterator<Item = Key>) {
        hal.keys.extend(keys);
        assert!(block_on(app.step(hal)));
    }

    fn open_block(app: &TestApp) -> Option<&str> {
        match &app.mode {
            AppMode::Terminal { pane, .. } => Some(&pane.block_id),
            _ => None,
        }
    }

    fn open_from_list(app: &mut TestApp, hal: &mut BlobHal, block: &str) {
        let pane = app.tree.find_pane(REX, block).unwrap().clone();
        app.tree.select_pane(&pane);
        press(app, hal, [Key::Enter]);
        assert_eq!(open_block(app), Some(block));
    }

    fn function_keys_tag_and_switch_panes(board: &Board) {
        let mut app = test_app();
        let mut hal = test_hal(blob(board, [""]));
        hal.saved.servers.push(RexServerProfile::default());
        hal.rex.tabs = alloc::vec![String::from("one"), String::from("two"), String::from("three")];
        hal.servers = alloc::vec![HalServerInfo {
            server_id: String::from(REX),
            label: String::from("Mac"),
            config_idx: Some(0),
            state: ServerConnState::Connected,
        }];
        app.init(&mut hal);
        settle(&mut app, &mut hal);
        let toast = |app: &TestApp| app.toast.as_ref().unwrap().0.clone();
        let badge = |app: &TestApp| app.tree.selected_row().unwrap().badge.clone();

        // In the list, they only tag, and only panes.
        press(&mut app, &mut hal, [Key::Home, Key::F(6)]);
        assert_eq!((toast(&app), hal.saved.tags.len()), (text::SELECT_TO_TAG.into(), 0));
        for (block, key) in [("three", 6), ("one", 10)] {
            let pane = app.tree.find_pane(REX, block).unwrap().clone();
            app.tree.select_pane(&pane);
            press(&mut app, &mut hal, [Key::F(key)]);
            assert_eq!(
                (toast(&app), badge(&app)),
                (format!("F{key} is now {block}"), format!("F{key}"))
            );
        }
        press(&mut app, &mut hal, [3, 4, 5].map(Key::F));
        assert_eq!((open_block(&app), badge(&app).as_str()), (None, "F10"));

        // In a pane, they switch to what has the tag.
        open_from_list(&mut app, &mut hal, "two");
        for (key, block) in [(6, "three"), (10, "one"), (7, "one")] {
            press(&mut app, &mut hal, [Key::F(key)]);
            assert_eq!(open_block(&app), Some(block));
        }
        assert_eq!(toast(&app), "There is no pane for F7");

        // The ones before and after, all around.
        for (key, block) in [(3, "three"), (3, "two"), (4, "three"), (4, "one")] {
            press(&mut app, &mut hal, [Key::F(key)]);
            assert_eq!(open_block(&app), Some(block));
        }
        // `F5` goes to the one before, and the program does not get it.
        press(&mut app, &mut hal, [Key::F(5)]);
        assert_eq!(open_block(&app), Some("three"));
        assert_eq!(hal.typed, "");

        // Tags are still there after a start. The same key again takes one away.
        press(&mut app, &mut hal, [Key::F(1)]);
        app = test_app();
        app.init(&mut hal);
        settle(&mut app, &mut hal);
        assert_eq!(app.tree.pane_for_hotkey(6).unwrap().block_id, "three");
        let pane = app.tree.find_pane(REX, "one").unwrap().clone();
        app.tree.select_pane(&pane);
        press(&mut app, &mut hal, [Key::F(10)]);
        assert_eq!((toast(&app).as_str(), badge(&app).as_str()), ("F10 is free again", ""));
        assert_eq!(hal.saved.tags.len(), 1);

        // Alone, there is none before or after.
        hal.rex.tabs = alloc::vec![String::from("one")];
        press(&mut app, &mut hal, [Key::Char('r')]);
        settle(&mut app, &mut hal);
        open_from_list(&mut app, &mut hal, "one");
        press(&mut app, &mut hal, [Key::F(4)]);
        assert_eq!((open_block(&app), toast(&app)), (Some("one"), text::NO_OTHER_PANE.into()));
    }

    #[expect(clippy::too_many_lines, reason = "one story, from the first pane to the last")]
    fn panes_are_opened_closed_and_found(board: &Board) {
        let mut app = test_app();
        let mut hal = test_hal(blob(board, [""]));
        hal.saved.servers.push(RexServerProfile::default());
        hal.rex.tabs = alloc::vec![String::from("one"), String::from("two"), String::from("three")];
        hal.servers = alloc::vec![HalServerInfo {
            server_id: String::from(REX),
            label: String::from("Mac"),
            config_idx: Some(0),
            state: ServerConnState::Connecting,
        }];
        app.init(&mut hal);
        settle(&mut app, &mut hal);
        assert_eq!(app.tree.rows.len(), 1);
        hal.servers[0].state = ServerConnState::Connected;
        settle(&mut app, &mut hal);
        assert_eq!(app.tree.ordered_panes.len(), 3);

        // `F1` goes back and forth between the list and the last pane.
        open_from_list(&mut app, &mut hal, "two");
        press(&mut app, &mut hal, [Key::F(1)]);
        assert_eq!(app.tree.selected_row().unwrap().label, "two");
        press(&mut app, &mut hal, [Key::F(1)]);
        assert_eq!(open_block(&app), Some("two"));
        // `F5` does between two panes, unless there is something new.
        press(&mut app, &mut hal, [Key::F(4)]);
        for block in ["two", "three", "two"] {
            press(&mut app, &mut hal, [Key::F(5)]);
            assert_eq!(open_block(&app), Some(block));
        }
        let news = |block: &str| RexNotification {
            server_id: String::from(REX),
            session_id: String::from("s"),
            block_id: String::from(block),
            summary: String::from("Done"),
        };
        hal.news = alloc::vec![news("one"), news("two"), news("one")];
        press(&mut app, &mut hal, []);
        assert_eq!((app.notice.as_ref().unwrap().0.block_id.as_str(), hal.chimes), ("one", 1));
        press(&mut app, &mut hal, [Key::F(5)]);
        assert_eq!((open_block(&app), &app.notice), (Some("one"), &None));
        // It is only said for a while.
        hal.news = alloc::vec![news("two")];
        press(&mut app, &mut hal, []);
        assert!(app.notice.is_some());
        hal.display.clock_us += NOTICE_US;
        press(&mut app, &mut hal, []);
        assert_eq!(app.notice, None);

        // Finding shows only what matches, and the keys are letters.
        press(&mut app, &mut hal, [Key::F(1)]);
        press(&mut app, &mut hal, "/ThR".chars().map(Key::Char));
        assert_eq!(app.tree.rows.len(), 1);
        press(&mut app, &mut hal, [Key::Enter]);
        assert_eq!((open_block(&app), &app.tree.filter), (Some("three"), &None));

        // The input methods work there, too, and draw only the last line.
        app.ime.set_methods(alloc::vec![InputMethod::Japanese]);
        press(&mut app, &mut hal, [Key::F(1), Key::Char('/'), Key::Ctrl(' ')]);
        // The list is read again after a pane was open.
        settle(&mut app, &mut hal);
        for key in "neko ".chars().map(Key::Char) {
            let before = hal.display.strips;
            press(&mut app, &mut hal, [key]);
            assert_eq!(hal.display.strips - before, 1);
        }
        assert_eq!((app.tree.filter.as_deref(), app.tree.rows.len()), (Some(""), 3));
        press(&mut app, &mut hal, [Key::Enter]);
        assert_eq!((app.tree.filter.as_deref(), app.tree.rows.len()), (Some("猫"), 0));
        // `Esc` drops what is being written first, then what to find.
        press(&mut app, &mut hal, [Key::Char('a'), Key::Esc]);
        assert_eq!((app.tree.filter.as_deref(), app.ime.is_composing()), (Some("猫"), false));
        press(&mut app, &mut hal, [Key::Esc]);
        assert_eq!(app.tree.filter, None);
        // Elsewhere in the list, keys are commands.
        press(&mut app, &mut hal, "/one".chars().map(Key::Char));
        assert!(app.ime.is_composing());
        press(&mut app, &mut hal, [Key::Esc, Key::Esc, Key::Char('/'), Key::Ctrl(' ')]);
        assert_eq!(app.ime.method(), None);
        press(&mut app, &mut hal, [Key::Esc]);
        open_from_list(&mut app, &mut hal, "three");

        // Closing needs an answer.
        press(&mut app, &mut hal, [Key::F(1), Key::Char('x'), Key::Esc]);
        assert_eq!(hal.rex.tabs.len(), 3);
        press(&mut app, &mut hal, [Key::Char('x'), Key::Enter]);
        assert_eq!(hal.rex.tabs, ["one", "two"]);
        assert_eq!(app.tree.selected_row().unwrap().label, "two");

        // A new pane comes into the tab of the selected one.
        press(&mut app, &mut hal, [Key::Char('n')]);
        assert_eq!(open_block(&app), Some("split"));
        press(&mut app, &mut hal, [Key::F(1)]);
        for _ in 0..2 {
            assert_eq!(app.tree.find_pane(REX, "split").unwrap().window_id, "w-two");
            assert_eq!(app.tree.selected_row().unwrap().label, "split");
            settle(&mut app, &mut hal);
        }
        press(&mut app, &mut hal, [Key::Char('x'), Key::Enter]);
        assert_eq!((hal.rex.splits.len(), hal.rex.tabs.len()), (0, 2));

        // A new tab comes into the session of the selected one.
        press(&mut app, &mut hal, [Key::Left]);
        assert_eq!(app.tree.selected_row().unwrap().kind, PickerRowKind::Session);
        press(&mut app, &mut hal, [Key::Char('n')]);
        assert_eq!(open_block(&app), Some("new"));
        press(&mut app, &mut hal, [Key::F(1)]);
        settle(&mut app, &mut hal);
        assert_eq!(app.tree.ordered_panes.len(), 3);

        // A pane comes back by itself after the network does.
        open_from_list(&mut app, &mut hal, "one");
        hal.network_lost = true;
        assert!(!block_on(app.step(&mut hal)));
        block_on(app.shutdown(&mut hal));
        hal.network_lost = false;
        app.init(&mut hal);
        settle(&mut app, &mut hal);
        assert_eq!(open_block(&app), Some("one"));

        hal.servers[0].state = ServerConnState::Error(String::from("refused"));
        press(&mut app, &mut hal, [Key::F(1)]);
        assert_eq!(app.toast.as_ref().unwrap().0, "Mac: refused");
        assert_eq!(app.tree.rows.len(), 1);

        // Nothing new can be made on it, and `C` does nothing.
        press(&mut app, &mut hal, [Key::Home, Key::Char('c')]);
        assert!(matches!(app.mode, AppMode::Picker));
        press(&mut app, &mut hal, [Key::Char('n')]);
        assert!(matches!(app.mode, AppMode::Picker));
        assert_eq!(app.toast.as_ref().unwrap().0, "Not connected");
        assert_eq!(app.tree.selected, 0);
    }

    fn new_host_keys_are_asked_about(board: &Board) {
        let mut app = test_app();
        let mut hal = test_hal(blob(board, [""]));
        for host in ["10.0.0.5", "10.0.0.6"] {
            let host = String::from(host);
            hal.saved.servers.push(RexServerProfile { host, ..RexServerProfile::default() });
        }
        let servers = hal.saved.servers.iter().enumerate();
        let info = |(idx, server): (usize, &RexServerProfile)| HalServerInfo {
            server_id: server.server_id(),
            label: server.tree_label(),
            config_idx: Some(idx),
            state: ServerConnState::Connecting,
        };
        hal.servers = servers.map(info).collect();
        app.init(&mut hal);
        settle(&mut app, &mut hal);
        let asks = |app: &TestApp| matches!(&app.mode, AppMode::Pages(pages) if matches!(pages[..], [Page::HostKey(_)]));
        let keys = |hal: &BlobHal| [0, 1].map(|at| hal.saved.servers[at].host_key.clone());

        // It comes by itself for the selected server, and only once.
        press(&mut app, &mut hal, [Key::Home]);
        hal.servers[0].state = ServerConnState::NewKey(String::from("SHA256:a"));
        settle(&mut app, &mut hal);
        assert!(asks(&app));
        press(&mut app, &mut hal, [Key::Enter]);
        assert!(asks(&app), "Enter is no answer");
        press(&mut app, &mut hal, [Key::Esc]);
        settle(&mut app, &mut hal);
        assert!(!asks(&app));
        assert_eq!(keys(&hal), ["", ""]);

        // The others wait until they are selected.
        hal.servers[1].state = ServerConnState::NewKey(String::from("SHA256:b"));
        settle(&mut app, &mut hal);
        assert!(!asks(&app));
        press(&mut app, &mut hal, [Key::Down, Key::Enter]);
        assert!(asks(&app));
        press(&mut app, &mut hal, [Key::Char('y')]);
        assert!(!asks(&app));
        assert_eq!(keys(&hal), ["", "SHA256:b"]);
    }

    fn sessions_are_closed_after_a_question(board: &Board) {
        let mut app = test_app();
        let mut hal = test_hal(blob(board, [""]));
        hal.saved.servers.push(RexServerProfile::default());
        hal.rex.tabs = alloc::vec![String::from("one"), String::from("two")];
        hal.rex.others = alloc::vec!["empty", "last"];
        hal.servers = alloc::vec![HalServerInfo {
            server_id: String::from(REX),
            label: String::from("Mac"),
            config_idx: Some(0),
            state: ServerConnState::Connected,
        }];
        app.init(&mut hal);
        settle(&mut app, &mut hal);
        let selected = |app: &TestApp| app.tree.selected_row().unwrap().label.clone();

        // A server is nothing to close.
        press(&mut app, &mut hal, [Key::Home, Key::Char('x')]);
        assert!(app.closing.is_none());

        press(&mut app, &mut hal, [Key::Down, Key::Char('x'), Key::Esc]);
        assert_eq!(hal.rex.closed, [""; 0]);
        press(&mut app, &mut hal, [Key::Char('x'), Key::Enter]);
        assert_eq!(hal.rex.closed, ["s"]);
        assert_eq!(app.tree.ordered_panes.len(), 0);
        // The next one takes its place, then the one above, then the server.
        assert_eq!(selected(&app), "empty");
        press(&mut app, &mut hal, [Key::End, Key::Char('x'), Key::Enter]);
        assert_eq!(hal.rex.closed, ["s", "last"]);
        assert_eq!(selected(&app), "empty");
        // `N` makes the first one in what is empty. This server refuses.
        press(&mut app, &mut hal, [Key::Char('n')]);
        assert_eq!(app.toast.as_ref().unwrap().0, "Could not start a new tab");
        press(&mut app, &mut hal, [Key::Char('x'), Key::Enter]);
        assert_eq!(selected(&app), "Mac");
        press(&mut app, &mut hal, [Key::Char('n')]);
        assert_eq!(app.toast.as_ref().unwrap().0, "Could not start a new session");
        settle(&mut app, &mut hal);
        assert_eq!((app.tree.rows.len(), app.tree.rows[0].badge.as_str()), (1, "No sessions"));
    }

    /// Whether there is an agent, and the color of the title.
    type Look = (bool, Tone);
    const SHELL: Look = (false, Tone::Group);

    fn look(pane: &PaneEntry) -> Look {
        (pane.agent.is_some(), pane_tone(pane))
    }

    fn looks(app: &TestApp) -> Vec<Look> {
        app.tree.ordered_panes.iter().map(look).collect()
    }

    fn panes_show_what_programs_do(board: &Board) {
        const WORKING: Look = (true, Tone::Good);
        const WAITING: Look = (true, Tone::Warn);
        const RESTING: Look = (true, Tone::Text);
        let mut hal = test_hal(blob(board, [""]));
        hal.saved.servers.push(RexServerProfile::default());
        hal.rex.tabs = ["one", "two", "three"].map(String::from).into();
        hal.rex.agents = alloc::vec![("one", "blocked"), ("two", "working")];
        hal.servers = alloc::vec![HalServerInfo {
            server_id: String::from(REX),
            label: String::from("Mac"),
            config_idx: Some(0),
            state: ServerConnState::Connected,
        }];
        let mut app = test_app();
        app.init(&mut hal);
        settle(&mut app, &mut hal);
        assert_eq!(looks(&app), [WAITING, WORKING, SHELL]);
        assert_eq!(hal.rex.asked, 3);

        // Events keep it up to date, also in the rows and when the list is read again.
        let change = |block: &str, status| StatusChange {
            server_id: String::from(REX),
            block_id: String::from(block),
            status,
        };
        hal.statuses = alloc::vec![
            change("one", ProgramStatus::Error),
            change("two", ProgramStatus::Done),
            // Not an agent.
            change("three", ProgramStatus::Working),
            // Not a pane.
            change("gone", ProgramStatus::Working),
        ];
        press(&mut app, &mut hal, []);
        let want = [(true, Tone::Bad), (true, Tone::Session), (false, Tone::Good)];
        assert_eq!(looks(&app), want);
        let in_rows = app.tree.rows.iter().filter_map(|row| match &row.kind {
            PickerRowKind::Pane(pane) => Some(look(pane)),
            _ => None,
        });
        assert!(in_rows.eq(want));
        press(&mut app, &mut hal, [Key::Char('r')]);
        settle(&mut app, &mut hal);
        assert_eq!((looks(&app), hal.rex.asked), (want.to_vec(), 3));

        // A new pane is asked, and all of them are after the server was away.
        hal.rex.tabs.push(String::from("four"));
        hal.rex.agents.push(("four", "working"));
        press(&mut app, &mut hal, [Key::Char('r')]);
        settle(&mut app, &mut hal);
        assert_eq!((looks(&app)[3], hal.rex.asked), (WORKING, 4));
        hal.servers[0].state = ServerConnState::Disconnected;
        settle(&mut app, &mut hal);
        hal.servers[0].state = ServerConnState::Connected;
        settle(&mut app, &mut hal);
        assert_eq!(looks(&app), [WAITING, WORKING, SHELL, WORKING]);
        assert_eq!(hal.rex.asked, 8);

        // `F5` goes round those that wait, and only then to the pane before.
        hal.statuses =
            alloc::vec![change("two", ProgramStatus::Idle), change("four", ProgramStatus::Blocked)];
        press(&mut app, &mut hal, []);
        assert_eq!(looks(&app), [WAITING, RESTING, SHELL, WAITING]);
        open_from_list(&mut app, &mut hal, "two");
        for block in ["four", "one", "four"] {
            press(&mut app, &mut hal, [Key::F(5)]);
            assert_eq!(open_block(&app), Some(block));
        }
        hal.statuses = alloc::vec![change("one", ProgramStatus::Silent)];
        press(&mut app, &mut hal, [Key::F(1)]);
        assert_eq!(looks(&app)[0], (true, Tone::Group));
        open_from_list(&mut app, &mut hal, "two");
        for block in ["four", "two"] {
            press(&mut app, &mut hal, [Key::F(5)]);
            assert_eq!(open_block(&app), Some(block));
        }
    }

    /// The color, label and badge.
    type AgentRow = (Tone, String, String);

    /// The rows without the second lines, and which one is selected.
    fn agent_rows(app: &TestApp) -> (Vec<AgentRow>, Option<usize>) {
        let (rows, selected) = app.agents.rows(&app.tree);
        let selected = selected.map(|at| rows[..at].iter().filter(|row| !row.continues).count());
        let rows = rows.iter().filter(|row| !row.continues);
        let row = |row: &Row<'_>| (row.tone, row.label.to_string(), row.badge.to_string());
        (rows.map(row).collect(), selected)
    }

    fn agents_are_listed_by_what_they_do(board: &Board) {
        let mut hal = test_hal(blob(board, [""]));
        hal.saved.servers.push(RexServerProfile::default());
        hal.rex.tabs = ["one", "two", "three", "four"].map(String::from).into();
        hal.servers = alloc::vec![HalServerInfo {
            server_id: String::from(REX),
            label: String::from("Mac · 10.0.0.6"),
            config_idx: Some(0),
            state: ServerConnState::Connected,
        }];
        let mut app = test_app();
        app.init(&mut hal);
        settle(&mut app, &mut hal);
        press(&mut app, &mut hal, [Key::F(2), Key::Down, Key::Enter, Key::Char('x'), Key::F(6)]);
        assert_eq!(
            agent_rows(&app),
            (alloc::vec![(Tone::Dim, "No agent is running".into(), String::new())], None)
        );
        assert_eq!(app.toast.as_ref().unwrap().0, text::SELECT_TO_TAG.get());

        let change = |block: &str, status| StatusChange {
            server_id: String::from(REX),
            block_id: String::from(block),
            status,
        };
        hal.rex.agents = alloc::vec![("one", "working"), ("two", "blocked"), ("four", "working")];
        hal.statuses = alloc::vec![
            change("one", ProgramStatus::Working),
            change("two", ProgramStatus::Blocked),
            change("four", ProgramStatus::Working),
        ];
        press(&mut app, &mut hal, [Key::Char('r')]);
        settle(&mut app, &mut hal);
        let row = |tone, label: &str, badge: &str| (tone, label.into(), badge.into());
        let want = alloc::vec![
            row(Tone::Warn, "Waiting for you", "1"),
            row(Tone::Warn, "two", ""),
            row(Tone::Good, "Working", "2"),
            row(Tone::Good, "one", ""),
            row(Tone::Good, "four", ""),
        ];
        assert_eq!(agent_rows(&app), (want, Some(1)));
        let (rows, _) = app.agents.rows(&app.tree);
        assert_eq!((rows[2].continues, rows[2].label.trim()), (true, "Mac · work · two"));

        // The selection goes along into another group.
        press(&mut app, &mut hal, [Key::Down, Key::F(8)]);
        hal.statuses =
            alloc::vec![change("one", ProgramStatus::Idle), change("two", ProgramStatus::Silent)];
        press(&mut app, &mut hal, []);
        let want = alloc::vec![
            row(Tone::Good, "Working", "1"),
            row(Tone::Good, "four", ""),
            row(Tone::Text, "Idle", "1"),
            row(Tone::Text, "one", "F8"),
            row(Tone::Group, "Unknown", "1"),
            row(Tone::Group, "two", ""),
        ];
        assert_eq!(agent_rows(&app), (want, Some(3)));
        assert_eq!(app.tree.pane_for_hotkey(8).unwrap().block_id, "one");

        // The first one comes after the last. `F2` goes back and forth, as `F1` does.
        press(&mut app, &mut hal, [Key::Down, Key::Down, Key::Enter]);
        assert_eq!(open_block(&app), Some("four"));
        press(&mut app, &mut hal, [Key::F(2)]);
        assert_eq!((open_block(&app), agent_rows(&app).1, hal.typed.as_str()), (None, Some(1), ""));
        press(&mut app, &mut hal, [Key::F(2)]);
        assert_eq!(open_block(&app), Some("four"));
        press(&mut app, &mut hal, [Key::F(1)]);
        assert!(!app.shows_agents && app.tree.selected_row().unwrap().label == "four");

        // What is closed is the agent, not what is selected in the tree.
        press(&mut app, &mut hal, [Key::Home, Key::F(2), Key::End, Key::Char('x'), Key::Enter]);
        assert_eq!(hal.rex.tabs, ["one", "three", "four"]);
        assert_eq!(agent_rows(&app).1, Some(3));
        press(&mut app, &mut hal, [Key::Esc]);
        assert!(!app.shows_agents);
    }

    /// Two machines with spaces, and one that is off: `t3` ended, `t4` got its label elsewhere, and `t5` has none.
    fn herdr_hal(board: &Board) -> BlobHal {
        let mut hal = test_hal(blob(board, [""]));
        hal.saved.servers.push(RexServerProfile::default());
        hal.servers = alloc::vec![HalServerInfo {
            server_id: String::from(HERDR),
            label: String::from("T"),
            config_idx: Some(0),
            state: ServerConnState::Connected,
        }];
        hal.herdr.terminals = r#"{"hidden_finished":2,"machines":[{"name":"rohan","state":"connected"},{"name":"away","state":"unreachable"}],"terminals":[
            {"address":"t1","name":"build","title":"","cwd":"/","state":"live","foreground":null,"labels":{"herdr.space":"sp1","herdr.tab":"tb1","where":"api / 1"}},
            {"address":"t2","name":null,"title":"","cwd":"/","foreground":{"pid":1,"name":"zsh","argv":[],"cwd":"/Users/me/src"},"labels":{"herdr.space":"sp1","herdr.tab":"tb1","where":"api / 1"}},
            {"address":"t4","name":"log","cwd":"/","labels":{"herdr.space":"sp1"}},
            {"address":"t5","name":"test","cwd":"/","labels":{}},
            {"address":"rohan/t1","title":"Fix it","cwd":"/home/me","foreground":{"name":"node","argv":["node","/usr/bin/claude"],"cwd":"/home/me/web"},"status":{"state":"blocked","kind":"question"},"labels":{"herdr.space":"sp1","herdr.tab":"tb1"}},
            {"address":"rohan/t2","name":"serve","cwd":"/","labels":{"herdr.space":"sp2","herdr.tab":"tb2","where":"docs / site"}}
        ]}"#;
        hal.herdr.documents = alloc::vec![
            (
                "",
                r#"{"spaces":[
                    {"id":"sp0","name":"old","folder":"/","tabs":[{"id":"tb0","name":"","root":{"id":"tb0","type":"row","children":[{"id":"p3","type":"block","content":{"terminal":"t3"}}]}}]},
                    {"id":"sp1","name":"api","folder":"/","new":1,"tabs":[{"id":"tb1","name":"","root":{"id":"tb1","type":"row","children":[
                        {"id":"p2","type":"block","content":{"terminal":"t2"},"size":{"weight":2}},
                        {"id":"s1","type":"column","children":[
                            {"id":"p1","type":"block","title":"make","content":{"terminal":"t1"}},
                            {"id":"p4","type":"block","content":{"mod":"files","props":{"a":[1]}}}]}]}}]}]}"#,
            ),
            (
                "rohan",
                r#"{"spaces":[{"id":"sp1","name":"","folder":"/home/me","tabs":[{"id":"tb1","name":"fix","root":{"id":"tb1","type":"row","children":[{"id":"p1","type":"block","content":{"terminal":"t1"}}]}}]}]}"#,
            ),
        ];
        hal
    }

    /// Depth, label, detail and badge of each row but the first, which is the server.
    fn rows_below_server(app: &TestApp) -> Vec<(usize, &str, &str, &str)> {
        let rows = app.tree.rows[1..].iter();
        rows.map(|row| (row.depth, row.label.as_str(), row.detail.as_str(), row.badge.as_str()))
            .collect()
    }

    fn herdr_core_terminals_are_listed_as_in_the_herdr_app(board: &Board) {
        let mut hal = herdr_hal(board);
        let mut app = test_app();
        app.init(&mut hal);
        settle(&mut app, &mut hal);
        assert_eq!(
            rows_below_server(&app),
            [
                (1, "api", "", ""),
                (2, "zsh", "~/src", ""),
                (2, "make", "", ""),
                (2, "files", "", "files"),
                (2, "log", "", ""),
                (1, "No session", "", ""),
                (2, "test", "", ""),
                (0, "away", "via T", "Offline"),
                (0, "rohan", "via T", ""),
                (1, "web", "", ""),
                (2, "claude · Fix it", "", ""),
                (1, "docs", "", ""),
                (2, "serve", "", ""),
            ]
        );
        let tabs = app.tree.rows.iter().filter_map(|row| row.tab.as_ref());
        let tabs: Vec<_> = tabs.map(|tab| (tab.label.as_str(), tab.goes_on)).collect();
        assert_eq!(tabs, [("", true), ("", false), ("", false), ("fix", false), ("site", false)]);
        let agents = app.tree.ordered_panes.iter().map(|pane| pane.agent);
        assert!(agents.eq([None, None, None, None, Some(Agent::Claude), None]));
        assert_eq!(looks(&app)[3..5], [SHELL, (true, Tone::Warn)]);
        press(&mut app, &mut hal, "/rohan".chars().map(Key::Char));
        assert_eq!(app.tree.rows.len(), 2);
        press(&mut app, &mut hal, [Key::Esc]);
        press(&mut app, &mut hal, "/src".chars().map(Key::Char));
        let found: Vec<_> =
            app.tree.rows.iter().map(|row| (row.label.as_str(), row.detail.as_str())).collect();
        assert_eq!(found, [("zsh", "~/src  api")]);

        // Without the documents, the labels still have the spaces.
        hal.herdr.documents.clear();
        press(&mut app, &mut hal, [Key::Esc, Key::Char('r')]);
        settle(&mut app, &mut hal);
        let sessions = app.tree.servers[0].sessions.iter();
        let sessions: Vec<_> =
            sessions.map(|s| (s.session_id.as_str(), s.label.as_str(), s.pane_count())).collect();
        let want = [
            ("/sp1", "api", 3),
            ("/", "No session", 1),
            ("rohan/sp1", "web", 1),
            ("rohan/sp2", "docs", 1),
        ];
        assert_eq!(sessions, want);
    }

    fn herdr_core_sessions_are_made_and_closed_as_in_the_herdr_app(board: &Board) {
        let mut hal = herdr_hal(board);
        let mut app = test_app();
        app.init(&mut hal);
        settle(&mut app, &mut hal);
        let select = |app: &mut TestApp, label: &str, detail: &str| {
            let mut rows = app.tree.rows.iter();
            app.tree.selected = rows.position(|r| r.label == label && r.detail == detail).unwrap();
        };

        // A new tab on the machine of the session, in the folder of the one next to it.
        select(&mut app, "docs", "");
        press(&mut app, &mut hal, [Key::Char('n')]);
        assert_eq!(open_block(&app), Some("rohan/t90"));
        let started = &hal.herdr.started[0];
        assert_eq!((&started["on"], &started["cwd"]), (&"rohan".into(), &"/of/rohan/t2".into()));
        assert_eq!(started["labels"], serde_json::json!({"herdr.space": "sp2", "herdr.seen": "0"}));
        let place = |app: &TestApp, block: &str| {
            let pane = app.tree.find_pane(HERDR, block).unwrap();
            (pane.session_id.clone(), pane.window_id.clone())
        };
        let before = place(&app, "rohan/t90");
        press(&mut app, &mut hal, [Key::F(1)]);
        settle(&mut app, &mut hal);
        assert_eq!(place(&app, "rohan/t90"), before);

        // A new session: on the server, on the other machine, and in the folder of a terminal
        // without one.
        select(&mut app, "T", "");
        press(&mut app, &mut hal, [Key::Char('n')]);
        assert_eq!(open_block(&app), Some("t91"));
        assert_eq!(hal.herdr.started[1]["labels"]["herdr.space"], "sp:t91");
        assert_eq!(hal.herdr.started[1]["cwd"], Value::Null);
        press(&mut app, &mut hal, [Key::F(1)]);
        select(&mut app, "rohan", "via T");
        press(&mut app, &mut hal, [Key::Char('n')]);
        assert_eq!(open_block(&app), Some("rohan/t92"));
        assert_eq!(
            (&hal.herdr.started[2]["on"], &hal.herdr.started[2]["cwd"]),
            (&"rohan".into(), &Value::Null)
        );
        assert_eq!(hal.herdr.started[2]["labels"]["herdr.space"], "sp:t92");
        press(&mut app, &mut hal, [Key::F(1)]);
        select(&mut app, "test", "");
        press(&mut app, &mut hal, [Key::Char('n'), Key::F(1)]);
        assert_eq!(hal.herdr.started[3]["cwd"], "/of/t5");
        settle(&mut app, &mut hal);
        assert_eq!(place(&app, "t91").0, "/sp:t91");
        assert_eq!(place(&app, "rohan/t92").0, "rohan/sp:t92");
        assert_eq!(place(&app, "t93").0, "/sp:t93");

        // Folding a machine hides what is on it, until one of its panes is selected.
        select(&mut app, "rohan", "via T");
        press(&mut app, &mut hal, [Key::Enter]);
        assert_eq!(app.tree.selected_row().unwrap().badge, "3 sessions");
        assert_eq!(app.tree.selected + 1, app.tree.rows.len());
        let pane = app.tree.find_pane(HERDR, "rohan/t1").unwrap().clone();
        app.tree.select_pane(&pane);
        assert_eq!(app.tree.selected_row().unwrap().label, "claude · Fix it");

        // A new pane in a tab of the app, and in one that the app does not know yet.
        for (near, made, tab) in [("t1", "t94", "tb1"), ("rohan/t90", "rohan/t95", "adopt:tb:t90")]
        {
            let pane = app.tree.find_pane(HERDR, near).unwrap().clone();
            app.tree.select_pane(&pane);
            press(&mut app, &mut hal, [Key::Char('n')]);
            assert_eq!(open_block(&app), Some(made));
            let started = hal.herdr.started.last().unwrap();
            assert_eq!(
                (&started["labels"]["herdr.tab"], &started["cwd"]),
                (&tab.into(), &format!("/of/{near}").into())
            );
            assert_eq!(place(&app, made), place(&app, near));
            press(&mut app, &mut hal, [Key::F(1)]);
            settle(&mut app, &mut hal);
            assert_eq!(place(&app, made), place(&app, near));
        }

        // Closing a pane, and all of a session but nothing else.
        select(&mut app, "make", "");
        press(&mut app, &mut hal, [Key::Char('x'), Key::Enter]);
        assert_eq!(hal.herdr.killed, ["t1"]);
        select(&mut app, "docs", "");
        press(&mut app, &mut hal, [Key::Char('x'), Key::Enter]);
        assert_eq!(hal.herdr.killed, ["t1", "rohan/t2", "rohan/t90", "rohan/t95"]);
        settle(&mut app, &mut hal);
        assert!(!app.tree.rows.iter().any(|row| row.label == "docs"));
        select(&mut app, "No session", "");
        press(&mut app, &mut hal, [Key::Char('x'), Key::Enter]);
        assert_eq!(hal.herdr.killed.len(), 4);

        // Without sessions, the machine itself is next, not the one below.
        for session in ["/sp1", "/", "/sp:t91", "/sp:t93"] {
            let is_it =
                |row: &crate::protocol::PickerRow| row.session_id.as_deref() == Some(session);
            app.tree.selected = app.tree.rows.iter().position(is_it).unwrap();
            app.tree.remove_session(HERDR, session);
        }
        assert_eq!(app.tree.selected, 0);
        assert_eq!(app.tree.rows[1].label, "away");

        // The folder of a pane may be gone.
        let new = New::Tab { server_id: String::from(HERDR), session_id: String::from("/sp1") };
        let made =
            backend::create_shell_pane(&mut hal, &new, Some("gone"), app.theme, FontSize::Px8);
        assert_eq!(block_on(made).unwrap().block_id, "t96");
        assert_eq!(hal.herdr.started[6]["cwd"], Value::Null);
    }

    fn herdr_core_pane_shows_output_and_takes_input(board: &Board) {
        let mut app = test_app();
        let mut hal = test_hal(blob(board, [""]));
        block_on(app.open_pane(&mut hal, herdr_pane())).unwrap();
        let attached = hal.herdr.attached.pop().unwrap();
        assert_eq!(attached["terminal"], "t7");
        assert_eq!((&attached["cols"], &attached["rows"]), (&80.into(), &39.into()));
        assert_eq!(attached["display"]["bg"], "#0e1118");

        // What painted the screen of a shell in herdr-core 0.1.23, shortened.
        let paint = b"\x18\x1b[!p\x1b[?1049l\x1b[H\x1b[2J\x1b[3g\x1b[9G\x1bH\x1b[H\x1b[0m\x1b[38;5;1mline 99\x1b[0m\r\nsh-3.2$ \x1b[2;9H\x1b[0m\x1b[?9001l";
        hal.output.extend(paint.chunks(7).map(<[u8]>::to_vec));
        hal.keys = [Key::Char('l'), Key::Char('s'), Key::Enter].into();
        assert!(block_on(app.step(&mut hal)));
        assert_eq!(hal.herdr.input, b"ls\r");
        // In the pane, a key goes through the input methods.
        app.ime.set_methods(alloc::vec![InputMethod::Zhuyin, InputMethod::Japanese]);
        hal.herdr.input.clear();
        hal.keys = [Key::Ctrl(' '), Key::Ctrl(' ')].into();
        hal.keys.extend("neko ".chars().map(Key::Char).chain([
            Key::Enter,
            Key::Ctrl(' '),
            Key::Char('a'),
        ]));
        assert!(block_on(app.step(&mut hal)));
        assert_eq!(hal.herdr.input, "猫a".as_bytes());
        while !hal.output.is_empty() {
            assert!(block_on(app.step(&mut hal)));
        }
        assert_eq!(row_text(&app, 0), "line 99");
        assert_eq!(row_text(&app, 1), "sh-3.2$");
        // Red is that of our theme.
        let AppMode::Terminal { term: Some(term), .. } = &app.mode else {
            panic!("no terminal");
        };
        let cell = term.screen().row(0).unwrap().next_cell().unwrap();
        assert_eq!((cell.fg.r, cell.fg.g, cell.fg.b), (0xe0, 0x60, 0x60));
    }

    /// Goes on until there is nothing more to draw.
    fn draw_all(app: &mut TestApp, hal: &mut BlobHal) {
        for _ in 0..50 {
            assert!(block_on(app.step(hal)));
        }
        assert!(hal.output.is_empty());
    }

    /// It is the same on both kinds of servers.
    fn size_is_taken_back_with_a_key(board: &Board) {
        for pane in [herdr_pane(), PaneEntry { server_id: String::from(REX), ..herdr_pane() }] {
            take_size_back(board, &pane);
        }
    }

    fn take_size_back(board: &Board, pane: &PaneEntry) {
        let mut app = test_app();
        let mut hal = test_hal(blob(board, [""]));
        let font = app.renderer.font();
        hal.herdr.lines = 3;
        let mut live = Terminal::new(font.cols(), font.rows()).unwrap();
        live.vt_write(b"line 0");
        hal.rex.snapshot = live.encode_snapshot(64 * 1024).unwrap();
        drop(live);
        // How often the output was opened, and the size taken.
        let count = |hal: &BlobHal| match ServerKind::of_server_id(&pane.server_id) {
            ServerKind::Rex => (hal.rex.opened, hal.rex.sizes.len()),
            // One does the other.
            ServerKind::HerdrCore => (hal.herdr.attached.len(), hal.herdr.attached.len()),
        };
        let input = |hal: &mut BlobHal| {
            core::mem::take(&mut hal.typed)
                + &String::from_utf8(core::mem::take(&mut hal.herdr.input)).unwrap()
        };
        let resized = |block_id: &str, cols, rows| SizeChange {
            server_id: pane.server_id.clone(),
            block_id: String::from(block_id),
            cols,
            rows,
        };
        let foreign = resized(&pane.block_id, 132, 50);
        let ours = resized(&pane.block_id, font.cols(), font.rows());

        block_on(app.open_pane(&mut hal, pane.clone())).unwrap();
        // Of taking it over.
        hal.sizes.push(ours.clone());
        draw_all(&mut app, &mut hal);
        assert_eq!(count(&hal), (1, 1));

        // Other panes may have any size.
        let before = hal.display.strips;
        hal.sizes.push(resized("other", 132, 50));
        draw_all(&mut app, &mut hal);
        assert!(!app.foreign_size);
        assert_eq!(hal.display.strips, before);

        // Only the bar is drawn, once, and nothing is taken back without a key.
        hal.sizes.push(foreign.clone());
        draw_all(&mut app, &mut hal);
        assert!(app.foreign_size);
        assert_eq!(hal.display.strips - before, 1);
        assert_eq!(count(&hal), (1, 1));

        // The key itself does not get to the program, but the next ones do.
        hal.keys = [Key::Enter, Key::Char('l'), Key::Char('s')].into();
        assert!(block_on(app.step(&mut hal)));
        assert_eq!(count(&hal), (2, 2));
        assert_eq!(input(&mut hal), "");
        hal.sizes.push(ours.clone());
        draw_all(&mut app, &mut hal);
        assert!(!app.foreign_size);
        assert_eq!(input(&mut hal), "ls");
        assert_eq!(count(&hal), (2, 2));
        assert_eq!(row_text(&app, 0), "line 0");

        // What was being composed is still finished, and gets to the program.
        app.ime.set_methods(alloc::vec![InputMethod::Japanese]);
        hal.keys = [Key::Ctrl(' ')].into();
        hal.keys.extend("neko ".chars().map(Key::Char));
        assert!(block_on(app.step(&mut hal)));
        hal.sizes.push(foreign.clone());
        hal.keys = [Key::Enter].into();
        assert!(block_on(app.step(&mut hal)));
        assert_eq!(input(&mut hal), "猫");
        assert_eq!(count(&hal), (3, 3));
        draw_all(&mut app, &mut hal);

        // If the size comes back by itself, only the screen is read again.
        hal.sizes.push(foreign.clone());
        draw_all(&mut app, &mut hal);
        hal.sizes.push(ours);
        draw_all(&mut app, &mut hal);
        assert!(!app.foreign_size);
        assert_eq!(count(&hal).0, 4);
        assert_eq!(hal.rex.sizes.len(), if pane.server_id == REX { 3 } else { 0 });
        assert!(hal.rex.sizes.iter().all(|size| *size == (80, 39)));

        // The keys that leave the pane still do.
        hal.sizes.push(foreign);
        hal.keys = [Key::F(1)].into();
        assert!(block_on(app.step(&mut hal)));
        assert!(matches!(app.mode, AppMode::Picker));
    }

    /// What the user and the program notice of a pane: the pixels, the input, and the beeps.
    type Noticed = (&'static str, u64, String, usize);

    /// The program in the pane wrote `lines` lines, and the server has them.
    fn set_lines(hal: &mut BlobHal, lines: usize) {
        hal.herdr.lines = lines;
        let mut live = backend::new_terminal(ThemeMode::Dark, FontSize::Px8).unwrap();
        live.vt_write(hal.herdr.paint(0).as_bytes());
        hal.rex.snapshot = live.encode_snapshot(64 * 1024).unwrap();
        hal.blob.len = 0;
        for i in 0..lines {
            write!(hal.blob, "{}{}", if i > 0 { "\r\n" } else { "" }, herdr_line(i)).unwrap();
        }
    }

    /// The first line on the screen while browsing the history.
    fn first_line(app: &TestApp, hal: &mut BlobHal) -> String {
        let AppMode::Terminal { scrollback: Some(Scrollback::Text(sb)), .. } = &app.mode else {
            return history_top(app, hal);
        };
        let line = sb.read_line_range(&mut hal.psram, sb.top_line, sb.top_line + 1).remove(0);
        String::from(line.split(['m', '\x1b']).nth(2).unwrap())
    }

    /// Uses a pane in all ways that a user can. What differs between the servers is only what is
    /// named here.
    fn use_pane(board: &Board, server_id: &str) -> Vec<Noticed> {
        let mut noticed = Vec::new();
        let mut app = test_app();
        let mut hal = test_hal(blob(board, [""]));
        let pane = PaneEntry {
            server_id: String::from(server_id),
            title: String::from("shell"),
            ..herdr_pane()
        };
        let mut look = |step, app: &mut TestApp, hal: &mut BlobHal, keys: &[Key]| {
            hal.keys.extend(keys.iter().copied());
            assert!(block_on(app.step(hal)));
            while !hal.output.is_empty() {
                assert!(block_on(app.step(hal)));
            }
            draw_all(app, hal);
            let pixels = hal.display.pixels.iter().fold(0, |hash: u64, strip| {
                (hash ^ strip).wrapping_mul(0x100_0000_01B3).rotate_left(7)
            });
            let input = core::mem::take(&mut hal.typed)
                + &String::from_utf8(core::mem::take(&mut hal.herdr.input)).unwrap();
            noticed.push((step, pixels, input, core::mem::take(&mut hal.beeps)));
        };
        let line = |i: usize| format!("line {i}");
        // herdr-core has a blank line between the history and the screen.
        let blank = usize::from(server_id == HERDR);
        let top = 1000 - ROWS;

        set_lines(&mut hal, 1000);
        block_on(app.enter_pane(&mut hal, pane.clone()));
        look("open", &mut app, &mut hal, &[]);
        assert_eq!([0, 38].map(|y| row_text(&app, y)), [line(top), line(999)]);
        look("type", &mut app, &mut hal, &[Key::Char('l'), Key::Char('s'), Key::Enter]);
        hal.output.push_back(b"\x1b[?1h\x1b[2J\x1b[H$ ls\r\nfile\x07".to_vec());
        look("output", &mut app, &mut hal, &[]);
        assert_eq!([0, 1].map(|y| row_text(&app, y)), ["$ ls", "file"]);
        look("cursor keys", &mut app, &mut hal, &[Key::Up, Key::Ctrl('c')]);

        // The history. Its place in it, and so what the screen shows, is off by that line.
        hal.loses_output = true;
        look("lost output", &mut app, &mut hal, &[]);
        assert_eq!(row_text(&app, 38), line(999));
        assert!(block_on(async {
            hal.keys.push_back(Key::PageUp);
            app.step(&mut hal).await
        }));
        assert_eq!(first_line(&app, &mut hal), line(top + blank - PAGE_STEP));
        // herdr-core sends it again with the older history.
        hal.output.push_back(format!("\r\n{}\x1b[39;9H", herdr_line(1000)).into_bytes());
        hal.herdr.lines += 1;
        draw_all(&mut app, &mut hal);
        assert_eq!(first_line(&app, &mut hal), line(top + blank - PAGE_STEP));
        for (key, first) in [
            (Key::Up, top + blank - PAGE_STEP - 1),
            (Key::Home, 0),
            (Key::PageDown, PAGE_STEP),
            (Key::Char('j'), PAGE_STEP + 1),
        ] {
            hal.keys.push_back(key);
            for _ in 0..100 {
                assert!(block_on(app.step(&mut hal)));
            }
            assert_eq!(first_line(&app, &mut hal), line(first), "{key:?}");
        }
        look("leave the history", &mut app, &mut hal, &[Key::Esc]);
        assert_eq!(row_text(&app, 38), line(1000));
        look("type in the history", &mut app, &mut hal, &[Key::PageUp, Key::Char('x')]);

        // A program with the whole screen scrolls by itself.
        assert!(block_on(app.step(&mut hal)));
        hal.keys.push_back(Key::PageUp);
        draw_all(&mut app, &mut hal);
        hal.output.push_back(b"\x1b[?1049h\x1b[Hvim".to_vec());
        hal.rex.on_alternate = true;
        look("whole screen", &mut app, &mut hal, &[]);
        look("scroll there", &mut app, &mut hal, &[Key::PageUp]);
        hal.output.push_back(b"\x1b[?1049l".to_vec());
        hal.rex.on_alternate = false;
        look("leave that", &mut app, &mut hal, &[]);

        let news = |block_id: &str| RexNotification {
            server_id: String::from(server_id),
            session_id: String::new(),
            block_id: String::from(block_id),
            summary: String::from("done"),
        };
        hal.news = alloc::vec![news("t7"), news("t8")];
        look("notifications", &mut app, &mut hal, &[]);

        // Without history, the program gets the key.
        set_lines(&mut hal, 20);
        look("back to the list", &mut app, &mut hal, &[Key::F(1)]);
        block_on(app.enter_pane(&mut hal, pane.clone()));
        look("no history", &mut app, &mut hal, &[]);
        look("scroll there", &mut app, &mut hal, &[Key::PageUp]);

        hal.ended = true;
        look("end", &mut app, &mut hal, &[]);
        assert!(matches!(app.mode, AppMode::Picker));
        hal.ended = false;
        block_on(app.enter_pane(&mut hal, pane.clone()));
        look("open again", &mut app, &mut hal, &[]);
        hal.unreachable = true;
        look("type to nobody", &mut app, &mut hal, &[Key::Char('x')]);
        assert!(matches!(app.mode, AppMode::Picker));
        block_on(app.enter_pane(&mut hal, pane));
        look("open nothing", &mut app, &mut hal, &[]);
        assert!(matches!(app.mode, AppMode::Picker));
        noticed
    }

    fn panes_are_alike_on_both_kinds_of_servers(board: &Board) {
        let (rex, herdr) = (use_pane(board, REX), use_pane(board, HERDR));
        let steps = rex.iter().zip(&herdr);
        let different: Vec<_> = steps.filter(|(rex, herdr)| rex != herdr).collect();
        assert!(different.is_empty(), "{different:?}");
        let input: Vec<&str> =
            rex.iter().map(|step| step.2.as_str()).filter(|input| !input.is_empty()).collect();
        assert_eq!(input, ["ls\r", "\x1bOA\x03", "x", "\x1b[5~", "\x1b[5~"]);
        assert_eq!(rex.iter().map(|step| step.3).sum::<usize>(), 1);
    }

    fn homepage_switches_the_font(board: &Board) {
        let mut app = test_app();
        let mut hal = test_hal(blob(board, [""]));
        for (font, size, cell) in
            [(FontSize::Px10, (64_u16, 31_u16), [5, 10]), (FontSize::Px8, (80, 39), [4, 8])]
        {
            app.mode = AppMode::Picker;
            hal.keys.push_back(Key::Char('f'));
            let before = hal.display.strips;
            assert!(block_on(app.step(&mut hal)));
            assert_eq!(app.renderer.font(), font);
            assert_eq!(hal.saved.font, font);
            assert_eq!(hal.display.strips - before, font.screen_rows());

            block_on(app.open_pane(&mut hal, herdr_pane())).unwrap();
            let attached = hal.herdr.attached.pop().unwrap();
            assert_eq!((&attached["cols"], &attached["rows"]), (&size.0.into(), &size.1.into()));
            assert_eq!(attached["display"]["cell"], serde_json::json!(cell));
            hal.output.push_back(b"\x1b[999;999Hx\x1b[?9001l".to_vec());
            assert!(block_on(app.step(&mut hal)));
            assert_eq!(row_text(&app, size.1 - 1).len(), usize::from(size.0));

            // History pages are as long as the screen.
            for i in 0..100 {
                hal.output.push_back(format!("\r\n{}", herdr_line(i)).into_bytes());
                assert!(block_on(app.step(&mut hal)));
            }
            hal.keys.push_back(Key::PageUp);
            let before = hal.display.strips;
            assert!(block_on(app.step(&mut hal)));
            assert_eq!(hal.display.strips - before, font.screen_rows());
            let above_live = usize::from(size.1) + font.page_step();
            assert_eq!(history_top(&app, &mut hal), format!("line {}", 100 - above_live));
        }
    }

    /// The text of the topmost line of the history on the screen.
    fn history_top(app: &TestApp, hal: &mut BlobHal) -> String {
        let AppMode::Terminal {
            term: Some(term), scrollback: Some(Scrollback::Lines(view)), ..
        } = &app.mode
        else {
            panic!("not browsing");
        };
        let line = view.top(&term.lines(), app.renderer.font());
        let page = term.load_history(&mut hal.psram, line).unwrap();
        let screen = term.screen();
        let mut cells = screen.line(page.as_ref(), line).unwrap();
        let text: String = core::iter::from_fn(|| cells.next_cell()).map(|cell| cell.ch).collect();
        String::from(text.trim_end())
    }

    fn herdr_core_history_is_that_of_the_terminal(board: &Board) {
        let mut app = test_app();
        let mut hal = test_hal(blob(board, [""]));
        let line = |i: usize| format!("line {i}");
        let press = |app: &mut TestApp, hal: &mut BlobHal, key| {
            hal.keys.push_back(key);
            assert!(block_on(app.step(hal)));
        };
        // Until nothing more happens.
        let settle = |app: &mut TestApp, hal: &mut BlobHal| {
            for _ in 0..2 {
                assert!(block_on(app.step(hal)));
                while !hal.output.is_empty() {
                    assert!(block_on(app.step(hal)));
                }
            }
        };
        let asked = |hal: &BlobHal| -> Vec<u64> {
            hal.herdr.attached.iter().map(|request| request["history"].as_u64().unwrap()).collect()
        };
        hal.herdr.lines = 3000;
        let top = 3000 - ROWS;
        block_on(app.open_pane(&mut hal, herdr_pane())).unwrap();
        // The history is not seen on its way.
        let strips = hal.display.strips;
        while hal.output.len() > 1 {
            assert!(block_on(app.step(&mut hal)));
        }
        assert!(hal.display.strips <= strips + 1, "{} strips", hal.display.strips - strips);
        settle(&mut app, &mut hal);
        assert_eq!((row_text(&app, 0), row_text(&app, 38)), (line(top), line(2999)));

        // A blank line is between the history and the screen.
        press(&mut app, &mut hal, Key::PageUp);
        assert_eq!(history_top(&app, &mut hal), line(top + 1 - PAGE_STEP));
        // Output does not move the view.
        for i in 3000..3100 {
            hal.output.push_back(format!("\r\n{}", herdr_line(i)).into_bytes());
        }
        hal.herdr.lines += 100;
        settle(&mut app, &mut hal);
        assert_eq!(history_top(&app, &mut hal), line(top + 1 - PAGE_STEP));
        for page in 2..=7 {
            press(&mut app, &mut hal, Key::PageUp);
            settle(&mut app, &mut hal);
            assert_eq!(history_top(&app, &mut hal), line(top + 1 - page * PAGE_STEP));
        }
        assert_eq!(asked(&hal), [150]);

        // Older history replaces it. The keys pressed meanwhile count.
        press(&mut app, &mut hal, Key::PageUp);
        assert_eq!(history_top(&app, &mut hal), line(top - 150));
        assert!(block_on(app.step(&mut hal)));
        assert_eq!(asked(&hal), [150, 1000]);
        press(&mut app, &mut hal, Key::Up);
        settle(&mut app, &mut hal);
        assert_eq!(history_top(&app, &mut hal), line(top - 151));
        assert_eq!(asked(&hal), [150, 1000]);

        press(&mut app, &mut hal, Key::Home);
        settle(&mut app, &mut hal);
        assert_eq!(asked(&hal), [150, 1000, 4096]);
        assert_eq!(history_top(&app, &mut hal), line(0));
        press(&mut app, &mut hal, Key::Up);
        settle(&mut app, &mut hal);
        assert_eq!(asked(&hal).len(), 3, "there is no more to fetch");
        press(&mut app, &mut hal, Key::PageDown);
        assert_eq!(history_top(&app, &mut hal), line(PAGE_STEP));
        press(&mut app, &mut hal, Key::Esc);
        settle(&mut app, &mut hal);
        assert_eq!(row_text(&app, 38), line(3099));

        // PageDown gets back to the live screen.
        press(&mut app, &mut hal, Key::PageUp);
        history_top(&app, &mut hal);
        press(&mut app, &mut hal, Key::PageDown);
        assert!(matches!(app.mode, AppMode::Terminal { scrollback: None, .. }));

        // A program that takes the whole screen ends browsing, and gets the key.
        press(&mut app, &mut hal, Key::PageUp);
        hal.output.push_back(b"\x1b[?1049h".to_vec());
        settle(&mut app, &mut hal);
        assert!(matches!(app.mode, AppMode::Terminal { scrollback: None, .. }));
        assert_eq!(hal.herdr.input, b"");
        press(&mut app, &mut hal, Key::PageUp);
        assert_eq!(hal.herdr.input, b"\x1b[5~");
        // So does one without history.
        hal.herdr.lines = 20;
        block_on(app.open_pane(&mut hal, herdr_pane())).unwrap();
        settle(&mut app, &mut hal);
        press(&mut app, &mut hal, Key::PageUp);
        assert_eq!(hal.herdr.input, b"\x1b[5~\x1b[5~");
    }

    fn herdr_core_pane_stays_within_heap_budget(board: &Board) {
        let word = |i: usize| format!("\x1b[38;5;{};48;5;{}mword123", i % 256, i % 251);
        let line = |y: usize| (0..10).map(|x| word(x * 11 + y * 7)).collect::<String>() + "\x1b[0m";
        let mut hal = test_hal(blob(board, [""]));
        let mut app = test_app();
        let start = (board.heap_use)().0;
        (board.reset_heap_peak)();
        block_on(app.open_pane(&mut hal, herdr_pane())).unwrap();
        hal.output.push_back(b"\x1b[?9001l".to_vec());
        for y in 0..160 {
            if y == 80 {
                hal.keys.push_back(Key::PageUp);
                assert!(block_on(app.step(&mut hal)));
                assert!(history_top(&app, &mut hal).starts_with("word123word123"));
                hal.output.push_back(b"\x1b[?1049h\x1b[H".to_vec());
            }
            hal.output.push_back((line(y) + "\r\n").into_bytes());
            assert!(block_on(app.step(&mut hal)));
        }
        while !hal.output.is_empty() {
            assert!(block_on(app.step(&mut hal)));
        }
        let peak = (board.heap_use)().1 - start;
        assert!(row_text(&app, 0).starts_with("word123word123"));
        assert!(peak <= PANE_HEAP_BUDGET, "{PANE_HEAP_BUDGET} bytes of heap allowed: {peak}");
    }
}
