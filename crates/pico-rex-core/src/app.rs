//! Unified `#![no_std]` PicoCalc Rex application state machine (`PicoRexApp`).
//!
//! The RP2350 firmware (`firmware/`) is a thin HAL adapter implementing [`PlatformHal`] over
//! this application core, which keeps the features, keybindings, tree picker, Chinese IME,
//! status bar, and terminal lifecycle testable on the host.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use pico_rex_vt::{Rgb, Terminal, VtError, memory_stats};
use serde_json::Value;

use crate::config::{
    PicoConfig, ServerConfigAction, ServerConfigState, ThemeMode, WifiAp, WifiConfigAction,
    WifiConfigState,
};
use crate::ime::{DictSource, ImeAction, PinyinIme};
use crate::key::Key;
use crate::protocol::{
    BootstrapPayload, ClientPerformPayload, DATA_SUBPROTOCOL, DataConnectPayload,
    DataConnectResponse, EmptyPayload, PaneEntry, PickerRowKind, RexNotification, ServerConnState,
    SessionAttachPayload, SessionDisownBlockPayload, SessionNode, SessionOwnBlockPayload,
    SwitchAppearanceArgs, TERMINAL_DATA_REF, TerminalBlobReadArgs, TerminalBlobReadPayload,
    TerminalBlobReadResponse, TerminalBlockMeta, TerminalFormatArgs, TerminalFormatPayload,
    TerminalFormatResponse, TerminalModesPayload, TerminalProcessPayload, TerminalResizeArgs,
    TerminalResizePayload, TerminalSetThemeArgs, TerminalSetThemePayload, TerminalTitlePayload,
    TerminalWriteArgs, TerminalWritePayload, TreePickerState, extract_panes_from_view,
    format_pane_display_title, is_alternate_screen, parse_other_app_client_ids, parse_session_list,
    parse_session_view, parse_terminal_process_resp, parse_terminal_title_resp,
    refresh_window_titles, session_create_shell_payload,
};
use crate::psram::PsramStore;
use crate::renderer::{CELL_H, CELL_W, DisplaySink, StripRenderer, TERM_COLS, TERM_ROWS};
use crate::snapshot_stream::{SnapshotAssembler, SnapshotError, SnapshotEvent};

/// Result of a non-blocking (or short-timeout) poll on `/api/data`.
pub enum DataPoll {
    None,
    Chunk(Vec<u8>),
    /// There was no room for some output, so nothing more comes until the stream is opened again.
    Lost,
    Closed,
}

/// Snapshot of one managed Rex server slot reported by the HAL to `PicoRexApp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HalServerInfo {
    pub server_id: String,
    pub label: String,
    pub config_idx: Option<usize>,
    pub state: ServerConnState,
}

/// Platform Hardware Abstraction Layer (implemented by the RP2350 Embassy HAL and by the tests).
#[allow(async_fn_in_trait)]
pub trait PlatformHal {
    type Display: DisplaySink;
    type Psram: PsramStore;

    fn display_mut(&mut self) -> &mut Self::Display;
    fn psram_mut(&mut self) -> &mut Self::Psram;

    /// Ordered list of all managed / saved Rex servers and their live connection states.
    fn servers(&self) -> Vec<HalServerInfo>;

    /// Summary label shown on the Server Config page (e.g. `"MacBook (+1)"` or `"Offline"`).
    fn header_label(&self) -> String {
        let srvs = self.servers();
        let connected: Vec<&str> = srvs
            .iter()
            .filter(|s| s.state == ServerConnState::Connected)
            .map(|s| s.label.as_str())
            .collect();
        match connected.len() {
            0 => String::from("Offline"),
            1 => connected[0].to_string(),
            n => format!("{} (+{})", connected[0], n - 1),
        }
    }

    /// Monotonic clock in microseconds.
    fn now_us(&self) -> u64;

    /// Polls the next keyboard input event (non-blocking).
    async fn poll_key(&mut self) -> Option<Key>;

    /// Optional hardware battery percentage (RP2350 I2C returns `Some(pct)`).
    async fn battery_pct(&mut self) -> Option<u8> {
        None
    }

    /// Plays a short, non-blocking terminal BEL (`0x07`) audio beep (PicoCalc PWM speaker / host alert).
    fn beep(&mut self) {}

    /// Plays a distinct non-blocking chime for Rex server task/desktop notifications.
    fn notify_sound(&mut self) {}

    /// Drains any newly arrived Rex server notifications across all connected servers (non-blocking).
    fn poll_notifications(&mut self) -> Vec<RexNotification> {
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

    /// Opens the `/api/data` binary stream on `server_id` using a single-use ticket and completes HELLO/WELCOME.
    async fn open_data_stream(&mut self, server_id: &str, ticket: &str) -> Result<(), ()>;

    /// Immediately closes the active `/api/data` stream (WS Close + socket/channel teardown).
    async fn close_data_stream(&mut self);

    /// Polls the next binary chunk (or close notification) from `/api/data`.
    /// When `wait` is `false`, returns immediately if no chunk is already buffered
    /// (avoiding artificial trailing timeouts after a burst before rendering).
    async fn poll_data_chunk(&mut self, wait: bool) -> Result<DataPoll, ()>;

    /// Requests connecting an additional (or disconnected) saved server `config_idx` into the
    /// multi-server pool without tearing down already-connected servers.
    async fn connect_server(&mut self, _config_idx: usize) -> Result<(), String> {
        Err(String::from("Connect not supported"))
    }

    /// Persists updated `UserDb` binary bytes to TF card / host storage.
    fn save_userdb(&mut self, bytes: &[u8]) -> bool;

    /// Loads saved Wi-Fi & Rex connection configuration from TF card / host disk.
    fn load_config(&mut self) -> PicoConfig {
        PicoConfig::default()
    }

    /// Saves Wi-Fi & Rex connection configuration to TF card / host disk.
    fn save_config(&mut self, _cfg: &PicoConfig) -> bool {
        false
    }

    /// Human-readable current Wi-Fi / network status shown on the config screen.
    fn net_status_label(&self) -> String {
        String::from("Connected")
    }

    /// Storage indicator shown in the bottom-right of the config screen (`"SD"`, `"Disk"`, `"RAM"`).
    fn storage_tag(&self) -> &str {
        "RAM"
    }

    /// Scans nearby Wi-Fi networks (CYW43439 on RP2350).
    async fn scan_wifi(&mut self) -> Vec<WifiAp> {
        Vec::new()
    }

    /// Returns `true` if the underlying Wi-Fi / network link has dropped and the
    /// outer firmware loop should automatically rejoin Wi-Fi and reconnect servers.
    fn is_network_lost(&mut self) -> bool {
        false
    }

    /// Applies updated Wi-Fi settings (`W` page). Returns `Ok(true)` if the caller should
    /// reconnect Wi-Fi + Rex sessions, `Ok(false)` to stay on the current connection, or `Err(msg)`.
    async fn apply_wifi_config(&mut self, _cfg: &PicoConfig) -> Result<bool, String> {
        Ok(false)
    }

    /// Applies updated Rex server profile / active server (`C` page). Returns `Ok(true)` if the
    /// outer loop should tear down & restart (e.g. offline -> online), `Ok(false)` if handled
    /// in-place in the live multi-server pool, or `Err(msg)`.
    async fn apply_server_config(&mut self, _cfg: &PicoConfig) -> Result<bool, String> {
        Ok(false)
    }
}

/// Platform memory limits for `PicoRexApp` (defaults match PicoCalc hardware constraints).
#[derive(Debug, Clone, Copy)]
pub struct AppConfig {
    /// Maximum snapshot buffer size accepted by `SnapshotAssembler`.
    pub max_snapshot_bytes: usize,
    /// Number of scrollback history pages decoded by `libghostty-vt` (`Some(0)` = viewport only).
    pub max_history_pages: Option<usize>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            max_snapshot_bytes: 4 * 1024 * 1024,
            max_history_pages: Some(0),
        }
    }
}

impl AppConfig {
    pub const fn rp2350() -> Self {
        Self {
            // Applies only to the up-to-READY active viewport prefix; history records
            // after TAG_READY are streamed & skipped with 0 bytes of SRAM.
            max_snapshot_bytes: 160 * 1024,
            max_history_pages: Some(0),
        }
    }
}

/// Layout of PicoCalc's 8 MiB PSRAM:
/// - `0x000000 .. 0x200000` (2 MiB): one oversized snapshot PAGE record while a pane opens
/// - `0x200000 .. 0x300000` (1 MiB): live terminal output that arrives while an RPC is pending
/// - `0x300000 .. 0x400000` (1 MiB): `PsramScrollback` (992 KiB server history text + 32 KiB line index)
/// - `0x400000 .. 0x800000` (4 MiB): `PsramCachedDict` (TF-card Rime dictionary cache)
const SNAPSHOT_PSRAM_AREA: core::ops::Range<usize> = 0..2 * 1024 * 1024;
/// Queue area for [`PlatformHal`] implementations (see the layout above).
pub const LIVE_DATA_PSRAM_AREA: core::ops::Range<usize> = 2 * 1024 * 1024..3 * 1024 * 1024;
const SCROLLBACK_PSRAM_BASE: usize = 3 * 1024 * 1024;
const SCROLLBACK_PSRAM_CAP: usize = 1024 * 1024 - SCROLLBACK_INDEX_BYTES;
const SCROLLBACK_MAX_LINES: usize = 4096;
/// One line index entry: little-endian `u32` text offset + `u32` byte length.
const SCROLLBACK_INDEX_ENTRY: usize = 8;
const SCROLLBACK_INDEX_BYTES: usize = SCROLLBACK_MAX_LINES * SCROLLBACK_INDEX_ENTRY;
/// History text fetched at a time, going back from the newest line.
const SCROLLBACK_SEGMENT_BYTES: usize = 8 * 1024;
/// Limit for one response, measured as JSON: dense SGR text grows by ~1.4x.
/// Decoding a response briefly needs ~3.5x this much heap.
const SCROLLBACK_MAX_RESPONSE: usize = 12 * 1024;
/// Longest pause between two frames of the live screen (usually as long as drawing took).
const LIVE_DRAW_PAUSE_MAX_US: u64 = 100_000;

const SCROLLBACK_PAGE_STEP: usize = (TERM_ROWS as usize) / 2;
/// Lines above the visible ones that carry multi-line ANSI styles into the view.
const SCROLLBACK_CONTEXT_LINES: usize = 4;
/// Older lines are fetched in the background while fewer than this many remain above the view.
const SCROLLBACK_LOOKAHEAD_LINES: usize = 4 * SCROLLBACK_PAGE_STEP;

const SCROLLBACK_HINT: &str = "SCROLL ↑↓ PgUp/Dn Esc:Live";

