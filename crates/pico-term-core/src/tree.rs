//! What the servers have, down to their panes, and the rows that the list of panes makes of it. It is
//! the same for both kinds of servers: [`crate::rex`] and [`crate::herdr`] read it.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::agent::Agent;
use crate::backend::{is_session, machine_of, new_session_on};
use crate::config::PaneTag;
use crate::events::{ProgramStatus, StatusChange};
use crate::i18n::Text;
use crate::text;
use crate::ui::row_after;

/// The most panes that are listed, those of all servers together.
pub const MAX_PANES: usize = 64;

/// Flattened pane item shown in the PicoCalc session/pane picker UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneEntry {
    pub server_id: String,
    pub session_id: String,
    pub session_label: String,
    pub window_id: String,
    /// Empty unless someone named the tab.
    pub window_label: String,
    pub block_id: String,
    pub title: String,
    /// How many bytes at the end of the title are the folder, see [`format_pane_display_title`].
    pub folder_len: usize,
    /// The coding agent that runs in it.
    pub agent: Option<Agent>,
    /// `None` if nobody asked.
    pub status: Option<ProgramStatus>,
    pub focused: bool,
}

impl PaneEntry {
    #[must_use]
    pub fn is(&self, server_id: &str, block_id: &str) -> bool {
        self.server_id == server_id && self.block_id == block_id
    }

    /// The title in two parts, either of which can be empty.
    #[must_use]
    pub fn name_and_folder(&self) -> (&str, &str) {
        let (name, folder) = self.title.split_at(self.title.len() - self.folder_len);
        (name.trim_end(), folder)
    }

    /// What the agent in it is doing, if there is one and that is known.
    #[must_use]
    pub fn agent_status(&self) -> Option<ProgramStatus> {
        self.agent.and(self.status)
    }
}

/// Full hierarchical Rex session model (`Session -> Window/Tab -> Layer -> Split/Block`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionNode {
    pub session_id: String,
    pub label: String,
    pub windows: Vec<WindowNode>,
}

impl SessionNode {
    pub fn pane_count(&self) -> usize {
        self.windows.iter().map(WindowNode::pane_count).sum()
    }

    /// Everything in it, whether it is a terminal or not.
    fn block_count(&self) -> usize {
        let layers = self.windows.iter().flat_map(|win| &win.layers);
        layers.map(|layer| layer.blocks.len()).sum()
    }

