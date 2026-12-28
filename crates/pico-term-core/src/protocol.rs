//! Rex control (`rex.control.v1`) and terminal data (`rex.data.terminal.v1`)
//! wire protocol codecs, `#![no_std]` + `alloc`.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::agent::{Agent, program_name};
use crate::config::{ServerId, ThemeMode};
use crate::events::{
    ProgramStatus, RexNotification, SizeChange, StatusChange, status_summary, truncate_summary,
};
use crate::fixed::{cut, whole};
use crate::json::{Array, Json, Object, Quoted, Str, array_at, number_at, str_at, string_at};
use crate::panes::{MAX_ID, MAX_TITLE, NewBlock, Panes, Title};
use crate::text;
use crate::tree::PaneEntry;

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

/// A message on the control stream.
#[derive(Debug)]
pub enum ControlIncoming<'a> {
    Welcome,
    Response {
        id: u64,
        /// The server refused the request.
        failed: bool,
    },
    Event(Json<'a>),
    Unknown,
}

/// Encodes the initial `rex.control.v1` HELLO frame.
#[must_use]
pub fn encode_control_hello(platform: &str, label: &str) -> String {
    let client = Object::new()
        .text("kind", "app")
        .text("platform", platform)
        .text("name", "pico-term")
        .text("version", env!("CARGO_PKG_VERSION"))
        .text("label", label);
    Object::new()
        .text("type", "hello")
        // 37 is the first that can format only a part of a terminal.
        .with("api_revision", 37)
        .with("api_min_revision", 0)
        .with("client", client)
        .end()
}

/// Encodes a `rex.control.v1` JSON RPC request frame. `payload` is JSON.
#[must_use]
pub fn encode_control_request(id: u64, method: &str, payload: &str) -> String {
    Object::new()
        .text("type", "request")
        .with("id", format_args!("\"{id}\""))
        .text("method", method)
        .with("payload", payload)
        .end()
}

