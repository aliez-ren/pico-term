//! What the app asks of herdr-core, and the codec of its connection (`hc connect` over SSH).
//!
//! The connection starts with a line of JSON each way (`hello`), then carries frames:
//! `[channel u32 LE][kind u8][len u32 LE][payload]`. Channel 0 has JSON-RPC, the others streams.

use core::ops::Range;

use pico_term_vt::Terminal;
use pico_term_vt::num::to_u32;

use crate::agent::program_name;
use crate::app::PlatformHal;
use crate::backend;
use crate::config::ServerId;
use crate::events::{ProgramStatus, RexNotification, SizeChange, StatusChange, status_summary};
use crate::fixed::{Line, cut, whole};
use crate::font::FontSize;
use crate::json::{
    Array, Json, Members, Object, Quoted, Reader, array_at, cut_at, number_at, str_at,
};
use crate::panes::{Id, MAX_ID, MAX_TITLE, MachineState, NewBlock, Panes, Title};
use crate::protocol::{Path, TerminalBlockMeta, format_pane_display_title};
use crate::psram::{HISTORY_PSRAM_AREA, PsramStore, SNAPSHOT_PSRAM_AREA};
use crate::reading::Reading;
use crate::spaces;
use crate::theme::{Colors, Hex};
use crate::tree::{New, PaneEntry, RowId};
use crate::words;

/// The first line to send. Frames follow the line that answers it.
pub const HELLO: &str = "{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"hello\",\"params\":{\"framed\":true,\"generation\":1}}\n";

/// Frame kinds.
pub const DATA: u8 = 0;
pub const CREDIT: u8 = 1;
pub const CLOSE: u8 = 2;

const HEADER: usize = 9;

/// Returns whether herdr-core accepted [`HELLO`], or `None` if the line is something else, such as
/// what a login script printed.
#[must_use]
pub fn hello_accepted(hello: Json<'_>) -> Option<bool> {
    hello.get("jsonrpc")?;
    Some(hello.get("result").and_then(|result| result.get("framed")).is_some_and(Json::is_true))
}

/// What goes before a payload of this length.
#[must_use]
pub fn frame_header(channel: u32, kind: u8, len: usize) -> [u8; HEADER] {
    let mut header = [0; HEADER];
    header[..4].copy_from_slice(&channel.to_le_bytes());
    header[4] = kind;
    header[5..].copy_from_slice(&to_u32(len).to_le_bytes());
    header
}

/// What goes before the parameters of a call. [`REQUEST_END`] goes after them.
#[must_use]
pub fn request_start(id: u32, method: &str) -> Line {
    words!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"{method}\",\"params\":")
}

pub const REQUEST_END: &str = "}";

#[derive(Debug, PartialEq, Eq)]
pub enum Incoming<'a> {
    /// The next bytes of a message on channel 0, and whether they are its last.
    Message {
        bytes: &'a [u8],
        ends: bool,
    },
    /// The next bytes of a stream.
    Stream {
        channel: u32,
        bytes: &'a [u8],
    },
    Close {
        channel: u32,
    },
}

/// Takes the connection apart as it arrives, without keeping any of the messages.
#[derive(Default)]
pub struct FrameDecoder {
    header: [u8; HEADER],
    header_len: usize,
    /// Bytes of the payload still to come.
    left: usize,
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
                let ends = self.left == 0;
                return (ends || !bytes.is_empty()).then_some(Incoming::Message { bytes, ends });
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
    pub fn parse(message: Json<'_>) -> Self {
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
pub fn parse_event(server_id: ServerId, line: Json<'_>) -> Event {
    let mut event = Event { refresh: Refresh::No, notification: None, status: None, size: None };
    let method = str_at(line, "method");
    if method.is_some_and(|method| method == "missed") {
        event.refresh = Refresh::Now;
    }
    let is_event = method.is_some_and(|method| method == "event");
    let Some(params) = line.get("params").filter(|_| is_event) else {
        return event;
    };
    let Some(block_id) = str_at(params, "terminal").map_or(Some(Id::new()), whole) else {
        return event;
    };
    let pane = RowId::new(server_id, &block_id);
    let data = params.get("data").unwrap_or(Json::NULL);
    match cut_at::<16>(params, "type").as_str() {
        "created" | "restarted" | "finished" | "removed" => event.refresh = Refresh::Now,
        // The document has the spaces of the Herdr app.
        "title" | "foreground" | "labels" | "doc" => event.refresh = Refresh::Soon,
        "size" => {
            if let (Some(cols), Some(rows)) = (number_at(data, "cols"), number_at(data, "rows")) {
                event.size = Some(SizeChange { pane, cols, rows });
            }
        }
        "status" => {
            let status = data.get("status").unwrap_or(Json::NULL);
            event.notification = status_summary(status).map(|summary| RexNotification {
                server_id,
                session_id: cut(format_args!("{}/", spaces::machine(&block_id))),
                block_id,
                summary,
            });
            let state = str_at(status, "state");
            let status = state.map_or(ProgramStatus::Silent, ProgramStatus::of);
            event.status = Some(StatusChange { pane, status });
        }
        _ => {}
    }
    event
}

/// The message that answers a call.
struct Answer<'h>(Reader<'h>);

impl Answer<'_> {
    fn json(&self) -> Json<'_> {
        self.0.json().get("result").unwrap_or(Json::NULL)
    }
}

