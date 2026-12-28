//! What the app asks of a server, whichever kind it is.

use alloc::string::String;
use alloc::vec::Vec;

use pico_term_vt::{Rgb, Terminal};

use crate::app::PlatformHal;
use crate::config::{ServerKind, ThemeMode};
use crate::font::FontSize;
use crate::herdr::FirstPaint;
use crate::protocol::{MachineNode, New, PaneEntry, SessionNode, TerminalSetThemeArgs};
use crate::scrollback::PsramScrollback;
use crate::{herdr, rex, spaces};

/// Asks a server that just connected to report events.
pub(crate) async fn bootstrap<H: PlatformHal>(hal: &mut H, server_id: &str) -> Result<(), ()> {
    match ServerKind::of_server_id(server_id) {
        ServerKind::Rex => rex::bootstrap(hal, server_id).await,
        // The connection does that by itself.
        ServerKind::HerdrCore => Ok(()),
    }
}

/// Lists the server's sessions, down to their panes, and the other machines that some of them
/// are on. `known` is what was read before, whose status events have kept up to date.
pub(crate) async fn fetch_sessions<H: PlatformHal>(
    hal: &mut H,
    server_id: &str,
    known: &[SessionNode],
) -> Result<(Vec<SessionNode>, Vec<MachineNode>), ()> {
    match ServerKind::of_server_id(server_id) {
        ServerKind::Rex => {
            rex::fetch_sessions(hal, server_id, known).await.map(|all| (all, Vec::new()))
        }
        ServerKind::HerdrCore => herdr::fetch_sessions(hal, server_id).await,
    }
}

/// The other machine that the session is on, or nothing if that is the server itself.
pub(crate) fn machine_of<'a>(server_id: &str, session_id: &'a str) -> &'a str {
    match ServerKind::of_server_id(server_id) {
        ServerKind::Rex => "",
        ServerKind::HerdrCore => spaces::parse_session_id(session_id).0,
    }
}

/// The session that stands for a new one on the machine.
pub(crate) fn new_session_on(machine: &str) -> String {
    spaces::session_id(machine, "")
}

/// Starts a shell in a new pane, tab or session. `near` is the block of a pane whose folder it
/// should start in, where the server does not see to that.
pub(crate) async fn create_shell_pane<H: PlatformHal>(
    hal: &mut H,
    new: &New,
    near: Option<&str>,
    theme: ThemeMode,
    font: FontSize,
) -> Result<PaneEntry, ()> {
    let (New::Session { server_id, .. } | New::Tab { server_id, .. } | New::Pane { server_id, .. }) =
        new
    else {
        return Err(());
    };
    match ServerKind::of_server_id(server_id) {
        ServerKind::Rex => rex::create_shell_pane(hal, server_id, new).await,
        ServerKind::HerdrCore => {
            herdr::create_shell_pane(hal, server_id, new, near, theme, font).await
        }
    }
}

/// Whether it is a session, and not what herdr-core has outside of them.
pub(crate) fn is_session(server_id: &str, session_id: &str) -> bool {
    match ServerKind::of_server_id(server_id) {
        ServerKind::Rex => true,
        ServerKind::HerdrCore => herdr::is_space(session_id),
    }
}

/// Ends what runs in the pane, and the pane.
pub(crate) async fn close_pane<H: PlatformHal>(hal: &mut H, pane: &PaneEntry) -> Result<(), ()> {
    match ServerKind::of_server_id(&pane.server_id) {
        ServerKind::Rex => rex::close_pane(hal, pane).await,
        ServerKind::HerdrCore => herdr::close_pane(hal, &pane.server_id, &pane.block_id).await,
    }
}

/// Ends what runs in all panes of the session, and the session.
pub(crate) async fn close_session<H: PlatformHal>(
    hal: &mut H,
    server_id: &str,
    session_id: &str,
) -> Result<(), ()> {
    match ServerKind::of_server_id(server_id) {
        ServerKind::Rex => rex::close_session(hal, server_id, session_id).await,
        ServerKind::HerdrCore => herdr::close_session(hal, server_id, session_id).await,
    }
}

/// Takes the pane over at our screen size and colors.
pub(crate) async fn claim_pane<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    theme: ThemeMode,
    font: FontSize,
) {
    match ServerKind::of_server_id(&pane.server_id) {
        ServerKind::Rex => rex::claim_pane(hal, pane, theme, font).await,
        // Opening the stream does.
        ServerKind::HerdrCore => {}
    }
}

/// Whether opening the pane's output gives it our size, without [`claim_pane`].
pub(crate) fn opening_takes_size(server_id: &str) -> bool {
    ServerKind::of_server_id(server_id) == ServerKind::HerdrCore
}

