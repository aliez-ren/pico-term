//! What the app asks of a server, whichever kind it is.

use pico_term_vt::{Rgb, Terminal};

use crate::app::{InputPath, PlatformHal};
use crate::config::{ServerId, ServerKind, ThemeMode};
use crate::font::FontSize;
use crate::herdr::FirstPaint;
use crate::panes::{Id, Panes};
use crate::protocol::TerminalSetThemeArgs;
use crate::scrollback::PsramScrollback;
use crate::tree::{New, PaneEntry};
use crate::{herdr, rex, spaces};

/// Asks a server that just connected to report events.
pub(crate) async fn bootstrap<H: PlatformHal>(hal: &mut H, server_id: ServerId) -> Result<(), ()> {
    match server_id.kind() {
        ServerKind::Rex => rex::bootstrap(hal, server_id).await,
        // The connection does that by itself.
        ServerKind::HerdrCore => Ok(()),
    }
}

/// Reads the server's sessions, down to their panes, and the other machines that some of them are on into
/// `panes`, in place of what it had. That stays as it was if this fails. `is_known` is whether events have
/// kept what the panes are doing up to date. Returns how many panes there was no room for.
pub(crate) async fn fetch_sessions<H: PlatformHal>(
    hal: &mut H,
    server_id: ServerId,
    panes: &mut Panes,
    is_known: bool,
) -> Result<usize, ()> {
    match server_id.kind() {
        ServerKind::Rex => rex::fetch_sessions(hal, server_id, panes, is_known).await,
        ServerKind::HerdrCore => herdr::fetch_sessions(hal, server_id, panes).await,
    }
}

/// The other machine that the session is on, or nothing if that is the server itself.
pub(crate) fn machine_of(server_id: ServerId, session_id: &str) -> &str {
    match server_id.kind() {
        ServerKind::Rex => "",
        ServerKind::HerdrCore => spaces::parse_session_id(session_id).0,
    }
}

/// The session that stands for a new one on the machine.
pub(crate) fn new_session_on(machine: &str) -> Id {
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
        *new
    else {
        return Err(());
    };
    match server_id.kind() {
        ServerKind::Rex => rex::create_shell_pane(hal, server_id, new).await,
        ServerKind::HerdrCore => {
            herdr::create_shell_pane(hal, server_id, new, near, theme, font).await
        }
    }
}

/// Whether it is a session, and not what herdr-core has outside of them.
pub(crate) fn is_session(server_id: ServerId, session_id: &str) -> bool {
    match server_id.kind() {
        ServerKind::Rex => true,
        ServerKind::HerdrCore => herdr::is_space(session_id),
    }
}

/// Ends what runs in the pane, and the pane.
pub(crate) async fn close_pane<H: PlatformHal>(hal: &mut H, pane: &PaneEntry) -> Result<(), ()> {
    match pane.server_id.kind() {
        ServerKind::Rex => rex::close_pane(hal, pane).await,
        ServerKind::HerdrCore => herdr::close_pane(hal, pane.server_id, &pane.block_id).await,
    }
}

/// Ends what runs in all panes of the session, and the session. `panes` may be read again for that.
pub(crate) async fn close_session<H: PlatformHal>(
    hal: &mut H,
    server_id: ServerId,
    session_id: &str,
    panes: &mut Panes,
) -> Result<(), ()> {
    match server_id.kind() {
        ServerKind::Rex => rex::close_session(hal, server_id, session_id).await,
        ServerKind::HerdrCore => herdr::close_session(hal, server_id, session_id, panes).await,
    }
}

/// Takes the pane over at our screen size and colors.
pub(crate) async fn claim_pane<H: PlatformHal>(
    hal: &mut H,
    pane: &PaneEntry,
    theme: ThemeMode,
    font: FontSize,
) {
    match pane.server_id.kind() {
        ServerKind::Rex => rex::claim_pane(hal, pane, theme, font).await,
        // Opening the stream does.
        ServerKind::HerdrCore => {}
    }
}

/// Gives the pane back, without waiting for that.
pub(crate) async fn release_pane<H: PlatformHal>(hal: &mut H, pane: &PaneEntry) {
    match pane.server_id.kind() {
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
    match pane.server_id.kind() {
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
    match pane.server_id.kind() {
        ServerKind::Rex => rex::read_screen(hal, pane, theme, font, screen).await,
        ServerKind::HerdrCore => Ok(false),
    }
}

/// Sends input to the pane. [`InputPath::posted`] says when the next may follow.
pub(crate) async fn write_input(
    path: &mut impl InputPath,
    pane: &PaneEntry,
    input: &str,
) -> Result<(), ()> {
    match pane.server_id.kind() {
        ServerKind::Rex => rex::write_input(path, pane, input).await,
        ServerKind::HerdrCore => path.write_data_stream(input.as_bytes()).await,
    }
}

/// Switches the other apps connected to the server to `theme`. Returns how many did.
pub(crate) async fn switch_app_themes<H: PlatformHal>(
    hal: &mut H,
    server_id: ServerId,
    theme: ThemeMode,
) -> usize {
    match server_id.kind() {
        ServerKind::Rex => rex::switch_app_themes(hal, server_id, theme).await,
        ServerKind::HerdrCore => 0,
    }
}

/// Returns whether the pane took the colors of `theme`.
pub(crate) async fn set_pane_theme<H: PlatformHal>(
    hal: &mut H,
    server_id: ServerId,
    session_id: &str,
    block_id: &str,
    theme: ThemeMode,
) -> bool {
    match server_id.kind() {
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
    match pane.server_id.kind() {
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
    match pane.server_id.kind() {
        ServerKind::Rex => rex::load_older_scrollback(hal, pane, sb).await,
        ServerKind::HerdrCore => Err(()),
    }
}