async fn call<'h, H: PlatformHal>(
    hal: &'h mut H,
    server_id: ServerId,
    method: &'static str,
    params: Object<impl Members>,
) -> Result<Answer<'h>, ()> {
    let answer = hal.rpc(server_id, method, &params).await?;
    Ok(Answer(Reader::new(hal.psram_mut(), answer)))
}

/// Adds one of the terminals that the server lists, without its place. Returns `false` if there is no
/// room.
#[inline(never)]
fn add_terminal(panes: &mut Panes, server_id: ServerId, info: Json<'_>) -> bool {
    let Some(address) = str_at(info, "address").and_then(whole::<MAX_ID>) else {
        return false;
    };
    // The list does not have those of others.
    let machine = spaces::machine(&address);
    let is_known = |at| panes.machine_name(at) == machine;
    if !machine.is_empty() && !panes.machines_of(server_id).any(is_known) {
        return false;
    }
    let terminal = spaces::Terminal(info);
    let foreground = terminal.foreground();
    let program: Path = cut_at(foreground, "name");
    let mut meta = TerminalBlockMeta {
        osc_title: cut_at(info, "title"),
        cwd: terminal.folder(),
        ..Default::default()
    };
    let mut argv =
        array_at(foreground, "argv").map(|arg| -> Path { arg.as_str().map_or_default(cut) });
    let (command, script) = (argv.next(), argv.next());
    // What an interpreter runs is its first argument.
    let name = program_name(&program);
    let is_interpreter = matches!(name, "node" | "bun") || name.starts_with("python");
    let script = script.filter(|arg| is_interpreter && !arg.starts_with('-'));
    meta.set_program([script.as_deref(), command.as_deref(), Some(&program)]);
    let (title, folder_len) = format_pane_display_title(&cut_at::<MAX_TITLE>(info, "name"), &meta);
    let state = info.get("status").and_then(|status| str_at(status, "state"));
    let new = NewBlock {
        id: &address,
        title: &title,
        folder_len,
        agent: meta.agent,
        status: Some(state.map_or(ProgramStatus::Silent, ProgramStatus::of)),
        listed_at: info.place(),
        ..NewBlock::default()
    };
    spaces::add_unplaced(panes, server_id, &new)
}

fn add_machine(panes: &mut Panes, server_id: ServerId, machine: Json<'_>) -> Option<()> {
    let name = whole::<MAX_ID>(str_at(machine, "name")?)?;
    let state = match cut_at::<16>(machine, "state").as_str() {
        "connected" => MachineState::Connected,
        "connecting" => MachineState::Connecting,
        "needs_login" => MachineState::NeedsLogin,
        _ => MachineState::Disconnected,
    };
    panes.add_machine(server_id, &name, state)
}

/// What [`crate::reading`] asks for next.
pub(crate) enum Next {
    /// The terminals and machines.
    List,
    /// The spaces of the Herdr app on this machine.
    Spaces {
        machine: Id,
        /// How many machines were before it.
        done: usize,
        /// Where the list is. The documents say where the terminals are, but come later.
        list: Range<usize>,
    },
}

impl Next {
    pub(crate) async fn ask<H: PlatformHal>(
        &self,
        hal: &mut H,
        server_id: ServerId,
    ) -> Result<(), ()> {
        match self {
            Self::List => hal.post(server_id, "terminal.list", &Object::new()).await,
            Self::Spaces { machine, .. } => {
                let on = (!machine.is_empty()).then_some(machine.as_str());
                let params = Object::new().text("name", spaces::DOCUMENT).with("on", Quoted(on));
                hal.post(server_id, "doc.get", &params).await
            }
        }
    }

