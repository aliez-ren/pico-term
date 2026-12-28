//! What the app asks of herdr-core, and the codec of its connection (`hc connect` over SSH).
//!
//! The connection starts with a line of JSON each way (`hello`), then carries frames:
//! `[channel u32 LE][kind u8][len u32 LE][payload]`. Channel 0 has JSON-RPC, the others streams.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use pico_term_vt::Terminal;
use pico_term_vt::num::to_u32;

use crate::agent::program_name;
use crate::app::PlatformHal;
use crate::backend;
use crate::config::ThemeMode;
use crate::events::{ProgramStatus, RexNotification, SizeChange, StatusChange, status_summary};
use crate::font::FontSize;
use crate::json::{Array, Json, Object, Quoted, array_at, number_at, str_at, string_at};
use crate::protocol::{TerminalBlockMeta, TerminalSetThemeArgs, format_pane_display_title};
use crate::psram::{HISTORY_PSRAM_AREA, PsramStore};
use crate::spaces::{self, Labels};
use crate::text;
use crate::tree::{
    BlockNode, MachineNode, New, PaneEntry, ServerConnState, SessionNode, collect_ordered_panes,
};

/// The first line to send. Frames follow the line that answers it.
pub const HELLO: &str = "{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"hello\",\"params\":{\"framed\":true,\"generation\":1}}\n";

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
    let hello = Json::parse(line).filter(|hello| hello.get("jsonrpc").is_some())?;
    Some(hello.get("result").and_then(|result| result.get("framed")).is_some_and(Json::is_true))
}