    /// Keeps the first blocks, up to `left`, which gets less by those. Returns how many are gone.
    pub(crate) fn cut(&mut self, left: &mut usize) -> usize {
        let before = self.block_count();
        for win in &mut self.windows {
            for layer in &mut win.layers {
                layer.blocks.truncate(*left);
                *left -= layer.blocks.len();
            }
            win.layers.retain(|layer| !layer.blocks.is_empty());
        }
        let gone = before - self.block_count();
        if gone > 0 {
            self.windows.retain(|win| !win.layers.is_empty());
        }
        gone
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowNode {
    /// Empty for what is in no tab.
    pub window_id: String,
    /// Empty unless someone named it.
    pub label: String,
    pub layers: Vec<LayerNode>,
}

impl WindowNode {
    #[must_use]
    pub fn pane_count(&self) -> usize {
        self.layers.iter().flat_map(|l| l.blocks.iter()).filter(|b| b.is_terminal).count()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerNode {
    pub layout: Option<LayoutTree>,
    pub blocks: Vec<BlockNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutTree {
    Leaf { block_id: String },
    Split { before: Box<LayoutTree>, after: Box<LayoutTree> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockNode {
    pub block_id: String,
    pub title: String,
    /// See [`PaneEntry::folder_len`].
    pub folder_len: usize,
    pub creator_name: String,
    pub agent: Option<Agent>,
    /// `None` if nobody asked.
    pub status: Option<ProgramStatus>,
    pub focused: bool,
    pub is_terminal: bool,
}

/// Connection state of one managed Rex server in the multi-server tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerConnState {
    Connected,
    Connecting,
    Disconnected,
    /// The user has to say first whether this is the fingerprint of its host key.
    NewKey(String),
    Error(String),
}

/// One server (connected, connecting, disconnected, or failed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerNode {
    pub server_id: String,
    pub label: String,
    pub config_idx: Option<usize>,
    pub state: ServerConnState,
    /// Those of each machine are together, in the order of the machines.
    pub sessions: Vec<SessionNode>,
    pub machines: Vec<MachineNode>,
    /// Whether these were read. Without that, nobody knows whether it is empty.
    pub loaded: bool,
    /// Its panes that are not listed, as there are too many.
    pub hidden: usize,
}

/// Another machine that a server passes on the sessions of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineNode {
    pub name: String,
    pub state: ServerConnState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerRowKind {
    /// Or a machine that is reached through one.
    Server {
        state: ServerConnState,
        /// Not for such a machine.
        config_idx: Option<usize>,
    },
    Session,
    Pane(PaneEntry),
    /// Something that is not a terminal.
    Block(PaneEntry),
    /// Makes the first server.
    AddServer,
}

/// What can be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum New {
    Server,
    /// On the machine of the session `near`, if the server has several.
    Session {
        server_id: String,
        near: String,
    },
    Tab {
        server_id: String,
        session_id: String,
    },
    /// In the tab, next to the block.
    Pane {
        server_id: String,
        session_id: String,
        window_id: String,
        block_id: String,
    },
}

impl New {
    #[must_use]
    pub const fn name(&self) -> Text {
        match self {
            Self::Server => text::SERVER,
            Self::Session { .. } => text::SESSION,
            Self::Tab { .. } => text::TAB,
            Self::Pane { .. } => text::PANE,
        }
    }

    /// What the keys call it.
    #[must_use]
    pub const fn label(&self) -> Text {
        match self {
            Self::Server => text::NEW_SERVER,
            // What is selected tells which. The first line has little room.
            Self::Session { .. } | Self::Tab { .. } | Self::Pane { .. } => text::NEW,
        }
    }
}

/// The first pane of a tab. A tab has no row of its own: a line joins its panes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabStart {
    /// Empty unless someone named the tab.
    pub label: String,
    /// Whether the tab has more panes.
    pub goes_on: bool,
}

/// One visible row of the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerRow {
    pub id: String,
    pub server_id: String,
    /// The session that the row is or belongs to.
    pub session_id: Option<String>,
    pub parent_idx: Option<usize>,
    /// For each ancestor below the server: `true` draws `│`, `false` draws blank.
    pub ancestor_cont: Vec<bool>,
    pub depth: usize,
    pub is_last: bool,
    pub has_children: bool,
    pub collapsed: bool,
    pub tab: Option<TabStart>,
    pub label: String,
    /// More about it, less important than the label.
    pub detail: String,
    pub badge: String,
    pub kind: PickerRowKind,
}

impl PickerRow {
    /// One that stands alone, and has nothing below it.
    fn new(id: String, server_id: &str, label: String, kind: PickerRowKind) -> Self {
        Self {
            id,
            server_id: server_id.to_string(),
            session_id: None,
            parent_idx: None,
            ancestor_cont: Vec::new(),
            depth: 0,
            is_last: false,
            has_children: false,
            collapsed: false,
            tab: None,
            label,
            detail: String::new(),
            badge: String::new(),
            kind,
        }
    }
}

fn scoped_row_id(server_id: &str, local_id: &str) -> String {
    format!("{server_id}/{local_id}")
}

/// The row of a server, or of a machine that is reached through it.
fn server_row_id(server_id: &str, machine: &str) -> String {
    if machine.is_empty() {
        return server_id.to_string();
    }
    scoped_row_id(server_id, &format!("machine:{machine}"))
}

/// The blocks of a window as they are arranged in it, from left to right and top to bottom, then
/// those that are not in the arrangement.
fn ordered_blocks(win: &WindowNode) -> Vec<&BlockNode> {
    fn walk<'a>(layer: &'a LayerNode, node: &LayoutTree, out: &mut Vec<&'a BlockNode>) {
        match node {
            LayoutTree::Leaf { block_id } => {
                out.extend(layer.blocks.iter().find(|b| b.block_id == *block_id));
            }
            LayoutTree::Split { before, after } => {
                walk(layer, before, out);
                walk(layer, after, out);
            }
        }
    }

    let mut out = Vec::new();
    for layer in &win.layers {
        let first = out.len();
        if let Some(layout) = &layer.layout {
            walk(layer, layout, &mut out);
        }
        for block in &layer.blocks {
            if !out[first..].iter().any(|b: &&BlockNode| b.block_id == block.block_id) {
                out.push(block);
            }
        }
    }
    out
}

fn pane_entry(
    server_id: &str,
    session: &SessionNode,
    win: &WindowNode,
    block: &BlockNode,
) -> PaneEntry {
    PaneEntry {
        server_id: server_id.to_string(),
        session_id: session.session_id.clone(),
        session_label: session.label.clone(),
        window_id: win.window_id.clone(),
        window_label: win.label.clone(),
        block_id: block.block_id.clone(),
        title: block.title.clone(),
        folder_len: block.folder_len,
        agent: block.agent,
        status: block.status,
        focused: block.focused,
    }
}

fn blocks_mut(sessions: &mut [SessionNode]) -> impl Iterator<Item = &mut BlockNode> {
    let windows = sessions.iter_mut().flat_map(|session| &mut session.windows);
    windows.flat_map(|win| &mut win.layers).flat_map(|layer| &mut layer.blocks)
}

/// What the program in a block says that it does, if that is known.
#[must_use]
pub fn status_of(sessions: &[SessionNode], block_id: &str) -> Option<ProgramStatus> {
    let windows = sessions.iter().flat_map(|session| &session.windows);
    let mut blocks = windows.flat_map(|win| &win.layers).flat_map(|layer| &layer.blocks);
    blocks.find(|block| block.block_id == block_id)?.status
}

/// Collects all terminal panes across `sessions` for one server in deterministic tree order.
#[must_use]
pub fn collect_ordered_panes(server_id: &str, sessions: &[SessionNode]) -> Vec<PaneEntry> {
    let mut out = Vec::new();
    for session in sessions {
        for win in &session.windows {
            let terminals = ordered_blocks(win).into_iter().filter(|b| b.is_terminal);
            out.extend(terminals.map(|block| pane_entry(server_id, session, win, block)));
        }
    }
    out
}

/// Collects all terminal panes across ALL connected servers in deterministic tree order.
#[must_use]
pub fn collect_ordered_panes_multi(servers: &[ServerNode]) -> Vec<PaneEntry> {
    let mut out = Vec::new();
    for srv in servers {
        if srv.state == ServerConnState::Connected {
            out.extend(collect_ordered_panes(&srv.server_id, &srv.sessions));
        }
    }
    out
}

fn count_label(count: usize, label: fn(usize, &str) -> String) -> String {
    label(count, if count == 1 { "" } else { "s" })
}

/// The key that the pane has, as a number.
fn tag_of(tags: &[PaneTag], server_id: &str, block_id: &str) -> Option<u8> {
    tags.iter().find(|tag| tag.server == server_id && tag.block == block_id).map(|tag| tag.key)
}

/// The row of a block, without its place and its key.
fn block_row(
    server_id: &str,
    session: &SessionNode,
    win: &WindowNode,
    block: &BlockNode,
) -> PickerRow {
    let pane = pane_entry(server_id, session, win, block);
    if block.is_terminal {
        return pane_row(pane, PickerRowKind::Pane);
    }
    let creator = block.creator_name.rsplit('.').next().unwrap_or_default();
    PickerRow { badge: String::from(creator), ..pane_row(pane, PickerRowKind::Block) }
}

fn pane_row(pane: PaneEntry, kind: fn(PaneEntry) -> PickerRowKind) -> PickerRow {
    let server_id = pane.server_id.clone();
    let id = scoped_row_id(&server_id, &pane.block_id);
    let (label, detail) = pane.name_and_folder();
    let (label, detail) = (String::from(label), String::from(detail));
    let session_id = Some(pane.session_id.clone());
    PickerRow { session_id, detail, ..PickerRow::new(id, &server_id, label, kind(pane)) }
}

/// Builds the visible rows of the picker: `Server -> Session -> Pane`. The panes of a tab are joined
/// by a line. How it is split makes no difference here, as only one pane fits on the screen.
#[must_use]
pub fn build_picker_rows(servers: &[ServerNode], collapsed_ids: &[String]) -> Vec<PickerRow> {
    let mut out = Vec::new();
    if servers.is_empty() {
        let (id, label) = (String::from("add"), text::ADD_SERVER.into());
        let row = PickerRow::new(id, "", label, PickerRowKind::AddServer);
        out.push(PickerRow { is_last: true, ..row });
    }
    for srv in servers {
        push_server(&mut out, srv, None, collapsed_ids);
        for machine in &srv.machines {
            push_server(&mut out, srv, Some(machine), collapsed_ids);
        }
    }
    out
}

/// Adds the server itself, or a machine that it is connected to, and what is below it.
fn push_server(
    out: &mut Vec<PickerRow>,
    srv: &ServerNode,
    machine: Option<&MachineNode>,
    collapsed_ids: &[String],
) {
    let server_id = srv.server_id.as_str();
    let name = machine.map_or("", |machine| machine.name.as_str());
    let state = machine.map_or(&srv.state, |machine| &machine.state);
    let is_here = |session: &&SessionNode| machine_of(server_id, &session.session_id) == name;
    let sessions: Vec<&SessionNode> = srv.sessions.iter().filter(is_here).collect();
    let is_connected = *state == ServerConnState::Connected;
    let id = server_row_id(server_id, name);
    let collapsed = is_connected && collapsed_ids.contains(&id);
    // An alias comes before the address, which is only there without one.
    let label = srv.label.split(" · ").next().unwrap_or_default();
    let badge = match state {
        ServerConnState::Connected if srv.hidden > 0 && machine.is_none() => {
            text::not_shown(srv.hidden)
        }
        ServerConnState::Connected if sessions.is_empty() => text::NO_SESSIONS.into(),
        ServerConnState::Connected if collapsed => {
            // What is in no session is not one.
            let is_one = |session: &&&SessionNode| is_session(server_id, &session.session_id);
            count_label(sessions.iter().filter(is_one).count(), text::sessions)
        }
        ServerConnState::Connected => String::new(),
        ServerConnState::Connecting => text::CONNECTING.into(),
        ServerConnState::Disconnected => text::OFFLINE.into(),
        ServerConnState::NewKey(_) => text::CHECK_KEY.into(),
        ServerConnState::Error(_) => text::FAILED.into(),
    };
    let kind = PickerRowKind::Server {
        state: state.clone(),
        config_idx: srv.config_idx.filter(|_| machine.is_none()),
    };
    let shown = String::from(if machine.is_some() { name } else { label });
    let server_idx = out.len();
    out.push(PickerRow {
        session_id: machine.map(|machine| new_session_on(&machine.name)),
        has_children: is_connected && srv.loaded && !sessions.is_empty(),
        collapsed,
        detail: if machine.is_some() { text::via(label) } else { String::new() },
        badge,
        ..PickerRow::new(id, server_id, shown, kind)
    });
    if is_connected && srv.loaded && !collapsed {
        for (at, session) in sessions.iter().enumerate() {
            let place = (server_idx, at + 1 == sessions.len());
            push_session(out, server_id, session, place, collapsed_ids);
        }
    }
}

/// Adds a session and its panes, below the row with this index, and whether it is the last one there.
fn push_session(
    out: &mut Vec<PickerRow>,
    server_id: &str,
    session: &SessionNode,
    (server_idx, last_session): (usize, bool),
    collapsed_ids: &[String],
) {
    let id = scoped_row_id(server_id, &session.session_id);
    let collapsed = collapsed_ids.contains(&id);
    let tabs: Vec<(&WindowNode, Vec<&BlockNode>)> = session
        .windows
        .iter()
        .map(|win| (win, ordered_blocks(win)))
        .filter(|(_, blocks)| !blocks.is_empty())
        .collect();
    let badge = if !collapsed && !tabs.is_empty() {
        String::new()
    } else if is_session(server_id, &session.session_id) {
        count_label(tabs.len(), text::tabs)
    } else {
        count_label(session.pane_count(), text::panes)
    };
    let session_idx = out.len();
    out.push(PickerRow {
        session_id: Some(session.session_id.clone()),
        parent_idx: Some(server_idx),
        depth: 1,
        is_last: last_session,
        has_children: !tabs.is_empty(),
        collapsed,
        badge,
        ..PickerRow::new(id, server_id, session.label.clone(), PickerRowKind::Session)
    });
    if collapsed {
        return;
    }
    let tab_total = tabs.len();
    for (at, (win, blocks)) in tabs.into_iter().enumerate() {
        let last_tab = at + 1 == tab_total;
        let total = blocks.len();
        // What is in no tab stands alone.
        let in_tab = if win.window_id.is_empty() { 1 } else { total };
        for (at, block) in blocks.into_iter().enumerate() {
            let is_last = last_tab && at + in_tab >= total;
            let is_first = at % in_tab == 0;
            out.push(PickerRow {
                parent_idx: Some(session_idx),
                depth: 2,
                ancestor_cont: if is_first {
                    alloc::vec![!last_session]
                } else {
                    alloc::vec![!last_session, !last_tab]
                },
                is_last: if is_first { is_last } else { at + 1 == total },
                tab: is_first.then(|| TabStart { label: win.label.clone(), goes_on: in_tab > 1 }),
                ..block_row(server_id, session, win, block)
            });
        }
    }
}

/// The panes that have all words of `query` somewhere in their names or those of their server,
/// session and tab.
fn build_filtered_rows(servers: &[ServerNode], query: &str) -> Vec<PickerRow> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut out = Vec::new();
    for pane in collect_ordered_panes_multi(servers) {
        let server = servers.iter().find(|s| s.server_id == pane.server_id);
        let machine = machine_of(&pane.server_id, &pane.session_id);
        let server = server.map_or("", |s| s.label.as_str());
        let names = [server, machine, &pane.session_label, &pane.window_label, &pane.title];
        let text = names.join(" ").to_lowercase();
        if !words.iter().all(|word| text.contains(word.as_str())) {
            continue;
        }
        let (_, folder) = pane.name_and_folder();
        let gap = if folder.is_empty() { "" } else { "  " };
        let detail = format!("{folder}{gap}{}", pane.session_label);
        out.push(PickerRow { detail, ..pane_row(pane, PickerRowKind::Pane) });
    }
    out
}