    /// See [`crate::reading::Reading::take`].
    pub(crate) fn take(
        &mut self,
        psram: &mut impl PsramStore,
        answer: Result<Range<usize>, ()>,
        server_id: ServerId,
        panes: &mut Panes,
        hidden: &mut usize,
    ) -> Result<bool, ()> {
        let (list, mut done) = match self {
            Self::List => {
                let list = Answer(Reader::new(psram, answer?));
                // Otherwise it is no list.
                list.json().get("terminals").ok_or(())?;
                let kept = list.0.keep(SNAPSHOT_PSRAM_AREA).ok_or(())?;
                let list = Answer(Reader::new(psram, kept.clone()));
                for machine in array_at(list.json(), "machines") {
                    add_machine(panes, server_id, machine);
                }
                panes.sort_machines();
                for terminal in array_at(list.json(), "terminals") {
                    *hidden += usize::from(!add_terminal(panes, server_id, terminal));
                }
                (kept, 0)
            }
            Self::Spaces { machine, done, list } => {
                {
                    // Without it, the labels still tell most.
                    let stored = answer.ok().map(|answer| Answer(Reader::new(psram, answer)));
                    let document = stored.as_ref().and_then(|stored| stored.json().get("value"));
                    let document = document.unwrap_or(Json::NULL);
                    // The app has panes of its own, too.
                    *hidden += spaces::place(panes, server_id, machine, document);
                }
                spaces::finish(panes, server_id, machine, &Reader::new(psram, list.clone()));
                (list.clone(), *done + 1)
            }
        };
        // First the server itself. Only machines that are connected have terminals in the list.
        loop {
            let machine = match done.checked_sub(1) {
                None => Some(Id::new()),
                Some(nth) => {
                    let at = panes.machines_of(server_id).nth(nth);
                    at.map(|at| cut(panes.machine_name(at)))
                }
            };
            let Some(machine) = machine else {
                return Ok(true);
            };
            if panes.sessions_on(server_id, &machine).next().is_some() {
                *self = Self::Spaces { machine, done, list };
                return Ok(false);
            }
            done += 1;
        }
    }
}

/// Our colors and cell size as JSON, which answer the queries of programs.
fn display(colors: &Colors, font: FontSize) -> Object<impl Members + use<>> {
    let text = |color| Quoted(Some(Hex(color)));
    Object::new()
        .with("fg", text(colors.foreground))
        .with("bg", text(colors.background))
        .with("cursor", text(colors.cursor))
        .with("cell", Array([font.cell_w(), font.line_h()].into_iter()))
}

/// A call that fails sooner was answered.
const NO_ANSWER_US: u64 = 5_000_000;

/// What is in one with a longer path starts elsewhere.
const MAX_FOLDER: usize = 512;

/// Starts a shell as the Herdr app does, in a new pane, tab or session. It starts in the folder of
/// `near`.
pub(crate) async fn create_shell_pane<H: PlatformHal>(
    hal: &mut H,
    server_id: ServerId,
    new: &New,
    near: Option<&str>,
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
            let params = Object::new().text("terminal", near);
            let near = call(hal, server_id, "terminal.get", params).await;
            near.ok().and_then(|near| {
                let program = near.json().get("foreground").filter(|program| !program.is_null());
                whole::<MAX_FOLDER>(str_at(program.unwrap_or(near.json()), "cwd")?)
            })
        }
        None => None,
    };
    let folder = folder.filter(|folder| !folder.is_empty());
    // Nobody saw anything of it yet.
    let space_label = Some(space).filter(|space| !space.is_empty());
    let tab_label = tab.map(|tab| spaces::local_id(machine, tab));
    let labels = Object::new()
        .text("herdr.seen", "0")
        .maybe("herdr.space", space_label.map(|label| Quoted(Some(label))))
        .maybe("herdr.tab", tab_label.map(|label| Quoted(Some(label))));
    let params = |folder, colors: &Colors| {
        Object::new()
            .with("size", Object::new().with("cols", font.cols()).with("rows", font.rows()))
            .with("display", display(colors, font))
            .with("on", Quoted((!machine.is_empty()).then_some(machine)))
            .with("cwd", Quoted(folder))
            .with("keep", true)
            .with("labels", labels)
    };
    let asked = hal.now_us();
    let address =
        |answer: Answer<'_>| -> Option<Id> { whole::<MAX_ID>(str_at(answer.json(), "address")?) };
    let first = params(folder.as_deref(), &hal.config().theme.colors);
    let created = call(hal, server_id, "terminal.run", first).await;
    let mut created = created.map(address);
    if created.is_err() && folder.is_some() && hal.now_us() < asked + NO_ANSWER_US {
        // The folder may be gone.
        let second = params(None, &hal.config().theme.colors);
        created = call(hal, server_id, "terminal.run", second).await.map(address);
    }
    let address = created?.ok_or(())?;

    let mut session_id = spaces::session_id(machine, space);
    if space.is_empty() {
        // No other terminal of the machine ever has its address, so no other space has this name.
        let local = address.rsplit('/').next().unwrap_or(&address);
        let space = whole::<MAX_ID>(format_args!("sp:{local}")).ok_or(())?;
        let labels = Object::new().text("herdr.space", &space);
        let params = Object::new().text("terminal", &address).with("labels", labels);
        // Otherwise it stays without a session.
        if call(hal, server_id, "terminal.label", params).await.is_ok() {
            session_id = spaces::session_id(machine, &space);
        }
    }
    Ok(PaneEntry {
        server_id,
        session_id,
        session_label: cut("shell"),
        window_id: tab.map_or_else(|| spaces::window_id(&address), Clone::clone),
        window_label: Title::new(),
        block_id: address,
        title: cut("shell"),
        folder_len: 0,
        agent: None,
        status: None,
        focused: true,
    })
}