#[must_use]
pub fn encode_frame(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(HEADER + payload.len());
    frame.extend_from_slice(&channel.to_le_bytes());
    frame.push(kind);
    frame.extend_from_slice(&to_u32(payload.len()).to_le_bytes());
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
    Stream {
        channel: u32,
        bytes: &'a [u8],
    },
    Close {
        channel: u32,
    },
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
#[derive(Clone, Copy, Default)]
pub struct ResponseHead {
    pub id: Option<u32>,
    /// Whether the call did what it should.
    pub is_ok: bool,
    /// The stream that the call opened.
    pub channel: Option<u32>,
}

impl ResponseHead {
    #[must_use]
    pub fn parse(message: &[u8]) -> Self {
        let Some(message) = Json::parse(message) else {
            return Self::default();
        };
        let part = |key| message.get(key).filter(|part| !part.is_null());
        let result = part("result");
        Self {
            id: number_at(message, "id"),
            is_ok: result.is_some() && part("error").is_none(),
            channel: result.and_then(|result| number_at(result, "channel")),
        }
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
    pub size: Option<SizeChange>,
}

/// Parses a line of the stream that `events.subscribe` opens.
#[must_use]
pub fn parse_event(server_id: &str, line: &[u8]) -> Event {
    let mut event = Event { refresh: Refresh::No, notification: None, status: None, size: None };
    let Some(line) = Json::parse(line) else {
        return event;
    };
    let method = str_at(line, "method");
    if method.is_some_and(|method| method == "missed") {
        event.refresh = Refresh::Now;
    }
    let is_event = method.is_some_and(|method| method == "event");
    let Some(params) = line.get("params").filter(|_| is_event) else {
        return event;
    };
    let block_id = string_at(params, "terminal");
    let data = params.get("data").unwrap_or(Json::NULL);
    match string_at(params, "type").as_str() {
        "created" | "restarted" | "finished" | "removed" => event.refresh = Refresh::Now,
        // The document has the spaces of the Herdr app.
        "title" | "foreground" | "labels" | "doc" => event.refresh = Refresh::Soon,
        "size" => {
            if let (Some(cols), Some(rows)) = (number_at(data, "cols"), number_at(data, "rows")) {
                let server_id = server_id.to_string();
                event.size = Some(SizeChange { server_id, block_id, cols, rows });
            }
        }
        "status" => {
            let status = data.get("status").unwrap_or(Json::NULL);
            let [state, kind, title, msg] =
                ["state", "kind", "title", "msg"].map(|key| string_at(status, key));
            event.status = Some(StatusChange {
                server_id: server_id.to_string(),
                block_id: block_id.clone(),
                status: ProgramStatus::of(&state),
            });
            let summary = status_summary(&state, &kind, &title, &msg);
            event.notification = summary.map(|summary| RexNotification {
                server_id: server_id.to_string(),
                session_id: spaces::session_id(spaces::machine(&block_id), ""),
                block_id,
                summary,
            });
        }
        _ => {}
    }
    event
}

/// The message that answers a call.
struct Answer(Vec<u8>);

impl Answer {
    fn json(&self) -> Json<'_> {
        Json::parse(&self.0).and_then(|message| message.get("result")).unwrap_or(Json::NULL)
    }
}

/// `params` is JSON.
async fn call<H: PlatformHal>(
    hal: &mut H,
    server_id: &str,
    method: &'static str,
    params: String,
) -> Result<Answer, ()> {
    hal.rpc(server_id, method, params).await.map(Answer)
}

/// The terminals in the answer of `terminal.list`.
async fn list_terminals<H: PlatformHal>(hal: &mut H, server_id: &str) -> Result<Answer, ()> {
    let list = call(hal, server_id, "terminal.list", String::from("{}")).await?;
    if list.json().get("terminals").is_some() { Ok(list) } else { Err(()) }
}

/// `/home/me/src` as `~/src`. Other users' folders look the same, but they are rare.
fn shorten_home(path: &str) -> String {
    let below_home = ["/home/", "/Users/"].into_iter().find_map(|homes| {
        let user = path.strip_prefix(homes)?;
        Some(user.find('/').map_or("", |end| &user[end..]))
    });
    below_home.map_or_else(|| path.to_string(), |rest| format!("~{rest}"))
}

/// Reads one of the terminals that the server lists.
fn read_terminal(info: Json<'_>) -> Option<spaces::Terminal> {
    let address = str_at(info, "address")?.to_string();
    // What runs in it, as far as the server knows.
    let foreground = info.get("foreground").filter(|program| !program.is_null());
    let program = string_at(foreground.unwrap_or(Json::NULL), "name");
    let mut meta = TerminalBlockMeta {
        osc_title: string_at(info, "title"),
        cwd: shorten_home(&string_at(foreground.unwrap_or(info), "cwd")),
        ..Default::default()
    };
    let mut argv = array_at(foreground.unwrap_or(Json::NULL), "argv")
        .map(|arg| arg.as_str().map_or_default(|arg| arg.to_string()));
    let (command, script) = (argv.next(), argv.next());
    // What an interpreter runs is its first argument.
    let name = program_name(&program);
    let is_interpreter = matches!(name, "node" | "bun") || name.starts_with("python");
    let script = script.filter(|arg| is_interpreter && !arg.starts_with('-'));
    meta.set_program([script.as_deref(), command.as_deref(), Some(&program)]);
    let (title, folder_len) = format_pane_display_title(&string_at(info, "name"), &meta);
    let status = info.get("status").map_or_default(|status| string_at(status, "state"));
    Some(spaces::Terminal {
        block: BlockNode {
            block_id: address,
            title,
            folder_len,
            creator_name: String::new(),
            agent: meta.agent,
            status: Some(ProgramStatus::of(&status)),
            focused: false,
            is_terminal: true,
        },
        labels: Labels::read(info.get("labels").unwrap_or(Json::NULL)),
        folder: meta.cwd,
    })
}

fn read_machine(machine: Json<'_>) -> Option<MachineNode> {
    let name = str_at(machine, "name")?.to_string();
    let state = match string_at(machine, "state").as_str() {
        "connected" => ServerConnState::Connected,
        "connecting" => ServerConnState::Connecting,
        "needs_login" => ServerConnState::Error(text::machine_login(&name)),
        _ => ServerConnState::Disconnected,
    };
    Some(MachineNode { name, state })
}

/// Lists the spaces of the Herdr app on each machine, and the terminals there that are in none.
/// Also returns the machines but the server itself, and how many panes there are besides the `max` listed.
pub(crate) async fn fetch_sessions<H: PlatformHal>(
    hal: &mut H,
    server_id: &str,
    mut max: usize,
) -> Result<(Vec<SessionNode>, Vec<MachineNode>, usize), ()> {
    let list = list_terminals(hal, server_id).await?;
    let mut machines: Vec<_> = array_at(list.json(), "machines").filter_map(read_machine).collect();
    machines.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    let mut all = array_at(list.json(), "terminals").filter_map(read_terminal);
    let mut terminals: Vec<_> = all.by_ref().take(max).collect();
    let mut hidden = all.count();
    // It can be long, as can the documents.
    drop(list);
    let mut sessions = Vec::new();
    // Only machines that are connected have terminals in the list.
    for machine in core::iter::once("").chain(machines.iter().map(|machine| machine.name.as_str()))
    {
        let is_here = |t: &mut spaces::Terminal| spaces::machine(&t.block.block_id) == machine;
        let here: Vec<_> = terminals.extract_if(.., is_here).collect();
        if here.is_empty() {
            continue;
        }
        let on = (!machine.is_empty()).then_some(machine);
        let params = Object::new().text("name", spaces::DOCUMENT).with("on", Quoted(on)).end();
        // Without it, the labels still tell most.
        let stored = call(hal, server_id, "doc.get", params).await;
        let document = stored.as_ref().ok().and_then(|stored| stored.json().get("value"));
        let (spaces, others) = spaces::arrange(machine, document.unwrap_or(Json::NULL), here);
        sessions.extend(spaces);
        sessions.extend(others);
    }
    // The app has panes of its own, too.
    sessions.retain_mut(|session| {
        hidden += session.cut(&mut max);
        !session.windows.is_empty()
    });
    Ok((sessions, machines, hidden))
}

/// Our colors and cell size as JSON, which answer the queries of programs.
fn display(theme: ThemeMode, font: FontSize) -> Object {
    let colors = TerminalSetThemeArgs::for_mode(theme);
    Object::new()
        .text("fg", colors.foreground)
        .text("bg", colors.background)
        .text("cursor", colors.cursor)
        .with("cell", Array([font.cell_w(), font.line_h()].iter()))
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
            let params = Object::new().text("terminal", near).end();
            let near = call(hal, server_id, "terminal.get", params).await;
            near.ok().map(|near| {
                let program = near.json().get("foreground").filter(|program| !program.is_null());
                string_at(program.unwrap_or(near.json()), "cwd")
            })
        }
        None => None,
    };
    let mut folder = folder.filter(|folder| !folder.is_empty());
    // Nobody saw anything of it yet.
    let mut labels = Object::new().text("herdr.seen", "0");
    if !space.is_empty() {
        labels = labels.text("herdr.space", space);
    }
    if let Some(tab) = tab {
        labels = labels.text("herdr.tab", spaces::local_id(machine, tab));
    }
    let params = |folder: Option<&str>| {
        Object::new()
            .with("size", Object::new().with("cols", font.cols()).with("rows", font.rows()))
            .with("display", display(theme, font))
            .with("on", Quoted((!machine.is_empty()).then_some(machine)))
            .with("cwd", Quoted(folder))
            .with("keep", true)
            .with("labels", &labels)
            .end()
    };
    let asked = hal.now_us();
    let mut created = call(hal, server_id, "terminal.run", params(folder.as_deref())).await;
    if created.is_err() && folder.take().is_some() && hal.now_us() < asked + NO_ANSWER_US {
        // The folder may be gone.
        created = call(hal, server_id, "terminal.run", params(None)).await;
    }
    let address = str_at(created?.json(), "address").ok_or(())?.to_string();

    let mut session_id = spaces::session_id(machine, space);
    if space.is_empty() {
        // No other terminal of the machine ever has its address, so no other space has this name.
        let space = format!("sp:{}", address.rsplit('/').next().unwrap_or(&address));
        let labels = Object::new().text("herdr.space", &space);
        let params = Object::new().text("terminal", &address).with("labels", labels).end();
        // Otherwise it stays without a session.
        if call(hal, server_id, "terminal.label", params).await.is_ok() {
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
        title: String::from("shell"),
        folder_len: 0,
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
    let params = Object::new().text("terminal", address).end();
    let killed = call(hal, server_id, "terminal.kill", params).await?;
    let state = str_at(killed.json(), "state").ok_or(())?;
    if state == "finished" { Ok(()) } else { Err(()) }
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
    let (mut sessions, ..) = fetch_sessions(hal, server_id, usize::MAX).await?;
    sessions.retain(|session| is_space(session_id) && session.session_id == session_id);
    let panes = collect_ordered_panes(server_id, &sessions);
    for pane in &panes {
        // Some may have ended with the one that started them.
        let _ = close_pane(hal, server_id, &pane.block_id).await;
    }
    let left = list_terminals(hal, server_id).await?;
    let is_left = |pane: &PaneEntry| {
        let mut addresses =
            array_at(left.json(), "terminals").filter_map(|info| str_at(info, "address"));
        addresses.any(|address| address == pane.block_id.as_str())
    };
    if panes.iter().any(is_left) { Err(()) } else { Ok(()) }
}

/// Attaches to a terminal, which takes our size. Returns the terminal to write the stream to, which
/// starts with [`FirstPaint`]. That has up to `history` lines from before the screen.
pub(crate) async fn open_stream<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    theme: ThemeMode,
    font: FontSize,
    history: usize,
) -> Result<(Terminal, FirstPaint), ()> {
    let mut term = backend::new_terminal(theme, font).ok_or(())?;
    if hal.psram_mut().capacity() >= HISTORY_PSRAM_AREA.end {
        term.keep_history(HISTORY_PSRAM_AREA).map_err(|_| ())?;
    }
    let params = Object::new()
        .text("terminal", &pane.block_id)
        .with("cols", font.cols())
        .with("rows", font.rows())
        .with("display", display(theme, font))
        // Asks for in-band size reports to come from the core, as we send none.
        .with("size_control", true)
        .with("history", history)
        .end();
    hal.open_data_stream(&pane.server_id, &params).await?;
    let give_up_us = hal.now_us() + FirstPaint::GIVE_UP_US;
    Ok((term, FirstPaint { history, matched: Some(0), give_up_us, has_oldest: false }))
}

