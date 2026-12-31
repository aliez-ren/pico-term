//! What the app asks of a Rex server: `rex.control.v1` calls, and a `rex.data.terminal.v1` stream
//! that starts with a snapshot of the pane.

use core::ops::Range;

use pico_term_vt::{Rgb, Terminal};

use crate::app::{InputPath, PlatformHal};
use crate::backend;
use crate::config::{ServerId, ThemeMode};
use crate::fixed::whole;
use crate::font::FontSize;
use crate::json::{Array, Json, LongText, Members, Object, Quoted, Reader, array_at, str_at};
use crate::panes::{Id, MAX_ID, Panes};
use crate::protocol::{
    DATA_SUBPROTOCOL, TERMINAL_DATA_REF, TerminalBlockMeta, TerminalSetThemeArgs,
    find_in_session_view, format_pane_display_title, is_alternate_screen,
    parse_other_app_client_ids, parse_program_status_resp, parse_terminal_process_resp,
    parse_terminal_title_resp, read_session_view, response_payload, shell_layout,
};
use crate::psram::PsramStore;
use crate::scrollback::{
    PsramScrollback, SCROLLBACK_CONTEXT_LINES, SCROLLBACK_INDEX_BYTES, SCROLLBACK_MAX_RESPONSE,
    SCROLLBACK_PSRAM_BASE, SCROLLBACK_PSRAM_CAP, SCROLLBACK_SEGMENT_BYTES,
};
use crate::tree::{New, PaneEntry};

/// The message that answers a call.
struct Answer<'h>(Reader<'h>);

impl<'h> Answer<'h> {
    fn json(&self) -> Json<'_> {
        response_payload(self.0.json())
    }

    /// The string at `key`, which can be long.
    fn into_text(self, key: &str) -> Result<LongText<'h>, ()> {
        self.0.into_text(|message| response_payload(message).get(key)?.as_str()).ok_or(())
    }
}

/// For the parts of a long string.
const PART: usize = 512;

async fn rpc<'h, H: PlatformHal>(
    hal: &'h mut H,
    server_id: ServerId,
    method: &'static str,
    payload: Object<impl Members>,
) -> Result<Answer<'h>, ()> {
    let answer = hal.rpc(server_id, method, &payload).await?;
    Ok(Answer(Reader::new(hal.psram_mut(), answer)))
}

fn session(session_id: &str) -> Object<impl Members> {
    Object::new().text("session_id", session_id)
}

fn block(session_id: &str, block_id: &str) -> Object<impl Members> {
    session(session_id).text("block_id", block_id)
}

/// Asks the terminal of a pane for something.
async fn ask_pane<'h, H: PlatformHal>(
    hal: &'h mut H,
    pane: &PaneEntry,
    method: &'static str,
    args: Object<impl Members>,
) -> Result<Answer<'h>, ()> {
    let payload = block(&pane.session_id, &pane.block_id).with("args", args);
    rpc(hal, pane.server_id, method, payload).await
}

/// What [`crate::reading`] asks for next.
pub(crate) enum Next {
    /// That a server that just connected reports events.
    Events,
    Sessions,
    /// What is in this session.
    Session(usize),
    Pane {
        session: usize,
        /// Which pane of the session.
        nth: usize,
        question: Question,
        /// What the answers said so far.
        meta: TerminalBlockMeta,
    },
}

/// Title and process are for rows with real titles, as those of the desktop Rex.
#[derive(Clone, Copy)]
pub(crate) enum Question {
    Title,
    Process,
    Status,
}

impl Next {
    pub(crate) const fn first(is_new: bool) -> Self {
        if is_new { Self::Events } else { Self::Sessions }
    }

