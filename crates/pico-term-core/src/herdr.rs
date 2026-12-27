//! What the app asks of herdr-core, and the codec of its connection (`hc connect` over SSH).
//!
//! The connection starts with a line of JSON each way (`hello`), then carries frames:
//! `[channel u32 LE][kind u8][len u32 LE][payload]`. Channel 0 has JSON-RPC, the others streams.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::format;

use pico_term_vt::{Rgb, Terminal};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};

use crate::agent::program_name;
use crate::backend;
use crate::font::FontSize;
use crate::app::{HistoryPoll, PlatformHal};
use crate::config::ThemeMode;
use crate::protocol::{
    BlockNode, MachineNode, New, PaneEntry, ProgramStatus, RexNotification, ServerConnState, SessionNode,
    StatusChange, TerminalBlockMeta, TerminalSetThemeArgs, collect_ordered_panes, format_pane_display_title, status_summary,
};
use crate::psram::PsramStore;
use crate::scrollback::{
    PsramScrollback, SCROLLBACK_INDEX_BYTES, SCROLLBACK_MAX_LINES,
    SCROLLBACK_PSRAM_BASE, SCROLLBACK_PSRAM_CAP,
};
use crate::spaces::{self, Document, Labels};
use crate::text;

/// The first line to send. Frames follow the line that answers it.
pub const HELLO: &str =
    "{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"hello\",\"params\":{\"framed\":true,\"generation\":1}}\n";

/// Frame kinds.
pub const DATA: u8 = 0;
pub const CREDIT: u8 = 1;
pub const CLOSE: u8 = 2;

/// Longest JSON message to receive.
pub const MAX_MESSAGE: usize = 96 * 1024;

const HEADER: usize = 9;

/// Returns whether herdr-core accepted [`HELLO`], or `None` if `line` is something else, such as
/// what a login script printed.
#[must_use]
pub fn hello_accepted(line: &[u8]) -> Option<bool> {
    #[derive(Deserialize)]
    struct Hello {
        #[serde(rename = "jsonrpc")]
        _jsonrpc: IgnoredAny,
        result: Option<Framed>,
    }
    #[derive(Deserialize)]
    struct Framed {
        #[serde(default)]
        framed: bool,
    }
    let hello: Hello = serde_json::from_slice(line).ok()?;
    Some(hello.result.is_some_and(|result| result.framed))
}

#[must_use]
pub fn encode_frame(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(HEADER + payload.len());
    frame.extend_from_slice(&channel.to_le_bytes());
    frame.push(kind);
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(payload);
    frame
}

/// `params` is JSON.
#[must_use]
pub fn encode_request(id: u32, method: &str, params: &str) -> Vec<u8> {
    let request =
        format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"{method}\",\"params\":{params}}}");
    encode_frame(0, DATA, request.as_bytes())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Incoming<'a> {
    /// A whole message on channel 0.
    Message(Vec<u8>),
    /// A message on channel 0 that was too long to keep.
    TooLong,
    /// The next bytes of a stream.
    Stream { channel: u32, bytes: &'a [u8] },
    Close { channel: u32 },
}

/// Takes the connection apart as it arrives, without keeping stream bytes.
#[derive(Default)]
pub struct FrameDecoder {
    header: [u8; HEADER],
    header_len: usize,
    /// Bytes of the payload still to come.
    left: usize,
    message: Vec<u8>,
    skip: bool,
}

