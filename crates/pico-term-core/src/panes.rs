//! What the servers have, down to their panes, in memory of a fixed size. It is the same for both kinds
//! of servers: [`crate::rex`] and [`crate::herdr`] fill it.
//!
//! Each part says what it is in, by its place. What is new comes last, so the parts of one thing are in
//! order, but others may be between them.

use heapless::Vec;
use pico_term_vt::num::to_u8;

use crate::agent::Agent;
use crate::backend::machine_of;
use crate::config::ServerId;
use crate::events::ProgramStatus;
use crate::fixed::cut;
use crate::names::{Name, Names};
use crate::text;
use crate::tree::{PaneEntry, RowId, ServerConnState};

/// The most panes that are listed, those of all servers together.
pub const MAX_PANES: usize = 64;
/// They can be empty, so there may be other ones than those of the panes.
pub(crate) const MAX_SESSIONS: usize = 64;
/// Those that are reached through others.
pub(crate) const MAX_MACHINES: usize = 16;
/// The longest name that something is found by. Those of Rex have up to 44 bytes.
pub(crate) const MAX_ID: usize = 96;
/// What is longer is cut, as no screen is that wide.
pub(crate) const MAX_TITLE: usize = 160;
/// For 64 panes of Rex, each in a tab of its own with a name and a long title.
const NAMES: usize = 12 * 1024;

pub(crate) type Id = heapless::String<MAX_ID>;
pub(crate) type Title = heapless::String<MAX_TITLE>;

#[derive(Clone, Copy)]
pub(crate) enum MachineState {
    Connected,
    Connecting,
    Disconnected,
    NeedsLogin,
}

struct Machine {
    server: ServerId,
    name: Name,
    state: MachineState,
}

struct Session {
    server: ServerId,
    id: Name,
    label: Name,
}

struct Tab {
    session: u8,
    /// Empty for what is in no tab.
    id: Name,
    /// Empty unless someone named it.
    label: Name,
}

struct Block {
    tab: u8,
    id: Name,
    title: Name,
    /// See [`PaneEntry::folder_len`].
    folder_len: u16,
    /// What shows it, if that is not a terminal.
    module: Name,
    is_terminal: bool,
    focused: bool,
    agent: Option<Agent>,
    /// `None` if nobody asked.
    status: Option<ProgramStatus>,
    /// Where the server's list has it, while that is being read.
    listed_at: u32,
}

/// Something to add to a tab.
#[derive(Default)]
pub(crate) struct NewBlock<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub folder_len: usize,
    /// `None` for a terminal.
    pub module: Option<&'a str>,
    pub focused: bool,
    pub agent: Option<Agent>,
    pub status: Option<ProgramStatus>,
    pub listed_at: usize,
}

pub struct Panes {
    names: Names<NAMES>,
    machines: Vec<Machine, MAX_MACHINES>,
    sessions: Vec<Session, MAX_SESSIONS>,
    tabs: Vec<Tab, MAX_PANES>,
    blocks: Vec<Block, MAX_PANES>,
}

impl Panes {
    pub(crate) const fn new() -> Self {
        Self {
            names: Names::new(),
            machines: Vec::new(),
            sessions: Vec::new(),
            tabs: Vec::new(),
            blocks: Vec::new(),
        }
    }

    /// How many more there may be.
    pub(crate) fn room(&self) -> usize {
        MAX_PANES - self.blocks.len()
    }

    /// Removes a name that nothing has any more.
    fn forget(&mut self, gone: Name) {
        let machines = self.machines.iter_mut().map(|machine| &mut machine.name);
        let sessions = self.sessions.iter_mut().flat_map(|it| [&mut it.id, &mut it.label]);
        let tabs = self.tabs.iter_mut().flat_map(|it| [&mut it.id, &mut it.label]);
        let blocks = &mut self.blocks;
        let blocks = blocks.iter_mut().flat_map(|it| [&mut it.id, &mut it.title, &mut it.module]);
        self.names.remove(gone, machines.chain(sessions).chain(tabs).chain(blocks));
    }

