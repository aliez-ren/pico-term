//! The list of panes: the rows that it makes of what the servers have, which is in [`Panes`].

use pico_term_vt::num::to_u8;

use crate::agent::Agent;
use crate::backend::{is_session, machine_of, new_session_on};
use crate::config::{MAX_SERVERS, PaneTag, PaneTags, ServerId, Typed};
use crate::events::{ProgramStatus, StatusChange};
use crate::fixed::{self, Words, cut};
use crate::i18n::Text;
use crate::panes::{Id, MAX_MACHINES, MAX_SESSIONS, Title};
use crate::room::{Held, Room};
use crate::ui::row_after;
use crate::{text, words};

pub use crate::panes::{MAX_PANES, PaneRef, Panes};

/// All about a pane, apart from the list, which can change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneEntry {
    pub server_id: ServerId,
    pub session_id: Id,
    pub session_label: Title,
    pub window_id: Id,
    /// Empty unless someone named the tab.
    pub window_label: Title,
    pub block_id: Id,
    pub title: Title,
    /// How many bytes at the end of the title are the folder, see
    /// [`crate::protocol::format_pane_display_title`].
    pub folder_len: usize,
    /// The coding agent that runs in it.
    pub agent: Option<Agent>,
    /// `None` if nobody asked.
    pub status: Option<ProgramStatus>,
    pub focused: bool,
}

impl PaneEntry {
    #[must_use]
    pub fn is(&self, server_id: ServerId, block_id: &str) -> bool {
        self.server_id == server_id && self.block_id == block_id
    }

    /// What tells it apart from everything else.
    #[must_use]
    pub fn id(&self) -> RowId {
        RowId::new(self.server_id, &self.block_id)
    }
}

/// Connection state of one managed Rex server in the multi-server tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerConnState {
    Connected,
    Connecting,
    Disconnected,
    /// The user has to say first whether this is the fingerprint of its host key.
    NewKey(Typed),
    Error(fixed::Line),
}

/// One server (connected, connecting, disconnected, or failed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerNode {
    pub server_id: ServerId,
    pub label: fixed::Line,
    pub config_idx: Option<usize>,
    pub state: ServerConnState,
    /// Whether its sessions were read. Without that, nobody knows whether it is empty.
    pub loaded: bool,
    /// Its panes that are not listed, as there are too many.
    pub hidden: usize,
}

impl ServerNode {
    /// An alias comes before the address, which is only there without one.
    #[must_use]
    pub fn name(&self) -> &str {
        self.label.split(" · ").next().unwrap_or_default()
    }
}

#[derive(Clone)]
pub enum PickerRowKind<'a> {
    /// Or a machine that is reached through one.
    Server {
        state: ServerConnState,
        /// Not for such a machine.
        config_idx: Option<usize>,
    },
    Session,
    Pane(PaneRef<'a>),
    /// Something that is not a terminal.
    Block(PaneRef<'a>),
    /// Makes the first server.
    AddServer,
}

/// What can be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum New {
    Server,
    /// On the machine of the session `near`, if the server has several.
    Session {
        server_id: ServerId,
        near: Id,
    },
    Tab {
        server_id: ServerId,
        session_id: Id,
    },
    /// In the tab, next to the block.
    Pane {
        server_id: ServerId,
        session_id: Id,
        window_id: Id,
        block_id: Id,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabStart<'a> {
    /// Empty unless someone named the tab.
    pub label: &'a str,
    /// Whether the tab has more panes.
    pub goes_on: bool,
}

/// What a row is about, whatever is in the list around it: a hash of the server and of what is there, a
/// session, a block or a machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowId(u64);

impl RowId {
    #[must_use]
    pub const fn new(server: ServerId, inside: &str) -> Self {
        Self(server.hash_of(inside))
    }

    /// The row of a server, or of a machine that is reached through it.
    pub(crate) fn of_server(server: ServerId, machine: &str) -> Self {
        if machine.is_empty() {
            return Self::new(server, "");
        }
        // No session has a name without a slash.
        Self::new(server, &words!("machine:{machine}"))
    }
}

/// One visible row of the picker.
#[derive(Clone)]
pub struct PickerRow<'a> {
    pub id: RowId,
    /// `None` if there are none.
    pub server_id: Option<ServerId>,
    /// The session that the row is or belongs to.
    pub session_id: Option<Id>,
    /// For each ancestor below the server: `true` draws `│`, `false` draws blank.
    pub above: &'a [bool],
    pub depth: u8,
    pub is_last: bool,
    pub has_children: bool,
    pub collapsed: bool,
    pub tab: Option<TabStart<'a>>,
    pub label: Words<'a>,
    /// More about it, less important than the label.
    pub detail: Words<'a>,
    pub badge: Words<'a>,
    pub kind: PickerRowKind<'a>,
}

impl PickerRow<'_> {
    /// Whether it is a session that can be closed, and not what is in none.
    pub(crate) fn is_real_session(&self) -> bool {
        let (Some(server), Some(session)) = (self.server_id, &self.session_id) else {
            return false;
        };
        matches!(self.kind, PickerRowKind::Session) && is_session(server, session)
    }
}