impl FrameDecoder {
    /// Takes the next part off the front of `input`, or returns `None` once it needs more.
    pub fn next<'a>(&mut self, input: &mut &'a [u8]) -> Option<Incoming<'a>> {
        loop {
            if self.header_len < HEADER {
                let n = input.len().min(HEADER - self.header_len);
                self.header[self.header_len..][..n].copy_from_slice(take(input, n));
                self.header_len += n;
                if self.header_len < HEADER {
                    return None;
                }
                self.left = u32::from_le_bytes([
                    self.header[5],
                    self.header[6],
                    self.header[7],
                    self.header[8],
                ]) as usize;
                self.message = Vec::new();
                self.skip = self.left > MAX_MESSAGE
                    || self.is_message() && self.message.try_reserve_exact(self.left).is_err();
            }
            let channel = u32::from_le_bytes([
                self.header[0],
                self.header[1],
                self.header[2],
                self.header[3],
            ]);
            let bytes = take(input, input.len().min(self.left));
            self.left -= bytes.len();
            if self.left == 0 {
                self.header_len = 0;
            }
            if self.is_message() {
                if !self.skip {
                    self.message.extend_from_slice(bytes);
                }
                if self.left > 0 {
                    return None;
                }
                return Some(if self.skip {
                    Incoming::TooLong
                } else {
                    Incoming::Message(core::mem::take(&mut self.message))
                });
            }
            match self.header[4] {
                DATA if !bytes.is_empty() => return Some(Incoming::Stream { channel, bytes }),
                CLOSE if self.left == 0 => return Some(Incoming::Close { channel }),
                _ if self.left > 0 => return None,
                _ => {}
            }
        }
    }

    fn is_message(&self) -> bool {
        self.header[..5] == [0, 0, 0, 0, DATA]
    }
}

fn take<'a>(input: &mut &'a [u8], n: usize) -> &'a [u8] {
    let (taken, rest) = input.split_at(n);
    *input = rest;
    taken
}

/// What the connection has to know of a response.
#[derive(Default, Deserialize)]
pub struct ResponseHead {
    pub id: Option<u32>,
    #[serde(default)]
    result: Option<OpenedChannel>,
    #[serde(default)]
    error: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct OpenedChannel {
    channel: Option<u32>,
}

impl ResponseHead {
    #[must_use]
    pub fn parse(message: &[u8]) -> Self {
        serde_json::from_slice(message).unwrap_or_default()
    }

    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.result.is_some() && self.error.is_none()
    }

    /// The stream that the call opened.
    #[must_use]
    pub fn channel(&self) -> Option<u32> {
        self.result.as_ref()?.channel
    }
}

/// When to list the terminals again after an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    No,
    /// Not urgent: some programs change their title many times a minute.
    Soon,
    Now,
}

/// What an event means to this client.
#[derive(Debug, PartialEq, Eq)]
pub struct Event {
    pub refresh: Refresh,
    pub notification: Option<RexNotification>,
    pub status: Option<StatusChange>,
    /// `(terminal, cols, rows)` of a terminal that changed size.
    pub size: Option<(String, u16, u16)>,
}

