//! Rex control (`rex.control.v1`) and terminal data (`rex.data.terminal.v1`)
//! wire protocol codecs, `#![no_std]` + `alloc`.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::{Agent, program_name};
use crate::config::ThemeMode;
use crate::events::{
    ProgramStatus, RexNotification, SizeChange, StatusChange, status_summary, truncate_summary,
};
use crate::text;
use crate::tree::{BlockNode, LayerNode, LayoutTree, SessionNode, WindowNode};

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
    Welcome,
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
pub fn encode_control_hello(platform: &str, label: Option<&str>) -> String {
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
    };
    serde_json::to_string(&msg).expect("hello serialization cannot fail")
}

/// Encodes a `rex.control.v1` JSON RPC request frame.
///
/// # Errors
/// If the payload cannot be JSON.
pub fn encode_control_request<P: Serialize>(
    id: u64,
    method: &str,
    payload: &P,
) -> Result<(String, String), ProtocolError> {
    let id_str = format!("{id}");
    let req = ControlRequest { kind: "request", id: &id_str, method, payload };
    let text = serde_json::to_string(&req).map_err(|_| ProtocolError::Json)?;
    Ok((id_str, text))
}

fn str_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn array_at<'a>(value: &'a Value, key: &str) -> Option<&'a Vec<Value>> {
    value.get(key)?.as_array()
}

/// The title of a block, or else its label.
fn block_title(block: &Value) -> Option<&str> {
    let given = |key| str_at(block, key).filter(|s| !s.is_empty());
    given("title").or_else(|| given("label"))
}

/// # Errors
/// If it is no message that we know.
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
    SessionCreatePayload { initial_windows: [InitialWindowSpec { layout: SHELL_LAYOUT }] }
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
pub const SHELL_LAYOUT: LayoutNodeSpec<'static> =
    LayoutNodeSpec { block: BlockSpec { flavor: TERMINAL_SHELL_FLAVOR } };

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

/// An event of a block, from a `rex.control.v1` `ControlIncoming::Event.payload`.
struct BlockEvent<'a> {
    session_id: &'a str,
    block_id: &'a str,
    name: &'a str,
    payload: Option<&'a Value>,
}

