//! Rex control (`rex.control.v1`) and terminal data (`rex.data.terminal.v1`)
//! wire protocol codecs, `#![no_std]` + `alloc`.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::{Agent, program_name};
use crate::backend::{is_session, machine_of, new_session_on};
use crate::config::{PaneTag, ThemeMode};
use crate::i18n::Text;
use crate::text;
use crate::ui::row_after;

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
        // 37 is the first that can format only a part of a terminal.
        api_revision: 37,
        api_min_revision: 0,
        client: ControlClientInfo {
            kind: "app",
            platform,
            name: "pico-term",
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
            layout: SHELL_LAYOUT,
        }],
    }
}

#[derive(Serialize)]
pub struct SessionNewSplitPayload<'a> {
    pub session_id: &'a str,
    /// The block whose space is split.
    pub anchor_id: &'a str,
    pub direction: &'static str,
    pub side: &'static str,
    pub layout: LayoutNodeSpec<'a>,
}

/// A shell alone.
pub const SHELL_LAYOUT: LayoutNodeSpec<'static> = LayoutNodeSpec {
    block: BlockSpec {
        flavor: TERMINAL_SHELL_FLAVOR,
    },
};

#[derive(Serialize)]
pub struct SessionNewWindowPayload<'a> {
    pub session_id: &'a str,
    pub layout: LayoutNodeSpec<'a>,
}

#[derive(Serialize)]
pub struct SessionDestroyPayload<'a> {
    pub session_id: &'a str,
}

#[derive(Serialize)]
pub struct BlockClosePayload<'a> {
    pub session_id: &'a str,
    pub block_id: &'a str,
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

/// What a program says that it is doing, with OSC 7501.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramStatus {
    /// It said nothing, or took it back.
    Silent,
    Idle,
    Working,
    /// It waits for the user.
    Blocked,
    Done,
    Error,
}

impl ProgramStatus {
    #[must_use]
    pub fn of(state: &str) -> Self {
        match state {
            "" => Self::Silent,
            "working" => Self::Working,
            "blocked" => Self::Blocked,
            "done" => Self::Done,
            "error" => Self::Error,
            // Also those that are not known yet, as Rex asks for.
            _ => Self::Idle,
        }
    }
}

/// A pane whose program says that it is doing something else now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusChange {
    pub server_id: String,
    pub block_id: String,
    pub status: ProgramStatus,
}

impl RexNotification {
    #[must_use]
    pub fn is_about(&self, pane: &PaneEntry) -> bool {
        self.server_id == pane.server_id && self.block_id == pane.block_id
    }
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
            ("blocked", "permission") => text::NOTICE_PERMISSION,
            ("blocked", "question") => text::NOTICE_QUESTION,
            ("blocked", "auth") => text::NOTICE_AUTH,
            ("blocked", _) => text::NOTICE_WAITING,
            ("error", _) => text::NOTICE_ERROR,
            _ => text::NOTICE_DONE,
        })
    })
}

/// An event of a block, from a `rex.control.v1` `ControlIncoming::Event.payload`.
struct BlockEvent<'a> {
    session_id: &'a str,
    block_id: &'a str,
    name: &'a str,
    payload: Option<&'a Value>,
}

impl<'a> BlockEvent<'a> {
    fn parse(event_payload: &'a Value) -> Option<Self> {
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
        Some(Self {
            session_id,
            block_id: bp.get("block_id").and_then(|v| v.as_str())?,
            name: bp.get("name").and_then(|v| v.as_str())?,
            payload: bp.get("payload"),
        })
    }
}

/// The status in the answer of `com.superlogical.terminal.program_status`. Records with an ID are
/// about parts of what the program does.
#[must_use]
pub fn parse_program_status_resp(val: &Value) -> ProgramStatus {
    let records = val.get("records").and_then(Value::as_array).into_iter().flatten();
    let mut roots = records.filter(|record| record.get("id").is_none());
    let state = roots.next().and_then(|record| record.get("state")).and_then(Value::as_str);
    ProgramStatus::of(state.unwrap_or(""))
}

/// Parses a `rex.control.v1` `ControlIncoming::Event.payload` for what a program says that it does.
#[must_use]
pub fn parse_rex_status(server_id: &str, event_payload: &Value) -> Option<StatusChange> {
    let event = BlockEvent::parse(event_payload)?;
    let payload = event.payload?;
    let status = match event.name {
        "program_status_changed" => {
            let record = payload.get("record").filter(|record| record.get("id").is_none())?;
            ProgramStatus::of(record.get("state")?.as_str()?)
        }
        // The program took it back, or ended.
        "program_status_removed" => {
            let ids = payload.get("ids")?.as_array()?;
            ids.iter().any(|id| id == "").then_some(ProgramStatus::Silent)?
        }
        _ => return None,
    };
    Some(StatusChange {
        server_id: server_id.to_string(),
        block_id: event.block_id.to_string(),
        status,
    })
}

