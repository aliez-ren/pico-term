//! What the app asks of a Rex server: `rex.control.v1` calls, and a `rex.data.terminal.v1` stream
//! that starts with a snapshot of the pane.

use alloc::string::ToString;
use alloc::vec::Vec;

use pico_term_vt::num::{to_u16, to_u32};
use pico_term_vt::{Rgb, Terminal};

use crate::app::PlatformHal;
use crate::backend;
use crate::config::ThemeMode;
use crate::font::FontSize;
use crate::json::{Json, Text};
use crate::protocol::{
    BlockClosePayload, BootstrapPayload, ClientPerformPayload, DATA_SUBPROTOCOL,
    DataConnectPayload, EmptyPayload, SHELL_LAYOUT, SessionAttachPayload, SessionDestroyPayload,
    SessionDisownBlockPayload, SessionNewSplitPayload, SessionNewWindowPayload,
    SessionOwnBlockPayload, SwitchAppearanceArgs, TERMINAL_DATA_REF, TerminalArea,
    TerminalBlobReadArgs, TerminalBlobReadPayload, TerminalBlockMeta, TerminalFormatArgs,
    TerminalFormatPayload, TerminalModesPayload, TerminalProcessPayload,
    TerminalProgramStatusPayload, TerminalResizeArgs, TerminalResizePayload, TerminalSetThemeArgs,
    TerminalSetThemePayload, TerminalTitlePayload, TerminalWriteArgs, TerminalWritePayload,
    format_pane_display_title, is_alternate_screen, parse_other_app_client_ids,
    parse_program_status_resp, parse_session_list, parse_session_view, parse_terminal_process_resp,
    parse_terminal_title_resp, response_payload, session_create_shell_payload,
};
use crate::psram::PsramStore;
use crate::scrollback::{
    PsramScrollback, SCROLLBACK_CONTEXT_LINES, SCROLLBACK_INDEX_BYTES, SCROLLBACK_MAX_RESPONSE,
    SCROLLBACK_PSRAM_BASE, SCROLLBACK_PSRAM_CAP, SCROLLBACK_SEGMENT_BYTES,
};
use crate::tree::{New, PaneEntry, SessionNode, collect_ordered_panes, status_of};

/// The message that answers a call.
struct Answer(Vec<u8>);

impl Answer {
    fn json(&self) -> Json<'_> {
        response_payload(Json::parse(&self.0).unwrap_or(Json::NULL))
    }

    /// The string at `key`, which can be long.
    fn into_text(self, key: &str) -> Result<Text, ()> {
        Text::take(self.0, |message| response_payload(message).get(key)?.as_str()).ok_or(())
    }
}

async fn rpc<H: PlatformHal, P: serde::Serialize>(
    hal: &mut H,
    server_id: &str,
    method: &'static str,
    payload: &P,
) -> Result<Answer, ()> {
    let payload = serde_json::to_string(payload).map_err(|_| ())?;
    hal.rpc(server_id, method, payload).await.map(Answer)
}

/// Asks a server that just connected to report events.
pub(crate) async fn bootstrap<H: PlatformHal>(hal: &mut H, server_id: &str) -> Result<(), ()> {
    let payload = BootstrapPayload { event_scope: "session", attach_session_ids: None };
    rpc(hal, server_id, "session.bootstrap", &payload).await.map(|_| ())
}

pub(crate) async fn fetch_sessions<H: PlatformHal>(
    hal: &mut H,
    server_id: &str,
    known: &[SessionNode],
) -> Result<Vec<SessionNode>, ()> {
    let ids =
        parse_session_list(rpc(hal, server_id, "session.list", &EmptyPayload {}).await?.json());
    let mut nodes = Vec::new();
    for session_id in &ids {
        if let Ok(view) =
            rpc(hal, server_id, "session.attach", &SessionAttachPayload { session_id }).await
            && let Some(mut node) = parse_session_view(view.json())
        {
            enrich_session_titles(hal, server_id, &mut node, known).await;
            nodes.push(node);
        }
    }
    Ok(nodes)
}

/// Queries `com.superlogical.terminal.title` and `com.superlogical.terminal.process`
/// for each terminal block so Window/Tab and Pane rows display real titles (matching desktop Rex).
/// Agents that are not in `known` are also asked what they are doing.
async fn enrich_session_titles<H: PlatformHal>(
    hal: &mut H,
    server_id: &str,
    session: &mut SessionNode,
    known: &[SessionNode],
) {
    let sid = session.session_id.clone();
    for win in &mut session.windows {
        for layer in &mut win.layers {
            for block in &mut layer.blocks {
                if !block.is_terminal {
                    continue;
                }
                let mut meta = TerminalBlockMeta::default();
                if let Ok(val) = rpc(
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
                    parse_terminal_title_resp(val.json(), &mut meta);
                }
                if let Ok(val) = rpc(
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
                    parse_terminal_process_resp(val.json(), &mut meta);
                }
                (block.title, block.folder_len) = format_pane_display_title(&block.title, &meta);
                block.agent = meta.agent;
                block.status = status_of(known, &block.block_id);
                if block.status.is_none() {
                    let payload = TerminalProgramStatusPayload {
                        session_id: &sid,
                        block_id: &block.block_id,
                        args: EmptyPayload {},
                    };
                    let method = "com.superlogical.terminal.program_status";
                    let answer = rpc(hal, server_id, method, &payload).await;
                    block.status = answer.ok().map(|val| parse_program_status_resp(val.json()));
                }
            }
        }
    }
}