/// Gives the pane back.
pub(crate) async fn release_pane<H: PlatformHal>(hal: &mut H, pane: &PaneEntry) {
    match ServerKind::of_server_id(&pane.server_id) {
        ServerKind::Rex => rex::release_pane(hal, pane).await,
        // Closing the stream did.
        ServerKind::HerdrCore => {}
    }
}

/// Opens the pane's output. Returns the terminal to write it to, or `None` if it starts with a
/// snapshot to make one from. `history` is how many lines from before the screen the terminal should
/// get, if it keeps them.
pub(crate) async fn open_stream<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    theme: ThemeMode,
    font: FontSize,
    history: usize,
) -> Result<Option<(Terminal, FirstPaint)>, ()> {
    match ServerKind::of_server_id(&pane.server_id) {
        ServerKind::Rex => rex::open_stream(hal, pane).await.map(|()| None),
        ServerKind::HerdrCore => {
            herdr::open_stream(hal, pane, theme, font, history).await.map(Some)
        }
    }
}

/// Makes an empty terminal without history, of our size and colors.
pub(crate) fn new_terminal(theme: ThemeMode, font: FontSize) -> Option<Terminal> {
    let rgb = |hex: &str| {
        let n = u32::from_str_radix(hex.rsplit('#').next()?, 16).ok()?;
        let [_, r, g, b] = n.to_be_bytes();
        Some(Rgb { r, g, b })
    };
    let colors = TerminalSetThemeArgs::for_mode(theme);
    let mut palette = [Rgb::BLACK; 16];
    for (to, hex) in palette.iter_mut().zip(colors.palette) {
        *to = rgb(hex)?;
    }
    let mut term = Terminal::new(font.cols(), font.rows()).ok()?;
    term.set_scrollback_limit(0).ok()?;
    term.set_default_colors(
        rgb(colors.foreground)?,
        rgb(colors.background)?,
        rgb(colors.cursor)?,
        &palette,
    )
    .ok()?;
    term.enable_bell();
    Some(term)
}

/// Reads what is on the pane's screen into `screen`, without its output stream. Returns whether
/// the server can do that. `screen` is `None` afterwards if it was not read.
pub(crate) async fn read_screen<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    theme: ThemeMode,
    font: FontSize,
    screen: &mut Option<Terminal>,
) -> Result<bool, ()> {
    match ServerKind::of_server_id(&pane.server_id) {
        ServerKind::Rex => rex::read_screen(hal, pane, theme, font, screen).await,
        ServerKind::HerdrCore => Ok(false),
    }
}

pub(crate) async fn write_input<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    input: &str,
) -> Result<(), ()> {
    match ServerKind::of_server_id(&pane.server_id) {
        ServerKind::Rex => rex::write_input(hal, pane, input).await,
        ServerKind::HerdrCore => hal.write_data_stream(input.as_bytes()).await,
    }
}

/// Switches the other apps connected to the server to `theme`. Returns how many did.
pub(crate) async fn switch_app_themes<H: PlatformHal>(
    hal: &mut H,
    server_id: &str,
    theme: ThemeMode,
) -> usize {
    match ServerKind::of_server_id(server_id) {
        ServerKind::Rex => rex::switch_app_themes(hal, server_id, theme).await,
        ServerKind::HerdrCore => 0,
    }
}

/// Returns whether the pane took the colors of `theme`.
pub(crate) async fn set_pane_theme<H: PlatformHal>(
    hal: &mut H,
    server_id: &str,
    session_id: &str,
    block_id: &str,
    theme: ThemeMode,
) -> bool {
    match ServerKind::of_server_id(server_id) {
        ServerKind::Rex => rex::set_pane_theme(hal, server_id, session_id, block_id, theme).await,
        // It takes them from whoever opens it.
        ServerKind::HerdrCore => false,
    }
}

/// Opens the pane's screen and history for browsing, at first with only the newest part.
/// Returns `Ok(None)` if the program should get `PageUp` instead: it has the alternate screen
/// (e.g. `vim`/`less`), or there is no history.
pub(crate) async fn open_scrollback<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    default_colors: (Rgb, Rgb),
    font: FontSize,
) -> Result<Option<PsramScrollback>, ()> {
    match ServerKind::of_server_id(&pane.server_id) {
        ServerKind::Rex => rex::open_scrollback(hal, pane, default_colors, font).await,
        // The terminal keeps it.
        ServerKind::HerdrCore => Ok(None),
    }
}

/// Fetches older history.
pub(crate) async fn load_older_scrollback<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    sb: &mut PsramScrollback,
) -> Result<(), ()> {
    match ServerKind::of_server_id(&pane.server_id) {
        ServerKind::Rex => rex::load_older_scrollback(hal, pane, sb).await,
        ServerKind::HerdrCore => Err(()),
    }
}