/// Ends the program of a terminal. The Herdr app then drops its pane.
pub(crate) async fn close_pane<H: PlatformHal>(
    hal: &mut H,
    server_id: ServerId,
    address: &str,
) -> Result<(), ()> {
    let params = Object::new().text("terminal", address);
    let killed = call(hal, server_id, "terminal.kill", params).await?;
    let state = str_at(killed.json(), "state").ok_or(())?;
    if state == "finished" { Ok(()) } else { Err(()) }
}

/// Whether the session is a space, and not the terminals without one.
pub(crate) fn is_space(session_id: &str) -> bool {
    !spaces::parse_session_id(session_id).1.is_empty()
}

/// How often a space is read again to end what is left in it.
const MAX_ROUNDS: usize = 8;

/// Ends all programs in a space. The Herdr app then drops it.
pub(crate) async fn close_session<H: PlatformHal>(
    hal: &mut H,
    server_id: ServerId,
    session_id: &str,
) -> Result<(), ()> {
    if !is_space(session_id) {
        return Err(());
    }
    // There may be more in it than when it was listed, or than there was room for.
    for _ in 0..MAX_ROUNDS {
        let mut reading = Reading::new(server_id, false).ok_or(())?;
        reading.finish(hal).await?;
        let (panes, _) = reading.found();
        let Some(session) = panes.find_session(server_id, session_id) else {
            return Ok(());
        };
        let mut closed = 0;
        for pane in panes.panes_in(session) {
            // Some may have ended with the one that started them.
            closed += usize::from(close_pane(hal, server_id, pane.block_id()).await.is_ok());
        }
        if closed == 0 {
            break;
        }
    }
    Err(())
}