/// Scrollback text fetched on demand from Rex server (`com.superlogical.terminal.format` +
/// `com.superlogical.terminal.blob_read`), newest part first: PageUp shows a screen after a few
/// KiB however long the history is, and older text follows as the user scrolls towards it. Both
/// the text and its line index live in PSRAM, so browsing costs no heap beyond the lines on screen.
pub struct PsramScrollback {
    base_addr: usize,
    /// Server result to read older text from (`None` if the whole history came at once).
    blob_id: Option<u64>,
    /// Length of the history text on the server.
    total: usize,
    /// Text offset stored at `base_addr`. Older text does not fit and is never fetched.
    window_start: usize,
    /// Text from here to `total` is in PSRAM.
    loaded_from: usize,
    /// End of the newest line that is not indexed yet.
    line_end: usize,
    /// `scan_from .. line_end` holds no line break.
    scan_from: usize,
    /// Ring slot of the oldest indexed line.
    first_line: usize,
    /// Indexed lines (at most the newest `SCROLLBACK_MAX_LINES`).
    line_count: usize,
    /// All the lines that fit are indexed.
    complete: bool,
    /// The server stopped answering, so older text stays unavailable.
    stalled: bool,
    /// Home was pressed: keep loading, then show the oldest line.
    to_oldest: bool,
    /// Topmost visible line index (`0 ..= max_top`).
    pub top_line: usize,
    /// Default `(fg, bg)` of the live terminal.
    default_colors: (Rgb, Rgb),
}

impl PsramScrollback {
    fn new(base_addr: usize, total: usize, blob_id: Option<u64>, default_colors: (Rgb, Rgb)) -> Self {
        Self {
            base_addr,
            blob_id,
            total,
            window_start: total.saturating_sub(SCROLLBACK_PSRAM_CAP),
            loaded_from: total,
            line_end: total,
            scan_from: total,
            first_line: 0,
            line_count: 0,
            complete: false,
            stalled: false,
            to_oldest: false,
            top_line: 0,
            default_colors,
        }
    }

    fn text_addr(&self, offset: usize) -> usize {
        self.base_addr + (offset - self.window_start)
    }

    fn index_addr(&self, line: usize) -> usize {
        let slot = (self.first_line + line) % SCROLLBACK_MAX_LINES;
        self.base_addr + SCROLLBACK_PSRAM_CAP + slot * SCROLLBACK_INDEX_ENTRY
    }

    /// Stores text that starts at `offset`, dropping what lies outside the window.
    fn store_text<P: PsramStore>(&self, psram: &mut P, offset: usize, text: &[u8]) {
        let n = text.len().min(self.total.saturating_sub(offset));
        psram.write(self.text_addr(offset), &text[..n]);
    }

    /// Indexes the line `start .. end` in front of the others.
    fn push_older_line<P: PsramStore>(&mut self, psram: &mut P, start: usize, mut end: usize) {
        if end > start {
            let mut last = [0u8; 1];
            psram.read(self.text_addr(end - 1), &mut last);
            if last[0] == b'\r' {
                end -= 1;
            }
        }
        // Skip the empty lines after the newest text.
        if self.line_count == 0 && end == start {
            return;
        }
        if self.line_count == SCROLLBACK_MAX_LINES {
            self.complete = true;
            return;
        }
        self.first_line = (self.first_line + SCROLLBACK_MAX_LINES - 1) % SCROLLBACK_MAX_LINES;
        let mut entry = [0u8; SCROLLBACK_INDEX_ENTRY];
        entry[..4].copy_from_slice(&((start - self.window_start) as u32).to_le_bytes());
        entry[4..].copy_from_slice(&((end - start) as u32).to_le_bytes());
        psram.write(self.index_addr(0), &entry);
        self.line_count += 1;
        // Keep showing the same text.
        self.top_line += 1;
    }

    /// Indexes the lines in text just stored from `from` up to the previous `loaded_from`.
    /// `oldest` tells that no older text will follow.
    fn index_loaded<P: PsramStore>(&mut self, psram: &mut P, from: usize, oldest: bool) {
        self.loaded_from = from;
        let mut block = [0u8; 256];
        while self.scan_from > from && !self.complete {
            let n = block.len().min(self.scan_from - from);
            let start = self.scan_from - n;
            psram.read(self.text_addr(start), &mut block[..n]);
            for i in (0..n).rev().filter(|&i| block[i] == b'\n') {
                self.push_older_line(psram, start + i + 1, self.line_end);
                self.line_end = start + i;
            }
            self.scan_from = start;
        }
        if oldest && !self.complete {
            // A window that starts inside the text starts inside a line, too: leave that one out.
            if self.window_start == 0 {
                self.push_older_line(psram, 0, self.line_end);
            }
            self.complete = true;
        }
    }

    /// Returns `(text offset, byte length)` of an indexed line.
    fn line<P: PsramStore>(&self, psram: &mut P, line: usize) -> (usize, usize) {
        let mut e = [0u8; SCROLLBACK_INDEX_ENTRY];
        psram.read(self.index_addr(line), &mut e);
        (
            u32::from_le_bytes([e[0], e[1], e[2], e[3]]) as usize,
            u32::from_le_bytes([e[4], e[5], e[6], e[7]]) as usize,
        )
    }

    pub fn line_count(&self) -> usize {
        self.line_count
    }

    pub fn max_top_line(&self) -> usize {
        self.line_count.saturating_sub(TERM_ROWS as usize)
    }

    /// Whether older text should be fetched now.
    fn wants_older(&self) -> bool {
        !self.complete
            && !self.stalled
            && (self.to_oldest || self.top_line < SCROLLBACK_LOOKAHEAD_LINES)
    }

    /// Lines that will be available once everything is loaded, judging by the text so far.
    fn estimated_line_count(&self) -> usize {
        let loaded = self.total - self.loaded_from;
        if self.complete || loaded == 0 {
            return self.line_count;
        }
        let window = (self.total - self.window_start) as u64;
        let lines = self.line_count as u64 * window / loaded as u64;
        (lines as usize).clamp(self.line_count, SCROLLBACK_MAX_LINES)
    }

    fn position_label(&self) -> String {
        let last = (self.top_line + TERM_ROWS as usize).min(self.line_count);
        if self.complete {
            format!("L{}-{}/{}", self.top_line + 1, last, self.line_count)
        } else if self.to_oldest {
            // Loading ends when either the line index or the text area is full.
            let text = (self.total - self.loaded_from) * 100 / (self.total - self.window_start);
            let lines = self.line_count * 100 / SCROLLBACK_MAX_LINES;
            format!("Loading {}%", text.max(lines))
        } else {
            // Line numbers count from the oldest line, which is not known yet.
            format!("-{}/{}+", self.line_count - last, self.line_count)
        }
    }

    fn read_line_range<P: PsramStore>(
        &self,
        psram: &mut P,
        start: usize,
        end: usize,
    ) -> Vec<String> {
        let end = end.min(self.line_count);
        let start = start.min(end);
        let mut out = Vec::with_capacity(end - start);
        let mut buf = Vec::new();
        for line in start..end {
            let (off, len) = self.line(psram, line);
            // Allow up to 4 KiB per line so TrueColor ANSI SGR rows render untruncated.
            let n = len.min(4096);
            buf.resize(n, 0);
            if n > 0 {
                psram.read(self.base_addr + off, &mut buf);
                out.push(String::from_utf8_lossy(&buf).into_owned());
            } else {
                out.push(String::new());
            }
        }
        out
    }

    /// Reads the lines immediately preceding `top_line` to carry multi-line ANSI styles.
    fn read_context_lines<P: PsramStore>(&self, psram: &mut P) -> Vec<String> {
        let start = self.top_line.saturating_sub(SCROLLBACK_CONTEXT_LINES);
        self.read_line_range(psram, start, self.top_line)
    }

    fn read_visible_lines<P: PsramStore>(&self, psram: &mut P) -> Vec<String> {
        self.read_line_range(psram, self.top_line, self.top_line + TERM_ROWS as usize)
    }
}

/// Counts the bytes of a cut-off character at the start of a server read.
///
/// If a read starts inside a multi-byte UTF-8 character, the server replaces each leftover
/// continuation byte (1 source byte, at most 3) with a 3-byte U+FFFD.
fn stray_utf8_bytes(chunk: &str) -> usize {
    chunk
        .chars()
        .take(3)
        .take_while(|&c| c == char::REPLACEMENT_CHARACTER)
        .count()
}

enum AppMode {
    Picker {
        status: String,
    },
    WifiConfig(WifiConfigState),
    ServerConfig(ServerConfigState),
    Terminal {
        pane: PaneEntry,
        assembler: Option<SnapshotAssembler>,
        term: Option<Terminal>,
        scrollback: Option<PsramScrollback>,
        loading_idle_ticks: u16,
        sync_skipped_bytes: usize,
    },
}

/// Single shared `#![no_std]` application core for PicoCalc `pico-rex`.
pub struct PicoRexApp<D: DictSource> {
    renderer: StripRenderer,
    theme: ThemeMode,
    active_notice: Option<RexNotification>,
    ime: PinyinIme<D>,
    tree: TreePickerState,
    bootstrapped_servers: Vec<String>,
    mode: AppMode,
    cfg: AppConfig,
    need_full_redraw: bool,
    /// New output is not drawn before this time ([`PlatformHal::now_us`]).
    next_live_draw_us: u64,
    ime_bar_dirty: bool,
    last_battery: Option<u8>,
}

impl<D: DictSource> PicoRexApp<D> {
    pub fn new(ime: PinyinIme<D>, cfg: AppConfig) -> Result<Self, ()> {
        Ok(Self {
            renderer: StripRenderer::new(),
            theme: ThemeMode::Dark,
            active_notice: None,
            ime,
            tree: TreePickerState::new(),
            bootstrapped_servers: Vec::new(),
            mode: AppMode::Picker {
                status: String::from("Press Enter to create shell"),
            },
            cfg,
            need_full_redraw: true,
            next_live_draw_us: 0,
            ime_bar_dirty: false,
            last_battery: None,
        })
    }

    pub fn into_ime(self) -> PinyinIme<D> {
        self.ime
    }

