//! The spaces of the Herdr app, which are the sessions of a herdr-core server here.
//!
//! herdr-core itself has only terminals. The app keeps what it makes of them, spaces with tabs and
//! panes, in a document on each machine. This only reads that. The labels `herdr.space` and
//! `herdr.tab` ask the app to give a terminal a place, and it drops those that were killed, so
//! there is no need to write it. Until the app does, the terminals are listed as it will have them.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::{format, vec};

use serde::Deserialize;

use crate::protocol::{BlockNode, LayerNode, SessionNode, WindowNode, number_tabs};
use crate::text;

/// Name of the document.
pub(crate) const DOCUMENT: &str = "herdr-app";

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct Document {
    spaces: Vec<Space>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Space {
    id: String,
    /// Empty if nobody gave it one.
    name: String,
    tabs: Vec<Tab>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Tab {
    id: String,
    name: String,
    root: Node,
}

/// A pane, or what is split into several.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Node {
    id: String,
    title: Option<String>,
    content: Option<Content>,
    children: Vec<Node>,
}

#[derive(Deserialize)]
struct Content {
    terminal: Option<String>,
    /// Something of the app's own, such as a file.
    #[serde(rename = "mod")]
    module: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct Labels {
    #[serde(rename = "herdr.space")]
    space: String,
    #[serde(rename = "herdr.tab")]
    tab: String,
    /// What the app calls the two: `space / tab`.
    #[serde(rename = "where")]
    names: String,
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
    SessionNode {
        session_id: session_id(machine, space),
        label,
        active_window_id: None,
        windows: Vec::new(),
    }
}

fn new_window(window_id: String, label: String, blocks: Vec<BlockNode>) -> WindowNode {
    WindowNode {
        window_id,
        label,
        active: false,
        focused_block_id: None,
        layers: vec![LayerNode {
            layer_id: String::new(),
            kind: String::from("tiled"),
            layout: None,
            blocks,
        }],
    }
}

/// Moves the terminals of the panes below `node` to `blocks`, in the order of the panes.
fn take_panes(
    machine: &str,
    node: Node,
    terminals: &mut Vec<Terminal>,
    space_name: &mut String,
    blocks: &mut Vec<BlockNode>,
) {
    let title = node.title.filter(|title| !title.is_empty());
    match node.content {
        Some(Content { terminal: Some(address), .. }) => {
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
        }
        Some(Content { module: Some(name), .. }) => blocks.push(BlockNode {
            block_id: qualify(machine, &node.id),
            title: title.unwrap_or_else(|| name.clone()),
            folder_len: 0,
            creator_name: name,
            flavor: String::new(),
            agent: None,
            status: None,
            focused: false,
            is_terminal: false,
        }),
        _ => {}
    }
    for child in node.children {
        take_panes(machine, child, terminals, space_name, blocks);
    }
}

/// Puts the terminals of a machine where the app has them. Returns the spaces, and what is in none.
pub(crate) fn arrange(
    machine: &str,
    document: Document,
    mut terminals: Vec<Terminal>,
) -> (Vec<SessionNode>, Option<SessionNode>) {
    let mut sessions = Vec::new();
    for space in document.spaces {
        let mut session = new_session(machine, &space.id, space.name);
        for tab in space.tabs {
            let mut blocks = Vec::new();
            take_panes(machine, tab.root, &mut terminals, &mut session.label, &mut blocks);
            if !blocks.is_empty() {
                session.windows.push(new_window(qualify(machine, &tab.id), tab.name, blocks));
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
    sessions.iter_mut().for_each(number_tabs);
    let others = (!others.is_empty()).then(|| {
        let mut session = new_session(machine, "", text::NO_SESSION.into());
        // These have no tabs.
        let blocks = others.into_iter().map(|terminal| terminal.block).collect();
        session.windows.push(new_window(String::new(), String::new(), blocks));
        session
    });
    (sessions, others)
}