/// What paints the terminal's history and then its screen, when a stream opens.
pub(crate) struct FirstPaint {
    /// Lines of history asked for.
    history: usize,
    /// How much of [`Self::END`] was just there. `None` after the end.
    matched: Option<usize>,
    /// When not to wait for more any longer.
    give_up_us: u64,
    /// There is no older history than what it had.
    has_oldest: bool,
}

impl FirstPaint {
    /// Lines of history to ask for first: enough to scroll a little, and soon there. Older history
    /// can only be had together with all that is newer, by opening the stream again.
    pub(crate) const FIRST_LINES: usize = 150;
    const MORE_LINES: usize = 1000;
    const MOST_LINES: usize = 4096;

    /// It ends by saying whether the program wants key events like those of Windows.
    const END: &'static [u8] = b"\x1b[?9001";
    const GIVE_UP_US: u64 = 10_000_000;

    pub(crate) fn is_arriving(&self) -> bool {
        self.matched.is_some()
    }

    /// Follows the output after `term` took it, or that there was none. Returns whether the paint
    /// just ended.
    pub(crate) fn ends_with(&mut self, output: &[u8], term: &Terminal, now_us: u64) -> bool {
        let Some(matched) = &mut self.matched else {
            return false;
        };
        let ended = output.iter().any(|&byte| {
            if byte != Self::END[*matched] {
                *matched = 0;
            }
            *matched += usize::from(byte == Self::END[*matched]);
            *matched == Self::END.len()
        });
        if !output.is_empty() {
            self.give_up_us = now_us + Self::GIVE_UP_US;
        }
        if !ended && now_us < self.give_up_us {
            return false;
        }
        self.matched = None;
        let lines = term.lines().len() - usize::from(term.screen().dims().1);
        self.has_oldest =
            self.history >= Self::MOST_LINES || !term.on_alternate_screen() && lines < self.history;
        true
    }