    pub(crate) async fn ask<H: PlatformHal>(
        &self,
        hal: &mut H,
        server_id: ServerId,
        panes: &Panes,
    ) -> Result<(), ()> {
        match *self {
            Self::Events => {
                let scope = Object::new().text("event_scope", "session");
                hal.post(server_id, "session.bootstrap", &scope).await
            }
            Self::Sessions => hal.post(server_id, "session.list", &Object::new()).await,
            Self::Session(at) => {
                hal.post(server_id, "session.attach", &session(panes.session_id(at))).await
            }
            Self::Pane { session, nth, question, .. } => {
                let pane = panes.panes_in(session).nth(nth).ok_or(())?;
                let method = match question {
                    Question::Title => "com.superlogical.terminal.title",
                    Question::Process => "com.superlogical.terminal.process",
                    Question::Status => "com.superlogical.terminal.program_status",
                };
                let about = block(pane.session_id(), pane.block_id()).with("args", Object::new());
                hal.post(server_id, method, &about).await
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
        known: Option<&Panes>,
    ) -> Result<bool, ()> {
        let answer = answer.map(|answer| Answer(Reader::new(psram, answer)));
        match self {
            Self::Events => {
                answer?;
                *self = Self::Sessions;
                return Ok(false);
            }
            Self::Sessions => {
                let list = answer?;
                let ids = array_at(list.json(), "sessions");
                for id in ids.filter_map(|session| str_at(session, "session_id")) {
                    if let Some(id) = whole::<MAX_ID>(id) {
                        panes.add_session(server_id, &id, "");
                    }
                }
                *self = Self::Session(0);
            }
            Self::Session(at) => {
                let at = *at;
                let view = answer.ok();
                let cut = view.and_then(|view| read_session_view(view.json(), panes, at));
                *hidden += cut.unwrap_or(0);
                // Those that are empty on the server are listed, too.
                if cut.is_none_or(|cut| cut > 0) && panes.first_tab(at).is_none() {
                    panes.remove_session(at);
                } else {
                    *self = Self::pane(at, 0);
                }
            }
            Self::Pane { session, nth, question, meta } => {
                let pane = panes.panes_in(*session).nth(*nth).ok_or(())?;
                let at = pane.at();
                let known = known.and_then(|known| {
                    known.in_order(server_id).find(|old| old.id() == pane.id())?.status()
                });
                match question {
                    Question::Title => {
                        if let Ok(answer) = answer {
                            parse_terminal_title_resp(answer.json(), meta);
                        }
                        *question = Question::Process;
                        return Ok(false);
                    }
                    Question::Process => {
                        if let Ok(answer) = answer {
                            parse_terminal_process_resp(answer.json(), meta);
                        }
                        let (title, folder_len) = format_pane_display_title(pane.title(), meta);
                        panes.set_title(at, &title, folder_len);
                        panes.set_agent(at, meta.agent);
                        if known.is_none() {
                            *question = Question::Status;
                            return Ok(false);
                        }
                        panes.set_status(at, known);
                    }
                    Question::Status => {
                        let status = answer.ok().map(|val| parse_program_status_resp(val.json()));
                        panes.set_status(at, status);
                    }
                }
                *self = Self::pane(*session, *nth + 1);
            }
        }
        // To the next one that there is.
        if let Self::Pane { session, nth, .. } = *self
            && panes.panes_in(session).nth(nth).is_none()
        {
            *self = Self::Session(session + 1);
        }
        Ok(matches!(*self, Self::Session(at) if at >= panes.session_count()))
    }

    fn pane(session: usize, nth: usize) -> Self {
        Self::Pane { session, nth, question: Question::Title, meta: TerminalBlockMeta::default() }
    }
}

/// Starts a shell in a new pane, tab or session.
pub(crate) async fn create_shell_pane<H: PlatformHal>(
    hal: &mut H,
    server_id: ServerId,
    new: &New,
) -> Result<PaneEntry, ()> {
    let created = match new {
        New::Pane { session_id, block_id, .. } => {
            let payload = session(session_id)
                // The block whose space is split.
                .text("anchor_id", block_id)
                .text("direction", "horizontal")
                .text("side", "after")
                .with("layout", shell_layout());
            rpc(hal, server_id, "session.new_split", payload).await?
        }
        New::Tab { session_id, .. } => {
            let payload = session(session_id).with("layout", shell_layout());
            rpc(hal, server_id, "session.new_window", payload).await?
        }
        _ => {
            let window = Object::new().with("layout", shell_layout());
            let payload = Object::new().with("initial_windows", Array(core::iter::once(window)));
            rpc(hal, server_id, "session.create", payload).await?
        }
    };
    let text = |key: &str| whole::<MAX_ID>(created.json().get(key)?.as_str()?);
    let created_session = text("session_id");
    let session_id: &str = match new {
        New::Pane { session_id, .. } | New::Tab { session_id, .. } => session_id,
        _ => created_session.as_ref().ok_or(())?,
    };
    let window_id = text("window_id");
    let block_id = match new {
        New::Pane { .. } => {
            let first =
                created.json().get("block_ids").and_then(|ids| ids.items().next()?.as_str());
            Some(first.and_then(whole::<MAX_ID>).ok_or(())?)
        }
        _ => None,
    };
    let view = rpc(hal, server_id, "session.attach", session(session_id)).await?;
    find_in_session_view(server_id, view.json(), window_id.as_deref(), block_id.as_deref())
        .ok_or(())
}

/// Ends what runs in the pane, and the pane.
pub(crate) async fn close_pane<H: PlatformHal>(hal: &mut H, pane: &PaneEntry) -> Result<(), ()> {
    let payload = block(&pane.session_id, &pane.block_id);
    rpc(hal, pane.server_id, "block.close", payload).await.map(|_| ())
}

/// Ends what runs in the session, and the session.
pub(crate) async fn close_session<H: PlatformHal>(
    hal: &mut H,
    server_id: ServerId,
    session_id: &str,
) -> Result<(), ()> {
    rpc(hal, server_id, "session.destroy", session(session_id)).await.map(|_| ())
}

fn own_payload(pane: &PaneEntry) -> Object<impl Members> {
    let blocks = core::iter::once(Quoted(Some(&pane.block_id)));
    session(&pane.session_id).with("block_ids", Array(blocks))
}

/// Takes the pane over at our screen size and colors.
pub(crate) async fn claim_pane<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    theme: ThemeMode,
    font: FontSize,
) {
    // Claim ownership first so Rex applies our resize immediately on the PTY.
    let payload = own_payload(pane).text("mode", "take");
    let _ = rpc(hal, pane.server_id, "session.own_block", payload).await;
    let args = Object::new()
        .with("columns", font.cols())
        .with("rows", font.rows())
        .with("cell_width_px", font.cell_w())
        .with("cell_height_px", font.line_h());
    let _ = ask_pane(hal, pane, "com.superlogical.terminal.resize", args).await;

    set_pane_theme(hal, pane.server_id, &pane.session_id, &pane.block_id, theme).await;
}

/// Gives the pane back, without waiting for that.
pub(crate) async fn release_pane<H: PlatformHal>(hal: &mut H, pane: &PaneEntry) {
    hal.tell(pane.server_id, "session.disown_block", &own_payload(pane)).await;
}

/// Requests a one-time `/api/data` ticket and opens the binary stream.
pub(crate) async fn open_stream<H: PlatformHal>(hal: &mut H, pane: &PaneEntry) -> Result<(), ()> {
    let payload = block(&pane.session_id, &pane.block_id)
        .text("data_ref_id", TERMINAL_DATA_REF)
        .text("subprotocol", DATA_SUBPROTOCOL);
    let answer = rpc(hal, pane.server_id, "data.connect", payload).await?;
    let ticket: Id = answer.json().get("ticket").and_then(Json::as_str).and_then(whole).ok_or(())?;
    hal.open_data_stream(pane.server_id, &ticket).await
}

/// Most screens fit.
const SCREEN_MAX_RESPONSE: usize = 6 * 1024;
/// Not wanted in [`read_screen`]: it would take the memory of a second screen and look the same.
const ALTERNATE_SCREEN: &[u8] = b"\x1b[?1049h";

/// Leaves [`ALTERNATE_SCREEN`] out of a text that comes in parts.
#[derive(Default)]
struct WithoutAlternate {
    /// How much of it came last.
    seen: usize,
}

impl WithoutAlternate {
    fn pass(&mut self, part: &[u8], mut write: impl FnMut(&[u8])) {
        let mut done = 0;
        for (at, &byte) in part.iter().enumerate() {
            if byte == ALTERNATE_SCREEN[self.seen] {
                self.seen += 1;
                if self.seen == ALTERNATE_SCREEN.len() {
                    write(&part[done..(at + 1).saturating_sub(self.seen).max(done)]);
                    (done, self.seen) = (at + 1, 0);
                }
            } else if self.seen > 0 {
                // What came with an earlier part was none.
                write(&ALTERNATE_SCREEN[..self.seen.saturating_sub(at)]);
                self.seen = usize::from(byte == ALTERNATE_SCREEN[0]);
            }
        }
        write(&part[done..(part.len() - self.seen.min(part.len())).max(done)]);
    }
}

/// Asks for a terminal as text with escape sequences: only `trim`med, or with the state that goes with it.
fn format_args(max_bytes: usize, trim: bool) -> Object<impl Members> {
    Object::new()
        .text("format", "vt")
        .with("max_bytes", max_bytes)
        .with("trim", trim)
        .with("extra_cursor", !trim)
        .with("extra_modes", !trim)
}

fn blob_args(id: u64, offset: usize, max_bytes: usize) -> Object<impl Members> {
    Object::new().with("id", id).with("offset", offset).with("max_bytes", max_bytes)
}

/// The ID and the length of the text that a terminal is formatted as, if it has more than the answer.
fn blob_of(answer: Json<'_>) -> (Option<u64>, Option<usize>) {
    let number = |key| answer.get(key)?.as_u64();
    (number("id"), number("total").and_then(|total| total.try_into().ok()))
}

/// See [`backend::read_screen`].
pub(crate) async fn read_screen<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    theme: ThemeMode,
    font: FontSize,
    screen: &mut Option<Terminal>,
) -> Result<bool, ()> {
    // From the first cell to the last one, without the history.
    let from = Object::new().text("tag", "active").with("x", 0).with("y", 0);
    let args =
        format_args(SCREEN_MAX_RESPONSE, false).with("area", Object::new().with("from", from));
    let resp = ask_pane(hal, pane, "com.superlogical.terminal.format", args).await?;
    let (id, total) = blob_of(resp.json());
    let total = total.unwrap_or(0);
    let mut answer = resp.into_text("content")?;

    // Not left behind half read, and there is no memory for a second one.
    *screen = None;
    let mut term = backend::new_terminal(theme, font).ok_or(())?;
    let (mut offset, mut line_feeds) = (0, 0);
    let (mut shown, mut buf) = (WithoutAlternate::default(), [0; PART]);
    let mut is_first = true;
    loop {
        let start = offset;
        while let Some(part) = answer.next(&mut buf) {
            // Servers before API revision 37 send the history too.
            line_feeds += part.split(|&byte| byte == b'\n').count() - 1;
            if line_feeds >= usize::from(font.rows()) {
                return Ok(false);
            }
            offset += part.len();
            shown.pass(part, |bytes| term.vt_write(bytes));
        }
        let Some(id) = id.filter(|_| offset < total) else {
            break;
        };
        if offset == start && !is_first {
            return Err(());
        }
        is_first = false;
        let args = blob_args(id, offset, SCREEN_MAX_RESPONSE);
        let resp = ask_pane(hal, pane, "com.superlogical.terminal.blob_read", args).await?;
        answer = resp.into_text("data")?;
    }
    *screen = Some(term);
    Ok(true)
}