/// The title of a block, or else its label.
fn block_title(block: Json<'_>) -> Option<Str<'_>> {
    let given = |key| str_at(block, key).filter(|s| !s.is_empty());
    given("title").or_else(|| given("label"))
}

/// `None` if it is no message of the protocol.
#[must_use]
pub fn decode_control_incoming(message: Json<'_>) -> Option<ControlIncoming<'_>> {
    let kind = str_at(message, "type")?;
    Some(if kind == "welcome" {
        ControlIncoming::Welcome
    } else if kind == "response" {
        let id = string_at(message, "id").parse().ok()?;
        let failed = message.get("error").is_some_and(|error| !error.is_null());
        ControlIncoming::Response { id, failed }
    } else if kind == "event" {
        ControlIncoming::Event(message.get("payload")?)
    } else {
        ControlIncoming::Unknown
    })
}

/// What a response has for the one who asked.
#[must_use]
pub fn response_payload(message: Json<'_>) -> Json<'_> {
    message.get("payload").unwrap_or(Json::NULL)
}

/// What the shell of a new pane, tab or session is made from.
#[must_use]
pub fn shell_layout() -> Object {
    Object::new().with("block", Object::new().text("flavor", TERMINAL_SHELL_FLAVOR))
}

#[derive(Debug, Clone, Copy)]
pub struct TerminalSetThemeArgs {
    pub background: &'static str,
    pub foreground: &'static str,
    pub cursor: &'static str,
    pub scheme: &'static str,
    pub palette: [&'static str; 16],
}

impl TerminalSetThemeArgs {
    #[must_use]
    pub fn to_json(&self) -> Object {
        let palette = self.palette.iter().map(|color| Quoted(Some(color)));
        Object::new()
            .text("background", self.background)
            .text("foreground", self.foreground)
            .text("cursor", self.cursor)
            .text("scheme", self.scheme)
            .with("palette", Array(palette))
    }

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

/// An event of a block, from a `rex.control.v1` `ControlIncoming::Event.payload`.
struct BlockEvent<'a> {
    session_id: String,
    block_id: String,
    name: Str<'a>,
    payload: Json<'a>,
}

impl<'a> BlockEvent<'a> {
    fn parse(event: Json<'a>) -> Option<Self> {
        let kind = str_at(event, "type")?;
        let (session_id, event) = if kind == "session_event" {
            let payload = event.get("payload")?;
            (string_at(payload, "session_id"), payload.get("event")?)
        } else {
            (String::new(), event)
        };
        str_at(event, "type").filter(|kind| *kind == "block_event")?;
        let payload = event.get("payload")?;
        Some(Self {
            session_id,
            block_id: str_at(payload, "block_id")?.to_string(),
            name: str_at(payload, "name")?,
            payload: payload.get("payload").unwrap_or(Json::NULL),
        })
    }
}

/// The status in the answer of `com.superlogical.terminal.program_status`. Records with an ID are
/// about parts of what the program does.
#[must_use]
pub fn parse_program_status_resp(answer: Json<'_>) -> ProgramStatus {
    let root = array_at(answer, "records").find(|record| record.get("id").is_none());
    ProgramStatus::of(&root.map_or_default(|record| string_at(record, "state")))
}

/// Reads a [`ControlIncoming::Event`] for what a program says that it does.
#[must_use]
pub fn parse_rex_status(server_id: ServerId, event: Json<'_>) -> Option<StatusChange> {
    let BlockEvent { block_id, name, payload, .. } = BlockEvent::parse(event)?;
    let status = if name == "program_status_changed" {
        let record = payload.get("record").filter(|record| record.get("id").is_none())?;
        ProgramStatus::of(&str_at(record, "state")?.to_string())
    } else if name == "program_status_removed" {
        // The program took it back, or ended.
        let is_root = |id: Json<'_>| id.as_str().is_some_and(Str::is_empty);
        array_at(payload, "ids").any(is_root).then_some(ProgramStatus::Silent)?
    } else {
        return None;
    };
    Some(StatusChange { server_id, block_id, status })
}

/// Reads a [`ControlIncoming::Event`] for the new size of a terminal.
#[must_use]
pub fn parse_rex_size(server_id: ServerId, event: Json<'_>) -> Option<SizeChange> {
    let event = BlockEvent::parse(event).filter(|event| event.name == "size_changed")?;
    Some(SizeChange {
        server_id,
        cols: number_at(event.payload, "columns")?,
        rows: number_at(event.payload, "rows")?,
        block_id: event.block_id,
    })
}

/// Reads a [`ControlIncoming::Event`] for terminal completion / attention notifications
/// (`desktop_notification` or `program_status_changed` with state `done`, `blocked`, or `error`).
#[must_use]
pub fn parse_rex_notification(server_id: ServerId, event: Json<'_>) -> Option<RexNotification> {
    let BlockEvent { session_id, block_id, name, payload } = BlockEvent::parse(event)?;
    let summary = if name == "desktop_notification" {
        let (title, body) = (string_at(payload, "title"), string_at(payload, "body"));
        match (body.trim(), title.trim()) {
            ("", "") => text::NOTICE_DONE.into(),
            ("", title) => truncate_summary(title, 40),
            (body, _) => truncate_summary(body, 40),
        }
    } else if name == "program_status_changed" {
        if str_at(payload, "reason").is_some_and(|reason| reason == "clear") {
            return None;
        }
        let record = payload.get("record")?;
        let [state, kind, title, msg] =
            ["state", "kind", "title", "msg"].map(|key| string_at(record, key));
        status_summary(&state, &kind, &title, &msg)?
    } else {
        return None;
    };
    Some(RexNotification { server_id, session_id, block_id, summary })
}

/// Extracts connected non-`pico-term` Rex app client IDs from a `client.list` response
/// so appearance changes (`client.appearance.switch_mode`) can be synced to desktop/mobile Rex apps.
#[must_use]
pub fn parse_other_app_client_ids(clients: Json<'_>) -> Vec<String> {
    let is = |value: Json<'_>, key, text: &str| str_at(value, key).is_some_and(|it| it == text);
    array_at(clients, "clients")
        .filter(|client| is(*client, "connection_state", "connected"))
        .filter(|client| {
            let info = client.get("info").unwrap_or(Json::NULL);
            is(info, "kind", "app") && !is(info, "name", "pico-term")
        })
        .filter_map(|client| Some(str_at(client, "client_id")?.to_string()))
        .collect()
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

pub fn parse_terminal_title_resp(answer: Json<'_>, meta: &mut TerminalBlockMeta) {
    meta.osc_title = string_at(answer, "title").trim().to_string();
    meta.title_owner_pid = answer.get("owner").and_then(|owner| number_at(owner, "pid"));
}

pub fn parse_terminal_process_resp(answer: Json<'_>, meta: &mut TerminalBlockMeta) {
    let Some(foreground) = answer.get("foreground") else {
        return;
    };
    // The script that an interpreter runs says the most.
    let names = ["script", "argv0", "name"].map(|key| string_at(foreground, key));
    meta.set_program(names.iter().map(|name| Some(name.as_str())));
    meta.fg_pid = number_at(foreground, "pid");
    meta.cwd = shorten_home(&string_at(foreground, "cwd"), &string_at(answer, "home"));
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
pub fn is_alternate_screen(modes: Json<'_>) -> bool {
    str_at(modes, "screen").is_some_and(|s| s == "alternate")
}

/// How many splits may be in each other.
const MAX_SPLITS: usize = 32;

/// Calls `found` with the ID of each block of a layout, from left to right and top to bottom.
fn walk_layout<'a>(node: Json<'a>, depth: usize, found: &mut dyn FnMut(Str<'a>)) {
    if let Some(block_id) = str_at(node, "block_id") {
        found(block_id);
    } else if let (Some(split), Some(depth)) = (node.get("split"), depth.checked_sub(1)) {
        for side in ["before", "after"].into_iter().filter_map(|side| split.get(side)) {
            walk_layout(side, depth, found);
        }
    }
}

/// Calls `found` with each block of a window as they are arranged in it, then with those that are not in
/// the arrangement. With each comes its ID.
fn for_each_block<'a>(win: Json<'a>, found: &mut dyn FnMut(Json<'a>, &str)) {
    for layer in array_at(win, "layers") {
        let layout = layer.get("layout").unwrap_or(Json::NULL);
        let blocks = || {
            let id = |block| Some((block, whole::<MAX_ID>(str_at(block, "block_id")?)?));
            array_at(layer, "blocks").filter_map(id)
        };
        walk_layout(layout, MAX_SPLITS, &mut |arranged| {
            if let Some((block, id)) = blocks().find(|(_, id)| arranged == id.as_str()) {
                found(block, &id);
            }
        });
        for (block, id) in blocks() {
            let mut is_arranged = false;
            walk_layout(layout, MAX_SPLITS, &mut |other| is_arranged |= other == id.as_str());
            if !is_arranged {
                found(block, &id);
            }
        }
    }
}

/// Calls `found` with each window of what `session.attach` answers, with its ID and its label.
fn for_each_window<'a>(view: Json<'a>, found: &mut dyn FnMut(Json<'a>, &str, &str)) {
    for win in array_at(view, "windows") {
        let Some(id) = str_at(win, "window_id").and_then(whole::<MAX_ID>) else {
            continue;
        };
        let label = str_at(win, "label").filter(|label| !label.is_empty());
        let label: Title = label.map_or_else(|| cut(&id), cut);
        found(win, &id, &label);
    }
}

/// The session in what `session.attach` answers.
fn session_view(answer: Json<'_>) -> Json<'_> {
    answer.get("view").unwrap_or(answer)
}

/// What a block is called before its terminal is asked: like the window if it has no name.
fn first_title(block: Json<'_>, window_label: &str) -> Title {
    block_title(block).map_or_else(|| cut(window_label), cut)
}

/// Adds what `session.attach` answers to `session`: its name, its windows and their blocks. Returns how
/// many blocks there was no room for, or `None` if it is no session.
pub(crate) fn read_session_view(
    answer: Json<'_>,
    panes: &mut Panes,
    session: usize,
) -> Option<usize> {
    let view = session_view(answer);
    let id = str_at(view, "session_id")?;
    let label = str_at(view, "label").filter(|label| !label.is_empty());
    panes.set_session_label(session, &cut::<MAX_TITLE>(label.unwrap_or(id)));
    let mut hidden = 0;
    for_each_window(view, &mut |win, window_id, label| {
        let focused = str_at(win, "focused_block_id");
        let mut tab = None;
        for_each_block(win, &mut |block, id| {
            let module: Title = cut(string_at(block, "creator_name"));
            let title = first_title(block, label);
            let new = NewBlock {
                id,
                title: &title,
                module: (module != TERMINAL_CREATOR).then_some(&module),
                focused: focused.is_some_and(|focused| focused == id),
                ..NewBlock::default()
            };
            // Without a block, the window is not there.
            tab = tab.or_else(|| panes.add_tab(session, window_id, &window_name(window_id, label)));
            if tab.and_then(|tab| panes.add_block(tab, &new)).is_none() {
                hidden += 1;
            }
        });
        if let Some(tab) = tab.filter(|&tab| panes.first_block(tab).is_none()) {
            panes.remove_tab(tab);
        }
    });
    Some(hidden)
}

/// The first terminal in what `session.attach` answers, of those in the window and with the ID, if there
/// are any to look for.
pub(crate) fn find_in_session_view(
    server_id: ServerId,
    answer: Json<'_>,
    window: Option<&str>,
    block: Option<&str>,
) -> Option<PaneEntry> {
    let view = session_view(answer);
    let session_id = str_at(view, "session_id")?.to_string();
    let label = Some(string_at(view, "label")).filter(|label| !label.is_empty());
    let session_label = label.unwrap_or_else(|| session_id.clone());
    let mut pane = None;
    for_each_window(view, &mut |win, window_id, label| {
        if window.is_some_and(|window| window != window_id) {
            return;
        }
        for_each_block(win, &mut |found, id| {
            let is_terminal =
                str_at(found, "creator_name").is_some_and(|creator| creator == TERMINAL_CREATOR);
            if pane.is_some() || !is_terminal || block.is_some_and(|block| block != id) {
                return;
            }
            pane = Some(PaneEntry {
                server_id,
                session_id: session_id.clone(),
                session_label: session_label.clone(),
                window_id: window_id.to_string(),
                window_label: window_name(window_id, label),
                block_id: id.to_string(),
                title: first_title(found, label).as_str().to_string(),
                folder_len: 0,
                agent: None,
                status: None,
                focused: str_at(win, "focused_block_id").is_some_and(|focused| focused == id),
            });
        });
    });
    pane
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
    use crate::config::ServerKind;
    use pico_term_vt::{Test, test_list};
    use serde_json::Value;

    const SRV: ServerId = ServerId::new(ServerKind::Rex, "srv");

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

    /// What `read` makes of the value, as if it came from a server.
    #[expect(clippy::missing_panics_doc, reason = "it is JSON")]
    pub fn sent<R>(value: &Value, read: impl FnOnce(Json<'_>) -> R) -> R {
        read(Json::parse(value.to_string().as_bytes()).unwrap())
    }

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
        let h = encode_control_hello("other", "picocalc");
        assert!(h.len() < 512);
        assert!(h.contains("\"type\":\"hello\""));
    }

    fn foreground_process_names_the_agent() {
        let parse = |foreground: Value| {
            let mut meta = TerminalBlockMeta::default();
            let resp = serde_json::json!({ "home": "/home/me", "foreground": foreground });
            sent(&resp, |resp| parse_terminal_process_resp(resp, &mut meta));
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
        let args = |mode| -> Value {
            let args = TerminalSetThemeArgs::for_mode(mode).to_json().end();
            serde_json::from_str(&args).unwrap()
        };
        let (dark, light) = (args(ThemeMode::Dark), args(ThemeMode::Light));
        assert_eq!(dark["scheme"], "dark");
        assert_eq!(dark["palette"].as_array().unwrap().len(), 16);
        assert_eq!(light["scheme"], "light");
        assert_eq!(light["background"], "#f8fafc");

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
            sent(&list, parse_other_app_client_ids),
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
        let n =
            sent(&desk, |event| parse_rex_notification(SRV, event)).expect("desktop notification");
        assert_eq!(n.server_id, SRV);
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
        let n2 = sent(&done, |event| parse_rex_notification(SRV, event)).expect("blocked status");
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
        assert!(sent(&working, |event| parse_rex_notification(SRV, event)).is_none());
    }

    fn block_event(name: &str, payload: &Value) -> Value {
        serde_json::json!({"type": "session_event", "payload": {"session_id": "session:1", "event": {
            "type": "block_event",
            "payload": {"block_id": "block:def", "name": name, "payload": payload}
        }}})
    }

    fn size_changes_name_the_terminal() {
        let size = serde_json::json!({"columns": 132, "rows": 50, "owner": "client:1"});
        let change =
            sent(&block_event("size_changed", &size), |event| parse_rex_size(SRV, event)).unwrap();
        assert_eq!((change.server_id, change.block_id.as_str()), (SRV, "block:def"));
        assert_eq!((change.cols, change.rows), (132, 50));
        assert_eq!(
            sent(&block_event("title_changed", &size), |event| parse_rex_size(SRV, event)),
            None
        );
    }

    fn program_status_is_that_of_the_root_record() {
        let parse = |name: &str, payload: Value| {
            let change = sent(&block_event(name, &payload), |event| parse_rex_status(SRV, event))?;
            assert_eq!((change.server_id, change.block_id.as_str()), (SRV, "block:def"));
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

        let answer = |records: Value| {
            sent(&serde_json::json!({"records": records}), parse_program_status_resp)
        };
        let sub = serde_json::json!({"id": "sub", "state": "done"});
        assert_eq!(answer(serde_json::json!([sub, {"state": "blocked"}])), ProgramStatus::Blocked);
        assert_eq!(answer(serde_json::json!([sub])), ProgramStatus::Silent);
        assert_eq!(answer(serde_json::json!([])), ProgramStatus::Silent);
    }
}
