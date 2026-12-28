//! The spaces of the Herdr app, which are the sessions of a herdr-core server here.
//!
//! herdr-core itself has only terminals. The app keeps what it makes of them, spaces with tabs and
//! panes, in a document on each machine. This only reads that. The labels `herdr.space` and
//! `herdr.tab` ask the app to give a terminal a place, and it drops those that were killed, so
//! there is no need to write it. Until the app does, the terminals are listed as it will have them.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::{format, vec};

use crate::json::{Json, array_at, string_at};
use crate::text;
use crate::tree::{BlockNode, LayerNode, SessionNode, WindowNode};

/// Name of the document.
pub(crate) const DOCUMENT: &str = "herdr-app";

/// How deep the splits of a tab may be in each other.
const MAX_DEPTH: usize = 32;

pub(crate) struct Labels {
    space: String,
    tab: String,
    /// What the app calls the two: `space / tab`.
    names: String,
}

impl Labels {
    pub(crate) fn read(labels: Json<'_>) -> Self {
        Self {
            space: string_at(labels, "herdr.space"),
            tab: string_at(labels, "herdr.tab"),
            names: string_at(labels, "where"),
        }
    }
}

/// A terminal to find the place of.
pub(crate) struct Terminal {
    pub block: BlockNode,
    pub labels: Labels,
    /// Where its program is, with `~` for the home folder.
    pub folder: String,
}

impl Terminal {
    /// What the app calls a space without a name, by its first terminal.
    fn space_name(&self) -> String {
        let name = match self.labels.names.rsplit_once(" / ") {
            Some((space, _)) => space,
            None => self.folder.trim_end_matches('/').rsplit('/').next().unwrap_or(""),
        };
        String::from(if name.is_empty() { "shell" } else { name })
    }

    /// The name that someone gave the tab. The others have a number.
    fn tab_name(&self) -> String {
        let name = self.labels.names.rsplit_once(" / ").map_or("", |(_, tab)| tab);
        let is_number = name.bytes().all(|byte| byte.is_ascii_digit());
        String::from(if is_number { "" } else { name })
    }
}

/// The machine in `machine/t7`, or nothing for a terminal of the server itself.
pub(crate) fn machine(address: &str) -> &str {
    address.rsplit_once('/').map_or("", |(machine, _)| machine)
}

/// What the machine calls `id` itself is `machine/id` on the server, unless it is the server.
fn qualify(machine: &str, id: &str) -> String {
    if machine.is_empty() { id.to_string() } else { format!("{machine}/{id}") }
}

/// What the machine calls that itself.
pub(crate) fn local_id<'a>(machine: &str, id: &'a str) -> &'a str {
    if machine.is_empty() {
        return id;
    }
    id.strip_prefix(machine).and_then(|id| id.strip_prefix('/')).unwrap_or(id)
}

/// The session of a space, or of the terminals of the machine that have none if `space` is empty.
pub(crate) fn session_id(machine: &str, space: &str) -> String {
    format!("{machine}/{space}")
}

/// The machine and the space in a [`session_id`].
pub(crate) fn parse_session_id(session_id: &str) -> (&str, &str) {
    session_id.split_once('/').unwrap_or(("", session_id))
}

/// The tab that the app makes for a terminal with a space but no tab.
pub(crate) fn window_id(address: &str) -> String {
    let machine = machine(address);
    let local = address.rsplit('/').next().unwrap_or(address);
    qualify(machine, &format!("adopt:tb:{local}"))
}

fn new_session(machine: &str, space: &str, label: String) -> SessionNode {
    SessionNode { session_id: session_id(machine, space), label, windows: Vec::new() }
}

fn new_window(window_id: String, label: String, blocks: Vec<BlockNode>) -> WindowNode {
    WindowNode { window_id, label, layers: vec![LayerNode { layout: None, blocks }] }
}