    /// Adds both or none.
    fn add_names<const N: usize>(&mut self, texts: [&str; N]) -> Option<[Name; N]> {
        let mut names = [Name::default(); N];
        for (at, text) in texts.into_iter().enumerate() {
            let Some(name) = self.names.add(text) else {
                for at in (0..at).rev() {
                    self.forget(names[at]);
                }
                return None;
            };
            names[at] = name;
        }
        Some(names)
    }

    /// `None` if there is no room.
    pub(crate) fn add_machine(
        &mut self,
        server: ServerId,
        name: &str,
        state: MachineState,
    ) -> Option<()> {
        if self.machines.is_full() {
            return None;
        }
        let [name] = self.add_names([name])?;
        self.machines.push(Machine { server, name, state }).ok()
    }

    pub(crate) fn sort_machines(&mut self) {
        let names = &self.names;
        self.machines.sort_unstable_by(|a, b| names.get(a.name).cmp(names.get(b.name)));
    }

    /// Returns where it is, or `None` if there is no room.
    pub(crate) fn add_session(&mut self, server: ServerId, id: &str, label: &str) -> Option<usize> {
        if self.sessions.is_full() {
            return None;
        }
        let [id, label] = self.add_names([id, label])?;
        self.sessions.push(Session { server, id, label }).ok()?;
        Some(self.sessions.len() - 1)
    }

    /// The same for a tab.
    pub(crate) fn add_tab(&mut self, session: usize, id: &str, label: &str) -> Option<usize> {
        if self.tabs.is_full() {
            return None;
        }
        let [id, label] = self.add_names([id, label])?;
        self.tabs.push(Tab { session: to_u8(session), id, label }).ok()?;
        Some(self.tabs.len() - 1)
    }

    /// The same for a pane, or what else is in a tab.
    pub(crate) fn add_block(&mut self, tab: usize, new: &NewBlock<'_>) -> Option<usize> {
        if self.blocks.is_full() {
            return None;
        }
        let [id, title, module] =
            self.add_names([new.id, new.title, new.module.unwrap_or_default()])?;
        let block = Block {
            tab: to_u8(tab),
            id,
            title,
            folder_len: u16::try_from(new.folder_len).unwrap_or(0),
            module,
            is_terminal: new.module.is_none(),
            focused: new.focused,
            agent: new.agent,
            status: new.status,
            listed_at: u32::try_from(new.listed_at).unwrap_or(0),
        };
        self.blocks.push(block).ok()?;
        Some(self.blocks.len() - 1)
    }

    /// Adds a pane with the session and the tab that it is in, unless they are there. Returns `false` if
    /// there is no room.
    pub(crate) fn add_pane(&mut self, pane: &PaneEntry) -> bool {
        let known = self.find_session(pane.server_id, &pane.session_id);
        let is_new = known.is_none();
        let session = known
            .or_else(|| self.add_session(pane.server_id, &pane.session_id, &pane.session_label));
        let Some(session) = session else {
            return false;
        };
        let tab = self
            .find_tab(session, &pane.window_id)
            .or_else(|| self.add_tab(session, &pane.window_id, &pane.window_label));
        let new = NewBlock {
            id: &pane.block_id,
            title: &pane.title,
            folder_len: pane.folder_len,
            focused: pane.focused,
            agent: pane.agent,
            status: pane.status,
            ..NewBlock::default()
        };
        let is_added = tab.and_then(|tab| self.add_block(tab, &new)).is_some();
        if !is_added && is_new {
            self.remove_session(session);
        } else if let Some(tab) = tab.filter(|&tab| self.first_block(tab).is_none()) {
            self.remove_tab(tab);
        }
        is_added
    }

    pub(crate) fn remove_block(&mut self, at: usize) {
        let Block { id, title, module, .. } = self.blocks.remove(at);
        self.forget_all(&mut [id, title, module]);
    }