/// Starts a shell in a new pane, tab or session.
pub(crate) async fn create_shell_pane<H: PlatformHal>(
    hal: &mut H,
    server_id: &str,
    new: &New,
) -> Result<PaneEntry, ()> {
    let created = match new {
        New::Pane { session_id, block_id, .. } => {
            let payload = SessionNewSplitPayload {
                session_id,
                anchor_id: block_id,
                direction: "horizontal",
                side: "after",
                layout: SHELL_LAYOUT,
            };
            rpc(hal, server_id, "session.new_split", &payload).await?
        }
        New::Tab { session_id, .. } => {
            let payload = SessionNewWindowPayload { session_id, layout: SHELL_LAYOUT };
            rpc(hal, server_id, "session.new_window", &payload).await?
        }
        _ => rpc(hal, server_id, "session.create", &session_create_shell_payload()).await?,
    };
    let text = |key: &str| Some(created.json().get(key)?.as_str()?.to_string());
    let created_session = text("session_id");
    let session_id = match new {
        New::Pane { session_id, .. } | New::Tab { session_id, .. } => session_id,
        _ => created_session.as_deref().ok_or(())?,
    };
    let window_id = text("window_id");
    let block_id = match new {
        New::Pane { .. } => {
            let first =
                created.json().get("block_ids").and_then(|ids| ids.items().next()?.as_str());
            Some(first.ok_or(())?.to_string())
        }
        _ => None,
    };
    let view = rpc(hal, server_id, "session.attach", &SessionAttachPayload { session_id }).await?;
    let session = parse_session_view(view.json()).ok_or(())?;
    collect_ordered_panes(server_id, &[session])
        .into_iter()
        .find(|pane| {
            window_id.as_ref().is_none_or(|id| pane.window_id == *id)
                && block_id.as_ref().is_none_or(|id| pane.block_id == *id)
        })
        .ok_or(())
}

/// Ends what runs in the pane, and the pane.
pub(crate) async fn close_pane<H: PlatformHal>(hal: &mut H, pane: &PaneEntry) -> Result<(), ()> {
    let payload = BlockClosePayload { session_id: &pane.session_id, block_id: &pane.block_id };
    rpc(hal, &pane.server_id, "block.close", &payload).await.map(|_| ())
}

/// Ends what runs in the session, and the session.
pub(crate) async fn close_session<H: PlatformHal>(
    hal: &mut H,
    server_id: &str,
    session_id: &str,
) -> Result<(), ()> {
    let payload = SessionDestroyPayload { session_id };
    rpc(hal, server_id, "session.destroy", &payload).await.map(|_| ())
}

