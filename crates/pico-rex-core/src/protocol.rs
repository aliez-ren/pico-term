//! Rex control (`rex.control.v1`) and terminal data (`rex.data.terminal.v1`)
//! wire protocol codecs, `#![no_std]` + `alloc`.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::ThemeMode;

pub const CONTROL_PATH: &str = "/api/control";
pub const CONTROL_SUBPROTOCOL: &str = "rex.control.v1";

pub const DATA_PATH: &str = "/api/data";
pub const DATA_SUBPROTOCOL: &str = "rex.data.terminal.v1";

pub const TERMINAL_CREATOR: &str = "com.superlogical.terminal";
pub const TERMINAL_SHELL_FLAVOR: &str = "com.superlogical.terminal.shell";
pub const TERMINAL_DATA_REF: &str = "terminal";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    Json,
    InvalidTicket,
    Rejected(u8),
    InvalidWelcome,
}

#[derive(Serialize)]
struct ControlHello<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    api_revision: u32,
    api_min_revision: u32,
    client: ControlClientInfo<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reconnect_token: Option<&'a str>,
}

#[derive(Serialize)]
struct ControlClientInfo<'a> {
    kind: &'static str,
    platform: &'a str,
    name: &'a str,
    version: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<&'a str>,
}

#[derive(Serialize)]
struct ControlRequest<'a, P> {
    #[serde(rename = "type")]
    kind: &'static str,
    id: &'a str,
    method: &'a str,
    payload: &'a P,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ControlWelcome {
    pub protocol: String,
    pub limits: ControlLimits,
    #[serde(default)]
    pub api_revision: u32,
    #[serde(default)]
    pub client: Option<WelcomeClient>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct ControlLimits {
    pub max_message_bytes: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WelcomeClient {
    pub id: String,
    pub reconnect_token: String,
    #[serde(default)]
    pub resumed: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WireError {
    pub code: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub status: u16,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlIncoming {
    Welcome(ControlWelcome),
    Response {
        id: String,
        #[serde(default)]
        seq: u64,
        #[serde(default)]
        payload: Option<Value>,
        #[serde(default)]
        error: Option<WireError>,
    },
    Event {
        seq: u64,
        payload: Value,
    },
    #[serde(other)]
    Unknown,
}

/// Encodes the initial `rex.control.v1` HELLO frame.
#[expect(clippy::missing_panics_doc, reason = "strings and numbers always serialize")]
#[must_use]
pub fn encode_control_hello(
    platform: &str,
    label: Option<&str>,
    reconnect_token: Option<&str>,
) -> String {
    let msg = ControlHello {
        kind: "hello",
        api_revision: 31,
        api_min_revision: 0,
        client: ControlClientInfo {
            kind: "app",
            platform,
            name: "pico-rex",
            version: env!("CARGO_PKG_VERSION"),
            label,
        },
        reconnect_token,
    };
    serde_json::to_string(&msg).expect("hello serialization cannot fail")
}

/// Encodes a `rex.control.v1` JSON RPC request frame.
pub fn encode_control_request<P: Serialize>(
    id: u64,
    method: &str,
    payload: &P,
) -> Result<(String, String), ProtocolError> {
    let id_str = format!("{id}");
    let req = ControlRequest {
        kind: "request",
        id: &id_str,
        method,
        payload,
    };
    let text = serde_json::to_string(&req).map_err(|_| ProtocolError::Json)?;
    Ok((id_str, text))
}

pub fn decode_control_incoming(text: &str) -> Result<ControlIncoming, ProtocolError> {
    serde_json::from_str(text).map_err(|_| ProtocolError::Json)
}

#[derive(Serialize)]
pub struct BootstrapPayload<'a> {
    pub event_scope: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attach_session_ids: Option<Vec<&'a str>>,
}

#[derive(Serialize)]
pub struct EmptyPayload {}

#[derive(Serialize)]
pub struct SessionAttachPayload<'a> {
    pub session_id: &'a str,
}

#[derive(Serialize)]
pub struct SessionOwnBlockPayload<'a> {
    pub session_id: &'a str,
    pub block_ids: [&'a str; 1],
    pub mode: &'a str,
}

#[derive(Serialize)]
pub struct SessionDisownBlockPayload<'a> {
    pub session_id: &'a str,
    pub block_ids: [&'a str; 1],
}

#[derive(Serialize)]
pub struct BlockSpec<'a> {
    pub flavor: &'a str,
}

#[derive(Serialize)]
pub struct LayoutNodeSpec<'a> {
    pub block: BlockSpec<'a>,
}

#[derive(Serialize)]
pub struct InitialWindowSpec<'a> {
    pub layout: LayoutNodeSpec<'a>,
}

#[derive(Serialize)]
pub struct SessionCreatePayload<'a> {
    pub initial_windows: [InitialWindowSpec<'a>; 1],
}

#[must_use]
pub fn session_create_shell_payload() -> SessionCreatePayload<'static> {
    SessionCreatePayload {
        initial_windows: [InitialWindowSpec {
            layout: LayoutNodeSpec {
                block: BlockSpec {
                    flavor: TERMINAL_SHELL_FLAVOR,
                },
            },
        }],
    }
}

#[derive(Serialize)]
pub struct DataConnectPayload<'a> {
    pub session_id: &'a str,
    pub block_id: &'a str,
    pub data_ref_id: &'a str,
    pub subprotocol: &'a str,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DataConnectResponse {
    pub ticket: String,
    pub expires_in_ms: u32,
}

#[derive(Serialize)]
pub struct TerminalWritePayload<'a> {
    pub session_id: &'a str,
    pub block_id: &'a str,
    pub args: TerminalWriteArgs<'a>,
}

#[derive(Serialize)]
pub struct TerminalWriteArgs<'a> {
    pub data: &'a str,
}

#[derive(Serialize)]
pub struct TerminalResizePayload<'a> {
    pub session_id: &'a str,
    pub block_id: &'a str,
    pub args: TerminalResizeArgs,
}

#[derive(Serialize)]
pub struct TerminalResizeArgs {
    pub columns: u16,
    pub rows: u16,
    pub cell_width_px: u16,
    pub cell_height_px: u16,
}

#[derive(Serialize)]
pub struct TerminalSetThemePayload<'a> {
    pub session_id: &'a str,
    pub block_id: &'a str,
    pub args: TerminalSetThemeArgs,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct TerminalSetThemeArgs {
    pub background: &'static str,
    pub foreground: &'static str,
    pub cursor: &'static str,
    pub scheme: &'static str,
    pub palette: [&'static str; 16],
}

impl TerminalSetThemeArgs {
    #[must_use]
    pub const fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self {
                background: "#0e1118",
                foreground: "#dce4f0",
                cursor: "#78dcaf",
                scheme: "dark",
                palette: [
                    "0=#181c24",
                    "1=#e06060",
                    "2=#6ed782",
                    "3=#ebc35f",
                    "4=#69a5f5",
                    "5=#cd87eb",
                    "6=#5fd2dc",
                    "7=#d7deea",
                    "8=#738094",
                    "9=#ff8080",
                    "10=#91f2a5",
                    "11=#ffe182",
                    "12=#8cc3ff",
                    "13=#e8a5ff",
                    "14=#87eef8",
                    "15=#fafcff",
                ],
            },
            ThemeMode::Light => Self {
                background: "#f8fafc",
                foreground: "#18202e",
                cursor: "#2563cd",
                scheme: "light",
                palette: [
                    "0=#24292f",
                    "1=#cf222e",
                    "2=#116329",
                    "3=#9a6700",
                    "4=#0969da",
                    "5=#8250df",
                    "6=#1b7c83",
                    "7=#6e7781",
                    "8=#57606a",
                    "9=#a40e26",
                    "10=#1a7f37",
                    "11=#7d4e00",
                    "12=#218bff",
                    "13=#a475f9",
                    "14=#3192aa",
                    "15=#8c959f",
                ],
            },
        }
    }
}

#[derive(Serialize)]
pub struct SwitchAppearanceArgs {
    pub mode: &'static str,
}