/// Does not wait until the server has it, see [`InputPath::posted`].
pub(crate) async fn write_input(
    path: &mut impl InputPath,
    pane: &PaneEntry,
    input: &str,
) -> Result<(), ()> {
    let args = Object::new().text("data", input);
    let payload = block(&pane.session_id, &pane.block_id).with("args", args);
    path.post(pane.server_id, "com.superlogical.terminal.write", &payload).await
}

/// Switches the other apps connected to the server to `theme`. Returns how many did.
pub(crate) async fn switch_app_themes<H: PlatformHal>(
    hal: &mut H,
    server_id: ServerId,
    theme: ThemeMode,
) -> usize {
    let Ok(clients) = rpc(hal, server_id, "client.list", Object::new()).await else {
        return 0;
    };
    let mut switched = 0;
    for client_id in parse_other_app_client_ids(clients.json()) {
        let payload = Object::new()
            .text("client_id", &client_id)
            .text("action", "client.appearance.switch_mode")
            .with("args", Object::new().text("mode", theme.as_scheme()))
            .with("timeout_ms", 1500);
        switched += usize::from(rpc(hal, server_id, "client.perform", payload).await.is_ok());
    }
    switched
}

/// Returns whether the pane took the colors of `theme`.
pub(crate) async fn set_pane_theme<H: PlatformHal>(
    hal: &mut H,
    server_id: ServerId,
    session_id: &str,
    block_id: &str,
    theme: ThemeMode,
) -> bool {
    let colors = TerminalSetThemeArgs::for_mode(theme);
    let payload = block(session_id, block_id).with("args", colors.to_json());
    rpc(hal, server_id, "com.superlogical.terminal.set_theme", payload).await.is_ok()
}