/// Moves the terminals of the panes below `node` to `blocks`, in the order of the panes. A node is a
/// pane, or what is split into several.
fn take_panes(
    machine: &str,
    node: Json<'_>,
    depth: usize,
    terminals: &mut Vec<Terminal>,
    space_name: &mut String,
    blocks: &mut Vec<BlockNode>,
) {
    let title = Some(string_at(node, "title")).filter(|title| !title.is_empty());
    let content = node.get("content").unwrap_or(Json::NULL);
    // Or something of the app's own, such as a file.
    let (address, module) = (string_at(content, "terminal"), string_at(content, "mod"));
    if !address.is_empty() {
        let address = qualify(machine, &address);
        // The app did not drop those yet that ended.
        if let Some(at) = terminals.iter().position(|t| t.block.block_id == address) {
            let mut terminal = terminals.remove(at);
            if space_name.is_empty() {
                *space_name = terminal.space_name();
            }
            if let Some(title) = title {
                terminal.block.title = title;
                terminal.block.folder_len = 0;
            }
            blocks.push(terminal.block);
        }
    } else if !module.is_empty() {
        blocks.push(BlockNode {
            block_id: qualify(machine, &string_at(node, "id")),
            title: title.unwrap_or_else(|| module.clone()),
            folder_len: 0,
            creator_name: module,
            agent: None,
            status: None,
            focused: false,
            is_terminal: false,
        });
    }
    if let Some(depth) = depth.checked_sub(1) {
        for child in array_at(node, "children") {
            take_panes(machine, child, depth, terminals, space_name, blocks);
        }
    }
}

/// Puts the terminals of a machine where the app has them. Returns the spaces, and what is in none.
/// `document` is that of the app, see [`DOCUMENT`].
pub(crate) fn arrange(
    machine: &str,
    document: Json<'_>,
    mut terminals: Vec<Terminal>,
) -> (Vec<SessionNode>, Option<SessionNode>) {
    let mut sessions = Vec::new();
    for space in array_at(document, "spaces") {
        // The name is empty if nobody gave it one.
        let mut session = new_session(machine, &string_at(space, "id"), string_at(space, "name"));
        for tab in array_at(space, "tabs") {
            let mut blocks = Vec::new();
            let root = tab.get("root").unwrap_or(Json::NULL);
            let label = &mut session.label;
            take_panes(machine, root, MAX_DEPTH, &mut terminals, label, &mut blocks);
            if !blocks.is_empty() {
                let id = qualify(machine, &string_at(tab, "id"));
                session.windows.push(new_window(id, string_at(tab, "name"), blocks));
            }
        }
        sessions.push(session);
    }

    // The app gives those with a label a place in this order.
    let (mut labeled, others): (Vec<_>, Vec<_>) =
        terminals.into_iter().partition(|terminal| !terminal.labels.space.is_empty());
    labeled.sort_by(|a, b| a.block.block_id.cmp(&b.block.block_id));
    for terminal in labeled {
        let id = session_id(machine, &terminal.labels.space);
        let at = sessions.iter().position(|s| s.session_id == id).unwrap_or_else(|| {
            sessions.push(new_session(machine, &terminal.labels.space, String::new()));
            sessions.len() - 1
        });
        let session = &mut sessions[at];
        if session.label.is_empty() {
            session.label = terminal.space_name();
        }
        let id = if terminal.labels.tab.is_empty() {
            window_id(&terminal.block.block_id)
        } else {
            qualify(machine, &terminal.labels.tab)
        };
        if let Some(win) = session.windows.iter_mut().find(|win| win.window_id == id) {
            win.layers[0].blocks.push(terminal.block);
        } else {
            let name = terminal.tab_name();
            session.windows.push(new_window(id, name, vec![terminal.block]));
        }
    }

    // Without a terminal there is nothing to open.
    sessions.retain(|session| session.pane_count() > 0);
    let others = (!others.is_empty()).then(|| {
        let mut session = new_session(machine, "", text::NO_SESSION.into());
        // These have no tabs.
        let blocks = others.into_iter().map(|terminal| terminal.block).collect();
        session.windows.push(new_window(String::new(), String::new(), blocks));
        session
    });
    (sessions, others)
}