#[derive(Serialize)]
pub struct ClientPerformPayload<'a, A: Serialize> {
    pub client_id: &'a str,
    pub action: &'a str,
    pub args: A,
    pub timeout_ms: u32,
}

/// Notification emitted by a Rex terminal block (`desktop_notification` via OSC 9/777/99,
/// or `program_status_changed` via OSC 7501 reaching `done` / `blocked` / `error`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RexNotification {
    pub server_id: String,
    pub session_id: String,
    pub block_id: String,
    pub summary: String,
}

fn truncate_summary(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        if ch == '\r' || ch == '\n' || ch == '\t' {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    out.trim().to_string()
}

/// What to tell the user about a program that reported its status with OSC 7501. Nothing unless
/// it is done or needs them.
#[must_use]
pub fn status_summary(state: &str, kind: &str, title: &str, msg: &str) -> Option<String> {
    if !matches!(state, "done" | "blocked" | "error") {
        return None;
    }
    let (kind, title, msg) = (kind.trim(), title.trim(), msg.trim());
    Some(if !msg.is_empty() {
        truncate_summary(msg, 40)
    } else if !title.is_empty() {
        truncate_summary(title, 40)
    } else {
        String::from(match (state, kind) {
            ("blocked", "permission") => "Permission",
            ("blocked", "question") => "Question",
            ("blocked", "auth") => "Auth",
            ("blocked", _) => "Waiting",
            ("error", _) => "Error",
            _ => "Done",
        })
    })
}

/// Parses a `rex.control.v1` `ControlIncoming::Event.payload` for terminal completion /
/// attention notifications (`desktop_notification` or `program_status_changed` with
/// state `done`, `blocked`, or `error`).
#[must_use]
pub fn parse_rex_notification(server_id: &str, event_payload: &Value) -> Option<RexNotification> {
    let ev_type = event_payload.get("type").and_then(|v| v.as_str())?;
    let (session_id, block_ev) = if ev_type == "session_event" {
        let sp = event_payload.get("payload")?;
        let sid = sp.get("session_id").and_then(|v| v.as_str()).unwrap_or("");
        (sid, sp.get("event")?)
    } else if ev_type == "block_event" {
        ("", event_payload)
    } else {
        return None;
    };

    if block_ev.get("type").and_then(|v| v.as_str()) != Some("block_event") {
        return None;
    }
    let bp = block_ev.get("payload")?;
    let block_id = bp.get("block_id").and_then(|v| v.as_str())?;
    let name = bp.get("name").and_then(|v| v.as_str())?;
    let inner = bp.get("payload");

    let summary = match name {
        "desktop_notification" => {
            let title = inner
                .and_then(|p| p.get("title"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let body = inner
                .and_then(|p| p.get("body"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if !body.is_empty() {
                truncate_summary(body, 40)
            } else if !title.is_empty() {
                truncate_summary(title, 40)
            } else {
                String::from("Done")
            }
        }
        "program_status_changed" => {
            let inner = inner?;
            if inner.get("reason").and_then(|v| v.as_str()) == Some("clear") {
                return None;
            }
            let rec = inner.get("record")?;
            let text = |key| rec.get(key).and_then(|v| v.as_str()).unwrap_or("");
            status_summary(text("state"), text("kind"), text("title"), text("msg"))?
        }
        _ => return None,
    };

    Some(RexNotification {
        server_id: server_id.to_string(),
        session_id: session_id.to_string(),
        block_id: block_id.to_string(),
        summary,
    })
}

/// Extracts connected non-`pico-rex` Rex app client IDs from a `client.list` response
/// so appearance changes (`client.appearance.switch_mode`) can be synced to desktop/mobile Rex apps.
#[must_use]
pub fn parse_other_app_client_ids(val: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(arr) = val.get("clients").and_then(|v| v.as_array()) else {
        return out;
    };
    for client in arr {
        let state = client
            .get("connection_state")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if state != "connected" {
            continue;
        }
        let Some(info) = client.get("info") else {
            continue;
        };
        let kind = info.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        let name = info.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if kind != "app" || name == "pico-rex" {
            continue;
        }
        if let Some(id) = client.get("client_id").and_then(|v| v.as_str()) {
            out.push(id.to_string());
        }
    }
    out
}

#[derive(Serialize)]
pub struct TerminalModesPayload<'a> {
    pub session_id: &'a str,
    pub block_id: &'a str,
    pub args: EmptyPayload,
}

#[derive(Serialize)]
pub struct TerminalTitlePayload<'a> {
    pub session_id: &'a str,
    pub block_id: &'a str,
    pub args: EmptyPayload,
}

#[derive(Serialize)]
pub struct TerminalProcessPayload<'a> {
    pub session_id: &'a str,
    pub block_id: &'a str,
    pub args: EmptyPayload,
}

/// Extracted metadata from `com.superlogical.terminal.title` and `com.superlogical.terminal.process`.
#[derive(Debug, Clone, Default)]
pub struct TerminalBlockMeta {
    pub osc_title: String,
    pub title_owner_pid: Option<u32>,
    pub fg_name: String,
    pub fg_pid: Option<u32>,
    pub cwd: String,
}

pub fn parse_terminal_title_resp(val: &Value, meta: &mut TerminalBlockMeta) {
    if let Some(t) = val.get("title").and_then(|v| v.as_str()) {
        meta.osc_title = t.trim().to_string();
    }
    meta.title_owner_pid = val
        .get("owner")
        .and_then(|o| o.get("pid"))
        .and_then(serde_json::Value::as_u64)
        .map(|p| p as u32);
}

pub fn parse_terminal_process_resp(val: &Value, meta: &mut TerminalBlockMeta) {
    let home = val.get("home").and_then(|v| v.as_str()).unwrap_or("");
    if let Some(fg) = val.get("foreground") {
        if let Some(name) = fg.get("name").and_then(|v| v.as_str()) {
            meta.fg_name = name.trim().to_string();
        }
        meta.fg_pid = fg
            .get("pid")
            .and_then(serde_json::Value::as_u64)
            .map(|p| p as u32);
        if let Some(cwd) = fg.get("cwd").and_then(|v| v.as_str()) {
            meta.cwd = shorten_home(cwd, home);
        }
    }
}

fn shorten_home(path: &str, home: &str) -> String {
    if !home.is_empty() && path.starts_with(home) {
        let rest = &path[home.len()..];
        if rest.is_empty() {
            return String::from("~");
        }
        if rest.starts_with('/') {
            return format!("~{rest}");
        }
    }
    path.to_string()
}

/// Returns true if `window.label` is Rex's auto-generated placeholder `"Window <id_suffix>"`.
fn is_default_window_label(window_id: &str, label: &str) -> bool {
    let raw = window_id.rsplit(':').next().unwrap_or(window_id);
    if let Some(rest) = label.strip_prefix("Window ")
        && rest.len() == 8
        && raw.ends_with(rest)
    {
        return true;
    }
    label.is_empty() || label == window_id
}

/// Formats a human-friendly pane title from its Rex block label + live OSC title + foreground process.
#[must_use]
pub fn format_pane_display_title(raw_label: &str, meta: &TerminalBlockMeta) -> String {
    let custom_label = !raw_label.is_empty() && raw_label != "shell";
    if custom_label {
        return raw_label.to_string();
    }

    let fg = meta.fg_name.trim();
    let osc = meta.osc_title.trim();
    let fg_set_title = meta.fg_pid.is_some() && meta.fg_pid == meta.title_owner_pid;

    if !osc.is_empty() && fg_set_title {
        // Foreground process itself set the OSC title (e.g. `claude`, `vim foo.rs`, or `zsh` -> `~/Projects/pico-rex`)
        if !fg.is_empty() && !osc.contains(fg) && (osc.starts_with('~') || osc.starts_with('/')) {
            return format!("{fg} · {osc}");
        }
        return osc.to_string();
    }

    if !fg.is_empty() {
        let ctx = if !osc.is_empty() {
            osc
        } else if !meta.cwd.is_empty() {
            meta.cwd.as_str()
        } else {
            ""
        };
        if !ctx.is_empty() && !ctx.contains(fg) {
            return format!("{fg} · {ctx}");
        }
        return fg.to_string();
    }

    if !osc.is_empty() {
        return osc.to_string();
    }
    if !meta.cwd.is_empty() {
        return meta.cwd.clone();
    }
    if raw_label.is_empty() {
        String::from("shell")
    } else {
        raw_label.to_string()
    }
}

/// Applies derived tab/window titles for windows that still have Rex's auto-generated
/// `"Window <hex8>"` label, using the window's focused (or first) terminal block title.
pub fn refresh_window_titles(session: &mut SessionNode) {
    for win in &mut session.windows {
        if !is_default_window_label(&win.window_id, &win.label) {
            continue;
        }
        let focused_title = win
            .layers
            .iter()
            .flat_map(|l| l.blocks.iter())
            .find(|b| b.is_terminal && b.focused && !b.title.is_empty() && b.title != "shell")
            .or_else(|| {
                win.layers
                    .iter()
                    .flat_map(|l| l.blocks.iter())
                    .find(|b| b.is_terminal && !b.title.is_empty() && b.title != "shell")
            })
            .map(|b| b.title.clone());
        if let Some(t) = focused_title {
            win.label = t;
        }
    }
}

/// Returns true if `com.superlogical.terminal.modes` reports the alternate screen
/// (e.g. `vim`, `less`, `htop`, full-screen TUI apps).
#[must_use]
pub fn is_alternate_screen(modes_resp: &Value) -> bool {
    modes_resp
        .get("screen")
        .and_then(|v| v.as_str())
        .is_some_and(|s| s == "alternate")
}

#[derive(Serialize)]
pub struct TerminalFormatPayload<'a> {
    pub session_id: &'a str,
    pub block_id: &'a str,
    pub args: TerminalFormatArgs<'a>,
}

#[derive(Serialize)]
pub struct TerminalFormatArgs<'a> {
    pub format: &'a str,
    pub max_bytes: u32,
    pub trim: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TerminalFormatResponse {
    pub content: String,
    #[serde(default)]
    pub eof: Option<bool>,
    #[serde(default)]
    pub id: Option<u64>,
    #[serde(default)]
    pub total: Option<usize>,
}

#[derive(Serialize)]
pub struct TerminalBlobReadPayload<'a> {
    pub session_id: &'a str,
    pub block_id: &'a str,
    pub args: TerminalBlobReadArgs,
}