/// Finds the best initial row to select in the tree picker:
/// first focused terminal pane -> first terminal pane -> row 0.
#[must_use]
pub fn default_picker_selection(rows: &[PickerRow]) -> usize {
    let first = |is_it: fn(&PaneEntry) -> bool| {
        rows.iter().position(|row| matches!(&row.kind, PickerRowKind::Pane(pane) if is_it(pane)))
    };
    first(|pane| pane.focused).or_else(|| first(|_| true)).unwrap_or(0)
}

/// Shared `#![no_std]` interactive state for the multi-server hierarchical
/// `Server -> Session -> Tab -> Pane` picker.
pub struct TreePickerState {
    pub servers: Vec<ServerNode>,
    pub collapsed_ids: Vec<String>,
    pub rows: Vec<PickerRow>,
    pub ordered_panes: Vec<PaneEntry>,
    pub selected: usize,
    /// The first visible row.
    pub top: usize,
    /// Only panes that match this are listed.
    pub filter: Option<String>,
    /// The panes that have a key, which are not all in the list.
    tags: Vec<PaneTag>,
}

impl Default for TreePickerState {
    fn default() -> Self {
        Self::new()
    }
}

impl TreePickerState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            servers: Vec::new(),
            collapsed_ids: Vec::new(),
            rows: build_picker_rows(&[], &[]),
            ordered_panes: Vec::new(),
            selected: 0,
            top: 0,
            filter: None,
            tags: Vec::new(),
        }
    }

    fn server_mut(&mut self, server_id: &str) -> Option<&mut ServerNode> {
        self.servers.iter_mut().find(|s| s.server_id == server_id)
    }

    /// Synchronizes the ordered list of servers & their connection states while preserving
    /// already-fetched `sessions` for servers that remain `Connected`.
    pub fn sync_servers(
        &mut self,
        specs: Vec<(String, String, Option<usize>, ServerConnState)>,
        prefer_id: Option<&str>,
    ) {
        let old = core::mem::take(&mut self.servers);
        for (server_id, label, config_idx, state) in specs {
            let (sessions, machines, loaded, hidden) = if state == ServerConnState::Connected {
                old.iter().find(|s| s.server_id == server_id).map_or_default(|s| {
                    (s.sessions.clone(), s.machines.clone(), s.loaded, s.hidden)
                })
            } else {
                Default::default()
            };
            self.servers.push(ServerNode {
                server_id,
                label,
                config_idx,
                state,
                sessions,
                machines,
                loaded,
                hidden,
            });
        }
        self.rebuild_rows(prefer_id);
    }

    /// Updates sessions for one connected server (`server_id`) and rebuilds visible rows.
    pub fn set_server_sessions(
        &mut self,
        server_id: &str,
        sessions: Vec<SessionNode>,
        prefer_pane: Option<(&str, &str)>,
    ) {
        let had_panes = !self.ordered_panes.is_empty();
        if let Some(srv) = self.server_mut(server_id) {
            srv.sessions = sessions;
            srv.loaded = true;
        }
        let prefer = prefer_pane.map(|(sid, bid)| scoped_row_id(sid, bid));
        if !had_panes && prefer.is_none() {
            self.build_rows();
            self.selected = default_picker_selection(&self.rows);
        } else {
            self.rebuild_rows(prefer.as_deref());
        }
    }

    /// Sets the other machines of a server, and how many panes there are besides those listed. The rows
    /// show it after [`Self::set_server_sessions`].
    pub fn set_server_machines(
        &mut self,
        server_id: &str,
        machines: Vec<MachineNode>,
        hidden: usize,
    ) {
        if let Some(srv) = self.server_mut(server_id) {
            srv.machines = machines;
            srv.hidden = hidden;
        }
    }

    /// How many panes this server may have, next to those of the others.
    #[must_use]
    pub fn room_for(&self, server_id: &str) -> usize {
        let others = self.servers.iter().filter(|srv| srv.server_id != server_id);
        let used: usize = others.flat_map(|srv| &srv.sessions).map(SessionNode::block_count).sum();
        MAX_PANES.saturating_sub(used)
    }

    /// The selected pane, or the first one in the selected session.
    #[must_use]
    pub fn selected_pane(&self) -> Option<&PaneEntry> {
        let row = self.selected_row()?;
        let in_session = |pane: &&PaneEntry| {
            pane.server_id == row.server_id && row.session_id.as_ref() == Some(&pane.session_id)
        };
        let mut panes = self.ordered_panes.iter().filter(in_session);
        match &row.kind {
            PickerRowKind::Pane(pane) => Some(pane),
            PickerRowKind::Session | PickerRowKind::Block(_) => panes.next(),
            PickerRowKind::Server { .. } | PickerRowKind::AddServer => None,
        }
    }

    /// What can be made in the selected row: a session on a server, a tab in a session, and next to
    /// a pane another one in its tab. Nothing on a server that is not connected.
    #[must_use]
    pub fn new_here(&self) -> Option<New> {
        let row = self.selected_row()?;
        let server_id = row.server_id.clone();
        let session_id = row.session_id.clone().unwrap_or_default();
        Some(match &row.kind {
            PickerRowKind::Server { state, .. } if *state != ServerConnState::Connected => {
                return None;
            }
            PickerRowKind::AddServer => New::Server,
            PickerRowKind::Session if is_session(&server_id, &session_id) => {
                New::Tab { server_id, session_id }
            }
            PickerRowKind::Pane(pane) | PickerRowKind::Block(pane)
                if !pane.window_id.is_empty() =>
            {
                New::Pane {
                    server_id,
                    session_id,
                    window_id: pane.window_id.clone(),
                    block_id: pane.block_id.clone(),
                }
            }
            // What is in no session gets one.
            _ => New::Session { server_id, near: session_id },
        })
    }

    pub fn set_tags(&mut self, tags: Vec<PaneTag>) {
        self.tags = tags;
        self.rebuild_rows(None);
    }

    /// The pane that has this key, if it is in the list.
    #[must_use]
    pub fn pane_for_hotkey(&self, key: u8) -> Option<&PaneEntry> {
        let tag = self.tags.iter().find(|tag| tag.key == key)?;
        self.find_pane(&tag.server, &tag.block)
    }

    /// The pane before or after this one, if there is another. The first one comes after the last.
    #[must_use]
    pub fn pane_beside(&self, server_id: &str, block_id: &str, after: bool) -> Option<&PaneEntry> {
        let is_it = |p: &PaneEntry| p.is(server_id, block_id);
        let panes = &self.ordered_panes;
        let beside = match panes.iter().position(is_it) {
            Some(at) => panes.get(row_after(at, panes.len(), after)),
            // The list does not have it yet, or not any more.
            None if after => panes.first(),
            None => panes.last(),
        };
        beside.filter(|pane| !is_it(pane))
    }

    /// The first pane after this one, or of all, whose agent waits for the user. After the last pane
    /// come those before this one.
    #[must_use]
    pub fn next_waiting(&self, open: Option<&PaneEntry>) -> Option<&PaneEntry> {
        let is_open =
            |p: &PaneEntry| open.is_some_and(|open| p.is(&open.server_id, &open.block_id));
        let at = self.ordered_panes.iter().position(is_open).map_or(0, |at| at + 1);
        let (before, after) = self.ordered_panes.split_at(at);
        let waits =
            |p: &&PaneEntry| p.agent_status() == Some(ProgramStatus::Blocked) && !is_open(p);
        after.iter().chain(before).find(waits)
    }

    #[must_use]
    pub fn find_pane(&self, server_id: &str, block_id: &str) -> Option<&PaneEntry> {
        self.ordered_panes.iter().find(|p| p.is(server_id, block_id))
    }

    /// Returns whether that is news about a pane in the list.
    pub fn set_status(&mut self, change: &StatusChange) -> bool {
        let Some(server) = self.server_mut(&change.server_id) else {
            return false;
        };
        let Some(block) = blocks_mut(&mut server.sessions).find(|b| b.block_id == change.block_id)
        else {
            return false;
        };
        let status = Some(change.status);
        if core::mem::replace(&mut block.status, status) == status {
            return false;
        }
        let in_rows = self.rows.iter_mut().filter_map(|row| match &mut row.kind {
            PickerRowKind::Pane(pane) => Some(pane),
            _ => None,
        });
        for pane in self.ordered_panes.iter_mut().chain(in_rows) {
            if pane.is(&change.server_id, &change.block_id) {
                pane.status = status;
            }
        }
        true
    }

    /// The key that the pane has, 6 to 10 for `F6` to `F10`.
    #[must_use]
    pub fn hotkey_for_pane(&self, server_id: &str, block_id: &str) -> Option<u8> {
        tag_of(&self.tags, server_id, block_id)
    }

    fn build_rows(&mut self) {
        self.ordered_panes = collect_ordered_panes_multi(&self.servers);
        self.rows = match &self.filter {
            Some(query) => build_filtered_rows(&self.servers, query),
            None => build_picker_rows(&self.servers, &self.collapsed_ids),
        };
        for row in &mut self.rows {
            if let PickerRowKind::Pane(pane) = &row.kind
                && let Some(key) = tag_of(&self.tags, &pane.server_id, &pane.block_id)
            {
                row.badge = format!("F{key}");
            }
        }
    }

    /// Lists only panes that match, or everything again. The selection stays if it can.
    pub fn set_filter(&mut self, filter: Option<String>) {
        self.filter = filter;
        self.rebuild_rows(None);
    }

    /// Selects the pane, unfolding what hides it.
    pub fn select_pane(&mut self, pane: &PaneEntry) {
        let session = scoped_row_id(&pane.server_id, &pane.session_id);
        self.collapsed_ids.retain(|c| *c != session);
        let server = server_row_id(&pane.server_id, machine_of(&pane.server_id, &pane.session_id));
        self.collapsed_ids.retain(|c| *c != server);
        self.rebuild_rows(Some(&scoped_row_id(&pane.server_id, &pane.block_id)));
    }

    /// Adds a pane that was just made, before the server sends a new list.
    pub fn insert_pane(&mut self, pane: &PaneEntry) {
        // With no server, that is what all of them leave.
        let is_full = self.room_for("") == 0;
        let Some(srv) = self.server_mut(&pane.server_id) else {
            return;
        };
        if is_full {
            srv.hidden += 1;
            self.rebuild_rows(None);
            return;
        }
        let known = srv.sessions.iter().position(|s| s.session_id == pane.session_id);
        let session = known.unwrap_or_else(|| {
            // The last one of its machine.
            let machine = machine_of(&pane.server_id, &pane.session_id);
            let is_there = |s: &SessionNode| machine_of(&pane.server_id, &s.session_id) == machine;
            let at =
                srv.sessions.iter().rposition(is_there).map_or(srv.sessions.len(), |at| at + 1);
            srv.sessions.insert(
                at,
                SessionNode {
                    session_id: pane.session_id.clone(),
                    label: pane.session_label.clone(),
                    windows: Vec::new(),
                },
            );
            at
        });
        let block = BlockNode {
            block_id: pane.block_id.clone(),
            title: pane.title.clone(),
            folder_len: pane.folder_len,
            creator_name: String::new(),
            agent: pane.agent,
            status: pane.status,
            focused: pane.focused,
            is_terminal: true,
        };
        let windows = &mut srv.sessions[session].windows;
        let known = windows.iter_mut().find(|win| win.window_id == pane.window_id);
        if let Some(layer) = known.and_then(|win| win.layers.first_mut()) {
            layer.blocks.push(block);
            self.rebuild_rows(None);
            return;
        }
        windows.push(WindowNode {
            window_id: pane.window_id.clone(),
            label: pane.window_label.clone(),
            layers: alloc::vec![LayerNode { layout: None, blocks: alloc::vec![block] }],
        });
        self.rebuild_rows(None);
    }

    /// Takes a pane that is gone off the list, before the server sends a new one.
    pub fn remove_pane(&mut self, server_id: &str, block_id: &str) {
        let Some(srv) = self.server_mut(server_id) else {
            return;
        };
        for session in &mut srv.sessions {
            for layer in session.windows.iter_mut().flat_map(|win| &mut win.layers) {
                layer.blocks.retain(|b| b.block_id != block_id);
            }
            session.windows.retain(|win| win.layers.iter().any(|l| !l.blocks.is_empty()));
        }
        srv.sessions.retain(|session| !session.windows.is_empty());
        // The one that took its place, or else the one above.
        if let Some(at) = self.rebuild_without(&scoped_row_id(server_id, block_id)) {
            let upto = self.rows.len().min(at + 1);
            let is_pane = |row: &PickerRow| matches!(row.kind, PickerRowKind::Pane(_));
            if let Some(near) = self.rows[..upto].iter().rposition(is_pane) {
                self.selected = near;
            }
        }
    }

    pub fn remove_session(&mut self, server_id: &str, session_id: &str) {
        let Some(srv) = self.server_mut(server_id) else {
            return;
        };
        srv.sessions.retain(|session| session.session_id != session_id);
        // The one that took its place, or else the one above, or else the server.
        if let Some(at) = self.rebuild_without(&scoped_row_id(server_id, session_id)) {
            let is_session = |row: &PickerRow| matches!(row.kind, PickerRowKind::Session);
            let is_near = |row: &PickerRow| is_session(row) || row.depth == 0;
            self.selected = if self.rows.get(at).is_some_and(is_session) {
                at
            } else {
                self.rows[..at].iter().rposition(is_near).unwrap_or(0)
            };
        }
    }

    /// Builds the rows after the one with this ID is gone. Returns where it was if it was selected.
    fn rebuild_without(&mut self, id: &str) -> Option<usize> {
        let selected = self.selected_row().filter(|row| row.id == id).map(|_| self.selected);
        self.rebuild_rows(None);
        selected
    }

    pub fn rebuild_rows(&mut self, prefer_id: Option<&str>) {
        let prev_id = prefer_id
            .map(ToString::to_string)
            .or_else(|| self.rows.get(self.selected).map(|r| r.id.clone()));
        self.build_rows();
        if let Some(id) = prev_id
            && let Some(idx) = self.rows.iter().position(|r| r.id == id)
        {
            self.selected = idx;
            return;
        }
        self.selected = default_picker_selection(&self.rows);
    }

    /// Moves to the row below or above. The first one comes after the last. Returns whether it did.
    pub fn move_around(&mut self, down: bool) -> bool {
        let to = row_after(self.selected, self.rows.len(), down);
        core::mem::replace(&mut self.selected, to) != to
    }

    /// Moves the selection by up to this many rows, but not past the ends. Returns whether it did.
    pub fn move_by(&mut self, rows: isize) -> bool {
        let last = self.rows.len().saturating_sub(1);
        let to = self.selected.saturating_add_signed(rows).min(last);
        core::mem::replace(&mut self.selected, to) != to
    }

    /// Left arrow: collapse current node if expanded, otherwise jump to parent node.
    pub fn handle_left(&mut self) -> bool {
        match self.selected_row() {
            Some(row) if row.has_children && !row.collapsed => self.toggle_selected_fold(),
            Some(PickerRow { parent_idx: Some(parent), .. }) => {
                self.selected = *parent;
                true
            }
            _ => false,
        }
    }

    /// Right arrow: expand current node if collapsed, otherwise step into its first child.
    pub fn handle_right(&mut self) -> bool {
        match self.selected_row() {
            Some(row) if row.has_children && row.collapsed => self.toggle_selected_fold(),
            Some(row) if row.has_children && self.selected + 1 < self.rows.len() => {
                self.selected += 1;
                true
            }
            _ => false,
        }
    }

    /// Toggles collapse/expand on a container row (server or session).
    pub fn toggle_selected_fold(&mut self) -> bool {
        let Some(row) = self.selected_row().filter(|row| row.has_children) else {
            return false;
        };
        let (id, collapsed) = (row.id.clone(), row.collapsed);
        self.collapsed_ids.retain(|c| *c != id);
        if !collapsed {
            self.collapsed_ids.push(id.clone());
        }
        self.rebuild_rows(Some(&id));
        true
    }

    #[must_use]
    pub fn selected_row(&self) -> Option<&PickerRow> {
        self.rows.get(self.selected)
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::protocol::{parse_session_view, tests::sent};
    use pico_term_vt::{Test, test_list};
    use serde_json::Value;

    pub const TESTS: &[Test] = &test_list![parse_session_view_and_build_tree_rows];

    #[expect(clippy::too_many_lines, reason = "most of it is the message from the server")]
    fn parse_session_view_and_build_tree_rows() {
        let raw: Value = serde_json::json!({
            "view": {
                "session_id": "session:s1",
                "label": "work",
                "active_window_id": "window:w1",
                "windows": [{
                    "window_id": "window:w1",
                    "label": "Tab 1",
                    "focused_block_id": "block:aaaa1111",
                    "layers": [{
                        "layer_id": "layer:l1",
                        "kind": "tiled",
                        "layout": {
                            "split": {
                                "split_id": "split:sp1",
                                "direction": "horizontal",
                                "before": { "block_id": "block:aaaa1111" },
                                "after": { "block_id": "block:bbbb2222" }
                            }
                        },
                        "blocks": [
                            { "block_id": "block:aaaa1111", "label": "shell", "creator_name": "com.superlogical.terminal", "flavor": "com.superlogical.terminal.shell" },
                            { "block_id": "block:bbbb2222", "label": "vim", "creator_name": "com.superlogical.terminal", "flavor": "com.superlogical.terminal.shell" }
                        ]
                    }]
                }]
            }
        });
        let node = sent(&raw, parse_session_view).expect("parse session view");
        assert_eq!(node.pane_count(), 2);

        let servers = alloc::vec![
            ServerNode {
                server_id: String::from("srv:0"),
                label: String::from("MacBook · user@192.168.1.50"),
                config_idx: Some(0),
                state: ServerConnState::Connected,
                sessions: alloc::vec![node.clone()],
                machines: Vec::new(),
                loaded: true,
                hidden: 0,
            },
            ServerNode {
                server_id: String::from("srv:1"),
                label: String::from("Home Lab · 192.168.1.80"),
                config_idx: Some(1),
                state: ServerConnState::Connected,
                sessions: alloc::vec![node.clone()],
                machines: Vec::new(),
                loaded: true,
                hidden: 0,
            },
            ServerNode {
                server_id: String::from("srv:2"),
                label: String::from("Offline · 10.0.0.9"),
                config_idx: Some(2),
                state: ServerConnState::Disconnected,
                sessions: Vec::new(),
                machines: Vec::new(),
                loaded: true,
                hidden: 0,
            },
        ];
        let rows = build_picker_rows(&servers, &[]);
        let shown = |rows: &[PickerRow]| -> Vec<(usize, String, String)> {
            rows.iter().map(|r| (r.depth, r.label.clone(), r.badge.clone())).collect()
        };
        let row =
            |depth, label: &str, badge: &str| (depth, String::from(label), String::from(badge));
        let server =
            |name| [row(0, name, ""), row(1, "work", ""), row(2, "shell", ""), row(2, "vim", "")];
        let mut expected = server("MacBook").to_vec();
        expected.extend(server("Home Lab"));
        expected.push(row(0, "Offline", "Offline"));
        assert_eq!(shown(&rows), expected);
        assert!(rows[1].is_last);
        assert_eq!(default_picker_selection(&rows), 2);

        // A line joins the panes of a tab. The first one has the name of the tab, if there is one.
        let mut tabs = servers[..1].to_vec();
        let windows = &mut tabs[0].sessions[0].windows;
        windows.push(windows[0].clone());
        windows[1].layers[0].blocks.remove(0);
        windows[1].label.clear();
        let lines = |tabs: &[ServerNode]| {
            let rows = build_picker_rows(tabs, &[]).split_off(2);
            let line = |row: PickerRow| {
                (row.ancestor_cont, row.is_last, row.tab.map(|tab| (tab.label, tab.goes_on)))
            };
            rows.into_iter().map(line).collect::<Vec<_>>()
        };
        let start = |label: &str, goes_on| Some((String::from(label), goes_on));
        let first = (alloc::vec![false], false, start("Tab 1", true));
        let second = (alloc::vec![false, true], true, None);
        assert_eq!(lines(&tabs), [first, second, (alloc::vec![false], true, start("", false))]);
        // What is in no tab is not joined.
        let windows = &mut tabs[0].sessions[0].windows;
        windows.truncate(1);
        windows[0].window_id.clear();
        windows[0].label.clear();
        assert_eq!(
            lines(&tabs),
            [false, true].map(|is_last| (alloc::vec![false], is_last, start("", false)))
        );

        assert_eq!(build_picker_rows(&servers[..2], &[String::from("srv:0")]).len(), 5);
        // What is folded says how many there are of what is right below it.
        for (id, at, badge) in [("srv:0", 0, "1 session"), ("srv:0/session:s1", 1, "1 tab")] {
            assert_eq!(build_picker_rows(&servers, &[String::from(id)])[at].badge, badge);
        }

        let mut st = TreePickerState::new();
        assert_eq!((st.rows.len(), st.rows[0].label.as_str()), (1, "Add server"));
        assert_eq!(st.new_here(), Some(New::Server));
        st.sync_servers(
            alloc::vec![
                (
                    String::from("srv:0"),
                    String::from("MacBook"),
                    Some(0),
                    ServerConnState::Connected,
                ),
                (
                    String::from("srv:1"),
                    String::from("Home Lab"),
                    Some(1),
                    ServerConnState::Connected,
                ),
            ],
            None,
        );
        // Nobody knows yet what is on them.
        assert_eq!(st.rows.len(), 2);
        st.set_server_sessions("srv:0", alloc::vec![node.clone()], None);
        st.set_server_sessions("srv:1", alloc::vec![node.clone()], None);

        // Panes have the keys that they were given, whatever their place is.
        let tag = |key, server: &str, block: &str| PaneTag {
            key,
            server: String::from(server),
            block: String::from(block),
        };
        st.set_tags(alloc::vec![tag(6, "srv:1", "block:bbbb2222"), tag(9, "srv:0", "gone")]);
        assert_eq!(st.pane_for_hotkey(6).unwrap().server_id, "srv:1");
        assert!([7, 9].iter().all(|&key| st.pane_for_hotkey(key).is_none()));
        assert_eq!(st.hotkey_for_pane("srv:1", "block:bbbb2222"), Some(6));
        assert_eq!(st.hotkey_for_pane("srv:0", "block:bbbb2222"), None);
        assert_eq!((st.rows[3].badge.as_str(), st.rows[7].badge.as_str()), ("", "F6"));

        // Next to a pane are those of other servers too, all around.
        let beside = |server: &str, block: &str, after| {
            let pane = st.pane_beside(server, block, after).unwrap();
            (pane.server_id.clone(), pane.title.clone())
        };
        let pane = |server: &str, title: &str| (String::from(server), String::from(title));
        assert_eq!(beside("srv:0", "block:bbbb2222", true), pane("srv:1", "shell"));
        assert_eq!(beside("srv:1", "block:bbbb2222", true), pane("srv:0", "shell"));
        assert_eq!(beside("srv:0", "block:aaaa1111", false), pane("srv:1", "vim"));
        assert_eq!(beside("srv:0", "gone", true), pane("srv:0", "shell"));
        assert_eq!(beside("srv:0", "gone", false), pane("srv:1", "vim"));

        // Finding looks at all the names.
        st.set_filter(Some(String::from("LAB vi")));
        assert_eq!(st.rows.len(), 1);
        assert_eq!((st.rows[0].server_id.as_str(), st.rows[0].badge.as_str()), ("srv:1", "F6"));
        st.set_filter(Some(String::from("nothing")));
        assert!(st.rows.is_empty() && st.selected_row().is_none());
        st.set_filter(None);
        assert_eq!(st.rows.len(), 8);

        // The first row comes after the last, but only one by one.
        st.selected = 0;
        assert!(!st.move_by(-5));
        assert!(st.move_around(false));
        assert_eq!(st.selected, 7);
        assert!(!st.move_by(5));
        assert!(st.move_around(true));
        assert_eq!(st.selected, 0);

        // Selecting a pane unfolds what hides it.
        let pane = st.pane_for_hotkey(6).unwrap().clone();
        st.collapsed_ids = [0, 4, 5].map(|at: usize| st.rows[at].id.clone()).into();
        st.select_pane(&pane);
        assert_eq!((st.selected, st.rows.len(), st.rows[4].label.as_str()), (4, 5, "vim"));
        st.remove_pane("srv:1", "block:bbbb2222");
        assert!(st.find_pane("srv:1", "block:bbbb2222").is_none());
        assert_eq!((st.selected, st.rows.len()), (3, 4));
        assert!(st.pane_for_hotkey(6).is_none());

        // Something new in what is selected.
        let server_id = || String::from("srv:1");
        let session_id = || String::from("session:s1");
        let (window_id, block_id) = (String::from("window:w1"), String::from("block:aaaa1111"));
        let pane =
            New::Pane { server_id: server_id(), session_id: session_id(), window_id, block_id };
        let tab = New::Tab { server_id: server_id(), session_id: session_id() };
        let session = New::Session { server_id: server_id(), near: String::new() };
        for (at, new) in [(3, pane), (2, tab.clone()), (1, session.clone())] {
            st.selected = at;
            assert_eq!(st.new_here(), Some(new));
        }
        // What is empty has nothing to fold.
        let mut empty = node;
        empty.windows.clear();
        for (sessions, badge, new) in
            [(alloc::vec![empty], "0 tabs", tab), (Vec::new(), "No sessions", session)]
        {
            st.set_server_sessions("srv:1", sessions, None);
            st.selected = st.rows.len() - 1;
            assert_eq!((st.rows[st.selected].badge.as_str(), st.new_here()), (badge, Some(new)));
            assert!(!st.toggle_selected_fold());
        }
        assert_eq!(st.rows.len(), 2);
    }
}