    /// Forgets the names of something that was just removed.
    fn forget_all(&mut self, names: &mut [Name]) {
        // From the last one in the memory, as that does not move the others.
        names.sort_unstable_by_key(|name| core::cmp::Reverse(name.start()));
        for name in names {
            self.forget(*name);
        }
    }

    /// Also removes what is in it.
    pub(crate) fn remove_tab(&mut self, at: usize) {
        while let Some(block) = self.first_block(at) {
            self.remove_block(block);
        }
        let Tab { id, label, .. } = self.tabs.remove(at);
        self.forget_all(&mut [id, label]);
        for block in self.blocks.iter_mut().filter(|block| usize::from(block.tab) > at) {
            block.tab -= 1;
        }
    }

    /// Also removes what is in it.
    pub(crate) fn remove_session(&mut self, at: usize) {
        while let Some(tab) = self.first_tab(at) {
            self.remove_tab(tab);
        }
        let Session { id, label, .. } = self.sessions.remove(at);
        self.forget_all(&mut [id, label]);
        for tab in self.tabs.iter_mut().filter(|tab| usize::from(tab.session) > at) {
            tab.session -= 1;
        }
    }

    /// Removes a pane, and what is empty without it.
    pub(crate) fn remove_pane(&mut self, server: ServerId, id: &str) {
        let Some(at) = self.find(server, id) else {
            return;
        };
        let tab = usize::from(self.blocks[at].tab);
        let session = usize::from(self.tabs[tab].session);
        self.remove_block(at);
        if self.first_block(tab).is_none() {
            self.remove_tab(tab);
        }
        if self.first_tab(session).is_none() {
            self.remove_session(session);
        }
    }

    /// Removes what is on all servers but those that `stays` is true for.
    pub(crate) fn retain_servers(&mut self, stays: impl Fn(ServerId) -> bool) {
        while let Some(at) = self.sessions.iter().position(|session| !stays(session.server)) {
            self.remove_session(at);
        }
        while let Some(at) = self.machines.iter().position(|machine| !stays(machine.server)) {
            let gone = self.machines.remove(at);
            self.forget(gone.name);
        }
    }

    /// Removes what is on the server.
    pub(crate) fn clear(&mut self, server: ServerId) {
        self.retain_servers(|other| other != server);
    }

    /// Adds all that the others are, which are on other servers. Returns how many of them there was no
    /// room for. What is empty without those is left out.
    pub(crate) fn append(&mut self, others: &Self) -> usize {
        let name = |name| others.names.get(name);
        for machine in &others.machines {
            // There is room for all that can be connected.
            let _ = self.add_machine(machine.server, name(machine.name), machine.state);
        }
        // Where each of the others is here.
        let mut sessions = Vec::<Option<usize>, MAX_SESSIONS>::new();
        for session in &others.sessions {
            let at = self.add_session(session.server, name(session.id), name(session.label));
            let _ = sessions.push(at);
        }
        let mut tabs = Vec::<Option<usize>, MAX_PANES>::new();
        for tab in &others.tabs {
            let session = sessions[usize::from(tab.session)];
            let at = session.and_then(|at| self.add_tab(at, name(tab.id), name(tab.label)));
            let _ = tabs.push(at);
        }
        let mut hidden = 0;
        for block in &others.blocks {
            let new = NewBlock {
                id: name(block.id),
                title: name(block.title),
                folder_len: block.folder_len.into(),
                module: (!block.is_terminal).then(|| name(block.module)),
                focused: block.focused,
                agent: block.agent,
                status: block.status,
                listed_at: 0,
            };
            let at = tabs[usize::from(block.tab)].and_then(|tab| self.add_block(tab, &new));
            hidden += usize::from(at.is_none());
        }
        // From the last one, as that does not move the others.
        for tab in tabs.into_iter().rev().flatten() {
            if self.first_block(tab).is_none() {
                self.remove_tab(tab);
            }
        }
        for (theirs, ours) in sessions.into_iter().enumerate().rev() {
            if let Some(ours) = ours
                && self.first_tab(ours).is_none()
                && others.first_tab(theirs).is_some()
            {
                self.remove_session(ours);
            }
        }
        hidden
    }