    pub fn ime(&self) -> &PinyinIme<D> {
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

    /// Reuses the app's single `StripRenderer` for boot / Wi-Fi / SSH splash screens
    /// (avoiding a duplicate 6.25 KiB strip buffer in firmware `main`).
    pub fn draw_status_screen<S: DisplaySink>(
        &mut self,
        display: &mut S,
        header: &str,
        message: &str,
    ) {
        self.renderer.draw_status_screen(display, header, message);
    }

    /// Reuses the app's single `StripRenderer` to draw the bottom status bar.
    pub fn draw_status_bar<S: DisplaySink>(&mut self, display: &mut S, left: &str, right: &str) {
        self.renderer.draw_status_bar(display, left, right);
    }

    async fn rpc<H: PlatformHal, P: serde::Serialize>(
        hal: &mut H,
        server_id: &str,
        method: &str,
        payload: &P,
    ) -> Result<Value, ()> {
        let val = serde_json::to_value(payload).map_err(|_| ())?;
        hal.control_rpc_raw(server_id, method, &val).await
    }

    async fn fetch_sessions<H: PlatformHal>(
        hal: &mut H,
        server_id: &str,
    ) -> Result<Vec<SessionNode>, ()> {
        let resp = Self::rpc(hal, server_id, "session.list", &EmptyPayload {}).await?;
        let summaries = parse_session_list(&resp);
        let mut nodes = Vec::new();
        for s in summaries {
            if let Ok(view) = Self::rpc(
                hal,
                server_id,
                "session.attach",
                &SessionAttachPayload {
                    session_id: &s.session_id,
                },
            )
            .await
            {
                if let Some(mut node) = parse_session_view(&view) {
                    Self::enrich_session_titles(hal, server_id, &mut node).await;
                    nodes.push(node);
                }
            }
        }
        Ok(nodes)
    }

    /// Queries `com.superlogical.terminal.title` and `com.superlogical.terminal.process`
    /// for each terminal block so Window/Tab and Pane rows display real titles (matching desktop Rex).
    async fn enrich_session_titles<H: PlatformHal>(
        hal: &mut H,
        server_id: &str,
        session: &mut SessionNode,
    ) {
        let sid = session.session_id.clone();
        for win in &mut session.windows {
            for layer in &mut win.layers {
                for block in &mut layer.blocks {
                    if !block.is_terminal {
                        continue;
                    }
                    let mut meta = TerminalBlockMeta::default();
                    if let Ok(val) = Self::rpc(
                        hal,
                        server_id,
                        "com.superlogical.terminal.title",
                        &TerminalTitlePayload {
                            session_id: &sid,
                            block_id: &block.block_id,
                            args: EmptyPayload {},
                        },
                    )
                    .await
                    {
                        parse_terminal_title_resp(&val, &mut meta);
                    }
                    if let Ok(val) = Self::rpc(
                        hal,
                        server_id,
                        "com.superlogical.terminal.process",
                        &TerminalProcessPayload {
                            session_id: &sid,
                            block_id: &block.block_id,
                            args: EmptyPayload {},
                        },
                    )
                    .await
                    {
                        parse_terminal_process_resp(&val, &mut meta);
                    }
                    block.title = format_pane_display_title(&block.title, &meta);
                }
            }
        }
        refresh_window_titles(session);
    }

    async fn create_shell_pane<H: PlatformHal>(
        hal: &mut H,
        server_id: &str,
    ) -> Result<PaneEntry, ()> {
        let created = Self::rpc(
            hal,
            server_id,
            "session.create",
            &session_create_shell_payload(),
        )
        .await?;
        let session_id = created
            .get("session_id")
            .and_then(|v| v.as_str())
            .ok_or(())?;
        let view = Self::rpc(
            hal,
            server_id,
            "session.attach",
            &SessionAttachPayload { session_id },
        )
        .await?;
        let mut new_panes = Vec::new();
        extract_panes_from_view(server_id, &view, &mut new_panes);
        new_panes.into_iter().next().ok_or(())
    }

    /// Immediately drops any active `Terminal`, `SnapshotAssembler`,
    /// and `PsramScrollback` so `libghostty-vt` live RAM drops back to 0 bytes before
    /// opening another pane or switching servers.
    fn release_terminal_resources(&mut self) {
        if matches!(self.mode, AppMode::Terminal { .. }) {
            self.mode = AppMode::Picker {
                status: String::new(),
            };
        }
    }

    /// Initializes the app directly on the Wi-Fi configuration page (`W`).
    pub fn init_wifi_config<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        status_msg: impl Into<String>,
        mandatory: bool,
    ) {
        self.release_terminal_resources();
        self.ime.clear();
        self.ime_bar_dirty = false;
        let cfg = hal.load_config();
        self.set_theme(cfg.theme);
        self.mode = AppMode::WifiConfig(WifiConfigState::new(cfg, status_msg, mandatory));
        self.need_full_redraw = true;
    }