/// Takes the pane over at our screen size and colors.
pub(crate) async fn claim_pane<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    theme: ThemeMode,
    font: FontSize,
) {
    // Claim ownership first so Rex applies our resize immediately on the PTY.
    let _ = rpc(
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

    let _ = rpc(
        hal,
        &pane.server_id,
        "com.superlogical.terminal.resize",
        &TerminalResizePayload {
            session_id: &pane.session_id,
            block_id: &pane.block_id,
            args: TerminalResizeArgs {
                columns: font.cols(),
                rows: font.rows(),
                cell_width_px: to_u16(font.cell_w()),
                cell_height_px: to_u16(font.line_h()),
            },
        },
    )
    .await;

    set_pane_theme(hal, &pane.server_id, &pane.session_id, &pane.block_id, theme).await;
}

/// Gives the pane back.
pub(crate) async fn release_pane<H: PlatformHal>(hal: &mut H, pane: &PaneEntry) {
    let _ = rpc(
        hal,
        &pane.server_id,
        "session.disown_block",
        &SessionDisownBlockPayload { session_id: &pane.session_id, block_ids: [&pane.block_id] },
    )
    .await;
}

/// Requests a one-time `/api/data` ticket and opens the binary stream.
pub(crate) async fn open_stream<H: PlatformHal>(hal: &mut H, pane: &PaneEntry) -> Result<(), ()> {
    let ticket_resp = rpc(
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
    let ticket = ticket_resp.into_text("ticket")?;
    hal.open_data_stream(&pane.server_id, ticket.as_str()).await
}

/// Like `SCROLLBACK_MAX_RESPONSE`, but there is less memory left while a snapshot arrives. Most
/// screens fit.
const SCREEN_MAX_RESPONSE: usize = 6 * 1024;
/// Not wanted in [`read_screen`]: it would take the memory of a second screen and look the same.
const ALTERNATE_SCREEN: &str = "\x1b[?1049h";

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
    let args = TerminalFormatArgs {
        format: "vt",
        max_bytes: to_u32(SCREEN_MAX_RESPONSE),
        trim: false,
        area: Some(TerminalArea::SCREEN),
        extra_cursor: true,
        extra_modes: true,
    };
    let payload =
        TerminalFormatPayload { session_id: &pane.session_id, block_id: &pane.block_id, args };
    let resp = rpc(hal, &pane.server_id, "com.superlogical.terminal.format", &payload).await?;
    let (id, total) = blob_of(resp.json());
    let total = total.unwrap_or(0);
    let mut answer = resp.into_text("content")?;

    // Not left behind half read, and there is no memory for a second one.
    *screen = None;
    let mut term = backend::new_terminal(theme, font).ok_or(())?;
    let (mut offset, mut line_feeds) = (0, 0);
    loop {
        let text = answer.as_str();
        // Servers before API revision 37 send the history too.
        line_feeds += text.bytes().filter(|&byte| byte == b'\n').count();
        if line_feeds >= usize::from(font.rows()) {
            return Ok(false);
        }
        offset += text.len();
        for part in text.split(ALTERNATE_SCREEN) {
            term.vt_write(part.as_bytes());
        }
        let Some(id) = id.filter(|_| offset < total) else {
            break;
        };
        let args = TerminalBlobReadArgs { id, offset, max_bytes: to_u32(SCREEN_MAX_RESPONSE) };
        let payload = TerminalBlobReadPayload {
            session_id: &pane.session_id,
            block_id: &pane.block_id,
            args,
        };
        let resp =
            rpc(hal, &pane.server_id, "com.superlogical.terminal.blob_read", &payload).await?;
        answer = resp.into_text("data")?;
        if answer.as_str().is_empty() {
            return Err(());
        }
    }
    *screen = Some(term);
    Ok(true)
}

pub(crate) async fn write_input<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    input: &str,
) -> Result<(), ()> {
    rpc(
        hal,
        &pane.server_id,
        "com.superlogical.terminal.write",
        &TerminalWritePayload {
            session_id: &pane.session_id,
            block_id: &pane.block_id,
            args: TerminalWriteArgs { data: input },
        },
    )
    .await
    .map(|_| ())
}

/// Switches the other apps connected to the server to `theme`. Returns how many did.
pub(crate) async fn switch_app_themes<H: PlatformHal>(
    hal: &mut H,
    server_id: &str,
    theme: ThemeMode,
) -> usize {
    let Ok(clients) = rpc(hal, server_id, "client.list", &EmptyPayload {}).await else {
        return 0;
    };
    let mut switched = 0;
    for client_id in parse_other_app_client_ids(clients.json()) {
        let payload = ClientPerformPayload {
            client_id: &client_id,
            action: "client.appearance.switch_mode",
            args: SwitchAppearanceArgs { mode: theme.as_scheme() },
            timeout_ms: 1500,
        };
        switched += usize::from(rpc(hal, server_id, "client.perform", &payload).await.is_ok());
    }
    switched
}

/// Returns whether the pane took the colors of `theme`.
pub(crate) async fn set_pane_theme<H: PlatformHal>(
    hal: &mut H,
    server_id: &str,
    session_id: &str,
    block_id: &str,
    theme: ThemeMode,
) -> bool {
    let payload = TerminalSetThemePayload {
        session_id,
        block_id,
        args: TerminalSetThemeArgs::for_mode(theme),
    };
    rpc(hal, server_id, "com.superlogical.terminal.set_theme", &payload).await.is_ok()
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
    if let Ok(modes) = rpc(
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
    let fmt_val = rpc(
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
                area: None,
                extra_cursor: false,
                extra_modes: false,
            },
        },
    )
    .await?;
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
        let content = fmt_val.into_text("content")?;
        let text = content.as_str().as_bytes();
        sb = PsramScrollback::new(SCROLLBACK_PSRAM_BASE, text.len(), None, default_colors, font);
        sb.store_text(hal.psram_mut(), 0, text);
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
        let val = rpc(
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
                    max_bytes: to_u32(((end - offset) * 2).clamp(256, SCROLLBACK_MAX_RESPONSE)),
                },
            },
        )
        .await?;
        let data = val.into_text("data")?;
        let mut text = data.as_str();
        if text.is_empty() {
            return Err(());
        }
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

/// Counts the bytes of a cut-off character at the start of a server read.
///
/// If a read starts inside a multi-byte UTF-8 character, the server replaces each leftover
/// continuation byte (1 source byte, at most 3) with a 3-byte U+FFFD.
fn stray_utf8_bytes(chunk: &str) -> usize {
    chunk.chars().take(3).take_while(|&c| c == char::REPLACEMENT_CHARACTER).count()
}