/// What a row shows, by the place in the lists.
#[derive(Clone, Copy)]
enum What {
    AddServer,
    Server(u8),
    /// With its server.
    Machine(u8, u8),
    Session(u8),
    Block(u8),
}

/// A row without its text, which [`TreePickerState::row`] adds.
struct Line {
    id: RowId,
    what: What,
    parent: Option<u8>,
    depth: u8,
    /// See [`PickerRow::above`], with how many of them there are.
    above: ([bool; 2], u8),
    is_last: bool,
    has_children: bool,
    is_folded: bool,
    /// For the first pane of a tab, see [`TabStart::goes_on`].
    goes_on: Option<bool>,
}

impl Line {
    /// One that stands alone, and has nothing below it.
    const fn new(id: RowId, what: What) -> Self {
        Self {
            id,
            what,
            parent: None,
            depth: 0,
            above: ([false; 2], 0),
            is_last: false,
            has_children: false,
            is_folded: false,
            goes_on: None,
        }
    }
}

const MAX_ROWS: usize = MAX_SERVERS + MAX_MACHINES + MAX_SESSIONS + MAX_PANES;
/// The most rows that stay folded.
const MAX_FOLDED: usize = 32;

/// What is long.
struct Lists {
    panes: Panes,
    lines: heapless::Vec<Line, MAX_ROWS>,
    /// Also those that are not there now.
    folded: heapless::Vec<RowId, MAX_FOLDED>,
}

/// There is one app, but the tests make the next one before the last one is gone.
const APPS: usize = if cfg!(feature = "selftest") { 2 } else { 1 };
static LISTS: Room<{ size_of::<Lists>().next_multiple_of(16) * APPS }, APPS> = Room::new();

fn count_label(count: usize, label: fn(usize, &str) -> fixed::Line) -> fixed::Line {
    label(count, if count == 1 { "" } else { "s" })
}

/// The key that the pane has, as a number.
fn tag_of(tags: &[PaneTag], pane: PaneRef<'_>) -> Option<u8> {
    tags.iter().find(|tag| pane.is(tag.server, &tag.block)).map(|tag| tag.key)
}

impl Lists {
    const fn new() -> Self {
        Self { panes: Panes::new(), lines: heapless::Vec::new(), folded: heapless::Vec::new() }
    }

    /// Adds a row and returns where it is. There is room for all that there can be.
    fn push(&mut self, line: Line) -> usize {
        let is_there = self.lines.push(line).is_ok();
        debug_assert!(is_there);
        self.lines.len() - 1
    }

    /// Makes the rows: `Server -> Session -> Pane`. The panes of a tab are joined by a line. How it is
    /// split makes no difference here, as only one pane fits on the screen.
    fn build(&mut self, servers: &[ServerNode]) {
        self.lines.clear();
        if servers.is_empty() {
            let line = Line::new(RowId(0), What::AddServer);
            self.push(Line { is_last: true, ..line });
        }
        for (at, server) in servers.iter().enumerate() {
            self.push_server(at, server, None);
            for machine in 0..MAX_MACHINES {
                if self.panes.machines_of(server.server_id).any(|it| it == machine) {
                    self.push_server(at, server, Some(machine));
                }
            }
        }
    }

    /// Adds the server itself, or a machine that it is connected to, and what is below it.
    fn push_server(&mut self, at: usize, server: &ServerNode, machine: Option<usize>) {
        let id = server.server_id;
        let name = machine.map_or("", |machine| self.panes.machine_name(machine));
        let state = machine.map(|machine| self.panes.machine_state(machine));
        let is_connected = *state.as_ref().unwrap_or(&server.state) == ServerConnState::Connected;
        let sessions: heapless::Vec<usize, MAX_SESSIONS> =
            self.panes.sessions_on(id, name).collect();
        let row_id = RowId::of_server(id, name);
        let is_folded = is_connected && self.folded.contains(&row_id);
        let is_loaded = is_connected && server.loaded;
        let what = machine
            .map_or(What::Server(to_u8(at)), |machine| What::Machine(to_u8(at), to_u8(machine)));
        let row = self.push(Line {
            has_children: is_loaded && !sessions.is_empty(),
            is_folded,
            ..Line::new(row_id, what)
        });
        if is_loaded && !is_folded {
            for (at, session) in sessions.iter().enumerate() {
                self.push_session(id, *session, row, at + 1 == sessions.len());
            }
        }
    }