    /// Puts it behind all that are in the tab.
    pub(crate) fn move_block(&mut self, at: usize, tab: usize) {
        self.blocks[at].tab = to_u8(tab);
        self.blocks[at..].rotate_left(1);
    }

    /// Puts it behind all others.
    pub(crate) fn move_session_to_end(&mut self, at: usize) {
        let last = self.sessions.len() - 1;
        self.sessions[at..].rotate_left(1);
        for tab in &mut self.tabs {
            tab.session = match usize::from(tab.session) {
                session if session == at => to_u8(last),
                session if session > at => tab.session - 1,
                _ => tab.session,
            };
        }
    }

    pub(crate) fn set_session_label(&mut self, at: usize, label: &str) {
        let old = core::mem::take(&mut self.sessions[at].label);
        self.forget(old);
        self.sessions[at].label = self.names.add_cut(label);
    }

    pub(crate) fn set_title(&mut self, at: usize, title: &str, folder_len: usize) {
        let old = core::mem::take(&mut self.blocks[at].title);
        self.forget(old);
        let name = self.names.add_cut(title);
        // What is cut is at the end.
        let gone = title.len() - self.names.get(name).len();
        self.blocks[at].title = name;
        self.blocks[at].folder_len = u16::try_from(folder_len.saturating_sub(gone)).unwrap_or(0);
    }

    pub(crate) fn set_agent(&mut self, at: usize, agent: Option<Agent>) {
        self.blocks[at].agent = agent;
    }

    pub(crate) fn set_status(&mut self, at: usize, status: Option<ProgramStatus>) {
        self.blocks[at].status = status;
    }

    pub(crate) fn listed_at(&self, at: usize) -> usize {
        usize::try_from(self.blocks[at].listed_at).unwrap_or(0)
    }

    /// Where the block is, whether it is a terminal or not.
    pub(crate) fn find(&self, server: ServerId, id: &str) -> Option<usize> {
        self.blocks.iter().position(|block| {
            let tab = &self.tabs[usize::from(block.tab)];
            self.names.get(block.id) == id
                && self.sessions[usize::from(tab.session)].server == server
        })
    }

    pub(crate) fn find_session(&self, server: ServerId, id: &str) -> Option<usize> {
        let is_it = |it: &Session| it.server == server && self.names.get(it.id) == id;
        self.sessions.iter().position(is_it)
    }

    pub(crate) fn find_tab(&self, session: usize, id: &str) -> Option<usize> {
        self.tabs_in(session).find(|&tab| self.names.get(self.tabs[tab].id) == id)
    }

    /// The session that a tab is in.
    pub(crate) fn session_of(&self, tab: usize) -> usize {
        self.tabs[tab].session.into()
    }

    pub(crate) fn session_count(&self) -> usize {
        self.sessions.len()
    }

    pub(crate) fn session_id(&self, at: usize) -> &str {
        self.names.get(self.sessions[at].id)
    }

    pub(crate) fn session_label(&self, at: usize) -> &str {
        self.names.get(self.sessions[at].label)
    }

    pub(crate) fn session_server(&self, at: usize) -> ServerId {
        self.sessions[at].server
    }

    pub(crate) fn tab_id(&self, at: usize) -> &str {
        self.names.get(self.tabs[at].id)
    }

    pub(crate) fn machine_name(&self, at: usize) -> &str {
        self.names.get(self.machines[at].name)
    }

    pub(crate) fn machine_state(&self, at: usize) -> ServerConnState {
        match self.machines[at].state {
            MachineState::Connected => ServerConnState::Connected,
            MachineState::Connecting => ServerConnState::Connecting,
            MachineState::Disconnected => ServerConnState::Disconnected,
            MachineState::NeedsLogin => {
                ServerConnState::Error(text::machine_login(self.machine_name(at)))
            }
        }
    }