/// Attaches to a terminal, which takes our size. Returns the terminal to write the stream to, which
/// starts with [`FirstPaint`]. That has up to `history` lines from before the screen.
pub(crate) async fn open_stream<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    font: FontSize,
    history: usize,
) -> Result<(Terminal, FirstPaint), ()> {
    let mut term = backend::new_terminal(&hal.config().theme.colors, font).ok_or(())?;
    if hal.psram_mut().capacity() >= HISTORY_PSRAM_AREA.end {
        term.keep_history(HISTORY_PSRAM_AREA).map_err(|_| ())?;
    }
    let params = Object::new()
        .text("terminal", &pane.block_id)
        .with("cols", font.cols())
        .with("rows", font.rows())
        .with("display", display(&hal.config().theme.colors, font))
        // Asks for in-band size reports to come from the core, as we send none.
        .with("size_control", true)
        .with("history", history);
    hal.open_data_stream(pane.server_id, &params).await?;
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
    use alloc::format;
    use alloc::vec::Vec;

    use super::*;
    use crate::config::ServerKind;
    use pico_term_vt::{Test, test_list};

    const SRV: ServerId = ServerId::new(ServerKind::HerdrCore, "srv");

    pub const TESTS: &[Test] = &test_list![
        hello_is_told_from_other_lines,
        frames_may_arrive_in_any_pieces,
        responses_say_which_stream_they_opened,
        events_tell_what_changed,
        the_first_paint_ends_wherever_the_output_is_cut,
    ];

    /// As [`Reader::json`] does.
    fn json(message: &[u8]) -> Json<'_> {
        Json::parse(message).unwrap_or(Json::NULL)
    }

    fn hello_is_told_from_other_lines() {
        let yes = br#"{"id":0,"jsonrpc":"2.0","result":{"framed":true,"generation":1}}"#;
        let no = br#"{"id":0,"jsonrpc":"2.0","error":{"code":-32000,"message":"no"}}"#;
        assert_eq!(hello_accepted(json(yes)), Some(true));
        assert_eq!(hello_accepted(json(no)), Some(false));
        for other in ["Welcome {to} this box", "", "{}", "[1]"] {
            assert_eq!(hello_accepted(json(other.as_bytes())), None, "{other}");
        }
    }

    /// Messages and closed channels in order, and the bytes of channel 7.
    fn decode(input: &[u8], piece: usize) -> (Vec<Vec<u8>>, Vec<u8>) {
        let mut decoder = FrameDecoder::default();
        let (mut events, mut stream) = (Vec::new(), Vec::new());
        let mut message = Vec::new();
        for mut piece in input.chunks(piece) {
            while let Some(incoming) = decoder.next(&mut piece) {
                match incoming {
                    Incoming::Message { bytes, ends } => {
                        message.extend_from_slice(bytes);
                        if ends {
                            events.push(core::mem::take(&mut message));
                        }
                    }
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

    fn encode_frame(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
        [&frame_header(channel, kind, payload.len()), payload].concat()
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
            encode_frame(
                0,
                DATA,
                format!("{}{{}}{REQUEST_END}", request_start(5, "terminal.list")).as_bytes(),
            ),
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

    fn responses_say_which_stream_they_opened() {
        let attached =
            ResponseHead::parse(json(br#"{"id":3,"result":{"channel":2,"terminal":{}}}"#));
        assert!(attached.is_ok);
        assert_eq!((attached.id, attached.channel), (Some(3), Some(2)));
        let listed = ResponseHead::parse(json(br#"{"id":4,"result":{"terminals":[]}}"#));
        assert!(listed.is_ok);
        assert_eq!(listed.channel, None);
        let failed =
            ResponseHead::parse(json(br#"{"id":5,"error":{"code":-32000,"message":"no"}}"#));
        assert!(!failed.is_ok);
        assert_eq!((failed.id, failed.channel), (Some(5), None));
        assert_eq!(ResponseHead::parse(json(b"{")).id, None);
    }

    fn events_tell_what_changed() {
        let event = |kind: &str, data: &str| {
            let line = format!(
                r#"{{"jsonrpc":"2.0","method":"event","params":{{"seq":4,"type":"{kind}","terminal":"rohan/t7","data":{data}}}}}"#
            );
            parse_event(SRV, json(line.as_bytes()))
        };
        assert_eq!(
            event("created", r#"{"address":"rohan/t7","status":null}"#).refresh,
            Refresh::Now
        );
        assert_eq!(event("title", r#"{"title":"x"}"#).refresh, Refresh::Soon);
        assert_eq!(event("foreground", "null").refresh, Refresh::Soon);
        let doc = br#"{"jsonrpc":"2.0","method":"event","params":{"seq":43,"type":"doc","data":{"name":"herdr-app","version":2}}}"#;
        assert_eq!(parse_event(SRV, json(doc)).refresh, Refresh::Soon);
        let resized = event("size", r#"{"cols":120,"rows":40}"#);
        let want = SizeChange { pane: RowId::new(SRV, "rohan/t7"), cols: 120, rows: 40 };
        assert_eq!(resized.size, Some(want));
        assert_eq!(resized.refresh, Refresh::No);

        let status =
            |status: &str| event("status", &format!(r#"{{"records":{{}},"status":{status}}}"#));
        let blocked = status(r#"{"state":"blocked","kind":"question","msg":"Go on?"}"#);
        let want = RexNotification {
            server_id: SRV,
            session_id: cut("rohan/"),
            block_id: cut("rohan/t7"),
            summary: cut("Go on?"),
        };
        assert_eq!(blocked.notification, Some(want));
        let want = |status| StatusChange { pane: RowId::new(SRV, "rohan/t7"), status };
        assert_eq!(blocked.status, Some(want(ProgramStatus::Blocked)));
        let working = status(r#"{"state":"working"}"#);
        assert_eq!(
            (working.notification, working.status),
            (None, Some(want(ProgramStatus::Working)))
        );
        let gone = status("null");
        assert_eq!((gone.notification, gone.status), (None, Some(want(ProgramStatus::Silent))));

        let heartbeat = br#"{"jsonrpc":"2.0","method":"heartbeat","params":{"seq":42}}"#;
        assert_eq!(parse_event(SRV, json(heartbeat)).refresh, Refresh::No);
        let missed = br#"{"jsonrpc":"2.0","method":"missed","params":{"seq":57,"terminals":[{"address":"t1"}]}}"#;
        assert_eq!(parse_event(SRV, json(missed)).refresh, Refresh::Now);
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