/// Parses a line of the stream that `events.subscribe` opens.
#[must_use]
pub fn parse_event(server_id: &str, line: &[u8]) -> Event {
    #[derive(Deserialize)]
    struct Line {
        method: String,
        #[serde(default)]
        params: Option<Params>,
    }
    #[derive(Deserialize)]
    struct Params {
        #[serde(rename = "type", default)]
        kind: String,
        #[serde(default)]
        terminal: String,
        #[serde(default)]
        data: Option<Data>,
    }
    #[derive(Deserialize)]
    struct Data {
        #[serde(default)]
        cols: u16,
        #[serde(default)]
        rows: u16,
        #[serde(default)]
        status: Option<Status>,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Status {
        state: String,
        kind: String,
        title: String,
        msg: String,
    }

    let mut event = Event {
        refresh: Refresh::No,
        notification: None,
        status: None,
        size: None,
    };
    let Ok(line) = serde_json::from_slice::<Line>(line) else {
        return event;
    };
    if line.method == "missed" {
        event.refresh = Refresh::Now;
    }
    let Some(params) = line.params.filter(|_| line.method == "event") else {
        return event;
    };
    match params.kind.as_str() {
        "created" | "restarted" | "finished" | "removed" => event.refresh = Refresh::Now,
        // The document has the spaces of the Herdr app.
        "title" | "foreground" | "labels" | "doc" => event.refresh = Refresh::Soon,
        "size" => {
            event.size = params.data.map(|data| (params.terminal, data.cols, data.rows));
        }
        "status" => {
            let status = params.data.and_then(|data| data.status).unwrap_or_default();
            event.status = Some(StatusChange {
                server_id: server_id.to_string(),
                block_id: params.terminal.clone(),
                status: ProgramStatus::of(&status.state),
            });
            let summary = status_summary(&status.state, &status.kind, &status.title, &status.msg);
            event.notification = summary.map(|summary| RexNotification {
                server_id: server_id.to_string(),
                session_id: spaces::session_id(spaces::machine(&params.terminal), ""),
                block_id: params.terminal,
                summary,
            });
        }
        _ => {}
    }
    event
}

/// Reduces the first paint of a stream to text for [`PsramScrollback`], and finds its end.
#[derive(Default)]
pub struct HistoryFilter {
    last: u8,
    matched: usize,
}

impl HistoryFilter {
    /// The paint ends by saying whether the program wants key events like those of Windows.
    const END: &'static [u8] = b"\x1b[?9001";

    /// Returns the text in `bytes`, and whether the paint ends there.
    pub fn push(&mut self, bytes: &[u8]) -> (Vec<u8>, bool) {
        let mut text = Vec::with_capacity(bytes.len());
        for &byte in bytes {
            // Line feeds in a row scroll the history off the screen. Empty lines end in CR LF.
            if byte != b'\n' || self.last != b'\n' {
                text.push(byte);
            }
            self.last = byte;
            if byte != Self::END[self.matched] {
                self.matched = 0;
            }
            if byte == Self::END[self.matched] {
                self.matched += 1;
                if self.matched == Self::END.len() {
                    self.matched = 0;
                    return (text, true);
                }
            }
        }
        (text, false)
    }
}

/// The screen starts with this where the history ends.
const SCREEN_START: &[u8] = b"\x1b[H\x1b[2J";

async fn call<H: PlatformHal, T: for<'de> Deserialize<'de>>(
    hal: &mut H,
    server_id: &str,
    method: &str,
    params: &Value,
) -> Result<T, ()> {
    #[derive(Deserialize)]
    struct Response<T> {
        result: T,
    }
    let response = hal.json_rpc(server_id, method, params).await?;
    let response: Response<T> = serde_json::from_slice(&response).map_err(|_| ())?;
    Ok(response.result)
}

/// `/home/me/src` as `~/src`. Other users' folders look the same, but they are rare.
fn shorten_home(path: &str) -> String {
    let below_home = ["/home/", "/Users/"].into_iter().find_map(|homes| {
        let user = path.strip_prefix(homes)?;
        Some(user.find('/').map_or("", |end| &user[end..]))
    });
    below_home.map_or_else(|| path.to_string(), |rest| format!("~{rest}"))
}

#[derive(Deserialize)]
struct List {
    terminals: Vec<Info>,
    #[serde(default)]
    machines: Vec<Machine>,
}

#[derive(Deserialize)]
struct Machine {
    name: String,
    #[serde(default)]
    state: String,
}

#[derive(Deserialize)]
struct Info {
    address: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    cwd: String,
    #[serde(default)]
    foreground: Option<Foreground>,
    #[serde(default)]
    labels: Labels,
    #[serde(default)]
    status: Option<Reported>,
}

/// What the program says that it is doing.
#[derive(Deserialize)]
struct Reported {
    state: String,
}

#[derive(Deserialize)]
struct Foreground {
    #[serde(default)]
    name: String,
    #[serde(default)]
    argv: Vec<String>,
    #[serde(default)]
    cwd: String,
}

impl Info {
    fn into_terminal(self) -> spaces::Terminal {
        let foreground = self.foreground.unwrap_or(Foreground {
            name: String::new(),
            argv: Vec::new(),
            cwd: self.cwd,
        });
        let mut meta = TerminalBlockMeta {
            osc_title: self.title,
            cwd: shorten_home(&foreground.cwd),
            ..Default::default()
        };
        let argv = |at: usize| foreground.argv.get(at).map(String::as_str);
        // What an interpreter runs is its first argument.
        let is_interpreter = matches!(program_name(&foreground.name), "node" | "bun");
        let script = argv(1).filter(|arg| is_interpreter && !arg.starts_with('-'));
        meta.set_program([script, argv(0), Some(&foreground.name)]);
        spaces::Terminal {
            block: BlockNode {
                block_id: self.address,
                title: format_pane_display_title(self.name.as_deref().unwrap_or(""), &meta),
                creator_name: String::new(),
                flavor: String::new(),
                agent: meta.agent,
                status: Some(ProgramStatus::of(self.status.as_ref().map_or("", |status| &status.state))),
                focused: false,
                is_terminal: true,
            },
            labels: self.labels,
            folder: meta.cwd,
        }
    }
}

impl Machine {
    fn into_node(self) -> MachineNode {
        let state = match self.state.as_str() {
            "connected" => ServerConnState::Connected,
            "connecting" => ServerConnState::Connecting,
            "needs_login" => ServerConnState::Error(text::machine_login(&self.name)),
            _ => ServerConnState::Disconnected,
        };
        MachineNode { name: self.name, state }
    }
}

/// Lists the spaces of the Herdr app on each machine, and the terminals there that are in none.
/// Also returns the machines but the server itself.
pub(crate) async fn fetch_sessions<H: PlatformHal>(
    hal: &mut H,
    server_id: &str,
) -> Result<(Vec<SessionNode>, Vec<MachineNode>), ()> {
    #[derive(Deserialize)]
    struct Stored {
        value: Option<Document>,
    }

    let list: List = call(hal, server_id, "terminal.list", &json!({})).await?;
    let mut machines: Vec<_> = list.machines.into_iter().map(Machine::into_node).collect();
    machines.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    let mut terminals: Vec<_> = list.terminals.into_iter().map(Info::into_terminal).collect();
    let mut sessions = Vec::new();
    // Only machines that are connected have terminals in the list.
    for machine in core::iter::once("").chain(machines.iter().map(|machine| machine.name.as_str())) {
        let is_here = |t: &mut spaces::Terminal| spaces::machine(&t.block.block_id) == machine;
        let here: Vec<_> = terminals.extract_if(.., is_here).collect();
        if here.is_empty() {
            continue;
        }
        let on = (!machine.is_empty()).then_some(machine);
        let params = json!({"name": spaces::DOCUMENT, "on": on});
        // Without it, the labels still tell most.
        let stored: Result<Stored, ()> = call(hal, server_id, "doc.get", &params).await;
        let document = stored.ok().and_then(|stored| stored.value).unwrap_or_default();
        let (spaces, others) = spaces::arrange(machine, document, here);
        sessions.extend(spaces);
        sessions.extend(others);
    }
    Ok((sessions, machines))
}

/// Our colors and cell size, which answer the queries of programs.
fn display(theme: ThemeMode, font: FontSize) -> Value {
    let colors = TerminalSetThemeArgs::for_mode(theme);
    json!({
        "fg": colors.foreground,
        "bg": colors.background,
        "cursor": colors.cursor,
        "cell": [font.cell_w(), font.line_h()],
    })
}

/// A call that fails sooner was answered.
const NO_ANSWER_US: u64 = 5_000_000;

/// Starts a shell as the Herdr app does, in a new pane, tab or session. It starts in the folder of
/// `near`.
pub(crate) async fn create_shell_pane<H: PlatformHal>(
    hal: &mut H,
    server_id: &str,
    new: &New,
    near: Option<&str>,
    theme: ThemeMode,
    font: FontSize,
) -> Result<PaneEntry, ()> {
    #[derive(Deserialize)]
    struct Created {
        address: String,
    }
    let (machine, space, tab) = match new {
        New::Server => return Err(()),
        New::Session { near, .. } => (spaces::parse_session_id(near).0, "", None),
        New::Tab { session_id, .. } => {
            let (machine, space) = spaces::parse_session_id(session_id);
            (machine, space, None)
        }
        New::Pane { session_id, window_id, .. } => {
            let (machine, space) = spaces::parse_session_id(session_id);
            (machine, space, Some(window_id))
        }
    };
    let folder = match near.filter(|near| spaces::machine(near) == machine) {
        Some(near) => {
            let near: Result<Info, ()> =
                call(hal, server_id, "terminal.get", &json!({"terminal": near})).await;
            near.ok().map(|near| near.foreground.map_or(near.cwd, |program| program.cwd))
        }
        None => None,
    };
    // Nobody saw anything of it yet.
    let mut labels = json!({"herdr.seen": "0"});
    if !space.is_empty() {
        labels["herdr.space"] = space.into();
    }
    if let Some(tab) = tab {
        labels["herdr.tab"] = spaces::local_id(machine, tab).into();
    }
    let mut params = json!({
        "size": {"cols": font.cols(), "rows": font.rows()},
        "display": display(theme, font),
        "on": (!machine.is_empty()).then_some(machine),
        "cwd": folder.filter(|folder| !folder.is_empty()),
        "keep": true,
        "labels": labels,
    });
    let asked = hal.now_us();
    let mut created: Result<Created, ()> = call(hal, server_id, "terminal.run", &params).await;
    if created.is_err() && !params["cwd"].is_null() && hal.now_us() < asked + NO_ANSWER_US {
        // The folder may be gone.
        params["cwd"] = Value::Null;
        created = call(hal, server_id, "terminal.run", &params).await;
    }
    let address = created?.address;

    let mut session_id = spaces::session_id(machine, space);
    if space.is_empty() {
        // No other terminal of the machine ever has its address, so no other space has this name.
        let space = format!("sp:{}", address.rsplit('/').next().unwrap_or(&address));
        let params = json!({"terminal": address, "labels": {"herdr.space": space}});
        let labeled: Result<IgnoredAny, ()> = call(hal, server_id, "terminal.label", &params).await;
        // Otherwise it stays without a session.
        if labeled.is_ok() {
            session_id = spaces::session_id(machine, &space);
        }
    }
    Ok(PaneEntry {
        server_id: server_id.to_string(),
        session_id,
        session_label: String::from("shell"),
        window_id: tab.map_or_else(|| spaces::window_id(&address), Clone::clone),
        window_label: String::new(),
        block_id: address,
        creator_name: String::new(),
        title: String::from("shell"),
        agent: None,
        status: None,
        focused: true,
    })
}

/// Ends the program of a terminal. The Herdr app then drops its pane.
pub(crate) async fn close_pane<H: PlatformHal>(
    hal: &mut H,
    server_id: &str,
    address: &str,
) -> Result<(), ()> {
    #[derive(Deserialize)]
    struct Killed {
        state: String,
    }
    let killed: Killed = call(hal, server_id, "terminal.kill", &json!({"terminal": address})).await?;
    if killed.state == "finished" { Ok(()) } else { Err(()) }
}

/// Whether the session is a space, and not the terminals without one.
pub(crate) fn is_space(session_id: &str) -> bool {
    !spaces::parse_session_id(session_id).1.is_empty()
}

/// Ends all programs in a space. The Herdr app then drops it.
pub(crate) async fn close_session<H: PlatformHal>(
    hal: &mut H,
    server_id: &str,
    session_id: &str,
) -> Result<(), ()> {
    // There may be more in it than when it was listed.
    let (mut sessions, _) = fetch_sessions(hal, server_id).await?;
    sessions.retain(|session| is_space(session_id) && session.session_id == session_id);
    let panes = collect_ordered_panes(server_id, &sessions);
    for pane in &panes {
        // Some may have ended with the one that started them.
        let _ = close_pane(hal, server_id, &pane.block_id).await;
    }
    let left: List = call(hal, server_id, "terminal.list", &json!({})).await?;
    let is_left = |pane: &PaneEntry| left.terminals.iter().any(|t| t.address == pane.block_id);
    if panes.iter().any(is_left) { Err(()) } else { Ok(()) }
}

/// Attaches to a terminal, which takes our size. Returns the terminal to write the stream to: it
/// starts with what paints the screen.
pub(crate) async fn open_stream<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    theme: ThemeMode,
    font: FontSize,
) -> Result<Terminal, ()> {
    let term = backend::new_terminal(theme, font).ok_or(())?;
    let params = json!({
        "terminal": pane.block_id,
        "cols": font.cols(),
        "rows": font.rows(),
        "display": display(theme, font),
        // Asks for in-band size reports to come from the core, as we send none.
        "size_control": true,
    });
    hal.open_data_stream(&pane.server_id, &params.to_string()).await?;
    Ok(term)
}