#[derive(Serialize)]
pub struct TerminalBlobReadArgs {
    pub id: u64,
    pub offset: usize,
    pub max_bytes: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TerminalBlobReadResponse {
    pub data: String,
    #[serde(default)]
    pub eof: bool,
    #[serde(default)]
    pub total: usize,
}

/// Flattened pane item shown in the PicoCalc session/pane picker UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneEntry {
    pub server_id: String,
    pub session_id: String,
    pub session_label: String,
    pub window_id: String,
    pub window_label: String,
    pub block_id: String,
    pub creator_name: String,
    pub title: String,
    pub focused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub session_id: String,
    pub label: String,
}

/// Full hierarchical Rex session model (`Session -> Window/Tab -> Layer -> Split/Block`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionNode {
    pub session_id: String,
    pub label: String,
    pub active_window_id: Option<String>,
    pub windows: Vec<WindowNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowNode {
    /// Empty where the server has no tabs: the panes then come right below the session.
    pub window_id: String,
    pub label: String,
    pub active: bool,
    pub focused_block_id: Option<String>,
    pub layers: Vec<LayerNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerNode {
    pub layer_id: String,
    pub kind: String,
    pub layout: Option<LayoutTree>,
    pub blocks: Vec<BlockNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutTree {
    Leaf {
        block_id: String,
    },
    Split {
        split_id: String,
        horizontal: bool,
        before: Box<LayoutTree>,
        after: Box<LayoutTree>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockNode {
    pub block_id: String,
    pub title: String,
    pub creator_name: String,
    pub flavor: String,
    pub focused: bool,
    pub is_terminal: bool,
}

/// Connection state of one managed Rex server in the multi-server tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerConnState {
    Connected,
    Connecting,
    Disconnected,
    Error(String),
}

/// One Rex server node (connected, connecting, disconnected, or failed) rendered at `depth = 0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerNode {
    pub server_id: String,
    pub label: String,
    pub config_idx: Option<usize>,
    pub state: ServerConnState,
    pub sessions: Vec<SessionNode>,
}

impl ServerNode {
    pub fn pane_count(&self) -> usize {
        self.sessions.iter().map(SessionNode::pane_count).sum()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerRowKind {
    Server {
        server_id: String,
        state: ServerConnState,
        config_idx: Option<usize>,
        session_count: usize,
        pane_count: usize,
    },
    Session {
        server_id: String,
        session_id: String,
        tab_count: usize,
        pane_count: usize,
    },
    Tab {
        window_id: String,
        active: bool,
        pane_count: usize,
    },
    Layer {
        layer_id: String,
        kind: String,
    },
    Split {
        split_id: String,
        horizontal: bool,
    },
    Pane(PaneEntry),
    Block {
        block_id: String,
        creator_short: String,
    },
    NewShell {
        server_id: String,
    },
}

/// One visible 8px row in the hierarchical tree picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerRow {
    pub id: String,
    pub parent_idx: Option<usize>,
    /// For each ancestor depth (0..depth-1): `true` draws `│`, `false` draws blank.
    pub ancestor_cont: Vec<bool>,
    pub depth: usize,
    pub is_last: bool,
    pub has_children: bool,
    pub collapsed: bool,
    pub label: String,
    pub badge: String,
    pub kind: PickerRowKind,
}

impl SessionNode {
    pub fn pane_count(&self) -> usize {
        self.windows.iter().map(WindowNode::pane_count).sum()
    }
}

impl WindowNode {
    #[must_use]
    pub fn pane_count(&self) -> usize {
        self.layers
            .iter()
            .flat_map(|l| l.blocks.iter())
            .filter(|b| b.is_terminal)
            .count()
    }
}

fn short_id_suffix(id: &str) -> &str {
    let raw = id.rsplit(':').next().unwrap_or(id);
    if raw.len() > 4 {
        &raw[raw.len() - 4..]
    } else {
        raw
    }
}

fn short_creator_name(creator: &str) -> String {
    creator
        .rsplit('.')
        .next()
        .unwrap_or(creator)
        .to_string()
}

fn parse_layout_tree(value: &Value) -> Option<LayoutTree> {
    if let Some(block_id) = value.get("block_id").and_then(|v| v.as_str()) {
        return Some(LayoutTree::Leaf {
            block_id: block_id.to_string(),
        });
    }
    if let Some(split) = value.get("split") {
        let split_id = split
            .get("split_id")
            .and_then(|v| v.as_str())
            .unwrap_or("split")
            .to_string();
        let horizontal = split.get("direction").and_then(|v| v.as_str()) != Some("vertical");
        let before = parse_layout_tree(split.get("before")?)?;
        let after = parse_layout_tree(split.get("after")?)?;
        return Some(LayoutTree::Split {
            split_id,
            horizontal,
            before: Box::new(before),
            after: Box::new(after),
        });
    }
    None
}

/// Parses a `session.view` or `session.attach` (`{"view": ...}`) JSON object into
/// a full hierarchical `SessionNode` (Sessions -> Tabs/Windows -> Layers -> Splits -> Blocks/Panes).
pub fn parse_session_view(value: &Value) -> Option<SessionNode> {
    let view = value.get("view").unwrap_or(value);
    let session_id = view.get("session_id").and_then(|v| v.as_str())?.to_string();
    let label = view
        .get("label")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&session_id)
        .to_string();
    let active_window_id = view
        .get("active_window_id")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);

    let mut windows = Vec::new();
    if let Some(win_arr) = view.get("windows").and_then(|v| v.as_array()) {
        for win in win_arr {
            let Some(window_id) = win.get("window_id").and_then(|v| v.as_str()) else {
                continue;
            };
            let window_label = win
                .get("label")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(window_id)
                .to_string();
            let focused_block_id = win
                .get("focused_block_id")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);

            let mut layers = Vec::new();
            if let Some(layer_arr) = win.get("layers").and_then(|v| v.as_array()) {
                for (li, layer) in layer_arr.iter().enumerate() {
                    let layer_id = layer
                        .get("layer_id")
                        .and_then(|v| v.as_str())
                        .map_or_else(|| format!("{window_id}:layer:{li}"), ToString::to_string);
                    let kind = layer
                        .get("kind")
                        .and_then(|v| v.as_str())
                        .unwrap_or("tiled")
                        .to_string();
                    let layout = layer.get("layout").and_then(parse_layout_tree);

                    let mut blocks = Vec::new();
                    if let Some(block_arr) = layer.get("blocks").and_then(|v| v.as_array()) {
                        for block in block_arr {
                            let Some(block_id) = block.get("block_id").and_then(|v| v.as_str())
                            else {
                                continue;
                            };
                            let creator_name = block
                                .get("creator_name")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_string();
                            let flavor = block
                                .get("flavor")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_string();
                            let title = block
                                .get("title")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                                .or_else(|| {
                                    block
                                        .get("label")
                                        .and_then(|v| v.as_str())
                                        .filter(|s| !s.is_empty())
                                })
                                .unwrap_or(&window_label)
                                .to_string();
                            blocks.push(BlockNode {
                                block_id: block_id.to_string(),
                                title,
                                is_terminal: creator_name == TERMINAL_CREATOR,
                                creator_name,
                                flavor,
                                focused: focused_block_id.as_deref() == Some(block_id),
                            });
                        }
                    }

                    layers.push(LayerNode {
                        layer_id,
                        kind,
                        layout,
                        blocks,
                    });
                }
            }

            windows.push(WindowNode {
                active: active_window_id.as_deref() == Some(window_id),
                window_id: window_id.to_string(),
                label: window_label,
                focused_block_id,
                layers,
            });
        }
    }

    Some(SessionNode {
        session_id,
        label,
        active_window_id,
        windows,
    })
}