    pub(crate) fn machines_of(&self, server: ServerId) -> impl Iterator<Item = usize> {
        (0..self.machines.len()).filter(move |&at| self.machines[at].server == server)
    }

    /// The sessions of a machine that is reached through the server, or its own if there is no name.
    pub(crate) fn sessions_on(
        &self,
        server: ServerId,
        machine: &str,
    ) -> impl Iterator<Item = usize> + Clone {
        (0..self.sessions.len()).filter(move |&at| {
            self.sessions[at].server == server && machine_of(server, self.session_id(at)) == machine
        })
    }

    pub(crate) fn tabs_in(&self, session: usize) -> impl Iterator<Item = usize> + Clone {
        (0..self.tabs.len()).filter(move |&at| usize::from(self.tabs[at].session) == session)
    }

    pub(crate) fn blocks_in(&self, tab: usize) -> impl Iterator<Item = usize> + Clone {
        (0..self.blocks.len()).filter(move |&at| usize::from(self.blocks[at].tab) == tab)
    }

    pub(crate) fn first_tab(&self, session: usize) -> Option<usize> {
        self.tabs_in(session).next()
    }

    pub(crate) fn first_block(&self, tab: usize) -> Option<usize> {
        self.blocks_in(tab).next()
    }

    /// The terminals in a session, as they are listed.
    pub(crate) fn panes_in(&self, session: usize) -> impl Iterator<Item = PaneRef<'_>> {
        let blocks = self.tabs_in(session).flat_map(|tab| self.blocks_in(tab));
        blocks.map(|at| self.pane(at)).filter(|pane| pane.block().is_terminal)
    }

    /// The terminals on the server, as they are listed.
    pub(crate) fn in_order(&self, server: ServerId) -> impl Iterator<Item = PaneRef<'_>> {
        let machines = self.machines_of(server).map(|at| self.machine_name(at));
        core::iter::once("")
            .chain(machines)
            .flat_map(move |machine| self.sessions_on(server, machine))
            .flat_map(|session| self.panes_in(session))
    }

    pub(crate) fn pane(&self, at: usize) -> PaneRef<'_> {
        PaneRef { panes: self, at }
    }

    /// Bytes of names, and of those that something has. They are the same.
    #[cfg(feature = "selftest")]
    fn names_used(&self) -> (usize, usize) {
        let machines = self.machines.iter().map(|it| it.name);
        let sessions = self.sessions.iter().flat_map(|it| [it.id, it.label]);
        let tabs = self.tabs.iter().flat_map(|it| [it.id, it.label]);
        let blocks = self.blocks.iter().flat_map(|it| [it.id, it.title, it.module]);
        let all = machines.chain(sessions).chain(tabs).chain(blocks);
        (self.names.used(), all.map(|name| self.names.get(name).len()).sum())
    }
}

/// A pane in the list, or something else there that is not a terminal.
#[derive(Clone, Copy)]
pub struct PaneRef<'a> {
    panes: &'a Panes,
    at: usize,
}