/// Opens the pane's screen + scrollback for browsing: asks the server to format it, then
/// fetches only the newest part (see [`PsramScrollback`]).
/// Returns `Ok(None)` if the terminal is in alternate screen (e.g. `vim`/`less`) or has no
/// history, signaling that `PageUp` should pass through to the remote program instead.
pub(crate) async fn open_scrollback<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    default_colors: (Rgb, Rgb),
    font: FontSize,
) -> Result<Option<PsramScrollback>, ()> {
    let modes = ask_pane(hal, pane, "com.superlogical.terminal.modes", Object::new()).await;
    if let Ok(modes) = modes
        && is_alternate_screen(modes.json())
    {
        return Ok(None);
    }
    if hal.psram_mut().capacity()
        < SCROLLBACK_PSRAM_BASE + SCROLLBACK_PSRAM_CAP + SCROLLBACK_INDEX_BYTES
    {
        return Err(());
    }

    // Reads go back from the end, so ask for little of the beginning.
    let fmt_val =
        ask_pane(hal, pane, "com.superlogical.terminal.format", format_args(512, true)).await?;
    let (id, total) = blob_of(fmt_val.json());

    let mut sb;
    if id.is_some() {
        let total = total.ok_or(())?;
        sb = PsramScrollback::new(SCROLLBACK_PSRAM_BASE, total, id, default_colors, font);
        let first_view = usize::from(font.rows()) + font.page_step() + SCROLLBACK_CONTEXT_LINES;
        while !sb.complete && sb.line_count() < first_view {
            load_older_scrollback(hal, pane, &mut sb).await?;
        }
    } else {
        let mut content = fmt_val.into_text("content")?;
        let total = content.count();
        sb = PsramScrollback::new(SCROLLBACK_PSRAM_BASE, total, None, default_colors, font);
        let (mut offset, mut buf) = (0, [0; PART]);
        while let Some(part) = content.next(&mut buf) {
            sb.store_text(content.psram(), offset, part);
            offset += part.len();
        }
        sb.index_loaded(hal.psram_mut(), 0, true);
    }
    if sb.line_count() <= usize::from(font.rows()) {
        return Ok(None);
    }
    sb.top_line = sb.max_top_line().saturating_sub(font.page_step());
    Ok(Some(sb))
}