    /// Adds a session and its panes, below the row `parent`.
    fn push_session(&mut self, server: ServerId, session: usize, parent: usize, is_last: bool) {
        let id = RowId::new(server, self.panes.session_id(session));
        let is_folded = self.folded.contains(&id);
        let tabs: heapless::Vec<usize, MAX_PANES> = self.panes.tabs_in(session).collect();
        let row = self.push(Line {
            parent: u8::try_from(parent).ok(),
            depth: 1,
            is_last,
            has_children: !tabs.is_empty(),
            is_folded,
            ..Line::new(id, What::Session(to_u8(session)))
        });
        if is_folded {
            return;
        }
        for (at, tab) in tabs.iter().enumerate() {
            let is_last_tab = at + 1 == tabs.len();
            let blocks: heapless::Vec<usize, MAX_PANES> = self.panes.blocks_in(*tab).collect();
            // What is in no tab stands alone.
            let in_tab = if self.panes.tab_id(*tab).is_empty() { 1 } else { blocks.len() };
            for (at, block) in blocks.iter().enumerate() {
                let is_first = at % in_tab == 0;
                self.push(Line {
                    parent: u8::try_from(row).ok(),
                    depth: 2,
                    above: ([!is_last, !is_last_tab], if is_first { 1 } else { 2 }),
                    is_last: if is_first {
                        is_last_tab && at + in_tab >= blocks.len()
                    } else {
                        at + 1 == blocks.len()
                    },
                    goes_on: is_first.then_some(in_tab > 1),
                    ..Line::new(self.panes.pane(*block).id(), What::Block(to_u8(*block)))
                });
            }
        }
    }

    /// Makes the rows of the panes that have all words of `query` somewhere in their names or those of
    /// their server, session and tab.
    fn build_filtered(&mut self, servers: &[ServerNode], query: &str) {
        self.lines.clear();
        for server in servers {
            let panes = &self.panes;
            for pane in panes.in_order(server.server_id) {
                let machine = machine_of(server.server_id, pane.session_id());
                let names = [
                    server.label.as_str(),
                    machine,
                    pane.session_label(),
                    pane.window_label(),
                    pane.title(),
                ];
                if query.split_whitespace().all(|word| has_word(names, word)) {
                    // The same as `push`, while the panes are read.
                    let _ = self.lines.push(Line::new(pane.id(), What::Block(to_u8(pane.at()))));
                }
            }
        }
    }
}

/// Whether one of the names has the word in it, in upper or lower case.
fn has_word(names: [&str; 5], word: &str) -> bool {
    let word = word.chars().flat_map(char::to_lowercase);
    let len = word.clone().count();
    names.into_iter().any(|name| {
        let mut rest = name.chars().flat_map(char::to_lowercase);
        loop {
            if rest.clone().take(len).eq(word.clone()) {
                return true;
            }
            if rest.next().is_none() {
                return false;
            }
        }
    })
}

/// The list of panes and what is selected in it.
pub struct TreePickerState {
    pub servers: heapless::Vec<ServerNode, MAX_SERVERS>,
    lists: Held<'static, (), Lists>,
    pub selected: usize,
    /// The first visible row.
    pub top: usize,
    /// Only panes that match this are listed.
    pub filter: Option<fixed::Line>,
    /// The panes that have a key, which are not all in the list.
    tags: PaneTags,
    /// Whether there was any when the rows were made.
    had_panes: bool,
}

impl Default for TreePickerState {
    fn default() -> Self {
        Self::new()
    }
}

impl TreePickerState {
    /// # Panics
    /// If there are more of them than apps.
    #[must_use]
    pub fn new() -> Self {
        let lists = LISTS.any().and_then(|space| space.hold(|| (), Lists::new));
        let mut tree = Self {
            servers: heapless::Vec::new(),
            lists: lists.expect("there is only one app"),
            selected: 0,
            top: 0,
            filter: None,
            tags: PaneTags::new(),
            had_panes: false,
        };
        tree.build_rows();
        tree
    }

    fn lists(&self) -> &Lists {
        self.lists.second()
    }

    fn lists_mut(&mut self) -> &mut Lists {
        self.lists.both().1
    }

    #[must_use]
    pub fn all(&self) -> &Panes {
        &self.lists().panes
    }

    /// To change what the servers have. The rows are wrong until [`Self::rebuild_rows`] or something else
    /// makes them again.
    pub(crate) fn all_mut(&mut self) -> &mut Panes {
        &mut self.lists_mut().panes
    }