fn scoped_row_id(server_id: &str, local_id: &str) -> String {
    format!("{server_id}/{local_id}")
}

#[allow(clippy::too_many_arguments)]
fn push_block_row(
    out: &mut Vec<PickerRow>,
    server_id: &str,
    session: &SessionNode,
    win: &WindowNode,
    block: &BlockNode,
    parent_idx: usize,
    ancestor_cont: &[bool],
    depth: usize,
    is_last: bool,
    hotkey_index: Option<usize>,
) {
    let suffix = short_id_suffix(&block.block_id);
    let row_id = scoped_row_id(server_id, &block.block_id);
    if block.is_terminal {
        let pane = PaneEntry {
            server_id: server_id.to_string(),
            session_id: session.session_id.clone(),
            session_label: session.label.clone(),
            window_id: win.window_id.clone(),
            window_label: win.label.clone(),
            block_id: block.block_id.clone(),
            creator_name: block.creator_name.clone(),
            title: block.title.clone(),
            focused: block.focused,
        };
        let badge = match hotkey_index {
            Some(idx) if idx < 9 => format!("F{}", idx + 2),
            _ => suffix.to_string(),
        };
        out.push(PickerRow {
            id: row_id,
            parent_idx: Some(parent_idx),
            ancestor_cont: ancestor_cont.to_vec(),
            depth,
            is_last,
            has_children: false,
            collapsed: false,
            label: block.title.clone(),
            badge,
            kind: PickerRowKind::Pane(pane),
        });
    } else {
        let creator_short = short_creator_name(&block.creator_name);
        let badge = format!("{creator_short} {suffix}");
        out.push(PickerRow {
            id: row_id,
            parent_idx: Some(parent_idx),
            ancestor_cont: ancestor_cont.to_vec(),
            depth,
            is_last,
            has_children: false,
            collapsed: false,
            label: block.title.clone(),
            badge,
            kind: PickerRowKind::Block {
                block_id: block.block_id.clone(),
                creator_short,
            },
        });
    }
}

/// Collects all terminal panes across `sessions` for one server in deterministic tree order.
#[must_use]
pub fn collect_ordered_panes(server_id: &str, sessions: &[SessionNode]) -> Vec<PaneEntry> {
    fn walk_layout(
        out: &mut Vec<PaneEntry>,
        server_id: &str,
        session: &SessionNode,
        win: &WindowNode,
        layer: &LayerNode,
        node: &LayoutTree,
        visited: &mut Vec<String>,
    ) {
        match node {
            LayoutTree::Leaf { block_id } => {
                if let Some(block) = layer.blocks.iter().find(|b| b.block_id == *block_id) {
                    visited.push(block.block_id.clone());
                    if block.is_terminal {
                        out.push(PaneEntry {
                            server_id: server_id.to_string(),
                            session_id: session.session_id.clone(),
                            session_label: session.label.clone(),
                            window_id: win.window_id.clone(),
                            window_label: win.label.clone(),
                            block_id: block.block_id.clone(),
                            creator_name: block.creator_name.clone(),
                            title: block.title.clone(),
                            focused: block.focused,
                        });
                    }
                }
            }
            LayoutTree::Split { before, after, .. } => {
                walk_layout(out, server_id, session, win, layer, before, visited);
                walk_layout(out, server_id, session, win, layer, after, visited);
            }
        }
    }

    let mut out = Vec::new();
    for session in sessions {
        for win in &session.windows {
            for layer in &win.layers {
                let mut visited = Vec::new();
                if let Some(layout) = layer.layout.as_ref() {
                    walk_layout(&mut out, server_id, session, win, layer, layout, &mut visited);
                }
                for block in &layer.blocks {
                    if block.is_terminal && !visited.iter().any(|v| v == &block.block_id) {
                        out.push(PaneEntry {
                            server_id: server_id.to_string(),
                            session_id: session.session_id.clone(),
                            session_label: session.label.clone(),
                            window_id: win.window_id.clone(),
                            window_label: win.label.clone(),
                            block_id: block.block_id.clone(),
                            creator_name: block.creator_name.clone(),
                            title: block.title.clone(),
                            focused: block.focused,
                        });
                    }
                }
            }
        }
    }
    out
}