/// Lines of history to ask for first, enough to show and scroll a little, and then.
const FIRST_LINES: usize = 150;
const MORE_LINES: usize = 1000;

/// Older history can only be had together with all that is newer, so it replaces what is shown.
pub(crate) struct Growth {
    /// Lines of history asked for.
    lines: usize,
    /// Lines being fetched now, if any.
    fetching: Option<usize>,
}

/// History being fetched must not touch what is shown, so this area is used in turns. The other
/// use of it is for snapshots, which herdr-core does not send.
const SECOND_PSRAM_BASE: usize = 1024 * 1024;

async fn start_history<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    font: FontSize,
    lines: usize,
    base: usize,
) -> Result<(), ()> {
    // Only another stream has the history in color.
    let params = json!({
        "terminal": pane.block_id,
        "cols": font.cols(),
        "rows": font.rows(),
        "observe": true,
        "history": lines,
    });
    let area = base..base + SCROLLBACK_PSRAM_CAP;
    hal.start_history(&pane.server_id, &params.to_string(), area).await
}

/// Indexes the text of a first paint with up to `lines` of history. Returns `None` if there is
/// no history.
fn index_history<P: PsramStore>(
    psram: &mut P,
    base: usize,
    len: usize,
    lines: usize,
    default_colors: (Rgb, Rgb),
    font: FontSize,
) -> Option<PsramScrollback> {
    let mut sb = PsramScrollback::new(base, len, None, default_colors, font);
    sb.index_loaded(psram, 0, true);
    let mut start = [0; SCREEN_START.len()];
    let history = (0..sb.line_count).rev().find(|&line| {
        let (offset, len) = sb.line(psram, line);
        len >= start.len() && psram.read(base + offset, &mut start) && start == SCREEN_START
    })?;
    sb.complete = history < lines || sb.line_count == SCROLLBACK_MAX_LINES;
    sb.growth = Some(Growth {
        lines,
        fetching: None,
    });
    Some(sb)
}