    /// Initializes the app directly on the Rex Server configuration page (`C`).
    pub fn init_server_config<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        status_msg: impl Into<String>,
        mandatory: bool,
    ) {
        self.release_terminal_resources();
        self.ime.clear();
        self.ime_bar_dirty = false;
        let cfg = hal.load_config();
        self.set_theme(cfg.theme);
        self.mode = AppMode::ServerConfig(ServerConfigState::new(cfg, status_msg, mandatory));
        self.need_full_redraw = true;
    }

    /// Synchronizes server list & connection states from the HAL, bootstraps any newly
    /// connected servers in the background, and updates the multi-server tree.
    /// Returns `true` if any server state or session tree changed.
    async fn sync_servers_and_bootstrap<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        prefer_id: Option<&str>,
    ) -> bool {
        let infos = hal.servers();
        let mut changed = infos.len() != self.tree.servers.len()
            || infos.iter().zip(self.tree.servers.iter()).any(|(a, b)| {
                a.server_id != b.server_id
                    || a.label != b.label
                    || a.config_idx != b.config_idx
                    || a.state != b.state
            });

        // Drop bootstrap markers for any server that disconnected or restarted.
        self.bootstrapped_servers.retain(|sid| {
            infos
                .iter()
                .any(|i| i.server_id == *sid && i.state == ServerConnState::Connected)
        });

        if changed {
            let specs: Vec<_> = infos
                .iter()
                .map(|i| {
                    (
                        i.server_id.clone(),
                        i.label.clone(),
                        i.config_idx,
                        i.state.clone(),
                    )
                })
                .collect();
            self.tree.sync_servers(specs, prefer_id);
        }

        // Bootstrap & load sessions for every newly connected server.
        for info in &infos {
            if info.state != ServerConnState::Connected {
                continue;
            }
            if self
                .bootstrapped_servers
                .iter()
                .any(|sid| sid == &info.server_id)
            {
                continue;
            }
            if Self::rpc(
                hal,
                &info.server_id,
                "session.bootstrap",
                &BootstrapPayload {
                    event_scope: "session",
                    attach_session_ids: None,
                },
            )
            .await
            .is_ok()
            {
                if let Ok(sessions) = Self::fetch_sessions(hal, &info.server_id).await {
                    self.bootstrapped_servers.push(info.server_id.clone());
                    self.tree.set_server_sessions(&info.server_id, sessions, None);
                    changed = true;
                }
            }
        }

        changed
    }

    /// Refreshes sessions on all currently connected servers.
    async fn refresh_all_connected<H: PlatformHal>(&mut self, hal: &mut H) {
        let _ = self.sync_servers_and_bootstrap(hal, None).await;
        let connected_ids: Vec<String> = self
            .tree
            .servers
            .iter()
            .filter(|s| s.state == ServerConnState::Connected)
            .map(|s| s.server_id.clone())
            .collect();
        for sid in connected_ids {
            if let Ok(sessions) = Self::fetch_sessions(hal, &sid).await {
                self.tree.set_server_sessions(&sid, sessions, None);
            }
        }
        self.last_battery = hal.battery_pct().await;
    }

    /// Runs initial multi-server sync & `session.bootstrap` for all currently connected servers.
    pub async fn init<H: PlatformHal>(&mut self, hal: &mut H) -> Result<(), ()> {
        self.release_terminal_resources();
        self.bootstrapped_servers.clear();
        self.ime.clear();
        self.ime_bar_dirty = false;
        let saved_cfg = hal.load_config();
        self.set_theme(saved_cfg.theme);
        self.active_notice = None;
        self.mode = AppMode::Picker {
            status: String::from("Press Enter to create shell"),
        };
        self.sync_servers_and_bootstrap(hal, None).await;
        if self.tree.connected_server_count() == 0
            && !self
                .tree
                .servers
                .iter()
                .any(|s| s.state == ServerConnState::Connecting)
        {
            return Err(());
        }
        self.last_battery = hal.battery_pct().await;
        self.need_full_redraw = true;
        Ok(())
    }

    /// Cleanly closes any open data stream and returns block ownership to Rex before exit.
    pub async fn shutdown<H: PlatformHal>(&mut self, hal: &mut H) {
        let leaving = match &self.mode {
            AppMode::Terminal { pane, .. } => Some(pane.clone()),
            _ => None,
        };
        self.release_terminal_resources();
        self.bootstrapped_servers.clear();
        self.tree = TreePickerState::new();
        if let Some(leaving) = leaving {
            hal.close_data_stream().await;
            let _ = Self::rpc(
                hal,
                &leaving.server_id,
                "session.disown_block",
                &SessionDisownBlockPayload {
                    session_id: &leaving.session_id,
                    block_ids: [&leaving.block_id],
                },
            )
            .await;
        }
    }

    async fn open_pane<H: PlatformHal>(&mut self, hal: &mut H, pane: PaneEntry) -> Result<(), ()> {
        // Free any previous Terminal BEFORE allocating RPC JSON or snapshots.
        self.release_terminal_resources();
        self.clear_notice_if_matches(&pane.server_id, &pane.block_id);

        let open_msg = format!("Opening {}/{}...", pane.session_label, pane.title);
        self.renderer
            .draw_status_bar(hal.display_mut(), &open_msg, "Resize + Ticket");

        // 1. Claim ownership first so Rex applies our resize immediately on the PTY.
        let _ = Self::rpc(
            hal,
            &pane.server_id,
            "session.own_block",
            &SessionOwnBlockPayload {
                session_id: &pane.session_id,
                block_ids: [&pane.block_id],
                mode: "take",
            },
        )
        .await;

        let _ = Self::rpc(
            hal,
            &pane.server_id,
            "com.superlogical.terminal.resize",
            &TerminalResizePayload {
                session_id: &pane.session_id,
                block_id: &pane.block_id,
                args: TerminalResizeArgs {
                    columns: TERM_COLS,
                    rows: TERM_ROWS,
                    cell_width_px: CELL_W as u16,
                    cell_height_px: CELL_H as u16,
                },
            },
        )
        .await;

        let _ = Self::rpc(
            hal,
            &pane.server_id,
            "com.superlogical.terminal.set_theme",
            &TerminalSetThemePayload {
                session_id: &pane.session_id,
                block_id: &pane.block_id,
                args: TerminalSetThemeArgs::for_mode(self.theme),
            },
        )
        .await;

        self.open_stream(hal, pane).await?;
        self.ime.clear();
        self.ime_bar_dirty = false;
        Ok(())
    }

    /// Requests a one-time `/api/data` ticket and opens the binary stream, which starts with a
    /// snapshot of the pane's screen.
    async fn open_stream<H: PlatformHal>(&mut self, hal: &mut H, pane: PaneEntry) -> Result<(), ()> {
        self.release_terminal_resources();
        let ticket_resp = Self::rpc(
            hal,
            &pane.server_id,
            "data.connect",
            &DataConnectPayload {
                session_id: &pane.session_id,
                block_id: &pane.block_id,
                data_ref_id: TERMINAL_DATA_REF,
                subprotocol: DATA_SUBPROTOCOL,
            },
        )
        .await?;
        let parsed: DataConnectResponse = serde_json::from_value(ticket_resp).map_err(|_| ())?;
        hal.open_data_stream(&pane.server_id, &parsed.ticket).await?;

        let open_msg = format!("Opening {}/{}...", pane.session_label, pane.title);
        self.renderer
            .draw_status_bar(hal.display_mut(), &open_msg, "Loading snap...");
        self.mode = AppMode::Terminal {
            pane,
            assembler: Some(SnapshotAssembler::new(
                self.cfg.max_snapshot_bytes,
                self.cfg.max_history_pages,
                SNAPSHOT_PSRAM_AREA,
            )),
            term: None,
            scrollback: None,
            loading_idle_ticks: 0,
            sync_skipped_bytes: 0,
        };
        self.need_full_redraw = true;
        Ok(())
    }

    async fn leave_pane<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        leaving_pane: PaneEntry,
        status: &str,
        restore_selection: bool,
    ) -> bool {
        // Release Terminal FIRST so SRAM is clean before RPCs & fetch_sessions.
        self.release_terminal_resources();
        self.ime.clear();
        self.ime_bar_dirty = false;
        hal.close_data_stream().await;
        let _ = Self::rpc(
            hal,
            &leaving_pane.server_id,
            "session.disown_block",
            &SessionDisownBlockPayload {
                session_id: &leaving_pane.session_id,
                block_ids: [&leaving_pane.block_id],
            },
        )
        .await;

        self.mode = AppMode::Picker {
            status: status.to_string(),
        };
        let prefer = if restore_selection {
            Some((leaving_pane.server_id.as_str(), leaving_pane.block_id.as_str()))
        } else {
            None
        };
        let _ = self.sync_servers_and_bootstrap(hal, None).await;
        if let Ok(sessions) = Self::fetch_sessions(hal, &leaving_pane.server_id).await {
            self.tree
                .set_server_sessions(&leaving_pane.server_id, sessions, prefer);
        }
        self.last_battery = hal.battery_pct().await;
        self.need_full_redraw = true;
        true
    }

    fn clear_notice_if_matches(&mut self, server_id: &str, block_id: &str) -> bool {
        if self
            .active_notice
            .as_ref()
            .is_some_and(|n| n.server_id == server_id && n.block_id == block_id)
        {
            self.active_notice = None;
            true
        } else {
            false
        }
    }

    fn prune_stale_notice(&mut self) {
        if let Some(n) = &self.active_notice {
            let srv_connected = self
                .tree
                .servers
                .iter()
                .any(|s| s.server_id == n.server_id && s.state == ServerConnState::Connected);
            if !srv_connected || !self.tree.has_pane(&n.server_id, &n.block_id) {
                self.active_notice = None;
            }
        }
    }

    /// Records newly arrived Rex server notifications into the status bar banner and plays
    /// the notification chime.
    fn ingest_notifications<H: PlatformHal>(&mut self, hal: &mut H, notifs: Vec<RexNotification>) {
        if notifs.is_empty() {
            return;
        }
        for n in notifs {
            self.active_notice = Some(n);
        }
        hal.notify_sound();
        match self.mode {
            AppMode::Picker { .. } => self.need_full_redraw = true,
            AppMode::Terminal { .. } => self.ime_bar_dirty = true,
            _ => {}
        }
    }

    fn draw_active_notice_bar<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        let Some(notice) = self.active_notice.clone() else {
            return false;
        };
        let hotkey = self.tree.hotkey_for_pane(&notice.server_id, &notice.block_id);
        let pane_name = self
            .tree
            .pane_title(&notice.server_id, &notice.block_id)
            .unwrap_or("pane");
        let badge = match hotkey {
            Some(f) => format!("★F{f}"),
            None => String::from("★"),
        };
        let msg = if notice.summary.is_empty() {
            pane_name.to_string()
        } else {
            format!("{pane_name}: {}", notice.summary)
        };
        let right = match hotkey {
            Some(f) => format!("→F{f}"),
            None => String::new(),
        };
        self.renderer
            .draw_notice_status_bar(hal.display_mut(), &badge, &msg, &right);
        true
    }

    fn draw_picker_screen<H: PlatformHal>(&mut self, hal: &mut H, status: &str) {
        let header = format!("PICO-REX  {}", hal.net_status_label());
        let right = match self.last_battery {
            Some(bat) => format!(
                "{}s {}p {}%",
                self.tree.total_sessions(),
                self.tree.total_panes(),
                bat
            ),
            None => format!(
                "{}s {}p",
                self.tree.total_sessions(),
                self.tree.total_panes()
            ),
        };
        self.renderer.draw_tree_picker(
            hal.display_mut(),
            &header,
            status,
            &self.tree.rows,
            self.tree.selected,
        );
        if self.draw_active_notice_bar(hal) {
            return;
        }
        let left = if status.is_empty() || status == "Press Enter to create shell" {
            "W:WiFi C:Srv T:Theme F2-10"
        } else {
            status
        };
        self.renderer
            .draw_status_bar(hal.display_mut(), left, &right);
    }

    /// Toggles Dark/Light mode locally (UI + persisted config) and syncs the new scheme
    /// to every connected Rex server:
    /// 1. Connected desktop/mobile Rex app clients via `client.perform("client.appearance.switch_mode")`
    /// 2. Every terminal block on each server via `com.superlogical.terminal.set_theme`
    async fn toggle_theme_and_sync<H: PlatformHal>(&mut self, hal: &mut H) {
        let next = self.theme.toggle();
        self.set_theme(next);

        // Persist theme preference to TF card / host config.
        let mut cfg = hal.load_config();
        cfg.theme = next;
        let _ = hal.save_config(&cfg);

        let syncing = format!("Theme: {} (syncing...)", next.label());
        self.draw_picker_screen(hal, &syncing);

        // Snapshot targets across all currently connected servers.
        let mut server_ids: Vec<String> = Vec::new();
        let mut blocks: Vec<(String, String, String)> = Vec::new();
        for srv in &self.tree.servers {
            if srv.state != ServerConnState::Connected {
                continue;
            }
            server_ids.push(srv.server_id.clone());
            for sess in &srv.sessions {
                for win in &sess.windows {
                    for layer in &win.layers {
                        for blk in &layer.blocks {
                            if blk.is_terminal {
                                blocks.push((
                                    srv.server_id.clone(),
                                    sess.session_id.clone(),
                                    blk.block_id.clone(),
                                ));
                            }
                        }
                    }
                }
            }
        }

        let theme_args = TerminalSetThemeArgs::for_mode(next);
        let mut synced_apps = 0usize;
        let mut synced_panes = 0usize;

        for sid in &server_ids {
            if let Ok(clients_val) = Self::rpc(hal, sid, "client.list", &EmptyPayload {}).await {
                for cid in parse_other_app_client_ids(&clients_val) {
                    if Self::rpc(
                        hal,
                        sid,
                        "client.perform",
                        &ClientPerformPayload {
                            client_id: &cid,
                            action: "client.appearance.switch_mode",
                            args: SwitchAppearanceArgs {
                                mode: next.as_scheme(),
                            },
                            timeout_ms: 1500,
                        },
                    )
                    .await
                    .is_ok()
                    {
                        synced_apps += 1;
                    }
                }
            }
        }

        for (sid, sess_id, block_id) in &blocks {
            if Self::rpc(
                hal,
                sid,
                "com.superlogical.terminal.set_theme",
                &TerminalSetThemePayload {
                    session_id: sess_id,
                    block_id,
                    args: theme_args,
                },
            )
            .await
            .is_ok()
            {
                synced_panes += 1;
            }
        }

        let done_msg = if synced_apps > 0 {
            format!("Theme: {} ({}p +{}app)", next.label(), synced_panes, synced_apps)
        } else if synced_panes > 0 {
            format!("Theme: {} ({}p synced)", next.label(), synced_panes)
        } else {
            format!("Theme: {}", next.label())
        };
        if let AppMode::Picker { status } = &mut self.mode {
            *status = done_msg;
        }
        self.need_full_redraw = true;
    }

    fn draw_term_status_bar<H: PlatformHal>(&mut self, hal: &mut H, pane: &PaneEntry) {
        let (live, _) = memory_stats();
        let left = match self.tree.hotkey_for_pane(&pane.server_id, &pane.block_id) {
            Some(f) => format!("F1:List F{f} {}", pane.title),
            None => format!("F1:List | {}", pane.title),
        };
        let sync_kb = match &self.mode {
            AppMode::Terminal {
                assembler: Some(_),
                term: Some(_),
                sync_skipped_bytes,
                ..
            } => Some(*sync_skipped_bytes / 1024),
            _ => None,
        };
        if let Some(view) = self.ime.bar_view() {
            self.renderer.draw_ime_status_bar(hal.display_mut(), &view);
        } else if self.draw_active_notice_bar(hal) {
            // Highlighted Rex notification with quick-jump F-key badge.
        } else if let Some(kb) = sync_kb {
            self.renderer
                .draw_status_bar(hal.display_mut(), &left, &format!("Sync {kb}K"));
        } else if self.ime.is_enabled() {
            self.renderer.draw_status_bar(
                hal.display_mut(),
                &left,
                &format!("中[{}] {}K", self.ime.dict_tag(), live / 1024),
            );
        } else {
            self.renderer.draw_status_bar(
                hal.display_mut(),
                &left,
                &format!("VT {}KB", live / 1024),
            );
        }
    }

    /// Switches directly from an active pane to the pane assigned to `F2..=F10`
    /// (seamlessly supporting panes on DIFFERENT already-connected servers!).
    async fn switch_pane_by_hotkey<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        current_pane: &PaneEntry,
        f_num: u8,
    ) -> bool {
        // Refresh any servers that received control events or if hotkey slot isn't populated yet.
        let events = hal.poll_control_events().await;
        if !events.is_empty() || self.tree.pane_for_hotkey(f_num).is_none() {
            let _ = self.sync_servers_and_bootstrap(hal, None).await;
            for sid in events {
                if let Ok(sessions) = Self::fetch_sessions(hal, &sid).await {
                    self.tree.set_server_sessions(
                        &sid,
                        sessions,
                        Some((&current_pane.server_id, &current_pane.block_id)),
                    );
                }
            }
        }
        let Some(target) = self.tree.pane_for_hotkey(f_num) else {
            return true;
        };
        if target.server_id == current_pane.server_id && target.block_id == current_pane.block_id {
            // Already on this pane: dismiss its notification and exit scrollback if active.
            if self.clear_notice_if_matches(&current_pane.server_id, &current_pane.block_id) {
                self.ime_bar_dirty = true;
            }
            if let AppMode::Terminal { scrollback, .. } = &mut self.mode {
                if scrollback.take().is_some() {
                    self.need_full_redraw = true;
                }
            }
            return true;
        }

        // Release current pane's Terminal FIRST, then close stream & disown.
        self.release_terminal_resources();
        self.ime.clear();
        self.ime_bar_dirty = false;
        hal.close_data_stream().await;
        let _ = Self::rpc(
            hal,
            &current_pane.server_id,
            "session.disown_block",
            &SessionDisownBlockPayload {
                session_id: &current_pane.session_id,
                block_ids: [&current_pane.block_id],
            },
        )
        .await;

        let target_row_id = TreePickerState::pane_row_id(&target.server_id, &target.block_id);
        self.tree.rebuild_rows(Some(&target_row_id));
        if self.open_pane(hal, target.clone()).await.is_ok() {
            true
        } else {
            // Target pane may have just exited; fall back to updated picker tree.
            self.mode = AppMode::Picker {
                status: String::from("Target pane closed"),
            };
            if let Ok(sessions) = Self::fetch_sessions(hal, &target.server_id).await {
                self.tree
                    .set_server_sessions(&target.server_id, sessions, None);
            }
            self.need_full_redraw = true;
            true
        }
    }

    /// Executes one frame/tick of the application loop.
    /// Returns `true` to continue running, or `false` if the control connection dropped
    /// or a reconnect was requested after saving new Wi-Fi or Rex server settings.
    pub async fn step<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        if matches!(self.mode, AppMode::Picker { .. } | AppMode::Terminal { .. })
            && hal.is_network_lost()
        {
            return false;
        }
        match &self.mode {
            AppMode::Picker { .. } => self.step_picker(hal).await,
            AppMode::WifiConfig(_) => self.step_wifi_config(hal).await,
            AppMode::ServerConfig(_) => self.step_server_config(hal).await,
            AppMode::Terminal { .. } => self.step_terminal(hal).await,
        }
    }

    async fn step_wifi_config<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        let mut pending_action = WifiConfigAction::None;
        while let Some(key) = hal.poll_key().await {
            if let AppMode::WifiConfig(st) = &mut self.mode {
                match st.handle_key(key) {
                    WifiConfigAction::None => {}
                    WifiConfigAction::Redraw => self.need_full_redraw = true,
                    other => {
                        pending_action = other;
                        break;
                    }
                }
            }
        }

        match pending_action {
            WifiConfigAction::Back => {
                self.mode = AppMode::Picker {
                    status: String::from("Press Enter to create shell"),
                };
                self.need_full_redraw = true;
                return true;
            }
            WifiConfigAction::ScanWifi => {
                if let AppMode::WifiConfig(st) = &mut self.mode {
                    st.status_msg = String::from("Scanning Wi-Fi...");
                }
                self.draw_wifi_config_screen(hal);
                let aps = hal.scan_wifi().await;
                if let AppMode::WifiConfig(st) = &mut self.mode {
                    st.set_scanned_aps(aps);
                }
                self.need_full_redraw = true;
            }
            WifiConfigAction::SaveAndConnect => {
                let cfg = match &self.mode {
                    AppMode::WifiConfig(st) => st.cfg.clone(),
                    _ => return true,
                };
                let saved = hal.save_config(&cfg);
                if let AppMode::WifiConfig(st) = &mut self.mode {
                    st.status_msg = if saved {
                        String::from("Saved! Connecting Wi-Fi...")
                    } else {
                        String::from("Saved (RAM). Connecting...")
                    };
                }
                self.draw_wifi_config_screen(hal);
                match hal.apply_wifi_config(&cfg).await {
                    Ok(true) => {
                        return false;
                    }
                    Ok(false) => {
                        if let AppMode::WifiConfig(st) = &mut self.mode {
                            st.status_msg = if saved {
                                String::from("Wi-Fi saved to config!")
                            } else {
                                String::from("Wi-Fi updated in RAM")
                            };
                        }
                        self.need_full_redraw = true;
                    }
                    Err(msg) => {
                        if let AppMode::WifiConfig(st) = &mut self.mode {
                            st.status_msg = msg;
                        }
                        self.need_full_redraw = true;
                    }
                }
            }
            WifiConfigAction::None | WifiConfigAction::Redraw => {}
        }

        if self.need_full_redraw {
            self.draw_wifi_config_screen(hal);
            self.need_full_redraw = false;
        }
        true
    }

    fn draw_wifi_config_screen<H: PlatformHal>(&mut self, hal: &mut H) {
        let net_status = hal.net_status_label();
        let storage_tag = hal.storage_tag().to_string();
        if let AppMode::WifiConfig(st) = &self.mode {
            self.renderer
                .draw_wifi_config(hal.display_mut(), st, &net_status, &storage_tag);
        }
    }

    async fn step_server_config<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        let mut pending_action = ServerConfigAction::None;
        while let Some(key) = hal.poll_key().await {
            if let AppMode::ServerConfig(st) = &mut self.mode {
                match st.handle_key(key) {
                    ServerConfigAction::None => {}
                    ServerConfigAction::Redraw => self.need_full_redraw = true,
                    other => {
                        pending_action = other;
                        break;
                    }
                }
            }
        }

        match pending_action {
            ServerConfigAction::Back => {
                let _ = self.sync_servers_and_bootstrap(hal, None).await;
                self.mode = AppMode::Picker {
                    status: String::from("Press Enter to create shell"),
                };
                self.need_full_redraw = true;
                return true;
            }
            ServerConfigAction::OpenWifi => {
                let mandatory = matches!(&self.mode, AppMode::ServerConfig(st) if st.mandatory);
                let cfg = hal.load_config();
                self.mode = AppMode::WifiConfig(WifiConfigState::new(
                    cfg,
                    "Edit Wi-Fi SSID & Pass",
                    mandatory,
                ));
                self.need_full_redraw = true;
                return true;
            }
            ServerConfigAction::DeleteSaved(idx) => {
                let cfg_opt = if let AppMode::ServerConfig(st) = &mut self.mode {
                    st.cfg.remove_server(idx);
                    if st.editing_server_idx == Some(idx) {
                        st.editing_server_idx = None;
                    } else if let Some(ei) = st.editing_server_idx {
                        if idx < ei {
                            st.editing_server_idx = Some(ei - 1);
                        }
                    }
                    if st.selected >= st.total_items() {
                        st.selected = st.total_items().saturating_sub(1);
                    }
                    st.status_msg = String::from("Removed saved server");
                    Some(st.cfg.clone())
                } else {
                    None
                };
                if let Some(cfg) = cfg_opt {
                    let _ = hal.save_config(&cfg);
                    let _ = self.sync_servers_and_bootstrap(hal, None).await;
                }
                self.need_full_redraw = true;
            }
            ServerConfigAction::ConnectSaved(idx) => {
                let cfg_opt = if let AppMode::ServerConfig(st) = &mut self.mode {
                    if idx < st.cfg.servers.len() {
                        st.cfg.active_server = idx;
                        st.editing_server_idx = Some(idx);
                        st.draft = st.cfg.servers[idx].clone();
                        st.status_msg = format!("Connecting {}...", st.draft.display_name());
                        Some(st.cfg.clone())
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(cfg) = cfg_opt {
                    let _ = hal.save_config(&cfg);
                    self.draw_server_config_screen(hal);
                    match hal.apply_server_config(&cfg).await {
                        Ok(true) => return false,
                        Ok(false) => {
                            let _ = self.sync_servers_and_bootstrap(hal, None).await;
                            self.mode = AppMode::Picker {
                                status: String::from("Connecting in background..."),
                            };
                            self.need_full_redraw = true;
                            return true;
                        }
                        Err(msg) => {
                            if let AppMode::ServerConfig(st) = &mut self.mode {
                                st.status_msg = msg;
                            }
                            self.need_full_redraw = true;
                        }
                    }
                }
            }
            ServerConfigAction::SaveAndConnect => {
                let cfg_opt = if let AppMode::ServerConfig(st) = &mut self.mode {
                    let idx = st.cfg.upsert_server(st.editing_server_idx, st.draft.clone());
                    st.editing_server_idx = Some(idx);
                    st.draft = st.cfg.servers[idx].clone();
                    st.status_msg = format!("Connecting {}...", st.draft.display_name());
                    Some(st.cfg.clone())
                } else {
                    None
                };
                if let Some(cfg) = cfg_opt {
                    let _ = hal.save_config(&cfg);
                    self.draw_server_config_screen(hal);
                    match hal.apply_server_config(&cfg).await {
                        Ok(true) => return false,
                        Ok(false) => {
                            let _ = self.sync_servers_and_bootstrap(hal, None).await;
                            self.mode = AppMode::Picker {
                                status: String::from("Server updated"),
                            };
                            self.need_full_redraw = true;
                            return true;
                        }
                        Err(msg) => {
                            if let AppMode::ServerConfig(st) = &mut self.mode {
                                st.status_msg = msg;
                            }
                            self.need_full_redraw = true;
                        }
                    }
                }
            }
            ServerConfigAction::None | ServerConfigAction::Redraw => {}
        }

        if self.need_full_redraw {
            self.draw_server_config_screen(hal);
            self.need_full_redraw = false;
        }
        true
    }

    fn draw_server_config_screen<H: PlatformHal>(&mut self, hal: &mut H) {
        let current_srv = hal.header_label();
        let storage_tag = hal.storage_tag().to_string();
        if let AppMode::ServerConfig(st) = &self.mode {
            self.renderer
                .draw_server_config(hal.display_mut(), st, &current_srv, &storage_tag);
        }
    }

    async fn step_picker<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        // 1. Drain all currently queued keys
        while let Some(key) = hal.poll_key().await {
            match key {
                Key::Up => {
                    if self.tree.move_up() {
                        self.need_full_redraw = true;
                    }
                }
                Key::Down => {
                    if self.tree.move_down() {
                        self.need_full_redraw = true;
                    }
                }
                Key::Left => {
                    if self.tree.handle_left() {
                        self.need_full_redraw = true;
                    }
                }
                Key::Right => {
                    if self.tree.handle_right() {
                        self.need_full_redraw = true;
                    }
                }
                Key::Char('w') | Key::Char('W') => {
                    let cfg = hal.load_config();
                    self.mode = AppMode::WifiConfig(WifiConfigState::new(
                        cfg,
                        "Select Scan or edit Wi-Fi",
                        false,
                    ));
                    self.need_full_redraw = true;
                    return true;
                }
                Key::Char('c') | Key::Char('C') => {
                    let cfg = hal.load_config();
                    self.mode = AppMode::ServerConfig(ServerConfigState::new(
                        cfg,
                        "Edit Alias/Host or pick server",
                        false,
                    ));
                    self.need_full_redraw = true;
                    return true;
                }
                Key::Char('r') | Key::Char('R') => {
                    self.refresh_all_connected(hal).await;
                    self.need_full_redraw = true;
                }
                Key::Char('t') | Key::Char('T') => {
                    self.toggle_theme_and_sync(hal).await;
                    break;
                }
                Key::Char('n') | Key::Char('N') => {
                    if let Some(sid) = self.tree.selected_server_id().map(ToString::to_string) {
                        if let Ok(pane) = Self::create_shell_pane(hal, &sid).await {
                            if let Ok(sessions) = Self::fetch_sessions(hal, &sid).await {
                                self.tree.set_server_sessions(
                                    &sid,
                                    sessions,
                                    Some((&pane.server_id, &pane.block_id)),
                                );
                            }
                            if self.open_pane(hal, pane).await.is_ok() {
                                return true;
                            }
                            if let AppMode::Picker { status } = &mut self.mode {
                                *status = String::from("Open pane failed");
                            }
                            self.need_full_redraw = true;
                        } else if let AppMode::Picker { status } = &mut self.mode {
                            *status = String::from("Create shell failed");
                            self.need_full_redraw = true;
                        }
                    }
                }
                Key::F(f @ 2..=10) => {
                    if let Some(pane) = self.tree.pane_for_hotkey(f) {
                        let row_id = TreePickerState::pane_row_id(&pane.server_id, &pane.block_id);
                        self.tree.rebuild_rows(Some(&row_id));
                        if self.open_pane(hal, pane).await.is_ok() {
                            return true;
                        }
                        if let AppMode::Picker { status } = &mut self.mode {
                            *status = String::from("Open pane failed");
                        }
                        self.need_full_redraw = true;
                    }
                }
                Key::Enter => match self.tree.selected_row().map(|r| r.kind.clone()) {
                    Some(PickerRowKind::Pane(pane)) => {
                        if self.open_pane(hal, pane).await.is_ok() {
                            return true;
                        }
                        if let AppMode::Picker { status } = &mut self.mode {
                            *status = String::from("Open pane failed");
                        }
                        self.need_full_redraw = true;
                    }
                    Some(PickerRowKind::NewShell { server_id }) => {
                        if let Ok(pane) = Self::create_shell_pane(hal, &server_id).await {
                            if let Ok(sessions) = Self::fetch_sessions(hal, &server_id).await {
                                self.tree.set_server_sessions(
                                    &server_id,
                                    sessions,
                                    Some((&pane.server_id, &pane.block_id)),
                                );
                            }
                            if self.open_pane(hal, pane).await.is_ok() {
                                return true;
                            }
                            if let AppMode::Picker { status } = &mut self.mode {
                                *status = String::from("Open pane failed");
                            }
                            self.need_full_redraw = true;
                        } else if let AppMode::Picker { status } = &mut self.mode {
                            *status = String::from("Create shell failed");
                            self.need_full_redraw = true;
                        }
                    }
                    Some(PickerRowKind::Server {
                        state: ServerConnState::Disconnected | ServerConnState::Error(_),
                        config_idx: Some(idx),
                        ..
                    }) => match hal.connect_server(idx).await {
                        Ok(()) => {
                            let _ = self.sync_servers_and_bootstrap(hal, None).await;
                            if let AppMode::Picker { status } = &mut self.mode {
                                *status = String::from("Connecting server...");
                            }
                            self.need_full_redraw = true;
                        }
                        Err(msg) => {
                            if let AppMode::Picker { status } = &mut self.mode {
                                *status = msg;
                            }
                            self.need_full_redraw = true;
                        }
                    },
                    Some(PickerRowKind::Server {
                        state: ServerConnState::Connecting,
                        ..
                    }) => {
                        if let AppMode::Picker { status } = &mut self.mode {
                            *status = String::from("Connecting in background...");
                        }
                        self.need_full_redraw = true;
                    }
                    Some(
                        PickerRowKind::Server {
                            state: ServerConnState::Connected,
                            ..
                        }
                        | PickerRowKind::Session { .. }
                        | PickerRowKind::Tab { .. }
                        | PickerRowKind::Layer { .. }
                        | PickerRowKind::Split { .. },
                    ) => {
                        if self.tree.toggle_selected_fold() {
                            self.need_full_redraw = true;
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }

        // 2. Poll live control events, notifications & background server transitions
        let notifs = hal.poll_notifications();
        self.ingest_notifications(hal, notifs);
        let event_servers = hal.poll_control_events().await;
        if self.sync_servers_and_bootstrap(hal, None).await {
            self.last_battery = hal.battery_pct().await;
            self.prune_stale_notice();
            self.need_full_redraw = true;
        }
        for sid in event_servers {
            if self.bootstrapped_servers.iter().any(|b| b == &sid) {
                if let Ok(sessions) = Self::fetch_sessions(hal, &sid).await {
                    self.tree.set_server_sessions(&sid, sessions, None);
                    self.last_battery = hal.battery_pct().await;
                    self.prune_stale_notice();
                    self.need_full_redraw = true;
                }
            }
        }

        // 3. Render tree picker if dirty
        if self.need_full_redraw {
            let status = match &self.mode {
                AppMode::Picker { status } => status.clone(),
                _ => String::new(),
            };
            self.draw_picker_screen(hal, &status);
            self.need_full_redraw = false;
        }
        true
    }

    /// Opens the pane's screen + scrollback for browsing: asks Rex server to format it, then
    /// fetches only the newest part (see [`PsramScrollback`]).
    /// Returns `Ok(None)` if the terminal is in alternate screen (e.g. `vim`/`less`) or has no
    /// history, signaling that `PageUp` should pass through to the remote program instead.
    async fn open_scrollback<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        pane: &PaneEntry,
    ) -> Result<Option<PsramScrollback>, ()> {
        if let Ok(modes) = Self::rpc(
            hal,
            &pane.server_id,
            "com.superlogical.terminal.modes",
            &TerminalModesPayload {
                session_id: &pane.session_id,
                block_id: &pane.block_id,
                args: EmptyPayload {},
            },
        )
        .await
        {
            if is_alternate_screen(&modes) {
                return Ok(None);
            }
        }
        if hal.psram_mut().capacity()
            < SCROLLBACK_PSRAM_BASE + SCROLLBACK_PSRAM_CAP + SCROLLBACK_INDEX_BYTES
        {
            return Err(());
        }

        let default_colors = match &self.mode {
            AppMode::Terminal { term: Some(term), .. } => term.default_colors(),
            _ => (Rgb::WHITE, Rgb::BLACK),
        };

        // Reads go back from the end, so ask for little of the beginning.
        let fmt_val = Self::rpc(
            hal,
            &pane.server_id,
            "com.superlogical.terminal.format",
            &TerminalFormatPayload {
                session_id: &pane.session_id,
                block_id: &pane.block_id,
                args: TerminalFormatArgs {
                    format: "vt",
                    max_bytes: 512,
                    trim: true,
                },
            },
        )
        .await?;
        let fmt: TerminalFormatResponse = serde_json::from_value(fmt_val).map_err(|_| ())?;

        let mut sb;
        if fmt.id.is_some() {
            let total = fmt.total.ok_or(())?;
            sb = PsramScrollback::new(SCROLLBACK_PSRAM_BASE, total, fmt.id, default_colors);
            let first_view = TERM_ROWS as usize + SCROLLBACK_PAGE_STEP + SCROLLBACK_CONTEXT_LINES;
            while !sb.complete && sb.line_count() < first_view {
                Self::load_older_scrollback(hal, pane, &mut sb).await?;
            }
        } else {
            let text = fmt.content.as_bytes();
            sb = PsramScrollback::new(SCROLLBACK_PSRAM_BASE, text.len(), None, default_colors);
            sb.store_text(hal.psram_mut(), 0, text);
            sb.index_loaded(hal.psram_mut(), 0, true);
        }
        if sb.line_count() <= TERM_ROWS as usize {
            return Ok(None);
        }
        sb.top_line = sb.max_top_line().saturating_sub(SCROLLBACK_PAGE_STEP);
        Ok(Some(sb))
    }

    /// Fetches the segment of history text just before what `sb` already holds.
    async fn load_older_scrollback<H: PlatformHal>(
        hal: &mut H,
        pane: &PaneEntry,
        sb: &mut PsramScrollback,
    ) -> Result<(), ()> {
        let id = sb.blob_id.ok_or(())?;
        let end = sb.loaded_from;
        let mut from = end
            .saturating_sub(SCROLLBACK_SEGMENT_BYTES)
            .max(sb.window_start);
        let oldest = from == sb.window_start;
        let mut offset = from;
        let mut first_read = true;
        while offset < end {
            let val = Self::rpc(
                hal,
                &pane.server_id,
                "com.superlogical.terminal.blob_read",
                &TerminalBlobReadPayload {
                    session_id: &pane.session_id,
                    block_id: &pane.block_id,
                    args: TerminalBlobReadArgs {
                        id,
                        offset,
                        // Enough for the rest of the segment in one read unless it is mostly
                        // control characters. Reading past `end` only repeats known text.
                        max_bytes: ((end - offset) * 2).clamp(256, SCROLLBACK_MAX_RESPONSE) as u32,
                    },
                },
            )
            .await?;
            let resp: TerminalBlobReadResponse = serde_json::from_value(val).map_err(|_| ())?;
            if resp.data.is_empty() {
                return Err(());
            }
            let mut text = resp.data.as_str();
            if first_read && from > 0 {
                // Leave a character that starts before `from` to the next, older segment.
                let stray = stray_utf8_bytes(text);
                text = &text[stray * char::REPLACEMENT_CHARACTER.len_utf8()..];
                from += stray;
                offset += stray;
            }
            first_read = false;
            sb.store_text(hal.psram_mut(), offset, text.as_bytes());
            offset += text.len();
        }
        sb.index_loaded(hal.psram_mut(), from, oldest);
        Ok(())
    }

    /// Fetches one more segment of older history if the user is getting close to it.
    async fn load_scrollback_ahead<H: PlatformHal>(&mut self, hal: &mut H, pane: &PaneEntry) {
        let AppMode::Terminal {
            scrollback: Some(sb),
            ..
        } = &mut self.mode
        else {
            return;
        };
        if !sb.wants_older() {
            return;
        }
        if Self::load_older_scrollback(hal, pane, sb).await.is_err() {
            sb.stalled = true;
        }
        if sb.to_oldest {
            sb.top_line = 0;
            sb.to_oldest = !sb.complete && !sb.stalled;
        }
        // The scroll bar and line numbers change for good once everything is loaded.
        if !sb.wants_older() {
            self.need_full_redraw = true;
        } else {
            let label = sb.position_label();
            self.renderer
                .draw_status_bar(hal.display_mut(), SCROLLBACK_HINT, &label);
        }
    }

    fn draw_scrollback_screen<H: PlatformHal>(&mut self, hal: &mut H) {
        let AppMode::Terminal {
            scrollback: Some(sb),
            ..
        } = &self.mode
        else {
            return;
        };
        let ctx_lines = sb.read_context_lines(hal.psram_mut());
        let lines = sb.read_visible_lines(hal.psram_mut());
        // Older lines still to come push the visible ones down the scroll bar.
        let total = sb.estimated_line_count();
        let top = sb.top_line + (total - sb.line_count());
        let (default_fg, default_bg) = sb.default_colors;
        self.renderer.draw_scrollback(
            hal.display_mut(),
            &ctx_lines,
            &lines,
            top,
            total,
            default_fg,
            default_bg,
        );
        let label = sb.position_label();
        self.renderer
            .draw_status_bar(hal.display_mut(), SCROLLBACK_HINT, &label);
    }

    async fn step_terminal<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        let pane_clone = match &self.mode {
            AppMode::Terminal { pane, .. } => pane.clone(),
            _ => return true,
        };

        // 1. Drain keyboard events (F1: picker; F2..F10: switch pane; CapsLock: IME; PageUp: scrollback)
        while let Some(key) = hal.poll_key().await {
            if key == Key::F(1) {
                return self.leave_pane(hal, pane_clone, "Returned to picker", true).await;
            }
            if let Key::F(f @ 2..=10) = key {
                return self.switch_pane_by_hotkey(hal, &pane_clone, f).await;
            }
            if self.clear_notice_if_matches(&pane_clone.server_id, &pane_clone.block_id) {
                self.ime_bar_dirty = true;
            }

            // If currently browsing PSRAM scrollback history, handle navigation locally
            let in_scrollback = matches!(
                self.mode,
                AppMode::Terminal {
                    scrollback: Some(_),
                    ..
                }
            );
            if in_scrollback {
                let mut exit_and_forward = false;
                if let AppMode::Terminal { scrollback, .. } = &mut self.mode {
                    if let Some(sb) = scrollback.as_mut() {
                        sb.to_oldest = false;
                        match key {
                            Key::PageUp => {
                                sb.top_line = sb.top_line.saturating_sub(SCROLLBACK_PAGE_STEP);
                                self.need_full_redraw = true;
                            }
                            Key::Up | Key::Char('k') => {
                                sb.top_line = sb.top_line.saturating_sub(1);
                                self.need_full_redraw = true;
                            }
                            Key::PageDown => {
                                let max_top = sb.max_top_line();
                                if sb.top_line + SCROLLBACK_PAGE_STEP >= max_top {
                                    *scrollback = None;
                                } else {
                                    sb.top_line += SCROLLBACK_PAGE_STEP;
                                }
                                self.need_full_redraw = true;
                            }
                            Key::Down | Key::Char('j') => {
                                let max_top = sb.max_top_line();
                                if sb.top_line >= max_top {
                                    *scrollback = None;
                                } else {
                                    sb.top_line += 1;
                                }
                                self.need_full_redraw = true;
                            }
                            Key::Home | Key::Char('g') => {
                                sb.top_line = 0;
                                sb.to_oldest = !sb.complete && !sb.stalled;
                                self.need_full_redraw = true;
                            }
                            Key::End | Key::Esc | Key::Char('q') | Key::Char('G') => {
                                *scrollback = None;
                                self.need_full_redraw = true;
                            }
                            _ => {
                                *scrollback = None;
                                self.need_full_redraw = true;
                                exit_and_forward = true;
                            }
                        }
                    }
                }
                if !exit_and_forward {
                    continue;
                }
            }

            // PageUp outside IME composition enters PSRAM scrollback (primary screen only)
            if key == Key::PageUp && !self.ime.is_composing() {
                match self.open_scrollback(hal, &pane_clone).await {
                    Ok(Some(sb)) => {
                        if let AppMode::Terminal { scrollback, .. } = &mut self.mode {
                            *scrollback = Some(sb);
                            self.need_full_redraw = true;
                        }
                        continue;
                    }
                    Ok(None) => {}
                    // Stay on the live screen. If the server is gone, its data stream says so.
                    Err(()) => {
                        self.need_full_redraw = true;
                        continue;
                    }
                }
            }

            let to_send: Option<String> = match self.ime.handle_key(key) {
                ImeAction::PassThrough => key.to_vt_string(),
                ImeAction::Consumed => {
                    self.ime_bar_dirty = true;
                    None
                }
                ImeAction::Commit(text) => {
                    self.ime_bar_dirty = true;
                    if self.ime.userdb().is_dirty() {
                        let bytes = self.ime.userdb().to_bytes();
                        if hal.save_userdb(&bytes) {
                            self.ime.userdb_mut().clear_dirty();
                        }
                    }
                    Some(text)
                }
            };
            if let Some(seq) = to_send {
                if Self::rpc(
                    hal,
                    &pane_clone.server_id,
                    "com.superlogical.terminal.write",
                    &TerminalWritePayload {
                        session_id: &pane_clone.session_id,
                        block_id: &pane_clone.block_id,
                        args: TerminalWriteArgs { data: &seq },
                    },
                )
                .await
                .is_err()
                {
                    return self
                        .leave_pane(hal, pane_clone, "Server disconnected", false)
                        .await;
                }
            }
        }

        // 2. Drain available `/api/data` binary chunks (even while viewing scrollback!)
        let mut close_reason: Option<String> = None;
        let mut got_chunk = false;
        let mut lost = false;
        let mut bell_rang = false;
        let max_chunks = if matches!(self.mode, AppMode::Terminal { assembler: Some(_), .. }) {
            64
        } else {
            32
        };
        for chunk_idx in 0..max_chunks {
            match hal.poll_data_chunk(chunk_idx == 0).await {
                Ok(DataPoll::None) => break,
                Ok(DataPoll::Lost) => {
                    lost = true;
                    break;
                }
                Ok(DataPoll::Closed) | Err(()) => {
                    close_reason = Some(String::from(
                        if matches!(self.mode, AppMode::Terminal { term: None, .. }) {
                            "Data stream closed"
                        } else {
                            "Pane closed"
                        },
                    ));
                    break;
                }
                Ok(DataPoll::Chunk(bytes)) => {
                    got_chunk = true;
                    if let AppMode::Terminal {
                        assembler,
                        term,
                        scrollback,
                        loading_idle_ticks,
                        sync_skipped_bytes,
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
                                    // The renderer only draws our actual screen dims.
                                    let _ = terminal.resize(
                                        TERM_COLS,
                                        TERM_ROWS,
                                        CELL_W as u32,
                                        CELL_H as u32,
                                    );
                                    if !tail_vt.is_empty() {
                                        terminal.vt_write(&tail_vt);
                                    }
                                    // Arm BEL callback only after snapshot + tail catch-up so
                                    // opening a pane never replays stale bells.
                                    terminal.enable_bell();
                                    *term = Some(terminal);
                                    *sync_skipped_bytes = total_bytes;
                                    if !history_pending {
                                        *assembler = None;
                                    }
                                    if scrollback.is_none() {
                                        self.need_full_redraw = true;
                                    }
                                }
                                Ok(Some(SnapshotEvent::Finished {
                                    tail_vt,
                                    total_bytes,
                                })) => {
                                    if let Some(t) = term.as_mut() {
                                        if !tail_vt.is_empty() {
                                            t.vt_write(&tail_vt);
                                            if t.take_bell() {
                                                bell_rang = true;
                                            }
                                        }
                                    }
                                    *sync_skipped_bytes = total_bytes;
                                    *assembler = None;
                                    self.ime_bar_dirty = true;
                                }
                                Ok(None) => {
                                    if term.is_some() {
                                        let now_bytes = asm.total_bytes();
                                        if now_bytes / (32 * 1024)
                                            != *sync_skipped_bytes / (32 * 1024)
                                        {
                                            *sync_skipped_bytes = now_bytes;
                                            self.ime_bar_dirty = true;
                                        }
                                    }
                                }
                                Err(err) => {
                                    let (live, peak) = memory_stats();
                                    let msg = match err {
                                        SnapshotError::TooLarge => String::from("Snap: too large"),
                                        SnapshotError::InvalidEnvelope => {
                                            String::from("Snap: bad header")
                                        }
                                        SnapshotError::Vt(VtError::OutOfMemory) => format!(
                                            "Snap: OOM ({}K/{}K)",
                                            live / 1024,
                                            peak / 1024
                                        ),
                                        SnapshotError::Vt(VtError::InvalidValue) => {
                                            String::from("Snap: VT InvalidVal")
                                        }
                                        SnapshotError::Vt(VtError::OutOfSpace) => {
                                            String::from("Snap: VT OutOfSpace")
                                        }
                                        SnapshotError::Vt(VtError::Unsupported) => {
                                            String::from("Snap: VT Unsupported")
                                        }
                                        SnapshotError::Vt(other) => {
                                            format!("Snap: VT {other:?}")
                                        }
                                    };
                                    close_reason = Some(msg);
                                    break;
                                }
                            }
                        } else if let Some(t) = term.as_mut() {
                            t.vt_write(&bytes);
                            if t.take_bell() {
                                bell_rang = true;
                            }
                        }
                    }
                }
            }
        }

        if bell_rang {
            hal.beep();
        }

        // Poll background Rex server notifications across all connected servers (non-blocking).
        let notifs = hal.poll_notifications();
        self.ingest_notifications(hal, notifs);

        // Watchdog: if `/api/data` stays completely silent while waiting for `TAG_READY`,
        // abort back to the picker instead of hanging on "Loading snap..." forever.
        if close_reason.is_none() && !got_chunk {
            if let AppMode::Terminal {
                assembler: Some(_),
                term: None,
                loading_idle_ticks,
                ..
            } = &mut self.mode
            {
                *loading_idle_ticks = loading_idle_ticks.saturating_add(1);
                if *loading_idle_ticks >= 2500 {
                    close_reason = Some(String::from("Snap: timeout"));
                }
            }
        }

        if let Some(reason) = close_reason {
            return self.leave_pane(hal, pane_clone, &reason, false).await;
        }

        // Start again from a new snapshot, but not before the user is done with the history.
        if lost && !matches!(self.mode, AppMode::Terminal { scrollback: Some(_), .. }) {
            if self.open_stream(hal, pane_clone.clone()).await.is_err() {
                return self.leave_pane(hal, pane_clone, "Pane closed", false).await;
            }
            return true;
        }

        // 3. Render either the PSRAM scrollback viewer or the live terminal + status bar
        if matches!(
            self.mode,
            AppMode::Terminal {
                scrollback: Some(_),
                ..
            }
        ) {
            if self.need_full_redraw {
                self.draw_scrollback_screen(hal);
                self.need_full_redraw = false;
            } else {
                self.load_scrollback_ahead(hal, &pane_clone).await;
            }
            return true;
        }

        // Nothing is received while a frame is drawn, so after each one leave as much time to the
        // network: otherwise a burst of output is drawn a few KiB at a time.
        let mut redrew_bar = false;
        let draw_start = hal.now_us();
        let mut draw_error = None;
        if let AppMode::Terminal { term: Some(term), .. } = &mut self.mode {
            let full = self.need_full_redraw;
            if full || (draw_start >= self.next_live_draw_us && term.take_changed()) {
                match self.renderer.draw_terminal(hal.display_mut(), term, full) {
                    Ok(rows) => redrew_bar = full || rows > 0,
                    Err(e) => draw_error = Some(format!("Draw: {e:?}")),
                }
            }
        }
        if let Some(msg) = draw_error {
            return self.leave_pane(hal, pane_clone, &msg, false).await;
        }
        if redrew_bar {
            self.draw_term_status_bar(hal, &pane_clone);
            self.need_full_redraw = false;
            self.ime_bar_dirty = false;
            let now = hal.now_us();
            let pause = (now - draw_start).min(LIVE_DRAW_PAUSE_MAX_US);
            self.next_live_draw_us = now + pause;
        }
        if self.ime_bar_dirty && !redrew_bar {
            self.draw_term_status_bar(hal, &pane_clone);
            self.ime_bar_dirty = false;
        }

        true
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::psram::PICOCALC_PSRAM_BYTES;
    use crate::renderer::STATUS_BAR_Y;
    use crate::selftest::{Board, BoardPsram};
    use alloc::collections::VecDeque;
    use core::fmt::Write;
    use pico_rex_vt::{Test, test_list};

    pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
        scrollback_holds_the_newest_lines_of_any_history,
        scrollback_opens_with_only_the_newest_text,
        scrollback_segments_may_start_inside_a_character,
        output_bursts_are_drawn_in_few_frames_and_up_to_the_end,
        lost_output_is_replaced_by_a_snapshot,
        heap_stays_within_budget,
    ];

    /// Keeps a hash of each strip's pixels, at its `y`. Each strip takes 1 ms.
    struct TestDisplay {
        clock_us: u64,
        strips: usize,
        pixels: Vec<u64>,
    }
    impl DisplaySink for TestDisplay {
        fn push_strip(&mut self, y: u16, _height: u16, rgb565: &[u16]) {
            self.pixels[y as usize] = rgb565.iter().fold(0, |hash, &pixel| {
                (hash ^ pixel as u64).wrapping_mul(0x100_0000_01B3)
            });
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
                let len = end - start - (end > start && last == b'\r') as usize;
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
        let mut blob = Blob {
            psram: board.psram(PICOCALC_PSRAM_BYTES),
            len: 0,
        };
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
    struct BlobHal {
        blob: Blob,
        psram: BoardPsram,
        display: TestDisplay,
        output: VecDeque<Vec<u8>>,
        /// Report `DataPoll::Lost` until the stream is opened, which then sends this.
        snapshot_after_loss: Option<Vec<u8>>,
        /// `(requested offset, starts on a character boundary)` per `blob_read`.
        reads: Vec<(usize, bool)>,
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
            Vec::new()
        }
        fn now_us(&self) -> u64 {
            self.display.clock_us
        }
        async fn poll_key(&mut self) -> Option<Key> {
            None
        }
        async fn control_rpc_raw(
            &mut self,
            _server_id: &str,
            method: &str,
            payload: &Value,
        ) -> Result<Value, ()> {
            let max_bytes = payload["args"]["max_bytes"].as_u64().unwrap_or(0) as usize;
            match method {
                "com.superlogical.terminal.modes" => Ok(serde_json::json!({"screen": "primary"})),
                "com.superlogical.terminal.format" => {
                    let (content, _) = self.read(0, max_bytes);
                    let total = self.blob.len;
                    Ok(serde_json::json!({"id": 1, "content": content, "total": total}))
                }
                "com.superlogical.terminal.blob_read" => {
                    let offset = payload["args"]["offset"].as_u64().unwrap() as usize;
                    self.reads.push((offset, self.blob.is_char_boundary(offset)));
                    let (data, eof) = self.read(offset, max_bytes);
                    Ok(serde_json::json!({"data": data, "eof": eof}))
                }
                "data.connect" => Ok(serde_json::json!({"ticket": "t", "expires_in_ms": 1000})),
                _ => Err(()),
            }
        }
        async fn poll_control_events(&mut self) -> Vec<String> {
            Vec::new()
        }
        async fn open_data_stream(&mut self, _server_id: &str, _ticket: &str) -> Result<(), ()> {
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
            if self.snapshot_after_loss.is_some() {
                return Ok(DataPoll::Lost);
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

    type TestApp = PicoRexApp<crate::ime::SliceDictSource>;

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
            focused: true,
        }
    }

    fn test_app() -> TestApp {
        let ime = PinyinIme::new_builtin(crate::ime::UserDb::new(16));
        PicoRexApp::new(ime, AppConfig::default()).unwrap()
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
        }
    }

    fn open(blob: Blob) -> (BlobHal, Option<PsramScrollback>) {
        let mut hal = test_hal(blob);
        hal.psram.write(SCROLLBACK_PSRAM_BASE - 4, b"LIVE");
        hal.psram.write(SCROLLBACK_PSRAM_BASE + 1024 * 1024, b"DICT");
        let mut app = test_app();
        let sb = block_on(app.open_scrollback(&mut hal, &test_pane())).unwrap();
        (hal, sb)
    }

    fn load_all(hal: &mut BlobHal, sb: &mut PsramScrollback) {
        while !sb.complete {
            block_on(TestApp::load_older_scrollback(hal, &test_pane(), sb)).unwrap();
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
        assert_eq!(sb.top_line, sb.max_top_line() - SCROLLBACK_PAGE_STEP);
        let label = sb.position_label();
        assert!(label.starts_with(&format!("-{SCROLLBACK_PAGE_STEP}/")), "{label}");

        // Loading older text leaves the view where it is.
        let before = sb.read_visible_lines(&mut hal.psram);
        load_all(&mut hal, &mut sb);
        assert_eq!(sb.read_visible_lines(&mut hal.psram), before);
        let last = 4096 - SCROLLBACK_PAGE_STEP;
        let first = last + 1 - TERM_ROWS as usize;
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
            misaligned += assert_holds_newest_lines(blob(board, text.chain([String::from("x").repeat(pad)])));
        }
        assert!(misaligned > 0, "test must cover reads that start inside a character");
    }

    fn output_bursts_are_drawn_in_few_frames_and_up_to_the_end(board: &Board) {
        let mut app = test_app();
        app.mode = AppMode::Terminal {
            pane: test_pane(),
            assembler: None,
            term: Some(Terminal::new(TERM_COLS, TERM_ROWS).unwrap()),
            scrollback: None,
            loading_idle_ticks: 0,
            sync_skipped_bytes: 0,
        };
        let mut hal = test_hal(blob(board, [""]));
        let mut step = |hal: &mut BlobHal, full: bool| {
            app.need_full_redraw |= full;
            let before = hal.display.strips;
            assert!(block_on(app.step(hal)));
            hal.display.strips - before
        };
        let frame = step(&mut hal, true);
        assert_eq!(frame, TERM_ROWS as usize + 1);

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
        let screen = |hal: &BlobHal| hal.display.pixels[..STATUS_BAR_Y].to_vec();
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

    fn lost_output_is_replaced_by_a_snapshot(board: &Board) {
        let live = |text: &str| {
            let mut term = Terminal::new(TERM_COLS, TERM_ROWS).unwrap();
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
        let sb = block_on(app.open_scrollback(&mut hal, &test_pane())).unwrap();
        assert!(sb.is_some());
        app.mode = AppMode::Terminal {
            pane: test_pane(),
            assembler: None,
            term: Some(live("old")),
            scrollback: sb,
            loading_idle_ticks: 0,
            sync_skipped_bytes: 0,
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

    /// Most of the firmware's 384 KiB heap that a pane may take. Each server connection needs
    /// about 24 KiB of the rest.
    const PANE_HEAP_BUDGET: usize = 192 * 1024;

    /// Of a computer: 200 rows of history and the alternate screen, colored like `colored` below.
    const BOTH_SCREENS: &[u8] = include_bytes!("../assets/selftest/both-screens.snap");

    fn heap_stays_within_budget(board: &Board) {
        // Each line changes color ten times, like highlighted code.
        let word = |i: usize| format!("\x1b[38;5;{};48;5;{}mword123", i % 256, i % 251);
        let line = |y: usize| (0..10).map(|x| word(x * 11 + y * 7)).collect::<String>() + "\x1b[0m\r\n";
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
            scrollback: None,
            loading_idle_ticks: 0,
            sync_skipped_bytes: 0,
        };
        let mut feed = |app: &mut TestApp, bytes: &[u8]| {
            hal.output.push_back(bytes.to_vec());
            assert!(block_on(app.step(&mut hal)));
            if let AppMode::Picker { status } = &app.mode {
                panic!("left the pane: {status}");
            }
        };
        for chunk in BOTH_SCREENS.chunks(4096) {
            feed(&mut app, chunk);
        }
        assert!(matches!(app.mode, AppMode::Terminal { assembler: None, term: Some(_), .. }));
        let opened = used();
        (0..60).for_each(|y| feed(&mut app, line(y).as_bytes()));
        feed(&mut app, b"\x1b[?1049l");
        (0..60).for_each(|y| feed(&mut app, line(y).as_bytes()));
        let live = used();
        let mut sb = block_on(app.open_scrollback(&mut hal, &test_pane())).unwrap().unwrap();
        while !sb.complete {
            block_on(TestApp::load_older_scrollback(&mut hal, &test_pane(), &mut sb)).unwrap();
        }
        let peak = used();

        assert!(
            peak <= PANE_HEAP_BUDGET,
            "{PANE_HEAP_BUDGET} bytes of heap allowed: {opened} opening a pane, {live} with output, {peak} with scrollback"
        );
    }
}