/// Collects all terminal panes across ALL connected servers in deterministic tree order
/// (matching the dynamic cross-server `F2..=F10` hotkey assignment: slot `i` -> `F(i + 2)`).
#[must_use]
pub fn collect_ordered_panes_multi(servers: &[ServerNode]) -> Vec<PaneEntry> {
    let mut out = Vec::new();
    for srv in servers {
        if srv.state == ServerConnState::Connected {
            out.extend(collect_ordered_panes(&srv.server_id, &srv.sessions));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn walk_layout_rows(
    out: &mut Vec<PickerRow>,
    server_id: &str,
    session: &SessionNode,
    win: &WindowNode,
    layer: &LayerNode,
    node: &LayoutTree,
    parent_idx: usize,
    ancestor_cont: &[bool],
    depth: usize,
    is_last: bool,
    collapsed_ids: &[String],
    visited_blocks: &mut Vec<String>,
    ordered_pane_ids: &[String],
) {
    match node {
        LayoutTree::Leaf { block_id } => {
            if let Some(block) = layer.blocks.iter().find(|b| b.block_id == *block_id) {
                visited_blocks.push(block.block_id.clone());
                let key = scoped_row_id(server_id, &block.block_id);
                let hk = ordered_pane_ids.iter().position(|id| id == &key);
                push_block_row(
                    out,
                    server_id,
                    session,
                    win,
                    block,
                    parent_idx,
                    ancestor_cont,
                    depth,
                    is_last,
                    hk,
                );
            }
        }
        LayoutTree::Split {
            split_id,
            horizontal,
            before,
            after,
        } => {
            let row_id = scoped_row_id(server_id, split_id);
            let collapsed = collapsed_ids.iter().any(|c| c == &row_id);
            let split_idx = out.len();
            let dir_label = if *horizontal { "H-split" } else { "V-split" };
            out.push(PickerRow {
                id: row_id,
                parent_idx: Some(parent_idx),
                ancestor_cont: ancestor_cont.to_vec(),
                depth,
                is_last,
                has_children: true,
                collapsed,
                label: dir_label.to_string(),
                badge: String::new(),
                kind: PickerRowKind::Split {
                    split_id: split_id.clone(),
                    horizontal: *horizontal,
                },
            });
            if !collapsed {
                let mut child_cont = ancestor_cont.to_vec();
                child_cont.push(!is_last);
                walk_layout_rows(
                    out,
                    server_id,
                    session,
                    win,
                    layer,
                    before,
                    split_idx,
                    &child_cont,
                    depth + 1,
                    false,
                    collapsed_ids,
                    visited_blocks,
                    ordered_pane_ids,
                );
                walk_layout_rows(
                    out,
                    server_id,
                    session,
                    win,
                    layer,
                    after,
                    split_idx,
                    &child_cont,
                    depth + 1,
                    true,
                    collapsed_ids,
                    visited_blocks,
                    ordered_pane_ids,
                );
            }
        }
    }
}

/// Builds the flat visible tree rows for the multi-server hierarchical
/// `Server -> Session -> Tab/Window -> Layer/Split -> Block/Pane` picker.
/// All connected servers can be expanded simultaneously.
#[must_use]
pub fn build_picker_rows(servers: &[ServerNode], collapsed_ids: &[String]) -> Vec<PickerRow> {
    let ordered_pane_ids: Vec<String> = collect_ordered_panes_multi(servers)
        .into_iter()
        .map(|p| scoped_row_id(&p.server_id, &p.block_id))
        .collect();
    let mut out = Vec::new();
    let srv_total = servers.len();

    for (si, srv) in servers.iter().enumerate() {
        let srv_last = si + 1 == srv_total;
        let is_connected = srv.state == ServerConnState::Connected;
        let srv_collapsed = is_connected && collapsed_ids.iter().any(|c| c == &srv.server_id);
        let srv_panes = srv.pane_count();
        let srv_badge = match &srv.state {
            ServerConnState::Connected => format!("{}s {}p", srv.sessions.len(), srv_panes),
            ServerConnState::Connecting => String::from("Connecting..."),
            ServerConnState::Disconnected => String::from("Connect"),
            ServerConnState::Error(_) => String::from("Retry"),
        };

        let srv_idx = out.len();
        out.push(PickerRow {
            id: srv.server_id.clone(),
            parent_idx: None,
            ancestor_cont: Vec::new(),
            depth: 0,
            is_last: srv_last,
            has_children: is_connected,
            collapsed: srv_collapsed,
            label: srv.label.clone(),
            badge: srv_badge,
            kind: PickerRowKind::Server {
                server_id: srv.server_id.clone(),
                state: srv.state.clone(),
                config_idx: srv.config_idx,
                session_count: srv.sessions.len(),
                pane_count: srv_panes,
            },
        });

        if !is_connected || srv_collapsed {
            continue;
        }

        let sid_prefix = srv.server_id.as_str();
        for session in &srv.sessions {
            // `+ New Shell Session` is always appended after sessions under each connected server.
            let s_last = false;
            let s_row_id = scoped_row_id(sid_prefix, &session.session_id);
            let s_collapsed = collapsed_ids.iter().any(|c| c == &s_row_id);
            let tab_count = session.windows.len();
            let pane_count = session.pane_count();
            let s_idx = out.len();
            out.push(PickerRow {
                id: s_row_id,
                parent_idx: Some(srv_idx),
                ancestor_cont: Vec::new(),
                depth: 1,
                is_last: s_last,
                has_children: !session.windows.is_empty(),
                collapsed: s_collapsed,
                label: session.label.clone(),
                badge: if session.windows.iter().all(|w| w.window_id.is_empty()) {
                    format!("{pane_count}p")
                } else {
                    format!("{tab_count}t {pane_count}p")
                },
                kind: PickerRowKind::Session {
                    server_id: srv.server_id.clone(),
                    session_id: session.session_id.clone(),
                    tab_count,
                    pane_count,
                },
            });
            if s_collapsed {
                continue;
            }

            let s_child_cont = alloc::vec![!s_last];
            let win_total = session.windows.len();
            for (wi, win) in session.windows.iter().enumerate() {
                let w_last = wi + 1 == win_total;
                let w_row_id = scoped_row_id(sid_prefix, &win.window_id);
                let w_collapsed = collapsed_ids.contains(&w_row_id);
                let w_has_children = win.layers.iter().any(|l| !l.blocks.is_empty());
                let w_panes = win.pane_count();
                let w_idx = out.len();
                let w_badge = if win.active {
                    format!("* {w_panes}p")
                } else {
                    format!("{w_panes}p")
                };
                let has_tab_row = !win.window_id.is_empty();
                if has_tab_row {
                    out.push(PickerRow {
                        id: w_row_id,
                        parent_idx: Some(s_idx),
                        ancestor_cont: s_child_cont.clone(),
                        depth: 2,
                        is_last: w_last,
                        has_children: w_has_children,
                        collapsed: w_collapsed,
                        label: win.label.clone(),
                        badge: w_badge,
                        kind: PickerRowKind::Tab {
                            window_id: win.window_id.clone(),
                            active: win.active,
                            pane_count: w_panes,
                        },
                    });
                }
                if w_collapsed {
                    continue;
                }

                let show_layer_nodes =
                    win.layers.len() > 1 || win.layers.iter().any(|l| l.kind != "tiled");
                let mut w_child_cont = s_child_cont.clone();
                if has_tab_row {
                    w_child_cont.push(!w_last);
                }
                let layer_total = win.layers.len();

                for (li, layer) in win.layers.iter().enumerate() {
                    let l_last = li + 1 == layer_total;
                    let (container_idx, container_cont, child_depth) = if show_layer_nodes {
                        let l_row_id = scoped_row_id(sid_prefix, &layer.layer_id);
                        let l_collapsed = collapsed_ids.iter().any(|c| c == &l_row_id);
                        let l_idx = out.len();
                        out.push(PickerRow {
                            id: l_row_id,
                            parent_idx: Some(w_idx),
                            ancestor_cont: w_child_cont.clone(),
                            depth: 3,
                            is_last: l_last,
                            has_children: !layer.blocks.is_empty(),
                            collapsed: l_collapsed,
                            label: layer.kind.clone(),
                            badge: format!("{}b", layer.blocks.len()),
                            kind: PickerRowKind::Layer {
                                layer_id: layer.layer_id.clone(),
                                kind: layer.kind.clone(),
                            },
                        });
                        if l_collapsed {
                            continue;
                        }
                        let mut next_cont = w_child_cont.clone();
                        next_cont.push(!l_last);
                        (l_idx, next_cont, 4usize)
                    } else if has_tab_row {
                        (w_idx, w_child_cont.clone(), 3usize)
                    } else {
                        (s_idx, w_child_cont.clone(), 2usize)
                    };

                    let mut visited = Vec::new();
                    if let Some(layout) = layer.layout.as_ref() {
                        let extra_after = layer
                            .blocks
                            .iter()
                            .any(|b| !layout_contains_block(layout, &b.block_id));
                        walk_layout_rows(
                            &mut out,
                            sid_prefix,
                            session,
                            win,
                            layer,
                            layout,
                            container_idx,
                            &container_cont,
                            child_depth,
                            !extra_after,
                            collapsed_ids,
                            &mut visited,
                            &ordered_pane_ids,
                        );
                    }

                    // Append any blocks not present in `layout` (e.g. unsplit or detached blocks),
                    // WITHOUT leaking children of collapsed splits.
                    let remaining: Vec<&BlockNode> = layer
                        .blocks
                        .iter()
                        .filter(|b| {
                            let in_layout = layer
                                .layout
                                .as_ref()
                                .is_some_and(|l| layout_contains_block(l, &b.block_id));
                            !in_layout && !visited.iter().any(|v| v == &b.block_id)
                        })
                        .collect();
                    let rem_len = remaining.len();
                    for (bi, block) in remaining.into_iter().enumerate() {
                        let key = scoped_row_id(sid_prefix, &block.block_id);
                        let hk = ordered_pane_ids.iter().position(|id| id == &key);
                        push_block_row(
                            &mut out,
                            sid_prefix,
                            session,
                            win,
                            block,
                            container_idx,
                            &container_cont,
                            child_depth,
                            bi + 1 == rem_len,
                            hk,
                        );
                    }
                }
            }
        }

        out.push(PickerRow {
            id: scoped_row_id(sid_prefix, "__new_shell__"),
            parent_idx: Some(srv_idx),
            ancestor_cont: Vec::new(),
            depth: 1,
            is_last: true,
            has_children: false,
            collapsed: false,
            label: String::from("+ New Shell Session"),
            badge: String::new(),
            kind: PickerRowKind::NewShell {
                server_id: srv.server_id.clone(),
            },
        });
    }

    out
}

fn layout_contains_block(node: &LayoutTree, block_id: &str) -> bool {
    match node {
        LayoutTree::Leaf { block_id: id } => id == block_id,
        LayoutTree::Split { before, after, .. } => {
            layout_contains_block(before, block_id) || layout_contains_block(after, block_id)
        }
    }
}

/// Finds the best initial row to select in the tree picker:
/// first focused terminal pane -> first terminal pane -> `+ New Shell Session` -> row 0.
#[must_use]
pub fn default_picker_selection(rows: &[PickerRow]) -> usize {
    if let Some(i) = rows
        .iter()
        .position(|r| matches!(&r.kind, PickerRowKind::Pane(p) if p.focused))
    {
        return i;
    }
    if let Some(i) = rows
        .iter()
        .position(|r| matches!(&r.kind, PickerRowKind::Pane(_)))
    {
        return i;
    }
    if let Some(i) = rows
        .iter()
        .position(|r| matches!(&r.kind, PickerRowKind::NewShell { .. }))
    {
        return i;
    }
    0
}

/// Shared `#![no_std]` interactive state for the multi-server hierarchical
/// `Server -> Session -> Tab/Window -> Layer/Split -> Block/Pane` picker.
pub struct TreePickerState {
    pub servers: Vec<ServerNode>,
    pub collapsed_ids: Vec<String>,
    pub rows: Vec<PickerRow>,
    pub ordered_panes: Vec<PaneEntry>,
    pub selected: usize,
}

impl Default for TreePickerState {
    fn default() -> Self {
        Self::new()
    }
}

impl TreePickerState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            servers: Vec::new(),
            collapsed_ids: Vec::new(),
            rows: Vec::new(),
            ordered_panes: Vec::new(),
            selected: 0,
        }
    }

    /// Synchronizes the ordered list of servers & their connection states while preserving
    /// already-fetched `sessions` for servers that remain `Connected`.
    pub fn sync_servers(
        &mut self,
        specs: Vec<(String, String, Option<usize>, ServerConnState)>,
        prefer_id: Option<&str>,
    ) {
        let old = core::mem::take(&mut self.servers);
        for (server_id, label, config_idx, state) in specs {
            let sessions = if state == ServerConnState::Connected {
                old.iter()
                    .find(|s| s.server_id == server_id)
                    .map_or_default(|s| s.sessions.clone())
            } else {
                Vec::new()
            };
            self.servers.push(ServerNode {
                server_id,
                label,
                config_idx,
                state,
                sessions,
            });
        }
        self.rebuild_rows(prefer_id);
    }

    /// Updates sessions for one connected server (`server_id`) and rebuilds visible rows.
    pub fn set_server_sessions(
        &mut self,
        server_id: &str,
        sessions: Vec<SessionNode>,
        prefer_pane: Option<(&str, &str)>,
    ) {
        let had_panes = !self.ordered_panes.is_empty();
        if let Some(srv) = self.servers.iter_mut().find(|s| s.server_id == server_id) {
            srv.sessions = sessions;
        }
        let prefer = prefer_pane.map(|(sid, bid)| scoped_row_id(sid, bid));
        if !had_panes && prefer.is_none() {
            self.ordered_panes = collect_ordered_panes_multi(&self.servers);
            self.rows = build_picker_rows(&self.servers, &self.collapsed_ids);
            self.selected = default_picker_selection(&self.rows);
        } else {
            self.rebuild_rows(prefer.as_deref());
        }
    }

    #[must_use]
    pub fn total_sessions(&self) -> usize {
        self.servers
            .iter()
            .filter(|s| s.state == ServerConnState::Connected)
            .map(|s| s.sessions.len())
            .sum()
    }

    #[must_use]
    pub fn total_panes(&self) -> usize {
        self.ordered_panes.len()
    }

    #[must_use]
    pub fn connected_server_count(&self) -> usize {
        self.servers
            .iter()
            .filter(|s| s.state == ServerConnState::Connected)
            .count()
    }

    /// Returns the `server_id` owning the currently selected row (or first connected server).
    #[must_use]
    pub fn selected_server_id(&self) -> Option<&str> {
        let mut idx = self.selected;
        while let Some(row) = self.rows.get(idx) {
            match &row.kind {
                PickerRowKind::Server { server_id, .. }
                | PickerRowKind::Session { server_id, .. }
                | PickerRowKind::NewShell { server_id } => return Some(server_id.as_str()),
                PickerRowKind::Pane(p) => return Some(p.server_id.as_str()),
                _ => {
                    if let Some(pidx) = row.parent_idx {
                        idx = pidx;
                    } else {
                        break;
                    }
                }
            }
        }
        self.servers
            .iter()
            .find(|s| s.state == ServerConnState::Connected)
            .map(|s| s.server_id.as_str())
    }

    /// Resolves dynamic hotkey `F2..=F10` (`f_num` in `2..=10`) across ALL connected servers.
    #[must_use]
    pub fn pane_for_hotkey(&self, f_num: u8) -> Option<PaneEntry> {
        if !(2..=10).contains(&f_num) {
            return None;
        }
        self.ordered_panes.get((f_num - 2) as usize).cloned()
    }

    /// Returns the display title of a known terminal pane, if present in the tree.
    #[must_use]
    pub fn pane_title(&self, server_id: &str, block_id: &str) -> Option<&str> {
        self.ordered_panes
            .iter()
            .find(|p| p.server_id == server_id && p.block_id == block_id)
            .map(|p| p.title.as_str())
    }

    #[must_use]
    pub fn has_pane(&self, server_id: &str, block_id: &str) -> bool {
        self.pane_title(server_id, block_id).is_some()
    }

    /// Returns the dynamic hotkey number (`2..=10`) for a given `(server_id, block_id)`.
    #[must_use]
    pub fn hotkey_for_pane(&self, server_id: &str, block_id: &str) -> Option<u8> {
        let idx = self
            .ordered_panes
            .iter()
            .position(|p| p.server_id == server_id && p.block_id == block_id)?;
        if idx < 9 {
            Some((idx + 2) as u8)
        } else {
            None
        }
    }

    #[must_use]
    pub fn pane_row_id(server_id: &str, block_id: &str) -> String {
        scoped_row_id(server_id, block_id)
    }

    pub fn rebuild_rows(&mut self, prefer_id: Option<&str>) {
        let prev_id = prefer_id
            .map(ToString::to_string)
            .or_else(|| self.rows.get(self.selected).map(|r| r.id.clone()));
        self.ordered_panes = collect_ordered_panes_multi(&self.servers);
        self.rows = build_picker_rows(&self.servers, &self.collapsed_ids);
        if let Some(id) = prev_id
            && let Some(idx) = self.rows.iter().position(|r| r.id == id)
        {
            self.selected = idx;
            return;
        }
        self.selected = default_picker_selection(&self.rows);
    }

    pub fn move_up(&mut self) -> bool {
        if self.selected > 0 {
            self.selected -= 1;
            true
        } else {
            false
        }
    }

    pub fn move_down(&mut self) -> bool {
        if self.selected + 1 < self.rows.len() {
            self.selected += 1;
            true
        } else {
            false
        }
    }

    /// Left arrow: collapse current node if expanded, otherwise jump to parent node.
    pub fn handle_left(&mut self) -> bool {
        let Some(row) = self.rows.get(self.selected) else {
            return false;
        };
        if row.has_children && !row.collapsed {
            let id = row.id.clone();
            self.collapsed_ids.push(id.clone());
            self.rebuild_rows(Some(&id));
            true
        } else if let Some(pidx) = row.parent_idx {
            self.selected = pidx;
            true
        } else {
            false
        }
    }

    /// Right arrow: expand current node if collapsed, otherwise step into its first child.
    pub fn handle_right(&mut self) -> bool {
        let Some(row) = self.rows.get(self.selected) else {
            return false;
        };
        if row.has_children && row.collapsed {
            let id = row.id.clone();
            self.collapsed_ids.retain(|c| c != &id);
            self.rebuild_rows(Some(&id));
            true
        } else if row.has_children && self.selected + 1 < self.rows.len() {
            self.selected += 1;
            true
        } else {
            false
        }
    }

    /// Toggles collapse/expand on a container row (Session / Tab / Layer / Split).
    pub fn toggle_selected_fold(&mut self) -> bool {
        let Some(row) = self.rows.get(self.selected) else {
            return false;
        };
        if !row.has_children {
            return false;
        }
        let id = row.id.clone();
        if let Some(pos) = self.collapsed_ids.iter().position(|c| c == &id) {
            self.collapsed_ids.remove(pos);
        } else {
            self.collapsed_ids.push(id.clone());
        }
        self.rebuild_rows(Some(&id));
        true
    }

    #[must_use]
    pub fn selected_row(&self) -> Option<&PickerRow> {
        self.rows.get(self.selected)
    }
}