/// Parses a `rex.control.v1` `ControlIncoming::Event.payload` for terminal completion /
/// attention notifications (`desktop_notification` or `program_status_changed` with
/// state `done`, `blocked`, or `error`).
#[must_use]
pub fn parse_rex_notification(server_id: &str, event_payload: &Value) -> Option<RexNotification> {
    let BlockEvent { session_id, block_id, name, payload: inner } = BlockEvent::parse(event_payload)?;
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
                text::NOTICE_DONE.into()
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

/// Extracts connected non-`pico-term` Rex app client IDs from a `client.list` response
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
        if kind != "app" || name == "pico-term" {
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
pub struct TerminalProgramStatusPayload<'a> {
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
    pub agent: Option<Agent>,
    pub fg_pid: Option<u32>,
    pub cwd: String,
}

impl TerminalBlockMeta {
    /// Sets what runs in the foreground from the names it has, the best one first.
    pub fn set_program<'a>(&mut self, names: impl IntoIterator<Item = Option<&'a str>>) {
        for name in names.into_iter().flatten().map(program_name).filter(|name| !name.is_empty()) {
            if self.fg_name.is_empty() {
                self.fg_name = name.to_string();
            }
            self.agent = self.agent.or_else(|| Agent::of(name));
        }
    }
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
        // The script that an interpreter runs says the most.
        meta.set_program(["script", "argv0", "name"].map(|key| fg.get(key).and_then(Value::as_str)));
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
/// Also returns how many bytes at its end are the folder, which is there if nothing better is.
#[must_use]
pub fn format_pane_display_title(raw_label: &str, meta: &TerminalBlockMeta) -> (String, usize) {
    let is_path = |text: &str| text.starts_with('~') || text.starts_with('/');
    let alone = |text: &str| (text.to_string(), if is_path(text) { text.len() } else { 0 });
    let custom_label = !raw_label.is_empty() && raw_label != "shell";
    if custom_label {
        return (raw_label.to_string(), 0);
    }

    let fg = meta.fg_name.trim();
    let osc = meta.osc_title.trim();
    let fg_set_title = meta.fg_pid.is_some() && meta.fg_pid == meta.title_owner_pid;

    if !osc.is_empty() && fg_set_title {
        // Foreground process itself set the OSC title (e.g. `claude`, `vim foo.rs`, or `zsh` -> `~/Projects/pico-term`)
        if !fg.is_empty() && is_path(osc) {
            return (format!("{fg} {osc}"), osc.len());
        }
        return alone(osc);
    }

    if !fg.is_empty() {
        let ctx = if !osc.is_empty() {
            osc
        } else if !meta.cwd.is_empty() {
            meta.cwd.as_str()
        } else {
            ""
        };
        if is_path(ctx) {
            return (format!("{fg} {ctx}"), ctx.len());
        }
        if !ctx.is_empty() && !ctx.contains(fg) {
            return (format!("{fg} · {ctx}"), 0);
        }
        return (fg.to_string(), 0);
    }

    if !osc.is_empty() {
        return alone(osc);
    }
    if !meta.cwd.is_empty() {
        return alone(&meta.cwd);
    }
    (String::from("shell"), 0)
}

/// Gives tabs without a name of their own a number.
pub fn number_tabs(session: &mut SessionNode) {
    for (at, win) in session.windows.iter_mut().enumerate() {
        if is_default_window_label(&win.window_id, &win.label) {
            win.label = text::tab_number(at + 1);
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area: Option<TerminalArea>,
    pub extra_cursor: bool,
    pub extra_modes: bool,
}

/// From a cell to the end of the screen.
#[derive(Serialize)]
pub struct TerminalArea {
    pub from: TerminalPoint,
}

impl TerminalArea {
    /// The screen without its history.
    pub const SCREEN: Self = Self { from: TerminalPoint { tag: "active", x: 0, y: 0 } };
}

#[derive(Serialize)]
pub struct TerminalPoint {
    pub tag: &'static str,
    pub x: u16,
    pub y: u16,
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
    /// How many bytes at the end of the title are the folder, see [`format_pane_display_title`].
    pub folder_len: usize,
    /// The coding agent that runs in it.
    pub agent: Option<Agent>,
    /// `None` if nobody asked.
    pub status: Option<ProgramStatus>,
    pub focused: bool,
}

impl PaneEntry {
    /// The title in two parts, either of which can be empty.
    #[must_use]
    pub fn name_and_folder(&self) -> (&str, &str) {
        let (name, folder) = self.title.split_at(self.title.len() - self.folder_len);
        (name.trim_end(), folder)
    }

    /// What the agent in it is doing, if there is one and that is known.
    #[must_use]
    pub fn agent_status(&self) -> Option<ProgramStatus> {
        self.agent.and(self.status)
    }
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
        before: Box<LayoutTree>,
        after: Box<LayoutTree>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockNode {
    pub block_id: String,
    pub title: String,
    /// See [`PaneEntry::folder_len`].
    pub folder_len: usize,
    pub creator_name: String,
    pub flavor: String,
    pub agent: Option<Agent>,
    /// `None` if nobody asked.
    pub status: Option<ProgramStatus>,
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

/// One server (connected, connecting, disconnected, or failed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerNode {
    pub server_id: String,
    pub label: String,
    pub config_idx: Option<usize>,
    pub state: ServerConnState,
    /// Those of each machine are together, in the order of the machines.
    pub sessions: Vec<SessionNode>,
    pub machines: Vec<MachineNode>,
    /// Whether these were read. Without that, nobody knows whether it is empty.
    pub loaded: bool,
}

/// Another machine that a server passes on the sessions of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineNode {
    pub name: String,
    pub state: ServerConnState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerRowKind {
    /// Or a machine that is reached through one.
    Server {
        state: ServerConnState,
        /// Not for such a machine.
        config_idx: Option<usize>,
    },
    Session,
    Tab,
    Pane(PaneEntry),
    /// Something that is not a terminal.
    Block,
    /// Makes the first one where there is nothing.
    Add(New),
}

/// What can be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum New {
    Server,
    /// On the machine of the session `near`, if the server has several.
    Session { server_id: String, near: String },
    Tab { server_id: String, session_id: String },
    /// In the tab, next to the block.
    Pane { server_id: String, session_id: String, window_id: String, block_id: String },
}

impl New {
    #[must_use]
    pub const fn name(&self) -> Text {
        match self {
            Self::Server => text::SERVER,
            Self::Session { .. } => text::SESSION,
            Self::Tab { .. } => text::TAB,
            Self::Pane { .. } => text::PANE,
        }
    }

    /// What the keys call it.
    #[must_use]
    pub const fn label(&self) -> Text {
        match self {
            Self::Server => text::NEW_SERVER,
            Self::Session { .. } => text::NEW_SESSION,
            Self::Tab { .. } => text::NEW_TAB,
            Self::Pane { .. } => text::NEW_PANE,
        }
    }
}

/// One visible row of the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerRow {
    pub id: String,
    pub server_id: String,
    /// The session that the row is or belongs to.
    pub session_id: Option<String>,
    pub parent_idx: Option<usize>,
    /// For each ancestor below the server: `true` draws `│`, `false` draws blank.
    pub ancestor_cont: Vec<bool>,
    pub depth: usize,
    pub is_last: bool,
    pub has_children: bool,
    pub collapsed: bool,
    pub label: String,
    /// More about it, less important than the label.
    pub detail: String,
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
        let before = parse_layout_tree(split.get("before")?)?;
        let after = parse_layout_tree(split.get("after")?)?;
        return Some(LayoutTree::Split {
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
                                folder_len: 0,
                                is_terminal: creator_name == TERMINAL_CREATOR,
                                creator_name,
                                flavor,
                                agent: None,
                                status: None,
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

/// The row of a server, or of a machine that is reached through it.
fn server_row_id(server_id: &str, machine: &str) -> String {
    if machine.is_empty() {
        return server_id.to_string();
    }
    scoped_row_id(server_id, &format!("machine:{machine}"))
}

/// The blocks of a window as they are arranged in it, from left to right and top to bottom, then
/// those that are not in the arrangement.
fn ordered_blocks(win: &WindowNode) -> Vec<&BlockNode> {
    fn walk<'a>(layer: &'a LayerNode, node: &LayoutTree, out: &mut Vec<&'a BlockNode>) {
        match node {
            LayoutTree::Leaf { block_id } => {
                out.extend(layer.blocks.iter().find(|b| b.block_id == *block_id));
            }
            LayoutTree::Split { before, after } => {
                walk(layer, before, out);
                walk(layer, after, out);
            }
        }
    }

    let mut out = Vec::new();
    for layer in &win.layers {
        let first = out.len();
        if let Some(layout) = &layer.layout {
            walk(layer, layout, &mut out);
        }
        for block in &layer.blocks {
            if !out[first..].iter().any(|b: &&BlockNode| b.block_id == block.block_id) {
                out.push(block);
            }
        }
    }
    out
}

fn pane_entry(server_id: &str, session: &SessionNode, win: &WindowNode, block: &BlockNode) -> PaneEntry {
    PaneEntry {
        server_id: server_id.to_string(),
        session_id: session.session_id.clone(),
        session_label: session.label.clone(),
        window_id: win.window_id.clone(),
        window_label: win.label.clone(),
        block_id: block.block_id.clone(),
        creator_name: block.creator_name.clone(),
        title: block.title.clone(),
        folder_len: block.folder_len,
        agent: block.agent,
        status: block.status,
        focused: block.focused,
    }
}

fn blocks_mut(sessions: &mut [SessionNode]) -> impl Iterator<Item = &mut BlockNode> {
    let windows = sessions.iter_mut().flat_map(|session| &mut session.windows);
    windows.flat_map(|win| &mut win.layers).flat_map(|layer| &mut layer.blocks)
}

/// What the program in a block says that it does, if that is known.
#[must_use]
pub fn status_of(sessions: &[SessionNode], block_id: &str) -> Option<ProgramStatus> {
    let windows = sessions.iter().flat_map(|session| &session.windows);
    let mut blocks = windows.flat_map(|win| &win.layers).flat_map(|layer| &layer.blocks);
    blocks.find(|block| block.block_id == block_id)?.status
}

/// Collects all terminal panes across `sessions` for one server in deterministic tree order.
#[must_use]
pub fn collect_ordered_panes(server_id: &str, sessions: &[SessionNode]) -> Vec<PaneEntry> {
    let mut out = Vec::new();
    for session in sessions {
        for win in &session.windows {
            let terminals = ordered_blocks(win).into_iter().filter(|b| b.is_terminal);
            out.extend(terminals.map(|block| pane_entry(server_id, session, win, block)));
        }
    }
    out
}

/// Collects all terminal panes across ALL connected servers in deterministic tree order.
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

fn count_label(count: usize, label: fn(usize, &str) -> String) -> String {
    label(count, if count == 1 { "" } else { "s" })
}

/// The key that the pane has, as a number.
fn tag_of(tags: &[PaneTag], server_id: &str, block_id: &str) -> Option<u8> {
    tags.iter().find(|tag| tag.server == server_id && tag.block == block_id).map(|tag| tag.key)
}

/// The row of a block, without its place and its key.
fn block_row(server_id: &str, session: &SessionNode, win: &WindowNode, block: &BlockNode) -> PickerRow {
    let pane = pane_entry(server_id, session, win, block);
    let (label, detail) = pane.name_and_folder();
    let (label, detail) = (String::from(label), String::from(detail));
    let (badge, kind) = if block.is_terminal {
        (String::new(), PickerRowKind::Pane(pane))
    } else {
        (short_creator_name(&block.creator_name), PickerRowKind::Block)
    };
    PickerRow {
        id: scoped_row_id(server_id, &block.block_id),
        server_id: server_id.to_string(),
        session_id: Some(session.session_id.clone()),
        parent_idx: None,
        ancestor_cont: Vec::new(),
        depth: 0,
        is_last: false,
        has_children: false,
        collapsed: false,
        label,
        detail,
        badge,
        kind,
    }
}

/// The row that makes the first one in the row `parent`, or the first server.
fn add_row(parent: Option<(usize, &PickerRow)>, ancestor_cont: Vec<bool>, new: New) -> PickerRow {
    let (parent_idx, parent) = parent.unzip();
    let (server_id, id) = parent.map_or(("", ""), |row| (&row.server_id, &row.id));
    PickerRow {
        id: scoped_row_id(id, "add"),
        server_id: server_id.to_string(),
        session_id: parent.and_then(|row| row.session_id.clone()),
        parent_idx,
        ancestor_cont,
        depth: parent.map_or(0, |row| row.depth + 1),
        is_last: true,
        has_children: false,
        collapsed: false,
        label: text::add(new.name()),
        detail: String::new(),
        badge: String::new(),
        kind: PickerRowKind::Add(new),
    }
}

/// Builds the visible rows of the picker: `Server -> Session -> Tab -> Pane`. How a tab is split
/// makes no difference here, as only one pane fits on the screen.
#[must_use]
pub fn build_picker_rows(servers: &[ServerNode], collapsed_ids: &[String]) -> Vec<PickerRow> {
    let is_collapsed = |id: &String| collapsed_ids.contains(id);
    let mut out = Vec::new();
    if servers.is_empty() {
        out.push(add_row(None, Vec::new(), New::Server));
    }

    // The server itself, and then the machines that it is connected to.
    let all = servers.iter().flat_map(|srv| {
        core::iter::once((srv, None)).chain(srv.machines.iter().map(move |machine| (srv, Some(machine))))
    });
    for (srv, machine) in all {
        let server_id = srv.server_id.as_str();
        let name = machine.map_or("", |machine| machine.name.as_str());
        let state = machine.map_or(&srv.state, |machine| &machine.state);
        let is_here = |session: &&SessionNode| machine_of(server_id, &session.session_id) == name;
        let sessions: Vec<&SessionNode> = srv.sessions.iter().filter(is_here).collect();
        let is_connected = *state == ServerConnState::Connected;
        let id = server_row_id(server_id, name);
        let server_collapsed = is_connected && is_collapsed(&id);
        let server_idx = out.len();
        // An alias comes before the address, which is only there without one.
        let label = srv.label.split(" · ").next().unwrap_or_default();
        out.push(PickerRow {
            id,
            server_id: srv.server_id.clone(),
            session_id: machine.map(|machine| new_session_on(&machine.name)),
            parent_idx: None,
            ancestor_cont: Vec::new(),
            depth: 0,
            is_last: false,
            has_children: is_connected && srv.loaded,
            collapsed: server_collapsed,
            label: String::from(if machine.is_some() { name } else { label }),
            detail: if machine.is_some() { text::via(label) } else { String::new() },
            badge: match state {
                ServerConnState::Connected if sessions.is_empty() => text::NO_SESSIONS.into(),
                ServerConnState::Connected if server_collapsed => {
                    // What is in no session is not one.
                    let is_one = |session: &&&SessionNode| is_session(server_id, &session.session_id);
                    count_label(sessions.iter().filter(is_one).count(), text::sessions)
                }
                ServerConnState::Connected => String::new(),
                ServerConnState::Connecting => text::CONNECTING.into(),
                ServerConnState::Disconnected => text::OFFLINE.into(),
                ServerConnState::Error(_) => text::FAILED.into(),
            },
            kind: PickerRowKind::Server {
                state: state.clone(),
                config_idx: srv.config_idx.filter(|_| machine.is_none()),
            },
        });
        if !is_connected || !srv.loaded || server_collapsed {
            continue;
        }
        if sessions.is_empty() {
            let row = &out[server_idx];
            let near = row.session_id.clone().unwrap_or_default();
            let new = New::Session { server_id: srv.server_id.clone(), near };
            out.push(add_row(Some((server_idx, row)), Vec::new(), new));
        }

        let session_total = sessions.len();
        for (at, session) in sessions.into_iter().enumerate() {
            let last_session = at + 1 == session_total;
            let id = scoped_row_id(server_id, &session.session_id);
            let collapsed = is_collapsed(&id);
            let tabs: Vec<(&WindowNode, Vec<&BlockNode>)> = session
                .windows
                .iter()
                .map(|win| (win, ordered_blocks(win)))
                .filter(|(_, blocks)| !blocks.is_empty())
                .collect();
            let badge = if !collapsed {
                String::new()
            } else if is_session(server_id, &session.session_id) {
                count_label(tabs.len(), text::tabs)
            } else {
                count_label(session.pane_count(), text::panes)
            };
            let session_idx = out.len();
            out.push(PickerRow {
                id,
                server_id: srv.server_id.clone(),
                session_id: Some(session.session_id.clone()),
                parent_idx: Some(server_idx),
                ancestor_cont: Vec::new(),
                depth: 1,
                is_last: last_session,
                has_children: true,
                collapsed,
                label: session.label.clone(),
                detail: String::new(),
                badge,
                kind: PickerRowKind::Session,
            });
            if collapsed {
                continue;
            }

            if tabs.is_empty() {
                let new = New::Tab {
                    server_id: srv.server_id.clone(),
                    session_id: session.session_id.clone(),
                };
                let row = &out[session_idx];
                out.push(add_row(Some((session_idx, row)), alloc::vec![!last_session], new));
            }
            let tab_total = tabs.len();
            for (at, (win, blocks)) in tabs.into_iter().enumerate() {
                let last_tab = at + 1 == tab_total;
                let has_row = !win.window_id.is_empty();
                let mut child = (session_idx, 2, alloc::vec![!last_session]);
                if has_row {
                    let id = scoped_row_id(server_id, &win.window_id);
                    let collapsed = is_collapsed(&id);
                    child = (out.len(), 3, alloc::vec![!last_session, !last_tab]);
                    out.push(PickerRow {
                        id,
                        server_id: srv.server_id.clone(),
                        session_id: Some(session.session_id.clone()),
                        parent_idx: Some(session_idx),
                        ancestor_cont: alloc::vec![!last_session],
                        depth: 2,
                        is_last: last_tab,
                        has_children: true,
                        collapsed,
                        label: win.label.clone(),
                        detail: String::new(),
                        badge: if collapsed { count_label(blocks.len(), text::panes) } else { String::new() },
                        kind: PickerRowKind::Tab,
                    });
                    if collapsed {
                        continue;
                    }
                }
                let block_total = blocks.len();
                for (at, block) in blocks.into_iter().enumerate() {
                    out.push(PickerRow {
                        parent_idx: Some(child.0),
                        depth: child.1,
                        ancestor_cont: child.2.clone(),
                        is_last: at + 1 == block_total && (has_row || last_tab),
                        ..block_row(server_id, session, win, block)
                    });
                }
            }
        }

    }

    out
}

/// The panes that have all words of `query` somewhere in their names or those of their server,
/// session and tab.
fn build_filtered_rows(servers: &[ServerNode], query: &str) -> Vec<PickerRow> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut out = Vec::new();
    for pane in collect_ordered_panes_multi(servers) {
        let server = servers.iter().find(|s| s.server_id == pane.server_id);
        let machine = machine_of(&pane.server_id, &pane.session_id);
        let server = server.map_or("", |s| s.label.as_str());
        let names = [server, machine, &pane.session_label, &pane.window_label, &pane.title];
        let text = names.join(" ").to_lowercase();
        if !words.iter().all(|word| text.contains(word.as_str())) {
            continue;
        }
        let (name, folder) = pane.name_and_folder();
        let gap = if folder.is_empty() { "" } else { "  " };
        out.push(PickerRow {
            id: scoped_row_id(&pane.server_id, &pane.block_id),
            server_id: pane.server_id.clone(),
            session_id: Some(pane.session_id.clone()),
            parent_idx: None,
            ancestor_cont: Vec::new(),
            depth: 0,
            is_last: false,
            has_children: false,
            collapsed: false,
            label: String::from(name),
            detail: format!("{folder}{gap}{}", pane.session_label),
            badge: String::new(),
            kind: PickerRowKind::Pane(pane),
        });
    }
    out
}

/// Finds the best initial row to select in the tree picker:
/// first focused terminal pane -> first terminal pane -> row 0.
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
    0
}

/// Shared `#![no_std]` interactive state for the multi-server hierarchical
/// `Server -> Session -> Tab -> Pane` picker.
pub struct TreePickerState {
    pub servers: Vec<ServerNode>,
    pub collapsed_ids: Vec<String>,
    pub rows: Vec<PickerRow>,
    pub ordered_panes: Vec<PaneEntry>,
    pub selected: usize,
    /// The first visible row.
    pub top: usize,
    /// Only panes that match this are listed.
    pub filter: Option<String>,
    /// The panes that have a key, which are not all in the list.
    tags: Vec<PaneTag>,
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
            rows: build_picker_rows(&[], &[]),
            ordered_panes: Vec::new(),
            selected: 0,
            top: 0,
            filter: None,
            tags: Vec::new(),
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
            let (sessions, machines, loaded) = if state == ServerConnState::Connected {
                old.iter()
                    .find(|s| s.server_id == server_id)
                    .map_or_default(|s| (s.sessions.clone(), s.machines.clone(), s.loaded))
            } else {
                Default::default()
            };
            self.servers.push(ServerNode {
                server_id,
                label,
                config_idx,
                state,
                sessions,
                machines,
                loaded,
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
            srv.loaded = true;
        }
        let prefer = prefer_pane.map(|(sid, bid)| scoped_row_id(sid, bid));
        if !had_panes && prefer.is_none() {
            self.build_rows();
            self.selected = default_picker_selection(&self.rows);
        } else {
            self.rebuild_rows(prefer.as_deref());
        }
    }

    /// Sets the other machines of a server. The rows show it after [`Self::set_server_sessions`].
    pub fn set_server_machines(&mut self, server_id: &str, machines: Vec<MachineNode>) {
        if let Some(srv) = self.servers.iter_mut().find(|s| s.server_id == server_id) {
            srv.machines = machines;
        }
    }

    /// The selected pane, or the first one in the selected tab or session.
    #[must_use]
    pub fn selected_pane(&self) -> Option<&PaneEntry> {
        let row = self.selected_row()?;
        let in_session = |pane: &&PaneEntry| {
            pane.server_id == row.server_id && row.session_id.as_ref() == Some(&pane.session_id)
        };
        let mut panes = self.ordered_panes.iter().filter(in_session);
        match &row.kind {
            PickerRowKind::Pane(pane) => Some(pane),
            PickerRowKind::Session | PickerRowKind::Block => panes.next(),
            PickerRowKind::Tab => {
                panes.find(|pane| scoped_row_id(&pane.server_id, &pane.window_id) == row.id)
            }
            PickerRowKind::Server { .. } | PickerRowKind::Add(_) => None,
        }
    }

    /// What there can be another one of next to the selected row, on the same level.
    #[must_use]
    pub fn new_beside(&self) -> New {
        let Some(row) = self.selected_row() else {
            return New::Server;
        };
        let server_id = row.server_id.clone();
        let session_id = row.session_id.clone().unwrap_or_default();
        let local_id = |row: &PickerRow| {
            row.id.strip_prefix(&row.server_id).and_then(|id| id.strip_prefix('/')).map(String::from)
        };
        let tab = row.parent_idx.map(|at| &self.rows[at]).filter(|row| row.kind == PickerRowKind::Tab);
        match (&row.kind, tab.and_then(local_id), local_id(row)) {
            (PickerRowKind::Server { .. }, ..) => New::Server,
            (PickerRowKind::Add(new), ..) => new.clone(),
            (PickerRowKind::Tab, ..) => New::Tab { server_id, session_id },
            (PickerRowKind::Pane(_) | PickerRowKind::Block, Some(window_id), Some(block_id)) => {
                New::Pane { server_id, session_id, window_id, block_id }
            }
            // What has no tab gets a session.
            _ => New::Session { server_id, near: session_id },
        }
    }

    pub fn set_tags(&mut self, tags: Vec<PaneTag>) {
        self.tags = tags;
        self.rebuild_rows(None);
    }

    /// The pane that has this key, if it is in the list.
    #[must_use]
    pub fn pane_for_hotkey(&self, key: u8) -> Option<&PaneEntry> {
        let tag = self.tags.iter().find(|tag| tag.key == key)?;
        self.find_pane(&tag.server, &tag.block)
    }

    /// The pane before or after this one, if there is another. The first one comes after the last.
    #[must_use]
    pub fn pane_beside(&self, server_id: &str, block_id: &str, after: bool) -> Option<&PaneEntry> {
        let is_it = |p: &PaneEntry| p.server_id == server_id && p.block_id == block_id;
        let panes = &self.ordered_panes;
        let beside = match panes.iter().position(is_it) {
            Some(at) => panes.get(row_after(at, panes.len(), after)),
            // The list does not have it yet, or not any more.
            None if after => panes.first(),
            None => panes.last(),
        };
        beside.filter(|pane| !is_it(pane))
    }

    /// The first pane after this one, or of all, whose agent waits for the user. After the last pane
    /// come those before this one.
    #[must_use]
    pub fn next_waiting(&self, open: Option<&PaneEntry>) -> Option<&PaneEntry> {
        let is_open = |p: &PaneEntry| {
            open.is_some_and(|open| p.server_id == open.server_id && p.block_id == open.block_id)
        };
        let at = self.ordered_panes.iter().position(is_open).map_or(0, |at| at + 1);
        let (before, after) = self.ordered_panes.split_at(at);
        let waits = |p: &&PaneEntry| p.agent_status() == Some(ProgramStatus::Blocked) && !is_open(p);
        after.iter().chain(before).find(waits)
    }

    #[must_use]
    pub fn find_pane(&self, server_id: &str, block_id: &str) -> Option<&PaneEntry> {
        self.ordered_panes
            .iter()
            .find(|p| p.server_id == server_id && p.block_id == block_id)
    }

    /// Returns whether that is news about a pane in the list.
    pub fn set_status(&mut self, change: &StatusChange) -> bool {
        let Some(server) = self.servers.iter_mut().find(|s| s.server_id == change.server_id) else {
            return false;
        };
        let Some(block) = blocks_mut(&mut server.sessions).find(|b| b.block_id == change.block_id) else {
            return false;
        };
        let status = Some(change.status);
        if core::mem::replace(&mut block.status, status) == status {
            return false;
        }
        let in_rows = self.rows.iter_mut().filter_map(|row| match &mut row.kind {
            PickerRowKind::Pane(pane) => Some(pane),
            _ => None,
        });
        for pane in self.ordered_panes.iter_mut().chain(in_rows) {
            if pane.server_id == change.server_id && pane.block_id == change.block_id {
                pane.status = status;
            }
        }
        true
    }

    /// The key that the pane has, 6 to 10 for `F6` to `F10`.
    #[must_use]
    pub fn hotkey_for_pane(&self, server_id: &str, block_id: &str) -> Option<u8> {
        tag_of(&self.tags, server_id, block_id)
    }

    fn build_rows(&mut self) {
        self.ordered_panes = collect_ordered_panes_multi(&self.servers);
        self.rows = match &self.filter {
            Some(query) => build_filtered_rows(&self.servers, query),
            None => build_picker_rows(&self.servers, &self.collapsed_ids),
        };
        for row in &mut self.rows {
            if let PickerRowKind::Pane(pane) = &row.kind
                && let Some(key) = tag_of(&self.tags, &pane.server_id, &pane.block_id)
            {
                row.badge = format!("F{key}");
            }
        }
    }

    /// Lists only panes that match, or everything again. The selection stays if it can.
    pub fn set_filter(&mut self, filter: Option<String>) {
        self.filter = filter;
        self.rebuild_rows(None);
    }

    /// Selects the pane, unfolding what hides it.
    pub fn select_pane(&mut self, pane: &PaneEntry) {
        for id in [&pane.session_id, &pane.window_id] {
            let id = scoped_row_id(&pane.server_id, id);
            self.collapsed_ids.retain(|c| *c != id);
        }
        let server = server_row_id(&pane.server_id, machine_of(&pane.server_id, &pane.session_id));
        self.collapsed_ids.retain(|c| *c != server);
        self.rebuild_rows(Some(&scoped_row_id(&pane.server_id, &pane.block_id)));
    }

    /// Adds a pane that was just made, before the server sends a new list.
    pub fn insert_pane(&mut self, pane: &PaneEntry) {
        let Some(srv) = self.servers.iter_mut().find(|s| s.server_id == pane.server_id) else {
            return;
        };
        let known = srv.sessions.iter().position(|s| s.session_id == pane.session_id);
        let session = known.unwrap_or_else(|| {
            // The last one of its machine.
            let machine = machine_of(&pane.server_id, &pane.session_id);
            let is_there = |s: &SessionNode| machine_of(&pane.server_id, &s.session_id) == machine;
            let at = srv.sessions.iter().rposition(is_there).map_or(srv.sessions.len(), |at| at + 1);
            srv.sessions.insert(at, SessionNode {
                session_id: pane.session_id.clone(),
                label: pane.session_label.clone(),
                active_window_id: None,
                windows: Vec::new(),
            });
            at
        });
        let block = BlockNode {
            block_id: pane.block_id.clone(),
            title: pane.title.clone(),
            folder_len: pane.folder_len,
            creator_name: pane.creator_name.clone(),
            flavor: String::new(),
            agent: pane.agent,
            status: pane.status,
            focused: pane.focused,
            is_terminal: true,
        };
        let windows = &mut srv.sessions[session].windows;
        let known = windows.iter_mut().find(|win| win.window_id == pane.window_id);
        if let Some(layer) = known.and_then(|win| win.layers.first_mut()) {
            layer.blocks.push(block);
            self.rebuild_rows(None);
            return;
        }
        let is_unnamed = is_default_window_label(&pane.window_id, &pane.window_label);
        let label = if is_unnamed { text::tab_number(windows.len() + 1) } else { pane.window_label.clone() };
        windows.push(WindowNode {
            window_id: pane.window_id.clone(),
            label,
            active: false,
            focused_block_id: None,
            layers: alloc::vec![LayerNode {
                layer_id: String::new(),
                kind: String::new(),
                layout: None,
                blocks: alloc::vec![block],
            }],
        });
        self.rebuild_rows(None);
    }

    /// Takes a pane that is gone off the list, before the server sends a new one.
    pub fn remove_pane(&mut self, server_id: &str, block_id: &str) {
        let Some(srv) = self.servers.iter_mut().find(|s| s.server_id == server_id) else {
            return;
        };
        for session in &mut srv.sessions {
            for layer in session.windows.iter_mut().flat_map(|win| &mut win.layers) {
                layer.blocks.retain(|b| b.block_id != block_id);
            }
            session.windows.retain(|win| win.layers.iter().any(|l| !l.blocks.is_empty()));
        }
        srv.sessions.retain(|session| !session.windows.is_empty());
        let id = scoped_row_id(server_id, block_id);
        let selected = self.selected_row().filter(|row| row.id == id).map(|_| self.selected);
        self.rebuild_rows(None);
        // The one that took its place, or else the one above.
        if let Some(at) = selected {
            let upto = self.rows.len().min(at + 1);
            let is_pane = |row: &PickerRow| matches!(row.kind, PickerRowKind::Pane(_));
            if let Some(near) = self.rows[..upto].iter().rposition(is_pane) {
                self.selected = near;
            }
        }
    }

    pub fn remove_session(&mut self, server_id: &str, session_id: &str) {
        let Some(srv) = self.servers.iter_mut().find(|s| s.server_id == server_id) else {
            return;
        };
        srv.sessions.retain(|session| session.session_id != session_id);
        let id = scoped_row_id(server_id, session_id);
        let selected = self.selected_row().filter(|row| row.id == id).map(|_| self.selected);
        self.rebuild_rows(None);
        // The one that took its place, or else the one above, or else the server.
        if let Some(at) = selected {
            let is_session = |row: &PickerRow| matches!(row.kind, PickerRowKind::Session);
            let is_near = |row: &PickerRow| is_session(row) || row.depth == 0;
            self.selected = if self.rows.get(at).is_some_and(is_session) {
                at
            } else {
                self.rows[..at].iter().rposition(is_near).unwrap_or(0)
            };
        }
    }

    pub fn rebuild_rows(&mut self, prefer_id: Option<&str>) {
        let prev_id = prefer_id
            .map(ToString::to_string)
            .or_else(|| self.rows.get(self.selected).map(|r| r.id.clone()));
        self.build_rows();
        if let Some(id) = prev_id
            && let Some(idx) = self.rows.iter().position(|r| r.id == id)
        {
            self.selected = idx;
            return;
        }
        self.selected = default_picker_selection(&self.rows);
    }

    /// Moves to the row below or above. The first one comes after the last. Returns whether it did.
    pub fn move_around(&mut self, down: bool) -> bool {
        let to = row_after(self.selected, self.rows.len(), down);
        core::mem::replace(&mut self.selected, to) != to
    }

    /// Moves the selection by up to this many rows, but not past the ends. Returns whether it did.
    pub fn move_by(&mut self, rows: isize) -> bool {
        let last = self.rows.len().saturating_sub(1);
        let to = self.selected.saturating_add_signed(rows).min(last);
        core::mem::replace(&mut self.selected, to) != to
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

    /// Toggles collapse/expand on a container row (server, session or tab).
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
                    folder_len: 0,
                    agent: None,
                    status: None,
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
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        data_hello_and_welcome_roundtrip,
        control_hello_is_compact,
        foreground_process_names_the_agent,
        titles_end_with_the_folder,
        parse_session_view_and_build_tree_rows,
        theme_payload_and_app_client_filter,
        parse_rex_notifications_for_desktop_and_program_status,
        program_status_is_that_of_the_root_record,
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

    fn foreground_process_names_the_agent() {
        let parse = |foreground: Value| {
            let mut meta = TerminalBlockMeta::default();
            let resp = serde_json::json!({ "home": "/home/me", "foreground": foreground });
            parse_terminal_process_resp(&resp, &mut meta);
            (meta.fg_name, meta.agent)
        };
        let wrapped = serde_json::json!({ "pid": 1, "name": ".claude-wrapped", "argv0": "claude" });
        assert_eq!(parse(wrapped), (String::from("claude"), Some(Agent::Claude)));
        let script = serde_json::json!({ "name": "node", "argv0": "node", "script": "/usr/bin/gemini" });
        assert_eq!(parse(script), (String::from("gemini"), Some(Agent::Gemini)));
        let shell = serde_json::json!({ "name": "zsh", "argv0": "-zsh" });
        assert_eq!(parse(shell), (String::from("zsh"), None));
        assert_eq!(parse(Value::Null), (String::new(), None));
    }

    fn titles_end_with_the_folder() {
        let title = |fg: &str, osc: &str, cwd: &str, label: &str| {
            let meta = TerminalBlockMeta {
                osc_title: osc.to_string(),
                fg_name: fg.to_string(),
                cwd: cwd.to_string(),
                ..Default::default()
            };
            let (title, folder_len) = format_pane_display_title(label, &meta);
            let (name, folder) = title.split_at(title.len() - folder_len);
            (String::from(name), String::from(folder))
        };
        let parts = |name: &str, folder: &str| (String::from(name), String::from(folder));
        assert_eq!(title("zsh", "", "~/src", "shell"), parts("zsh ", "~/src"));
        assert_eq!(title("zsh", "/tmp", "~/src", ""), parts("zsh ", "/tmp"));
        assert_eq!(title("pi", "", "~/pico-term", ""), parts("pi ", "~/pico-term"));
        assert_eq!(title("claude", "Fix /login", "~/src", ""), parts("claude · Fix /login", ""));
        assert_eq!(title("", "", "~/源码", ""), parts("", "~/源码"));
        assert_eq!(title("zsh", "", "~/src", "~/mine"), parts("~/mine", ""));
        assert_eq!(title("", "", "", ""), parts("shell", ""));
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
                machines: Vec::new(),
                loaded: true,
            },
            ServerNode {
                server_id: String::from("srv:1"),
                label: String::from("Home Lab · 192.168.1.80"),
                config_idx: Some(1),
                state: ServerConnState::Connected,
                sessions: alloc::vec![node.clone()],
                machines: Vec::new(),
                loaded: true,
            },
            ServerNode {
                server_id: String::from("srv:2"),
                label: String::from("Offline · 10.0.0.9"),
                config_idx: Some(2),
                state: ServerConnState::Disconnected,
                sessions: Vec::new(),
                machines: Vec::new(),
                loaded: true,
            },
        ];
        let rows = build_picker_rows(&servers, &[]);
        let shown = |rows: &[PickerRow]| -> Vec<(usize, String, String)> {
            rows.iter().map(|r| (r.depth, r.label.clone(), r.badge.clone())).collect()
        };
        let row = |depth, label: &str, badge: &str| (depth, String::from(label), String::from(badge));
        let server = |name| {
            [
                row(0, name, ""),
                row(1, "work", ""),
                row(2, "Tab 1", ""),
                row(3, "shell", ""),
                row(3, "vim", ""),
            ]
        };
        let mut expected = server("MacBook").to_vec();
        expected.extend(server("Home Lab"));
        expected.push(row(0, "Offline", "Offline"));
        assert_eq!(shown(&rows), expected);
        assert_eq!(rows[4].ancestor_cont, [false, false]);
        assert!(rows[1].is_last);
        assert_eq!(default_picker_selection(&rows), 3);

        // A tab with one pane still has a row for each, so that there can be another of both.
        let mut single = servers[..1].to_vec();
        single[0].sessions[0].windows[0].layers[0].blocks.remove(0);
        let rows = build_picker_rows(&single, &[]);
        assert_eq!(rows.len(), 4);
        assert_eq!((rows[2].label.as_str(), rows[3].label.as_str()), ("Tab 1", "vim"));

        let collapsed = build_picker_rows(&servers[..2], &[String::from("srv:0/window:w1")]);
        assert_eq!(collapsed.len(), 8);
        assert_eq!(collapsed[2].badge, "2 panes");
        assert_eq!(build_picker_rows(&servers[..2], &[String::from("srv:0")]).len(), 6);
        // What is folded says how many there are of what is right below it.
        for (id, at, badge) in [("srv:0", 0, "1 session"), ("srv:0/session:s1", 1, "1 tab")] {
            assert_eq!(build_picker_rows(&servers, &[String::from(id)])[at].badge, badge);
        }

        let mut st = TreePickerState::new();
        assert_eq!((st.rows.len(), st.rows[0].label.as_str()), (1, "Add server"));
        assert_eq!(st.new_beside(), New::Server);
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
        // Nobody knows yet what is on them.
        assert_eq!(st.rows.len(), 2);
        st.set_server_sessions("srv:0", alloc::vec![node.clone()], None);
        st.set_server_sessions("srv:1", alloc::vec![node.clone()], None);

        // Panes have the keys that they were given, whatever their place is.
        let tag = |key, server: &str, block: &str| PaneTag {
            key,
            server: String::from(server),
            block: String::from(block),
        };
        st.set_tags(alloc::vec![tag(6, "srv:1", "block:bbbb2222"), tag(9, "srv:0", "gone")]);
        assert_eq!(st.pane_for_hotkey(6).unwrap().server_id, "srv:1");
        assert!([7, 9].iter().all(|&key| st.pane_for_hotkey(key).is_none()));
        assert_eq!(st.hotkey_for_pane("srv:1", "block:bbbb2222"), Some(6));
        assert_eq!(st.hotkey_for_pane("srv:0", "block:bbbb2222"), None);
        assert_eq!((st.rows[4].badge.as_str(), st.rows[9].badge.as_str()), ("", "F6"));

        // Next to a pane are those of other servers too, all around.
        let beside = |server: &str, block: &str, after| {
            let pane = st.pane_beside(server, block, after).unwrap();
            (pane.server_id.clone(), pane.title.clone())
        };
        let pane = |server: &str, title: &str| (String::from(server), String::from(title));
        assert_eq!(beside("srv:0", "block:bbbb2222", true), pane("srv:1", "shell"));
        assert_eq!(beside("srv:1", "block:bbbb2222", true), pane("srv:0", "shell"));
        assert_eq!(beside("srv:0", "block:aaaa1111", false), pane("srv:1", "vim"));
        assert_eq!(beside("srv:0", "gone", true), pane("srv:0", "shell"));
        assert_eq!(beside("srv:0", "gone", false), pane("srv:1", "vim"));

        // Finding looks at all the names.
        st.set_filter(Some(String::from("LAB vi")));
        assert_eq!(st.rows.len(), 1);
        assert_eq!((st.rows[0].server_id.as_str(), st.rows[0].badge.as_str()), ("srv:1", "F6"));
        st.set_filter(Some(String::from("nothing")));
        assert!(st.rows.is_empty() && st.selected_row().is_none());
        st.set_filter(None);
        assert_eq!(st.rows.len(), 10);

        // The first row comes after the last, but only one by one.
        st.selected = 0;
        assert!(!st.move_by(-5));
        assert!(st.move_around(false));
        assert_eq!(st.selected, 9);
        assert!(!st.move_by(5));
        assert!(st.move_around(true));
        assert_eq!(st.selected, 0);

        // Selecting a pane unfolds what hides it.
        let pane = st.pane_for_hotkey(6).unwrap().clone();
        st.collapsed_ids = [0, 5, 6].map(|at: usize| st.rows[at].id.clone()).into();
        st.select_pane(&pane);
        assert_eq!((st.selected, st.rows.len()), (5, 6));
        st.remove_pane("srv:1", "block:bbbb2222");
        assert!(st.find_pane("srv:1", "block:bbbb2222").is_none());
        assert_eq!((st.selected, st.rows.len()), (4, 5));
        assert!(st.pane_for_hotkey(6).is_none());

        // Another one of what is selected.
        let server_id = || String::from("srv:1");
        let session_id = || String::from("session:s1");
        let (window_id, block_id) = (String::from("window:w1"), String::from("block:aaaa1111"));
        let pane = New::Pane { server_id: server_id(), session_id: session_id(), window_id, block_id };
        let tab = New::Tab { server_id: server_id(), session_id: session_id() };
        let session = New::Session { server_id: server_id(), near: session_id() };
        for (at, new) in [(4, pane), (3, tab.clone()), (2, session), (1, New::Server)] {
            st.selected = at;
            assert_eq!(st.new_beside(), new);
        }
        // Where there is nothing, a row makes the first one.
        let mut empty = node;
        empty.windows.clear();
        st.set_server_sessions("srv:1", alloc::vec![empty], None);
        let last = |st: &TreePickerState| {
            let row = st.rows.last().unwrap();
            (st.rows.len(), row.depth, row.label.clone(), row.kind.clone())
        };
        assert_eq!(last(&st), (4, 2, String::from("Add tab"), PickerRowKind::Add(tab)));
        assert_eq!(st.rows[3].parent_idx, Some(2));
        st.set_server_sessions("srv:1", Vec::new(), None);
        let session = New::Session { server_id: server_id(), near: String::new() };
        assert_eq!(last(&st), (3, 1, String::from("Add session"), PickerRowKind::Add(session)));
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
                    "info": { "kind": "app", "name": "pico-term" }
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

    fn program_status_is_that_of_the_root_record() {
        let parse = |name: &str, payload: Value| {
            let event = serde_json::json!({"type": "session_event", "payload": {"session_id": "session:1", "event": {
                "type": "block_event",
                "payload": {"block_id": "block:def", "name": name, "payload": payload}
            }}});
            let change = parse_rex_status("srv:0", &event)?;
            assert_eq!((change.server_id.as_str(), change.block_id.as_str()), ("srv:0", "block:def"));
            Some(change.status)
        };
        let report = |record: Value| parse("program_status_changed", serde_json::json!({"record": record}));
        let removed = |ids: Value| parse("program_status_removed", serde_json::json!({"ids": ids}));
        assert_eq!(report(serde_json::json!({"state": "working"})), Some(ProgramStatus::Working));
        assert_eq!(report(serde_json::json!({"state": "napping"})), Some(ProgramStatus::Idle));
        assert_eq!(report(serde_json::json!({"state": "done", "id": "sub"})), None);
        assert_eq!(removed(serde_json::json!(["sub"])), None);
        assert_eq!(removed(serde_json::json!(["sub", ""])), Some(ProgramStatus::Silent));
        assert_eq!(parse("title_changed", Value::Null), None);

        let answer = |records: Value| parse_program_status_resp(&serde_json::json!({"records": records}));
        let sub = serde_json::json!({"id": "sub", "state": "done"});
        assert_eq!(answer(serde_json::json!([sub, {"state": "blocked"}])), ProgramStatus::Blocked);
        assert_eq!(answer(serde_json::json!([sub])), ProgramStatus::Silent);
        assert_eq!(answer(serde_json::json!([])), ProgramStatus::Silent);
    }
}