impl<'a> BlockEvent<'a> {
    fn parse(event_payload: &'a Value) -> Option<Self> {
        let ev_type = str_at(event_payload, "type")?;
        let (session_id, block_ev) = if ev_type == "session_event" {
            let sp = event_payload.get("payload")?;
            let sid = str_at(sp, "session_id").unwrap_or("");
            (sid, sp.get("event")?)
        } else if ev_type == "block_event" {
            ("", event_payload)
        } else {
            return None;
        };

        if str_at(block_ev, "type") != Some("block_event") {
            return None;
        }
        let bp = block_ev.get("payload")?;
        Some(Self {
            session_id,
            block_id: str_at(bp, "block_id")?,
            name: str_at(bp, "name")?,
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

/// Parses a `rex.control.v1` `ControlIncoming::Event.payload` for the new size of a terminal.
#[must_use]
pub fn parse_rex_size(server_id: &str, event_payload: &Value) -> Option<SizeChange> {
    let event = BlockEvent::parse(event_payload).filter(|event| event.name == "size_changed")?;
    let number = |key| u16::try_from(event.payload?.get(key)?.as_u64()?).ok();
    Some(SizeChange {
        server_id: server_id.to_string(),
        block_id: event.block_id.to_string(),
        cols: number("columns")?,
        rows: number("rows")?,
    })
}

/// Parses a `rex.control.v1` `ControlIncoming::Event.payload` for terminal completion /
/// attention notifications (`desktop_notification` or `program_status_changed` with
/// state `done`, `blocked`, or `error`).
#[must_use]
pub fn parse_rex_notification(server_id: &str, event_payload: &Value) -> Option<RexNotification> {
    let BlockEvent { session_id, block_id, name, payload: inner } =
        BlockEvent::parse(event_payload)?;
    let summary = match name {
        "desktop_notification" => {
            let title =
                inner.and_then(|p| p.get("title")).and_then(|v| v.as_str()).unwrap_or("").trim();
            let body =
                inner.and_then(|p| p.get("body")).and_then(|v| v.as_str()).unwrap_or("").trim();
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
            if str_at(inner, "reason") == Some("clear") {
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
    let Some(arr) = array_at(val, "clients") else {
        return out;
    };
    for client in arr {
        let state = str_at(client, "connection_state").unwrap_or("");
        if state != "connected" {
            continue;
        }
        let Some(info) = client.get("info") else {
            continue;
        };
        let kind = str_at(info, "kind").unwrap_or("");
        let name = str_at(info, "name").unwrap_or("");
        if kind != "app" || name == "pico-term" {
            continue;
        }
        if let Some(id) = str_at(client, "client_id") {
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
    if let Some(t) = str_at(val, "title") {
        meta.osc_title = t.trim().to_string();
    }
    meta.title_owner_pid = val
        .get("owner")
        .and_then(|o| o.get("pid"))
        .and_then(serde_json::Value::as_u64)
        .and_then(|pid| pid.try_into().ok());
}

pub fn parse_terminal_process_resp(val: &Value, meta: &mut TerminalBlockMeta) {
    let home = str_at(val, "home").unwrap_or("");
    if let Some(fg) = val.get("foreground") {
        // The script that an interpreter runs says the most.
        meta.set_program(
            ["script", "argv0", "name"].map(|key| fg.get(key).and_then(Value::as_str)),
        );
        meta.fg_pid = fg.get("pid").and_then(Value::as_u64).and_then(|pid| pid.try_into().ok());
        if let Some(cwd) = str_at(fg, "cwd") {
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

/// The name that someone gave the window, or nothing.
fn window_name(window_id: &str, label: &str) -> String {
    String::from(if is_default_window_label(window_id, label) { "" } else { label })
}

/// Returns true if `com.superlogical.terminal.modes` reports the alternate screen
/// (e.g. `vim`, `less`, `htop`, full-screen TUI apps).
#[must_use]
pub fn is_alternate_screen(modes_resp: &Value) -> bool {
    str_at(modes_resp, "screen").is_some_and(|s| s == "alternate")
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub session_id: String,
    pub label: String,
}

fn parse_layout_tree(value: &Value) -> Option<LayoutTree> {
    if let Some(block_id) = str_at(value, "block_id") {
        return Some(LayoutTree::Leaf { block_id: block_id.to_string() });
    }
    if let Some(split) = value.get("split") {
        let before = parse_layout_tree(split.get("before")?)?;
        let after = parse_layout_tree(split.get("after")?)?;
        return Some(LayoutTree::Split { before: Box::new(before), after: Box::new(after) });
    }
    None
}

/// Parses a `session.view` or `session.attach` (`{"view": ...}`) JSON object into
/// a full hierarchical `SessionNode` (Sessions -> Tabs/Windows -> Layers -> Splits -> Blocks/Panes).
pub fn parse_session_view(value: &Value) -> Option<SessionNode> {
    let view = value.get("view").unwrap_or(value);
    let session_id = str_at(view, "session_id")?.to_string();
    let label = str_at(view, "label").filter(|s| !s.is_empty()).unwrap_or(&session_id).to_string();
    let active_window_id = str_at(view, "active_window_id").map(ToString::to_string);

    let mut windows = Vec::new();
    if let Some(win_arr) = array_at(view, "windows") {
        for win in win_arr {
            let Some(window_id) = str_at(win, "window_id") else {
                continue;
            };
            let window_label =
                str_at(win, "label").filter(|s| !s.is_empty()).unwrap_or(window_id).to_string();
            let focused_block_id = str_at(win, "focused_block_id").map(ToString::to_string);

            let mut layers = Vec::new();
            if let Some(layer_arr) = array_at(win, "layers") {
                for (li, layer) in layer_arr.iter().enumerate() {
                    let layer_id = str_at(layer, "layer_id")
                        .map_or_else(|| format!("{window_id}:layer:{li}"), ToString::to_string);
                    let kind = str_at(layer, "kind").unwrap_or("tiled").to_string();
                    let layout = layer.get("layout").and_then(parse_layout_tree);

                    let mut blocks = Vec::new();
                    if let Some(block_arr) = array_at(layer, "blocks") {
                        for block in block_arr {
                            let Some(block_id) = str_at(block, "block_id") else {
                                continue;
                            };
                            let creator_name =
                                str_at(block, "creator_name").unwrap_or_default().to_string();
                            let flavor = str_at(block, "flavor").unwrap_or_default().to_string();
                            let title = block_title(block).unwrap_or(&window_label).to_string();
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

                    layers.push(LayerNode { layer_id, kind, layout, blocks });
                }
            }

            windows.push(WindowNode {
                active: active_window_id.as_deref() == Some(window_id),
                window_id: window_id.to_string(),
                label: window_name(window_id, &window_label),
                focused_block_id,
                layers,
            });
        }
    }

    Some(SessionNode { session_id, label, active_window_id, windows })
}

/// Parses `session.list` response (`{"sessions": [...]}`) into session summaries.
#[must_use]
pub fn parse_session_list(value: &Value) -> Vec<SessionSummary> {
    let sessions = array_at(value, "sessions").into_iter().flatten();
    sessions
        .filter_map(|s| {
            Some(SessionSummary {
                session_id: str_at(s, "session_id")?.to_string(),
                label: str_at(s, "label")?.to_string(),
            })
        })
        .collect()
}

/// Binary WELCOME decoded from `/api/data` (`rex.data.terminal.v1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataWelcome {
    pub token: [u8; 16],
    pub retention_ms: u32,
    pub nonce: u64,
}

/// Encodes the 17-byte `/api/data` HELLO frame (`[0x01, ticket[16]]`).
///
/// # Errors
/// If the ticket is not 16 bytes in Base64.
pub fn encode_data_hello(ticket_b64url: &str) -> Result<[u8; 17], ProtocolError> {
    let decoded =
        URL_SAFE_NO_PAD.decode(ticket_b64url).map_err(|_| ProtocolError::InvalidTicket)?;
    if decoded.len() != 16 {
        return Err(ProtocolError::InvalidTicket);
    }
    let mut out = [0u8; 17];
    out[0] = 0x01;
    out[1..17].copy_from_slice(&decoded);
    Ok(out)
}

/// Decodes the 32-byte `/api/data` WELCOME (or REJECT `0x82`) frame.
///
/// # Errors
/// If the server rejects us, or it is no such frame.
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
    Ok(DataWelcome { token, retention_ms, nonce })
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
        theme_payload_and_app_client_filter,
        parse_rex_notifications_for_desktop_and_program_status,
        program_status_is_that_of_the_root_record,
        size_changes_name_the_terminal,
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
        let h = encode_control_hello("other", Some("picocalc"));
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
        let script =
            serde_json::json!({ "name": "node", "argv0": "node", "script": "/usr/bin/gemini" });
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
        assert_eq!(parse_other_app_client_ids(&list), alloc::vec![String::from("client:rex-mac")]);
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

    fn block_event(name: &str, payload: &Value) -> Value {
        serde_json::json!({"type": "session_event", "payload": {"session_id": "session:1", "event": {
            "type": "block_event",
            "payload": {"block_id": "block:def", "name": name, "payload": payload}
        }}})
    }

    fn size_changes_name_the_terminal() {
        let size = serde_json::json!({"columns": 132, "rows": 50, "owner": "client:1"});
        let change = parse_rex_size("srv:0", &block_event("size_changed", &size)).unwrap();
        assert_eq!((change.server_id.as_str(), change.block_id.as_str()), ("srv:0", "block:def"));
        assert_eq!((change.cols, change.rows), (132, 50));
        assert_eq!(parse_rex_size("srv:0", &block_event("title_changed", &size)), None);
    }

    fn program_status_is_that_of_the_root_record() {
        let parse = |name: &str, payload: Value| {
            let change = parse_rex_status("srv:0", &block_event(name, &payload))?;
            assert_eq!(
                (change.server_id.as_str(), change.block_id.as_str()),
                ("srv:0", "block:def")
            );
            Some(change.status)
        };
        let report =
            |record: Value| parse("program_status_changed", serde_json::json!({"record": record}));
        let removed = |ids: Value| parse("program_status_removed", serde_json::json!({"ids": ids}));
        assert_eq!(report(serde_json::json!({"state": "working"})), Some(ProgramStatus::Working));
        assert_eq!(report(serde_json::json!({"state": "napping"})), Some(ProgramStatus::Idle));
        assert_eq!(report(serde_json::json!({"state": "done", "id": "sub"})), None);
        assert_eq!(removed(serde_json::json!(["sub"])), None);
        assert_eq!(removed(serde_json::json!(["sub", ""])), Some(ProgramStatus::Silent));
        assert_eq!(parse("title_changed", Value::Null), None);

        let answer =
            |records: Value| parse_program_status_resp(&serde_json::json!({"records": records}));
        let sub = serde_json::json!({"id": "sub", "state": "done"});
        assert_eq!(answer(serde_json::json!([sub, {"state": "blocked"}])), ProgramStatus::Blocked);
        assert_eq!(answer(serde_json::json!([sub])), ProgramStatus::Silent);
        assert_eq!(answer(serde_json::json!([])), ProgramStatus::Silent);
    }
}