/// Parses `session.list` response (`{"sessions": [...]}`) into session summaries.
#[must_use]
pub fn parse_session_list(value: &Value) -> Vec<SessionSummary> {
    let mut sessions = Vec::new();
    if let Some(arr) = value.get("sessions").and_then(|v| v.as_array()) {
        for s in arr {
            if let (Some(id), Some(label)) = (
                s.get("session_id").and_then(|v| v.as_str()),
                s.get("label").and_then(|v| v.as_str()),
            ) {
                sessions.push(SessionSummary {
                    session_id: id.to_string(),
                    label: label.to_string(),
                });
            }
        }
    }
    sessions
}

/// Parses `session.bootstrap` response into session summaries and initial terminal panes.
#[must_use]
pub fn parse_bootstrap_response(value: &Value) -> (Vec<SessionSummary>, Vec<PaneEntry>) {
    let mut sessions = Vec::new();
    if let Some(arr) = value
        .get("attach_all")
        .and_then(|v| v.get("sessions"))
        .and_then(|v| v.as_array())
    {
        for s in arr {
            if let (Some(id), Some(label)) = (
                s.get("session_id").and_then(|v| v.as_str()),
                s.get("label").and_then(|v| v.as_str()),
            ) {
                sessions.push(SessionSummary {
                    session_id: id.to_string(),
                    label: label.to_string(),
                });
            }
        }
    }

    let mut panes = Vec::new();
    if let Some(view) = value.get("selected_session").and_then(|v| v.get("view")) {
        extract_panes_from_view("", view, &mut panes);
    }
    if let Some(attached) = value.get("attached_sessions").and_then(|v| v.as_array()) {
        for item in attached {
            if let Some(view) = item.get("view") {
                extract_panes_from_view("", view, &mut panes);
            }
        }
    }

    (sessions, panes)
}