impl<'a> PaneRef<'a> {
    fn block(self) -> &'a Block {
        &self.panes.blocks[self.at]
    }

    fn tab(self) -> &'a Tab {
        &self.panes.tabs[usize::from(self.block().tab)]
    }

    fn session(self) -> &'a Session {
        &self.panes.sessions[usize::from(self.tab().session)]
    }

    fn name(self, name: Name) -> &'a str {
        self.panes.names.get(name)
    }

    /// Where [`Panes`] has it.
    pub(crate) const fn at(self) -> usize {
        self.at
    }

    #[must_use]
    pub fn server_id(self) -> ServerId {
        self.session().server
    }

    #[must_use]
    pub fn session_id(self) -> &'a str {
        self.name(self.session().id)
    }

    #[must_use]
    pub fn session_label(self) -> &'a str {
        self.name(self.session().label)
    }

    #[must_use]
    pub fn window_id(self) -> &'a str {
        self.name(self.tab().id)
    }

    #[must_use]
    pub fn window_label(self) -> &'a str {
        self.name(self.tab().label)
    }

    #[must_use]
    pub fn block_id(self) -> &'a str {
        self.name(self.block().id)
    }

    #[must_use]
    pub fn title(self) -> &'a str {
        self.name(self.block().title)
    }

    /// What shows it, if it is not a terminal.
    pub(crate) fn module(self) -> &'a str {
        self.name(self.block().module)
    }

    pub(crate) fn is_terminal(self) -> bool {
        self.block().is_terminal
    }

    #[must_use]
    pub fn agent(self) -> Option<Agent> {
        self.block().agent
    }

    #[must_use]
    pub fn status(self) -> Option<ProgramStatus> {
        self.block().status
    }

    #[must_use]
    pub fn focused(self) -> bool {
        self.block().focused
    }

    /// What tells it apart from everything else.
    #[must_use]
    pub fn id(self) -> RowId {
        RowId::new(self.server_id(), self.block_id())
    }

    #[must_use]
    pub fn is(self, server_id: ServerId, block_id: &str) -> bool {
        self.block_id() == block_id && self.server_id() == server_id
    }

    /// The title in two parts, either of which can be empty.
    #[must_use]
    pub fn name_and_folder(self) -> (&'a str, &'a str) {
        let title = self.title();
        let (name, folder) = title.split_at(title.len() - usize::from(self.block().folder_len));
        (name.trim_end(), folder)
    }

    /// What the agent in it is doing, if there is one and that is known.
    #[must_use]
    pub fn agent_status(self) -> Option<ProgramStatus> {
        self.agent().and(self.status())
    }

    /// All about it, for when the list changes.
    #[must_use]
    pub fn entry(self) -> PaneEntry {
        PaneEntry {
            server_id: self.server_id(),
            session_id: cut(self.session_id()),
            session_label: cut(self.session_label()),
            window_id: cut(self.window_id()),
            window_label: cut(self.window_label()),
            block_id: cut(self.block_id()),
            title: cut(self.title()),
            folder_len: self.block().folder_len.into(),
            agent: self.agent(),
            status: self.status(),
            focused: self.focused(),
        }
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::boxed::Box;
    use alloc::format;
    use alloc::vec::Vec;

    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        removing_any_part_keeps_the_names_of_the_others,
        others_come_in_the_same_order_as_far_as_there_is_room,
        what_does_not_fit_leaves_nothing_behind,
    ];

    /// Has two servers with two sessions, each with two tabs of two panes. All names say where they are.
    fn full() -> (Box<Panes>, [ServerId; 2]) {
        let servers = ["one", "two"].map(ServerId::of);
        let mut panes = Box::new(Panes::new());
        for block in 0..16 {
            let (server, session, tab) = (block / 8, block / 4, block / 2);
            let pane = PaneEntry {
                server_id: servers[server],
                session_id: cut(format_args!("s{session}")),
                session_label: cut(format_args!("session {session}")),
                window_id: cut(format_args!("s{session} w{tab}")),
                window_label: cut(format_args!("tab {tab}")),
                block_id: cut(format_args!("s{session} w{tab} b{block}")),
                title: cut(format_args!("ü{block}")),
                folder_len: 1,
                agent: None,
                status: None,
                focused: false,
            };
            assert!(panes.add_pane(&pane));
        }
        (panes, servers)
    }

    fn check(panes: &Panes, servers: [ServerId; 2], count: usize) {
        let all: Vec<_> = servers.iter().flat_map(|server| panes.in_order(*server)).collect();
        assert_eq!(all.len(), count);
        for pane in all {
            let mut parts = pane.block_id().split(' ');
            let (session, tab) = (parts.next().unwrap(), parts.next().unwrap());
            let block = &parts.next().unwrap()[1..];
            assert_eq!(pane.session_id(), session);
            assert_eq!(pane.session_label(), format!("session {}", &session[1..]));
            assert_eq!(pane.window_id(), format!("{session} {tab}"));
            assert_eq!(pane.window_label(), format!("tab {}", &tab[1..]));
            assert_eq!(pane.title(), format!("ü{block}"));
        }
        let (used, had) = panes.names_used();
        assert_eq!(used, had);
    }

    fn removing_any_part_keeps_the_names_of_the_others() {
        for at in 0..16 {
            let (mut panes, servers) = full();
            check(&panes, servers, 16);
            // One of a pair, then the other with their tab.
            let ids = [at, at ^ 1].map(|at| panes.pane(at).entry().block_id);
            panes.remove_pane(servers[at / 8], &ids[0]);
            check(&panes, servers, 15);
            assert_eq!(panes.tabs.len(), 8);
            panes.remove_pane(servers[at / 8], &ids[1]);
            check(&panes, servers, 14);
            assert_eq!(panes.tabs.len(), 7);
            // The same ID on another server is something else.
            panes.remove_pane(servers[1 - at / 8], &ids[0]);
            check(&panes, servers, 14);
        }
        for at in 0..4 {
            let (mut panes, servers) = full();
            panes.move_session_to_end(at);
            panes.set_title(3, "ü3", 0);
            check(&panes, servers, 16);
            panes.remove_session(at);
            check(&panes, servers, 12);
        }
        let (mut panes, servers) = full();
        panes.clear(servers[0]);
        check(&panes, servers, 8);
        panes.clear(servers[1]);
        assert_eq!(panes.names_used(), (0, 0));
    }

    fn others_come_in_the_same_order_as_far_as_there_is_room() {
        let (others, servers) = full();
        let mut panes = Panes::new();
        assert_eq!(panes.append(&others), 0);
        check(&panes, servers, 16);
        panes.clear(servers[0]);
        let used = panes.names_used().0;
        // Those of the other server are there again, but only some of their names fit.
        let filler = "x".repeat(NAMES - used - 60);
        panes.set_title(7, &filler, 0);
        let (tabs, sessions) = (panes.tabs.len(), panes.sessions.len());
        let mut theirs = Panes::new();
        theirs.append(&others);
        theirs.clear(servers[1]);
        let hidden = panes.append(&theirs);
        assert!((1..=8).contains(&hidden), "{hidden}");
        assert_eq!(panes.blocks.len(), 16 - hidden);
        assert!((tabs..panes.tabs.len()).all(|tab| panes.first_block(tab).is_some()));
        assert!((sessions..panes.sessions.len()).all(|at| panes.first_tab(at).is_some()));
        let (used, had) = panes.names_used();
        assert_eq!(used, had);
    }

    fn what_does_not_fit_leaves_nothing_behind() {
        let (mut panes, servers) = full();
        let mut pane = panes.pane(0).entry();
        // There is room for the session, but not for the pane.
        pane.session_id = cut("new");
        pane.title = cut("x".repeat(MAX_TITLE));
        let filler = "x".repeat(NAMES - panes.names_used().0 - MAX_TITLE / 2);
        panes.set_title(15, &filler, 0);
        let used = panes.names_used();
        assert!(!panes.add_pane(&pane));
        assert_eq!(panes.names_used(), used);
        panes.set_title(15, "ü15", 0);
        check(&panes, servers, 16);
        panes.set_title(15, &filler, 0);
        pane.session_id = cut("s0");
        assert!(!panes.add_pane(&pane));
        pane.window_id = cut("new");
        assert!(!panes.add_pane(&pane));
        assert_eq!(panes.names_used(), used);
        panes.set_title(15, "ü15", 0);
        // A title is cut instead, and what is missing is of the folder.
        panes.set_title(0, &"x".repeat(NAMES), NAMES);
        let entry = panes.pane(0).entry();
        let title_len = panes.pane(0).title().len();
        assert_eq!((panes.names_used().0, entry.folder_len), (NAMES, title_len));
        assert!(!panes.add_pane(&PaneEntry { title: cut("y"), ..entry }));
        panes.set_title(0, "ü0", 0);
        check(&panes, servers, 16);
    }
}