/// Returns `Ok(None)` if there is no history, or a full-screen program that has its own.
pub(crate) async fn open_scrollback<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    default_colors: (Rgb, Rgb),
    font: FontSize,
    on_alternate_screen: bool,
) -> Result<Option<PsramScrollback>, ()> {
    if on_alternate_screen {
        return Ok(None);
    }
    if hal.psram_mut().capacity()
        < SCROLLBACK_PSRAM_BASE + SCROLLBACK_PSRAM_CAP + SCROLLBACK_INDEX_BYTES
    {
        return Err(());
    }
    start_history(hal, pane, font, FIRST_LINES, SCROLLBACK_PSRAM_BASE).await?;
    let deadline = hal.now_us() + 10_000_000;
    let len = loop {
        match hal.poll_history(true).await {
            HistoryPoll::Done(len) => break len,
            HistoryPoll::Failed => return Err(()),
            HistoryPoll::Pending if hal.now_us() >= deadline => return Err(()),
            HistoryPoll::Pending => {}
        }
    };
    let psram = hal.psram_mut();
    let sb = index_history(psram, SCROLLBACK_PSRAM_BASE, len, FIRST_LINES, default_colors, font);
    Ok(sb.filter(|sb| sb.line_count > usize::from(font.rows())).map(|mut sb| {
        sb.top_line = sb.max_top_line().saturating_sub(font.page_step());
        sb
    }))
}