/// Extracts all terminal blocks from a `session.view` or `session.attach` (`{"view": ...}`) JSON object.
pub fn extract_panes_from_view(server_id: &str, value: &Value, out: &mut Vec<PaneEntry>) {
    let view = value.get("view").unwrap_or(value);
    let session_id = view
        .get("session_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let session_label = view
        .get("label")
        .and_then(|v| v.as_str())
        .unwrap_or(session_id);
    let Some(windows) = view.get("windows").and_then(|v| v.as_array()) else {
        return;
    };

    for win in windows {
        let window_id = win
            .get("window_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let window_label = win
            .get("label")
            .and_then(|v| v.as_str())
            .unwrap_or(window_id);
        let focused_block_id = win.get("focused_block_id").and_then(|v| v.as_str());

        let Some(layers) = win.get("layers").and_then(|v| v.as_array()) else {
            continue;
        };
        for layer in layers {
            let Some(blocks) = layer.get("blocks").and_then(|v| v.as_array()) else {
                continue;
            };
            for block in blocks {
                let creator_name = block
                    .get("creator_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                if creator_name != TERMINAL_CREATOR {
                    continue;
                }
                let Some(block_id) = block.get("block_id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let title = block
                    .get("title")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        block
                            .get("label")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or(window_label);
                out.push(PaneEntry {
                    server_id: server_id.to_string(),
                    session_id: session_id.to_string(),
                    session_label: session_label.to_string(),
                    window_id: window_id.to_string(),
                    window_label: window_label.to_string(),
                    block_id: block_id.to_string(),
                    creator_name: creator_name.to_string(),
                    title: title.to_string(),
                    focused: focused_block_id == Some(block_id),
                });
            }
        }
    }
}

/// Binary WELCOME decoded from `/api/data` (`rex.data.terminal.v1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataWelcome {
    pub token: [u8; 16],
    pub retention_ms: u32,
    pub nonce: u64,
}

/// Encodes the 17-byte `/api/data` HELLO frame (`[0x01, ticket[16]]`).
pub fn encode_data_hello(ticket_b64url: &str) -> Result<[u8; 17], ProtocolError> {
    let decoded = URL_SAFE_NO_PAD
        .decode(ticket_b64url)
        .map_err(|_| ProtocolError::InvalidTicket)?;
    if decoded.len() != 16 {
        return Err(ProtocolError::InvalidTicket);
    }
    let mut out = [0u8; 17];
    out[0] = 0x01;
    out[1..17].copy_from_slice(&decoded);
    Ok(out)
}

/// Encodes the 25-byte `/api/data` RESUME frame (`[0x02, token[16], offset: u64le]`).
#[must_use]
pub fn encode_data_resume(token: &[u8; 16], offset: u64) -> [u8; 25] {
    let mut out = [0u8; 25];
    out[0] = 0x02;
    out[1..17].copy_from_slice(token);
    out[17..25].copy_from_slice(&offset.to_le_bytes());
    out
}

/// Decodes the 32-byte `/api/data` WELCOME (or REJECT `0x82`) frame.
pub fn decode_data_welcome(bytes: &[u8]) -> Result<DataWelcome, ProtocolError> {
    if bytes.first() == Some(&0x82) {
        return Err(ProtocolError::Rejected(*bytes.get(1).unwrap_or(&0)));
    }
    if bytes.len() != 32 || bytes[0] != 0x81 {
        return Err(ProtocolError::InvalidWelcome);
    }
    let mut token = [0u8; 16];
    token.copy_from_slice(&bytes[1..17]);
    let retention_ms = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    let nonce = u64::from_le_bytes([
        bytes[24], bytes[25], bytes[26], bytes[27], bytes[28], bytes[29], bytes[30], bytes[31],
    ]);
    if nonce == 0 {
        return Err(ProtocolError::InvalidWelcome);
    }
    Ok(DataWelcome {
        token,
        retention_ms,
        nonce,
    })
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use pico_rex_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        data_hello_and_welcome_roundtrip,
        control_hello_is_compact,
        parse_session_view_and_build_tree_rows,
        theme_payload_and_app_client_filter,
        parse_rex_notifications_for_desktop_and_program_status,
    ];

    fn data_hello_and_welcome_roundtrip() {
        let ticket = URL_SAFE_NO_PAD.encode([0xABu8; 16]);
        let hello = encode_data_hello(&ticket).unwrap();
        assert_eq!(hello[0], 0x01);
        assert_eq!(&hello[1..], &[0xABu8; 16]);

        let mut raw_welcome = [0u8; 32];
        raw_welcome[0] = 0x81;
        raw_welcome[1..17].copy_from_slice(&[0x11u8; 16]);
        raw_welcome[20..24].copy_from_slice(&60_000u32.to_le_bytes());
        raw_welcome[24..32].copy_from_slice(&42u64.to_le_bytes());
        let w = decode_data_welcome(&raw_welcome).unwrap();
        assert_eq!(w.token, [0x11u8; 16]);
        assert_eq!(w.retention_ms, 60_000);
        assert_eq!(w.nonce, 42);
    }

    fn control_hello_is_compact() {
        let h = encode_control_hello("other", Some("picocalc"), None);
        assert!(h.len() < 512);
        assert!(h.contains("\"type\":\"hello\""));
    }

    fn parse_session_view_and_build_tree_rows() {
        let raw: Value = serde_json::json!({
            "view": {
                "session_id": "session:s1",
                "label": "work",
                "active_window_id": "window:w1",
                "windows": [{
                    "window_id": "window:w1",
                    "label": "Tab 1",
                    "focused_block_id": "block:aaaa1111",
                    "layers": [{
                        "layer_id": "layer:l1",
                        "kind": "tiled",
                        "layout": {
                            "split": {
                                "split_id": "split:sp1",
                                "direction": "horizontal",
                                "before": { "block_id": "block:aaaa1111" },
                                "after": { "block_id": "block:bbbb2222" }
                            }
                        },
                        "blocks": [
                            { "block_id": "block:aaaa1111", "label": "shell", "creator_name": "com.superlogical.terminal", "flavor": "com.superlogical.terminal.shell" },
                            { "block_id": "block:bbbb2222", "label": "vim", "creator_name": "com.superlogical.terminal", "flavor": "com.superlogical.terminal.shell" }
                        ]
                    }]
                }]
            }
        });
        let node = parse_session_view(&raw).expect("parse session view");
        assert_eq!(node.pane_count(), 2);

        let servers = alloc::vec![
            ServerNode {
                server_id: String::from("srv:0"),
                label: String::from("MacBook · user@192.168.1.50"),
                config_idx: Some(0),
                state: ServerConnState::Connected,
                sessions: alloc::vec![node.clone()],
            },
            ServerNode {
                server_id: String::from("srv:1"),
                label: String::from("Home Lab · 192.168.1.80"),
                config_idx: Some(1),
                state: ServerConnState::Connected,
                sessions: alloc::vec![node.clone()],
            },
            ServerNode {
                server_id: String::from("srv:2"),
                label: String::from("Offline · 10.0.0.9"),
                config_idx: Some(2),
                state: ServerConnState::Disconnected,
                sessions: Vec::new(),
            },
        ];
        let rows = build_picker_rows(&servers, &[]);
        // 2 connected expanded servers (7 rows each) + 1 disconnected server = 15 rows
        assert_eq!(rows.len(), 15);
        assert!(matches!(
            rows[0].kind,
            PickerRowKind::Server {
                state: ServerConnState::Connected,
                ..
            }
        ));
        assert_eq!(rows[4].badge, "F2");
        assert_eq!(rows[5].badge, "F3");
        assert!(matches!(rows[6].kind, PickerRowKind::NewShell { .. }));
        // Second server expands simultaneously and continues dynamic hotkeys F4, F5!
        assert!(matches!(
            rows[7].kind,
            PickerRowKind::Server {
                state: ServerConnState::Connected,
                ..
            }
        ));
        assert_eq!(rows[11].badge, "F4");
        assert_eq!(rows[12].badge, "F5");
        assert!(matches!(
            rows[14].kind,
            PickerRowKind::Server {
                state: ServerConnState::Disconnected,
                config_idx: Some(2),
                ..
            }
        ));
        assert_eq!(default_picker_selection(&rows), 4);

        let mut st = TreePickerState::new();
        st.sync_servers(
            alloc::vec![
                (
                    String::from("srv:0"),
                    String::from("MacBook"),
                    Some(0),
                    ServerConnState::Connected,
                ),
                (
                    String::from("srv:1"),
                    String::from("Home Lab"),
                    Some(1),
                    ServerConnState::Connected,
                ),
            ],
            None,
        );
        st.set_server_sessions("srv:0", alloc::vec![node.clone()], None);
        st.set_server_sessions("srv:1", alloc::vec![node.clone()], None);
        assert_eq!(st.pane_for_hotkey(2).unwrap().server_id, "srv:0");
        assert_eq!(st.pane_for_hotkey(4).unwrap().server_id, "srv:1");
        assert_eq!(st.hotkey_for_pane("srv:0", "block:aaaa1111"), Some(2));
        assert_eq!(st.hotkey_for_pane("srv:1", "block:aaaa1111"), Some(4));

        // Collapsing split on srv:0 hides ONLY srv:0's 2 panes (srv:1 unaffected)
        let collapsed = build_picker_rows(&servers[..2], &[String::from("srv:0/split:sp1")]);
        assert_eq!(collapsed.len(), 12);

        // Collapsing srv:0 hides srv:0 children while srv:1 stays expanded
        let srv_collapsed = build_picker_rows(&servers[..2], &[String::from("srv:0")]);
        assert_eq!(srv_collapsed.len(), 8);
    }

    fn theme_payload_and_app_client_filter() {
        let dark = serde_json::to_value(TerminalSetThemePayload {
            session_id: "session:1",
            block_id: "block:2",
            args: TerminalSetThemeArgs::for_mode(ThemeMode::Dark),
        })
        .unwrap();
        assert_eq!(dark["args"]["scheme"], "dark");
        assert_eq!(dark["args"]["palette"].as_array().unwrap().len(), 16);

        let light = serde_json::to_value(TerminalSetThemePayload {
            session_id: "session:1",
            block_id: "block:2",
            args: TerminalSetThemeArgs::for_mode(ThemeMode::Light),
        })
        .unwrap();
        assert_eq!(light["args"]["scheme"], "light");
        assert_eq!(light["args"]["background"], "#f8fafc");

        let list = serde_json::json!({
            "clients": [
                {
                    "client_id": "client:rex-mac",
                    "connection_state": "connected",
                    "info": { "kind": "app", "name": "Rex" }
                },
                {
                    "client_id": "client:self",
                    "connection_state": "connected",
                    "info": { "kind": "app", "name": "pico-rex" }
                },
                {
                    "client_id": "client:cli",
                    "connection_state": "connected",
                    "info": { "kind": "cli", "name": "rex" }
                },
                {
                    "client_id": "client:offline",
                    "connection_state": "reconnecting",
                    "info": { "kind": "app", "name": "Rex" }
                }
            ]
        });
        assert_eq!(
            parse_other_app_client_ids(&list),
            alloc::vec![String::from("client:rex-mac")]
        );
    }

    fn parse_rex_notifications_for_desktop_and_program_status() {
        let desk = serde_json::json!({
            "type": "session_event",
            "payload": {
                "session_id": "session:1",
                "event": {
                    "type": "block_event",
                    "payload": {
                        "block_id": "block:abc",
                        "creator_name": "com.superlogical.terminal",
                        "name": "desktop_notification",
                        "payload": { "title": "Claude", "body": "Build succeeded" }
                    }
                }
            }
        });
        let n = parse_rex_notification("srv:0", &desk).expect("desktop notification");
        assert_eq!(n.server_id, "srv:0");
        assert_eq!(n.session_id, "session:1");
        assert_eq!(n.block_id, "block:abc");
        assert_eq!(n.summary, "Build succeeded");

        let done = serde_json::json!({
            "type": "session_event",
            "payload": {
                "session_id": "session:1",
                "event": {
                    "type": "block_event",
                    "payload": {
                        "block_id": "block:def",
                        "creator_name": "com.superlogical.terminal",
                        "name": "program_status_changed",
                        "payload": {
                            "reason": "report",
                            "record": { "state": "blocked", "kind": "permission" }
                        }
                    }
                }
            }
        });
        let n2 = parse_rex_notification("srv:0", &done).expect("blocked status");
        assert_eq!(n2.summary, "Permission");

        let working = serde_json::json!({
            "type": "session_event",
            "payload": {
                "session_id": "session:1",
                "event": {
                    "type": "block_event",
                    "payload": {
                        "block_id": "block:def",
                        "creator_name": "com.superlogical.terminal",
                        "name": "program_status_changed",
                        "payload": {
                            "reason": "report",
                            "record": { "state": "working", "msg": "Compiling" }
                        }
                    }
                }
            }
        });
        assert!(parse_rex_notification("srv:0", &working).is_none());
    }
}