    /// How much of the history `term` has, if there is as much as was asked for.
    pub(crate) fn percent(&self, term: &Terminal) -> usize {
        (term.lines().end as usize * 100 / self.history).min(100)
    }

    pub(crate) fn has_oldest(&self) -> bool {
        self.has_oldest
    }

    /// Lines to ask for if that was not enough.
    pub(crate) fn more_lines(&self, to_oldest: bool) -> usize {
        if to_oldest || self.history >= Self::MORE_LINES {
            Self::MOST_LINES
        } else {
            Self::MORE_LINES
        }
    }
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
        the_first_paint_ends_wherever_the_output_is_cut,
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
                    Incoming::Close { channel } => {
                        events.push(format!("close {channel}").into_bytes());
                    }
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
        input[5..].copy_from_slice(&(to_u32(MAX_MESSAGE) + 1).to_le_bytes());
        input.resize(HEADER + MAX_MESSAGE + 1, b'x');
        input.extend(encode_frame(7, DATA, b"next"));
        let (events, stream) = decode(&input, 2048);
        assert_eq!(events, [b"too long"]);
        assert_eq!(stream, b"next");
    }

    fn responses_say_which_stream_they_opened() {
        let attached = ResponseHead::parse(br#"{"id":3,"result":{"channel":2,"terminal":{}}}"#);
        assert!(attached.is_ok);
        assert_eq!((attached.id, attached.channel), (Some(3), Some(2)));
        let listed = ResponseHead::parse(br#"{"id":4,"result":{"terminals":[]}}"#);
        assert!(listed.is_ok);
        assert_eq!(listed.channel, None);
        let failed = ResponseHead::parse(br#"{"id":5,"error":{"code":-32000,"message":"no"}}"#);
        assert!(!failed.is_ok);
        assert_eq!((failed.id, failed.channel), (Some(5), None));
        assert_eq!(ResponseHead::parse(b"{").id, None);
    }

    fn events_tell_what_changed() {
        let event = |kind: &str, data: &str| {
            let line = format!(
                r#"{{"jsonrpc":"2.0","method":"event","params":{{"seq":4,"type":"{kind}","terminal":"rohan/t7","data":{data}}}}}"#
            );
            parse_event("srv", line.as_bytes())
        };
        assert_eq!(
            event("created", r#"{"address":"rohan/t7","status":null}"#).refresh,
            Refresh::Now
        );
        assert_eq!(event("title", r#"{"title":"x"}"#).refresh, Refresh::Soon);
        assert_eq!(event("foreground", "null").refresh, Refresh::Soon);
        let doc = br#"{"jsonrpc":"2.0","method":"event","params":{"seq":43,"type":"doc","data":{"name":"herdr-app","version":2}}}"#;
        assert_eq!(parse_event("srv", doc).refresh, Refresh::Soon);
        let resized = event("size", r#"{"cols":120,"rows":40}"#);
        let want = SizeChange {
            server_id: String::from("srv"),
            block_id: String::from("rohan/t7"),
            cols: 120,
            rows: 40,
        };
        assert_eq!(resized.size, Some(want));
        assert_eq!(resized.refresh, Refresh::No);

        let status =
            |status: &str| event("status", &format!(r#"{{"records":{{}},"status":{status}}}"#));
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
        assert_eq!(
            (working.notification, working.status),
            (None, Some(want(ProgramStatus::Working)))
        );
        let gone = status("null");
        assert_eq!((gone.notification, gone.status), (None, Some(want(ProgramStatus::Silent))));

        let heartbeat = br#"{"jsonrpc":"2.0","method":"heartbeat","params":{"seq":42}}"#;
        assert_eq!(parse_event("srv", heartbeat).refresh, Refresh::No);
        let missed = br#"{"jsonrpc":"2.0","method":"missed","params":{"seq":57,"terminals":[{"address":"t1"}]}}"#;
        assert_eq!(parse_event("srv", missed).refresh, Refresh::Now);
    }

    fn the_first_paint_ends_wherever_the_output_is_cut() {
        let paint = b"\x18\x1b[H\x1b[2Jold\x1b[?90\x1b\x1b[?9001l";
        let end = paint.len() - 1;
        let term = Terminal::new(80, 39).unwrap();
        for piece in 1..=paint.len() {
            let mut first =
                FirstPaint { history: 150, matched: Some(0), give_up_us: 5, has_oldest: false };
            for (i, part) in paint.chunks(piece).enumerate() {
                let from = i * piece;
                let ends = (from..from + piece).contains(&(end - 1));
                assert_eq!(first.ends_with(part, &term, 0), ends, "{from} in pieces of {piece}");
            }
            assert!(!first.is_arriving() && first.has_oldest());
        }
        let mut first =
            FirstPaint { history: 150, matched: Some(0), give_up_us: 5, has_oldest: false };
        assert!(!first.ends_with(b"", &term, 4));
        assert!(first.ends_with(b"", &term, 5));
    }
}