/// Fetches more history while the user goes on browsing. Returns whether `sb` changed.
pub(crate) async fn load_older_scrollback<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    sb: &mut PsramScrollback,
) -> Result<bool, ()> {
    let base = if sb.base_addr == SCROLLBACK_PSRAM_BASE {
        SECOND_PSRAM_BASE
    } else {
        SCROLLBACK_PSRAM_BASE
    };
    let to_oldest = sb.to_oldest;
    let growth = sb.growth.as_mut().ok_or(())?;
    let Some(lines) = growth.fetching else {
        let lines = if to_oldest || growth.lines >= MORE_LINES {
            SCROLLBACK_MAX_LINES
        } else {
            MORE_LINES
        };
        start_history(hal, pane, sb.font, lines, base).await?;
        growth.fetching = Some(lines);
        return Ok(false);
    };
    let len = match hal.poll_history(false).await {
        HistoryPoll::Pending => return Ok(false),
        HistoryPoll::Failed => return Err(()),
        HistoryPoll::Done(len) => len,
    };
    let psram = hal.psram_mut();
    let mut longer = index_history(psram, base, len, lines, sb.default_colors, sb.font).ok_or(())?;
    longer.top_line = same_place(psram, sb, &longer);
    longer.to_oldest = to_oldest;
    longer.joins_characters = sb.joins_characters;
    *sb = longer;
    Ok(true)
}