/// Fetches the segment of history text just before what `sb` already holds.
pub(crate) async fn load_older_scrollback<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    sb: &mut PsramScrollback,
) -> Result<(), ()> {
    let id = sb.blob_id.ok_or(())?;
    let end = sb.loaded_from;
    let mut from = end.saturating_sub(SCROLLBACK_SEGMENT_BYTES).max(sb.window_start);
    let oldest = from == sb.window_start;
    let mut offset = from;
    let mut first_read = true;
    while offset < end {
        // Enough for the rest of the segment in one read unless it is mostly control characters.
        // Reading past `end` only repeats known text.
        let max_bytes = ((end - offset) * 2).clamp(256, SCROLLBACK_MAX_RESPONSE);
        let args = blob_args(id, offset, max_bytes);
        let val = ask_pane(hal, pane, "com.superlogical.terminal.blob_read", args).await?;
        let mut data = val.into_text("data")?;
        let (start, mut buf) = (offset, [0; PART]);
        while let Some(mut part) = data.next(&mut buf) {
            if first_read && from > 0 {
                // Leave a character that starts before `from` to the next, older segment.
                let stray = stray_utf8_bytes(part);
                part = &part[stray * REPLACEMENT.len()..];
                from += stray;
                offset += stray;
            }
            first_read = false;
            sb.store_text(data.psram(), offset, part);
            offset += part.len();
        }
        if offset == start {
            return Err(());
        }
    }
    sb.index_loaded(hal.psram_mut(), from, oldest);
    Ok(())
}

/// Counts the bytes of a cut-off character at the start of a server read.
///
/// If a read starts inside a multi-byte UTF-8 character, the server replaces each leftover
/// continuation byte (1 source byte, at most 3) with a 3-byte U+FFFD.
fn stray_utf8_bytes(part: &[u8]) -> usize {
    part.chunks(REPLACEMENT.len()).take(3).take_while(|&bytes| bytes == REPLACEMENT).count()
}

/// U+FFFD.
const REPLACEMENT: &[u8] = "\u{fffd}".as_bytes();

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![the_other_screen_is_left_out_wherever_the_text_is_cut];

    fn the_other_screen_is_left_out_wherever_the_text_is_cut() {
        let text = b"\x1b[?1049h1\x1b[?10\x1b[?1049h2\x1b\x1b[?1049l3\x1b[?1049h\x1b[?1049h4";
        for size in 1..=text.len() {
            let (mut shown, mut out) = (WithoutAlternate::default(), alloc::vec::Vec::new());
            for part in text.chunks(size) {
                shown.pass(part, |bytes| out.extend_from_slice(bytes));
            }
            assert_eq!(out, b"1\x1b[?102\x1b\x1b[?1049l34", "parts of {size}");
        }
    }
}