    /// All terminals in the order of the list, also those that are folded.
    pub fn panes(&self) -> impl Iterator<Item = PaneRef<'_>> {
        self.servers.iter().flat_map(|server| self.all().in_order(server.server_id))
    }

    #[must_use]
    pub fn row_count(&self) -> usize {
        self.lists().lines.len()
    }

    pub fn rows(&self) -> impl Iterator<Item = PickerRow<'_>> {
        (0..self.row_count()).filter_map(|at| self.row(at))
    }

    #[must_use]
    pub fn row(&self, at: usize) -> Option<PickerRow<'_>> {
        let line = self.lists().lines.get(at)?;
        let (above, count) = &line.above;
        let row = PickerRow {
            id: line.id,
            server_id: None,
            session_id: None,
            above: &above[..usize::from(*count)],
            depth: line.depth,
            is_last: line.is_last,
            has_children: line.has_children,
            collapsed: line.is_folded,
            tab: None,
            label: text::ADD_SERVER.get().into(),
            detail: Words::Given(""),
            badge: Words::Given(""),
            kind: PickerRowKind::AddServer,
        };
        Some(match line.what {
            What::AddServer => row,
            What::Server(at) => self.server_row(&row, &self.servers[usize::from(at)], None),
            What::Machine(at, machine) => {
                self.server_row(&row, &self.servers[usize::from(at)], Some(machine.into()))
            }
            What::Session(at) => self.session_row(row, at.into()),
            What::Block(at) => self.block_row(&row, line, self.all().pane(at.into())),
        })
    }

    fn server_row<'a>(
        &'a self,
        row: &PickerRow<'a>,
        server: &'a ServerNode,
        machine: Option<usize>,
    ) -> PickerRow<'a> {
        let id = server.server_id;
        let panes = self.all();
        let state = machine.map_or_else(|| server.state.clone(), |at| panes.machine_state(at));
        let name = machine.map_or("", |at| panes.machine_name(at));
        let mut sessions = panes.sessions_on(id, name);
        let badge = match state {
            ServerConnState::Connected if server.hidden > 0 && machine.is_none() => {
                text::not_shown(server.hidden).into()
            }
            ServerConnState::Connected if sessions.clone().next().is_none() => {
                text::NO_SESSIONS.get().into()
            }
            ServerConnState::Connected if row.collapsed => {
                // What is in no session is not one.
                let is_one = |at: &usize| is_session(id, panes.session_id(*at));
                count_label(sessions.by_ref().filter(is_one).count(), text::sessions).into()
            }
            ServerConnState::Connected => Words::Given(""),
            ServerConnState::Connecting => text::CONNECTING.get().into(),
            ServerConnState::Disconnected => text::OFFLINE.get().into(),
            ServerConnState::NewKey(_) => text::CHECK_KEY.get().into(),
            ServerConnState::Error(_) => text::FAILED.get().into(),
        };
        let config_idx = server.config_idx.filter(|_| machine.is_none());
        PickerRow {
            server_id: Some(id),
            session_id: machine.map(|_| new_session_on(name)),
            label: if machine.is_some() { name.into() } else { server.name().into() },
            detail: machine.map_or(Words::Given(""), |_| text::via(server.name()).into()),
            badge,
            kind: PickerRowKind::Server { state, config_idx },
            ..*row
        }
    }

    fn session_row<'a>(&'a self, row: PickerRow<'a>, at: usize) -> PickerRow<'a> {
        let panes = self.all();
        let (server, id) = (panes.session_server(at), panes.session_id(at));
        let badge = if !row.collapsed && row.has_children {
            Words::Given("")
        } else if is_session(server, id) {
            count_label(panes.tabs_in(at).count(), text::tabs).into()
        } else {
            count_label(panes.panes_in(at).count(), text::panes).into()
        };
        PickerRow {
            server_id: Some(server),
            session_id: Some(cut(id)),
            label: panes.session_label(at).into(),
            badge,
            kind: PickerRowKind::Session,
            ..row
        }
    }

    fn block_row<'a>(&self, row: &PickerRow<'a>, line: &Line, pane: PaneRef<'a>) -> PickerRow<'a> {
        let (label, folder) = pane.name_and_folder();
        let detail = if self.filter.is_some() {
            let gap = if folder.is_empty() { "" } else { "  " };
            words!("{folder}{gap}{}", pane.session_label()).into()
        } else {
            folder.into()
        };
        let badge = if pane.is_terminal() {
            let key = tag_of(&self.tags, pane);
            key.map_or(Words::Given(""), |key| words!("F{key}").into())
        } else {
            pane.module().rsplit('.').next().unwrap_or_default().into()
        };
        PickerRow {
            server_id: Some(pane.server_id()),
            session_id: Some(cut(pane.session_id())),
            tab: line.goes_on.map(|goes_on| TabStart { label: pane.window_label(), goes_on }),
            label: label.into(),
            detail,
            badge,
            kind: if pane.is_terminal() {
                PickerRowKind::Pane(pane)
            } else {
                PickerRowKind::Block(pane)
            },
            ..*row
        }
    }

    fn server_mut(&mut self, server_id: ServerId) -> Option<&mut ServerNode> {
        self.servers.iter_mut().find(|s| s.server_id == server_id)
    }

    /// Takes over which servers there are and how they are connected. Those that stay connected keep what
    /// they have.
    pub fn sync_servers(
        &mut self,
        specs: impl IntoIterator<Item = (ServerId, fixed::Line, Option<usize>, ServerConnState)>,
        prefer_id: Option<RowId>,
    ) {
        let known: heapless::Vec<_, MAX_SERVERS> =
            self.servers.iter().map(|it| (it.server_id, it.loaded, it.hidden)).collect();
        self.servers.clear();
        for (server_id, label, config_idx, state) in specs {
            let known = known.iter().find(|(id, ..)| *id == server_id);
            let known = known.filter(|_| state == ServerConnState::Connected);
            let (loaded, hidden) =
                known.map_or((false, 0), |(_, loaded, hidden)| (*loaded, *hidden));
            let server = ServerNode { server_id, label, config_idx, state, loaded, hidden };
            if self.servers.push(server).is_err() {
                break;
            }
        }
        let servers = &self.servers;
        let is_connected = |id: ServerId| {
            servers.iter().any(|s| s.server_id == id && s.state == ServerConnState::Connected)
        };
        self.lists.both().1.panes.retain_servers(is_connected);
        self.rebuild_rows(prefer_id);
    }

    /// Notes that the sessions of the server were read, and how many of its panes are not listed.
    pub fn set_loaded(&mut self, server_id: ServerId, hidden: usize) {
        if let Some(server) = self.server_mut(server_id) {
            (server.loaded, server.hidden) = (true, hidden);
        }
        if self.had_panes {
            self.rebuild_rows(None);
        } else {
            self.build_rows();
            self.selected = self.default_selection();
        }
    }

    /// The selected pane, or the first one in the selected session.
    #[must_use]
    pub fn selected_pane(&self) -> Option<PaneRef<'_>> {
        let row = self.selected_row()?;
        match row.kind {
            PickerRowKind::Pane(pane) => Some(pane),
            PickerRowKind::Session | PickerRowKind::Block(_) => {
                let session = self.all().find_session(row.server_id?, &row.session_id?)?;
                self.all().panes_in(session).next()
            }
            PickerRowKind::Server { .. } | PickerRowKind::AddServer => None,
        }
    }

    /// What can be made in the selected row: a session on a server, a tab in a session, and next to
    /// a pane another one in its tab. Nothing on a server that is not connected.
    #[must_use]
    pub fn new_here(&self) -> Option<New> {
        let row = self.selected_row()?;
        let Some(server_id) = row.server_id else {
            return Some(New::Server);
        };
        let session_id = row.session_id.unwrap_or_default();
        Some(match &row.kind {
            PickerRowKind::Server { state, .. } if *state != ServerConnState::Connected => {
                return None;
            }
            PickerRowKind::Session if is_session(server_id, &session_id) => {
                New::Tab { server_id, session_id }
            }
            PickerRowKind::Pane(pane) | PickerRowKind::Block(pane)
                if !pane.window_id().is_empty() =>
            {
                New::Pane {
                    server_id,
                    session_id,
                    window_id: cut(pane.window_id()),
                    block_id: cut(pane.block_id()),
                }
            }
            // What is in no session gets one.
            _ => New::Session { server_id, near: session_id },
        })
    }

    pub fn set_tags(&mut self, tags: PaneTags) {
        self.tags = tags;
        self.rebuild_rows(None);
    }

    /// The pane that has this key, if it is in the list.
    #[must_use]
    pub fn pane_for_hotkey(&self, key: u8) -> Option<PaneRef<'_>> {
        let tag = self.tags.iter().find(|tag| tag.key == key)?;
        self.find_pane(tag.server, &tag.block)
    }

    /// The pane before or after this one, if there is another. The first one comes after the last.
    #[must_use]
    pub fn pane_beside(&self, id: RowId, after: bool) -> Option<PaneRef<'_>> {
        let beside = match self.panes().position(|pane| pane.id() == id) {
            Some(at) => self.panes().nth(row_after(at, self.panes().count(), after)),
            // The list does not have it yet, or not any more.
            None if after => self.panes().next(),
            None => self.panes().last(),
        };
        beside.filter(|pane| pane.id() != id)
    }

    /// The first pane after this one, or of all, whose agent waits for the user. After the last pane
    /// come those before this one.
    #[must_use]
    pub fn next_waiting(&self, open: Option<RowId>) -> Option<PaneRef<'_>> {
        let is_open = |pane: &PaneRef<'_>| Some(pane.id()) == open;
        let at = self.panes().position(|pane| is_open(&pane)).map_or(0, |at| at + 1);
        let waits =
            |p: &PaneRef<'_>| p.agent_status() == Some(ProgramStatus::Blocked) && !is_open(p);
        self.panes().skip(at).chain(self.panes().take(at)).find(waits)
    }

    #[must_use]
    pub fn find_pane(&self, server_id: ServerId, block_id: &str) -> Option<PaneRef<'_>> {
        let pane = self.all().find(server_id, block_id).map(|at| self.all().pane(at));
        pane.filter(|pane| pane.is_terminal())
    }

    /// The same by what [`PaneRef::id`] says.
    #[must_use]
    pub fn pane_by_id(&self, id: RowId) -> Option<PaneRef<'_>> {
        self.panes().find(|pane| pane.id() == id)
    }

    /// Returns whether that is news about a pane in the list.
    pub fn set_status(&mut self, change: &StatusChange) -> bool {
        let Some(at) = self.pane_by_id(change.pane).map(PaneRef::at) else {
            return false;
        };
        let status = Some(change.status);
        let is_news = self.all().pane(at).status() != status;
        self.all_mut().set_status(at, status);
        is_news
    }

    /// The key that the pane has, 6 to 10 for `F6` to `F10`.
    #[must_use]
    pub fn hotkey_for_pane(&self, server_id: ServerId, block_id: &str) -> Option<u8> {
        let is_it = |tag: &&PaneTag| tag.server == server_id && tag.block == block_id;
        self.tags.iter().find(is_it).map(|tag| tag.key)
    }

    fn build_rows(&mut self) {
        let ((), lists) = self.lists.both();
        match &self.filter {
            Some(query) => lists.build_filtered(&self.servers, query),
            None => lists.build(&self.servers),
        }
        let had_panes = self.panes().next().is_some();
        self.had_panes = had_panes;
    }

    /// Lists only panes that match, or everything again. The selection stays if it can.
    pub fn set_filter(&mut self, filter: Option<fixed::Line>) {
        self.filter = filter;
        self.rebuild_rows(None);
    }

    /// Selects the pane, unfolding what hides it.
    pub fn select_pane(&mut self, pane: &PaneEntry) {
        let machine = machine_of(pane.server_id, &pane.session_id);
        let hiding = [
            RowId::new(pane.server_id, &pane.session_id),
            RowId::of_server(pane.server_id, machine),
        ];
        self.lists_mut().folded.retain(|id| !hiding.contains(id));
        self.rebuild_rows(Some(pane.id()));
    }

    /// Adds a pane that was just made, before the server sends a new list.
    pub fn insert_pane(&mut self, pane: &PaneEntry) {
        let is_added = self.all_mut().add_pane(pane);
        if let Some(server) = self.server_mut(pane.server_id).filter(|_| !is_added) {
            server.hidden += 1;
        }
        self.rebuild_rows(None);
    }

    /// Takes a pane that is gone off the list, before the server sends a new one.
    pub fn remove_pane(&mut self, server_id: ServerId, block_id: &str) {
        self.all_mut().remove_pane(server_id, block_id);
        // The one that took its place, or else the one above.
        if let Some(at) = self.rebuild_without(RowId::new(server_id, block_id)) {
            let is_pane = |at: &usize| {
                self.row(*at).is_some_and(|r| matches!(r.kind, PickerRowKind::Pane(_)))
            };
            if let Some(near) = (0..self.row_count().min(at + 1)).rev().find(is_pane) {
                self.selected = near;
            }
        }
    }

    pub fn remove_session(&mut self, server_id: ServerId, session_id: &str) {
        if let Some(at) = self.all().find_session(server_id, session_id) {
            self.all_mut().remove_session(at);
        }
        // The one that took its place, or else the one above, or else the server.
        if let Some(at) = self.rebuild_without(RowId::new(server_id, session_id)) {
            let depth = |at: usize| self.lists().lines.get(at).map(|line| line.depth);
            self.selected = if depth(at) == Some(1) {
                at
            } else {
                (0..at).rev().find(|&at| depth(at).is_some_and(|depth| depth < 2)).unwrap_or(0)
            };
        }
    }

    /// Builds the rows after the one with this ID is gone. Returns where it was if it was selected.
    fn rebuild_without(&mut self, id: RowId) -> Option<usize> {
        let selected = (self.selected_id() == Some(id)).then_some(self.selected);
        self.rebuild_rows(None);
        selected
    }

    fn selected_id(&self) -> Option<RowId> {
        self.lists().lines.get(self.selected).map(|line| line.id)
    }

    /// Makes the rows again. Selects the one of `prefer_id`, or what was selected before.
    pub fn rebuild_rows(&mut self, prefer_id: Option<RowId>) {
        let id = prefer_id.or_else(|| self.selected_id());
        self.build_rows();
        let at = self.lists().lines.iter().position(|line| Some(line.id) == id);
        self.selected = at.unwrap_or_else(|| self.default_selection());
    }

    /// The pane that has the focus on its server, or else the first one.
    fn default_selection(&self) -> usize {
        let first = |has_focus: bool| {
            self.rows().position(|row| match row.kind {
                PickerRowKind::Pane(pane) => pane.focused() || !has_focus,
                _ => false,
            })
        };
        first(true).or_else(|| first(false)).unwrap_or(0)
    }

    /// Moves to the row below or above. The first one comes after the last. Returns whether it did.
    pub fn move_around(&mut self, down: bool) -> bool {
        let to = row_after(self.selected, self.row_count(), down);
        core::mem::replace(&mut self.selected, to) != to
    }

    /// Moves the selection by up to this many rows, but not past the ends. Returns whether it did.
    pub fn move_by(&mut self, rows: isize) -> bool {
        let last = self.row_count().saturating_sub(1);
        let to = self.selected.saturating_add_signed(rows).min(last);
        core::mem::replace(&mut self.selected, to) != to
    }

    /// Left arrow: collapse current node if expanded, otherwise jump to parent node.
    pub fn handle_left(&mut self) -> bool {
        match self.lists().lines.get(self.selected) {
            Some(line) if line.has_children && !line.is_folded => self.toggle_selected_fold(),
            Some(Line { parent: Some(parent), .. }) => {
                self.selected = usize::from(*parent);
                true
            }
            _ => false,
        }
    }

    /// Right arrow: expand current node if collapsed, otherwise step into its first child.
    pub fn handle_right(&mut self) -> bool {
        match self.lists().lines.get(self.selected) {
            Some(line) if line.has_children && line.is_folded => self.toggle_selected_fold(),
            Some(line) if line.has_children && self.selected + 1 < self.row_count() => {
                self.selected += 1;
                true
            }
            _ => false,
        }
    }

    /// Toggles collapse/expand on a container row (server or session).
    pub fn toggle_selected_fold(&mut self) -> bool {
        let line = self.lists().lines.get(self.selected).filter(|line| line.has_children);
        let Some((id, is_folded)) = line.map(|line| (line.id, line.is_folded)) else {
            return false;
        };
        let folded = &mut self.lists_mut().folded;
        folded.retain(|it| *it != id);
        if !is_folded {
            if folded.is_full() {
                folded.remove(0);
            }
            let _ = folded.push(id);
        }
        self.rebuild_rows(Some(id));
        true
    }

    #[must_use]
    pub fn selected_row(&self) -> Option<PickerRow<'_>> {
        self.row(self.selected)
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    use super::*;
    use crate::config::ServerKind;
    use crate::protocol::{read_session_view, tests::sent};
    use pico_term_vt::{Test, test_list};
    use serde_json::Value;

    const SRV0: ServerId = ServerId::new(ServerKind::Rex, "srv:0");
    const SRV1: ServerId = ServerId::new(ServerKind::Rex, "srv:1");
    const SRV2: ServerId = ServerId::new(ServerKind::Rex, "srv:2");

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
        let add = |st: &mut TreePickerState, server| {
            let session = st.all_mut().add_session(server, "session:s1", "").unwrap();
            let hidden = sent(&raw, |view| read_session_view(view, st.all_mut(), session));
            assert_eq!((hidden, st.all().in_order(server).count()), (Some(0), 2));
            st.set_loaded(server, 0);
        };

        let mut st = TreePickerState::new();
        assert_eq!((st.row_count(), &*st.row(0).unwrap().label), (1, "Add server"));
        assert_eq!(st.new_here(), Some(New::Server));
        let connected = ServerConnState::Connected;
        st.sync_servers(
            [
                (SRV0, cut("MacBook · user@192.168.1.50"), Some(0), connected.clone()),
                (SRV1, cut("Home Lab · 192.168.1.80"), Some(1), connected),
                (SRV2, cut("Offline · 10.0.0.9"), Some(2), ServerConnState::Disconnected),
            ],
            None,
        );
        // Nobody knows yet what is on them.
        assert_eq!(st.row_count(), 3);
        add(&mut st, SRV0);
        add(&mut st, SRV1);
        let shown = |st: &TreePickerState| -> Vec<(u8, String, String)> {
            st.rows().map(|r| (r.depth, r.label.to_string(), r.badge.to_string())).collect()
        };
        let row =
            |depth, label: &str, badge: &str| (depth, String::from(label), String::from(badge));
        let server =
            |name| [row(0, name, ""), row(1, "work", ""), row(2, "shell", ""), row(2, "vim", "")];
        let mut expected = server("MacBook").to_vec();
        expected.extend(server("Home Lab"));
        expected.push(row(0, "Offline", "Offline"));
        assert_eq!(shown(&st), expected);
        assert!(st.row(1).unwrap().is_last);
        assert_eq!(st.default_selection(), 2);

        // A line joins the panes of a tab. The first one has the name of the tab, if there is one.
        let lines = |st: &TreePickerState| {
            let line = |row: PickerRow<'_>| {
                let tab = row.tab.map(|tab| (String::from(tab.label), tab.goes_on));
                (row.above.to_vec(), row.is_last, tab)
            };
            st.rows().filter(|r| r.server_id == Some(SRV0)).skip(2).map(line).collect::<Vec<_>>()
        };
        let start = |label: &str, goes_on| Some((String::from(label), goes_on));
        let other = PaneEntry {
            window_id: cut("other"),
            window_label: Title::new(),
            block_id: cut("alone"),
            ..st.find_pane(SRV0, "block:bbbb2222").unwrap().entry()
        };
        st.insert_pane(&other);
        let first = (alloc::vec![false], false, start("Tab 1", true));
        let second = (alloc::vec![false, true], true, None);
        assert_eq!(lines(&st), [first, second, (alloc::vec![false], true, start("", false))]);
        st.remove_pane(SRV0, "alone");
        // What is in no tab is not joined.
        st.remove_session(SRV0, "session:s1");
        for block_id in ["a", "b"].map(cut) {
            st.insert_pane(&PaneEntry { window_id: Id::new(), block_id, ..other.clone() });
        }
        assert_eq!(
            lines(&st),
            [false, true].map(|is_last| (alloc::vec![false], is_last, start("", false)))
        );
        st.remove_session(SRV0, "session:s1");
        add(&mut st, SRV0);
        assert_eq!(shown(&st), expected);

        // What is folded says how many there are of what is right below it.
        for (at, badge, rows) in [(0, "1 session", 6), (1, "1 tab", 7)] {
            st.selected = at;
            assert!(st.toggle_selected_fold());
            assert_eq!((&*st.selected_row().unwrap().badge, st.row_count()), (badge, rows));
            assert!(st.handle_right());
            assert_eq!((st.selected, st.row_count()), (at, 9));
        }
        let servers: Vec<_> = st.servers[..2]
            .iter()
            .map(|it| (it.server_id, it.label.clone(), it.config_idx, it.state.clone()))
            .collect();
        st.sync_servers(servers, None);
        assert_eq!(shown(&st), expected[..8]);

        // Panes have the keys that they were given, whatever their place is.
        let tag = |key, server, block: &str| PaneTag { key, server, block: cut(block) };
        let tags = [tag(6, SRV1, "block:bbbb2222"), tag(9, SRV0, "gone")];
        st.set_tags(tags.into_iter().collect());
        assert_eq!(st.pane_for_hotkey(6).unwrap().server_id(), SRV1);
        assert!([7, 9].iter().all(|&key| st.pane_for_hotkey(key).is_none()));
        assert_eq!(st.hotkey_for_pane(SRV1, "block:bbbb2222"), Some(6));
        assert_eq!(st.hotkey_for_pane(SRV0, "block:bbbb2222"), None);
        let badge = |at| st.row(at).unwrap().badge;
        assert_eq!((&*badge(3), &*badge(7)), ("", "F6"));

        // Next to a pane are those of other servers too, all around.
        let beside = |server, block: &str, after| {
            let pane = st.pane_beside(RowId::new(server, block), after).unwrap();
            (pane.server_id(), String::from(pane.title()))
        };
        let pane = |server: ServerId, title: &str| (server, String::from(title));
        assert_eq!(beside(SRV0, "block:bbbb2222", true), pane(SRV1, "shell"));
        assert_eq!(beside(SRV1, "block:bbbb2222", true), pane(SRV0, "shell"));
        assert_eq!(beside(SRV0, "block:aaaa1111", false), pane(SRV1, "vim"));
        assert_eq!(beside(SRV0, "gone", true), pane(SRV0, "shell"));
        assert_eq!(beside(SRV0, "gone", false), pane(SRV1, "vim"));

        // Finding looks at all the names.
        st.set_filter(Some(cut("LAB vi")));
        assert_eq!(st.row_count(), 1);
        let row = st.row(0).unwrap();
        assert_eq!((row.server_id, &*row.badge, &*row.detail), (Some(SRV1), "F6", "work"));
        st.set_filter(Some(cut("nothing")));
        assert!(st.row_count() == 0 && st.selected_row().is_none());
        st.set_filter(None);
        assert_eq!(st.row_count(), 8);

        // The first row comes after the last, but only one by one.
        st.selected = 0;
        assert!(!st.move_by(-5));
        assert!(st.move_around(false));
        assert_eq!(st.selected, 7);
        assert!(!st.move_by(5));
        assert!(st.move_around(true));
        assert_eq!(st.selected, 0);

        // Selecting a pane unfolds what hides it.
        let pane = st.pane_for_hotkey(6).unwrap().entry();
        for at in [5, 4, 0] {
            st.selected = at;
            assert!(st.toggle_selected_fold());
        }
        assert_eq!(st.row_count(), 2);
        st.select_pane(&pane);
        assert_eq!((st.selected, st.row_count()), (4, 5));
        assert_eq!(st.selected_row().unwrap().label, "vim");
        st.remove_pane(SRV1, "block:bbbb2222");
        assert!(st.find_pane(SRV1, "block:bbbb2222").is_none());
        assert_eq!((st.selected, st.row_count()), (3, 4));
        assert!(st.pane_for_hotkey(6).is_none());

        // Something new in what is selected.
        let session_id = || cut("session:s1");
        let (window_id, block_id) = (cut("window:w1"), cut("block:aaaa1111"));
        let pane = New::Pane { server_id: SRV1, session_id: session_id(), window_id, block_id };
        let tab = New::Tab { server_id: SRV1, session_id: session_id() };
        let session = New::Session { server_id: SRV1, near: Id::new() };
        for (at, new) in [(3, pane), (2, tab.clone()), (1, session.clone())] {
            st.selected = at;
            assert_eq!(st.new_here(), Some(new));
        }
        // What is empty has nothing to fold.
        st.all_mut().clear(SRV1);
        st.all_mut().add_session(SRV1, "session:s1", "work").unwrap();
        for (badge, new) in [("0 tabs", tab), ("No sessions", session)] {
            st.set_loaded(SRV1, 0);
            st.selected = st.row_count() - 1;
            assert_eq!((&*st.selected_row().unwrap().badge, st.new_here()), (badge, Some(new)));
            assert!(!st.toggle_selected_fold());
            st.all_mut().clear(SRV1);
        }
        assert_eq!(st.row_count(), 2);
    }
}