/// The line of `new` that shows what `old` shows at its top. It is as far from the end, unless
/// output arrived between the two.
fn same_place<P: PsramStore>(
    psram: &mut P,
    old: &PsramScrollback,
    new: &PsramScrollback,
) -> usize {
    const COMPARED_LINES: usize = 6;
    const MAX_NEW_OUTPUT: usize = 500;
    let from_end = old.line_count - old.top_line;
    let expected = new.line_count.saturating_sub(from_end).min(new.max_top_line());
    let shown = old.read_line_range(psram, old.top_line, old.top_line + COMPARED_LINES);
    (expected.saturating_sub(MAX_NEW_OUTPUT)..=expected)
        .rev()
        .find(|&top| new.read_line_range(psram, top, top + COMPARED_LINES) == shown)
        .unwrap_or(expected)
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        hello_is_told_from_other_lines,
        frames_may_arrive_in_any_pieces,
        messages_too_long_to_keep_are_skipped,
        responses_say_which_stream_they_opened,
        events_tell_what_changed,
        history_filter_drops_what_scrolls_the_history_away,
    ];

    fn hello_is_told_from_other_lines() {
        let yes = br#"{"id":0,"jsonrpc":"2.0","result":{"framed":true,"generation":1}}"#;
        let no = br#"{"id":0,"jsonrpc":"2.0","error":{"code":-32000,"message":"no"}}"#;
        assert_eq!(hello_accepted(yes), Some(true));
        assert_eq!(hello_accepted(no), Some(false));
        for other in ["Welcome {to} this box", "", "{}", "[1]"] {
            assert_eq!(hello_accepted(other.as_bytes()), None, "{other}");
        }
    }

    /// Messages and closed channels in order, and the bytes of channel 7.
    fn decode(input: &[u8], piece: usize) -> (Vec<Vec<u8>>, Vec<u8>) {
        let mut decoder = FrameDecoder::default();
        let (mut events, mut stream) = (Vec::new(), Vec::new());
        for mut piece in input.chunks(piece) {
            while let Some(incoming) = decoder.next(&mut piece) {
                match incoming {
                    Incoming::Message(message) => events.push(message),
                    Incoming::TooLong => events.push(b"too long".to_vec()),
                    Incoming::Stream { channel, bytes } => {
                        assert_eq!(channel, 7);
                        assert_ne!(bytes, b"");
                        stream.extend_from_slice(bytes);
                    }
                    Incoming::Close { channel } => events.push(format!("close {channel}").into_bytes()),
                }
            }
            assert_eq!(piece, b"");
        }
        (events, stream)
    }

    fn frames_may_arrive_in_any_pieces() {
        let input = [
            encode_frame(0, DATA, b"{\"id\":1}"),
            encode_frame(7, DATA, b"first "),
            encode_frame(7, DATA, b""),
            encode_frame(7, 3, &[53, 0, 39, 0]),
            encode_frame(0, DATA, b""),
            encode_frame(7, DATA, b"second"),
            encode_frame(9, CLOSE, b"{\"reason\":\"exited\"}"),
            encode_frame(7, CLOSE, b""),
            encode_request(5, "terminal.list", "{}"),
        ]
        .concat();
        let want = [
            &b"{\"id\":1}"[..],
            b"",
            b"close 9",
            b"close 7",
            b"{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"terminal.list\",\"params\":{}}",
        ];
        for piece in 1..=input.len() {
            let (events, stream) = decode(&input, piece);
            assert!(events == want, "pieces of {piece}");
            assert!(stream == b"first second", "pieces of {piece}");
        }
    }

    fn messages_too_long_to_keep_are_skipped() {
        let mut input = encode_frame(0, DATA, &[]);
        input[5..].copy_from_slice(&(MAX_MESSAGE as u32 + 1).to_le_bytes());
        input.resize(HEADER + MAX_MESSAGE + 1, b'x');
        input.extend(encode_frame(7, DATA, b"next"));
        let (events, stream) = decode(&input, 2048);
        assert_eq!(events, [b"too long"]);
        assert_eq!(stream, b"next");
    }

    fn responses_say_which_stream_they_opened() {
        let attached = ResponseHead::parse(br#"{"id":3,"result":{"channel":2,"terminal":{}}}"#);
        assert!(attached.is_ok());
        assert_eq!((attached.id, attached.channel()), (Some(3), Some(2)));
        let listed = ResponseHead::parse(br#"{"id":4,"result":{"terminals":[]}}"#);
        assert!(listed.is_ok());
        assert_eq!(listed.channel(), None);
        let failed = ResponseHead::parse(br#"{"id":5,"error":{"code":-32000,"message":"no"}}"#);
        assert!(!failed.is_ok());
        assert_eq!((failed.id, failed.channel()), (Some(5), None));
        assert_eq!(ResponseHead::parse(b"{").id, None);
    }

    fn events_tell_what_changed() {
        let event = |kind: &str, data: &str| {
            let line = format!(
                r#"{{"jsonrpc":"2.0","method":"event","params":{{"seq":4,"type":"{kind}","terminal":"rohan/t7","data":{data}}}}}"#
            );
            parse_event("srv", line.as_bytes())
        };
        assert_eq!(event("created", r#"{"address":"rohan/t7","status":null}"#).refresh, Refresh::Now);
        assert_eq!(event("title", r#"{"title":"x"}"#).refresh, Refresh::Soon);
        assert_eq!(event("foreground", "null").refresh, Refresh::Soon);
        let doc = br#"{"jsonrpc":"2.0","method":"event","params":{"seq":43,"type":"doc","data":{"name":"herdr-app","version":2}}}"#;
        assert_eq!(parse_event("srv", doc).refresh, Refresh::Soon);
        let resized = event("size", r#"{"cols":120,"rows":40}"#);
        assert_eq!(resized.size, Some((String::from("rohan/t7"), 120, 40)));
        assert_eq!(resized.refresh, Refresh::No);

        let status = |status: &str| event("status", &format!(r#"{{"records":{{}},"status":{status}}}"#));
        let blocked = status(r#"{"state":"blocked","kind":"question","msg":"Go on?"}"#);
        let want = RexNotification {
            server_id: String::from("srv"),
            session_id: String::from("rohan/"),
            block_id: String::from("rohan/t7"),
            summary: String::from("Go on?"),
        };
        assert_eq!(blocked.notification, Some(want));
        let want = |status| StatusChange {
            server_id: String::from("srv"),
            block_id: String::from("rohan/t7"),
            status,
        };
        assert_eq!(blocked.status, Some(want(ProgramStatus::Blocked)));
        let working = status(r#"{"state":"working"}"#);
        assert_eq!((working.notification, working.status), (None, Some(want(ProgramStatus::Working))));
        let gone = status("null");
        assert_eq!((gone.notification, gone.status), (None, Some(want(ProgramStatus::Silent))));

        let heartbeat = br#"{"jsonrpc":"2.0","method":"heartbeat","params":{"seq":42}}"#;
        assert_eq!(parse_event("srv", heartbeat).refresh, Refresh::No);
        let missed = br#"{"jsonrpc":"2.0","method":"missed","params":{"seq":57,"terminals":[{"address":"t1"}]}}"#;
        assert_eq!(parse_event("srv", missed).refresh, Refresh::Now);
    }

    fn history_filter_drops_what_scrolls_the_history_away() {
        let paint = b"\x18\x1b[?47l\x1b[H\x1b[2Jold\r\n\r\nolder\x1b[0m\r\n\n\n\n\x1b[H\x1b[2Jnew\x1b[?90\x1b[?9001l\rlive\n\n";
        let want = b"\x18\x1b[?47l\x1b[H\x1b[2Jold\r\n\r\nolder\x1b[0m\r\n\x1b[H\x1b[2Jnew\x1b[?90\x1b[?9001";
        for piece in 1..=paint.len() {
            let mut filter = HistoryFilter::default();
            let mut text = Vec::new();
            for piece in paint.chunks(piece) {
                let (more, ended) = filter.push(piece);
                text.extend(more);
                if ended {
                    break;
                }
            }
            assert!(text == want, "pieces of {piece}");
        }
    }
}
