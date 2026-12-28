//! The spaces of the Herdr app, which are the sessions of a herdr-core server here.
//!
//! herdr-core itself has only terminals. The app keeps what it makes of them, spaces with tabs and
//! panes, in a document on each machine. This only reads that. The labels `herdr.space` and
//! `herdr.tab` ask the app to give a terminal a place, and it drops those that were killed, so
//! there is no need to write it. Until the app does, the terminals are listed as it will have them.

use alloc::format;
use alloc::string::{String, ToString};

use crate::config::ServerId;
use crate::fixed::{cut, whole};
use crate::json::{Json, Reader, Str, array_at, str_at, string_at};
use crate::panes::{Id, MAX_PANES, NewBlock, PaneRef, Panes, Title};
use crate::text;

/// Name of the document.
pub(crate) const DOCUMENT: &str = "herdr-app";

/// How deep the splits of a tab may be in each other.
const MAX_DEPTH: usize = 32;

/// One of the terminals that the server lists.
#[derive(Clone, Copy)]
pub(crate) struct Terminal<'a>(pub Json<'a>);

impl<'a> Terminal<'a> {
    fn label(self, key: &str) -> Option<Str<'a>> {
        str_at(self.0.get("labels")?, key).filter(|label| !label.is_empty())
    }

    /// What the app calls the space and the tab.
    fn names(self) -> Option<(Title, Title)> {
        let names: Title = cut(self.label("where")?);
        let (space, tab) = names.rsplit_once(" / ")?;
        Some((cut(space), cut(tab)))
    }

    /// What runs in it, as far as the server knows, or `null`.
    pub(crate) fn foreground(self) -> Json<'a> {
        self.0.get("foreground").unwrap_or(Json::NULL)
    }

    /// Where its program is, with `~` for the home folder.
    pub(crate) fn folder(self) -> String {
        let foreground = self.foreground();
        shorten_home(&string_at(if foreground.is_null() { self.0 } else { foreground }, "cwd"))
    }

    /// What the app calls a space without a name, by its first terminal.
    fn space_name(self) -> Title {
        let name = self.names().map_or_else(
            || cut(self.folder().trim_end_matches('/').rsplit('/').next().unwrap_or("")),
            |(space, _)| space,
        );
        if name.is_empty() { cut("shell") } else { name }
    }

    /// The name that someone gave the tab. The others have a number.
    fn tab_name(self) -> Title {
        let name = self.names().map(|(_, tab)| tab);
        name.filter(|name| !name.bytes().all(|byte| byte.is_ascii_digit())).unwrap_or_default()
    }
}

/// `/home/me/src` as `~/src`. Other users' folders look the same, but they are rare.
fn shorten_home(path: &str) -> String {
    let below_home = ["/home/", "/Users/"].into_iter().find_map(|homes| {
        let user = path.strip_prefix(homes)?;
        Some(user.find('/').map_or("", |end| &user[end..]))
    });
    below_home.map_or_else(|| path.to_string(), |rest| format!("~{rest}"))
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

/// The same as [`qualify`]. `None` if it is too long.
fn qualified(machine: &str, id: Str<'_>) -> Option<Id> {
    if machine.is_empty() { whole(id) } else { whole(format_args!("{machine}/{id}")) }
}

/// Adds a terminal to those of its machine that have no place yet, with everything but that. Returns
/// `false` if there is no room.
pub(crate) fn add_unplaced(panes: &mut Panes, server: ServerId, new: &NewBlock<'_>) -> bool {
    let Some(id) = whole::<{ crate::panes::MAX_ID }>(format_args!("{}/", machine(new.id))) else {
        return false;
    };
    let session = panes
        .find_session(server, &id)
        .or_else(|| panes.add_session(server, &id, text::NO_SESSION.get()));
    // These have no tab.
    let tab = session
        .and_then(|session| panes.find_tab(session, "").or_else(|| panes.add_tab(session, "", "")));
    tab.is_some_and(|tab| panes.add_block(tab, new).is_some())
}

/// Puts the terminals of a machine where the app has them.
struct Placing<'a> {
    panes: &'a mut Panes,
    server: ServerId,
    machine: &'a str,
    /// The tab of those that have no place yet.
    unplaced: usize,
    /// What there was no room for.
    hidden: usize,
}

/// A tab in the document, which is only listed if there is something in it.
struct DocTab<'a> {
    session: usize,
    tab: Json<'a>,
    /// Where it is in the list.
    listed: Option<usize>,
}

impl<'a> Placing<'a> {
    /// `None` if the machine has no terminals.
    fn new(panes: &'a mut Panes, server: ServerId, machine: &'a str) -> Option<Self> {
        let session = panes.find_session(server, &session_id(machine, ""))?;
        let unplaced = panes.find_tab(session, "")?;
        Some(Self { panes, server, machine, unplaced, hidden: 0 })
    }

    fn unplaced_session(&self) -> usize {
        self.panes.session_of(self.unplaced)
    }

    /// The session of a space. It is new if there is none yet.
    fn session(&mut self, space: Str<'_>, name: &str) -> Option<usize> {
        let id: Id = whole(format_args!("{}/{space}", self.machine))?;
        let known = self.panes.find_session(self.server, &id);
        known.or_else(|| self.panes.add_session(self.server, &id, name))
    }

    /// The same for a tab.
    fn tab(&mut self, session: usize, id: &str, name: &str) -> Option<usize> {
        let known = self.panes.find_tab(session, id);
        known.or_else(|| self.panes.add_tab(session, id, name))
    }

    fn doc_tab(&mut self, tab: &mut DocTab<'_>) -> Option<usize> {
        if tab.listed.is_none() {
            let id = qualified(self.machine, str_at(tab.tab, "id")?)?;
            let name: Title = str_at(tab.tab, "name").map_or_default(cut);
            tab.listed = self.tab(tab.session, &id, &name);
        }
        tab.listed
    }

    /// Moves the terminals of the panes below `node` to the tab, in the order of the panes. A node is a
    /// pane, or what is split into several.
    fn take_panes(&mut self, node: Json<'_>, depth: usize, tab: &mut DocTab<'_>) {
        let title = str_at(node, "title").filter(|title| !title.is_empty());
        let title: Option<Title> = title.map(cut);
        let content = node.get("content").unwrap_or(Json::NULL);
        // Or something of the app's own, such as a file.
        let content = |key| str_at(content, key).filter(|text| !text.is_empty());
        if let Some(address) = content("terminal") {
            let address = qualified(self.machine, address);
            let is_it = |at: &usize| address.as_deref() == Some(self.panes.pane(*at).block_id());
            // The app did not drop those yet that ended.
            let known = self.panes.blocks_in(self.unplaced).find(is_it);
            if let Some(at) = known
                && let Some(tab) = self.doc_tab(tab)
            {
                if let Some(title) = title {
                    self.panes.set_title(at, &title, 0);
                }
                self.panes.move_block(at, tab);
            }
        } else if let Some(module) = content("mod") {
            let module: Title = cut(module);
            let id = str_at(node, "id").and_then(|id| qualified(self.machine, id));
            let new = NewBlock {
                id: id.as_deref().unwrap_or_default(),
                title: title.as_ref().unwrap_or(&module),
                module: Some(&module),
                ..NewBlock::default()
            };
            let tab = self.doc_tab(tab);
            if tab.and_then(|tab| self.panes.add_block(tab, &new)).is_none() {
                self.hidden += 1;
            }
        }
        if let Some(depth) = depth.checked_sub(1) {
            for child in array_at(node, "children") {
                self.take_panes(child, depth, tab);
            }
        }
    }

    /// The app gives those with a label a place, in the order of their addresses.
    fn take_labeled(&mut self, list: &Reader<'_>) {
        let terminal = |panes: &Panes, at| Terminal(list.json_at(panes.listed_at(at)));
        let mut labeled: heapless::Vec<Id, MAX_PANES> = heapless::Vec::new();
        for at in self.panes.blocks_in(self.unplaced) {
            if terminal(self.panes, at).label("herdr.space").is_some()
                && let Some(address) = whole(self.panes.pane(at).block_id())
            {
                let _ = labeled.push(address);
            }
        }
        labeled.sort_unstable();
        for address in labeled {
            let Some(at) = self.panes.find(self.server, &address) else {
                continue;
            };
            let terminal = terminal(self.panes, at);
            let tab = match terminal.label("herdr.tab") {
                Some(tab) => qualified(self.machine, tab),
                None => whole(window_id(&address)),
            };
            let session = terminal.label("herdr.space").and_then(|space| self.session(space, ""));
            let place = session.zip(tab);
            let place =
                place.and_then(|(session, id)| self.tab(session, &id, &terminal.tab_name()));
            if let Some(tab) = place {
                self.panes.move_block(at, tab);
            }
        }
    }

    /// Names the spaces that nobody gave a name, and leaves out those without a terminal, as there is
    /// nothing to open.
    fn finish(&mut self, list: &Reader<'_>) {
        let mut done = 0;
        loop {
            let session = self.panes.sessions_on(self.server, self.machine).nth(done);
            let Some(session) = session else {
                return;
            };
            let first = self.panes.panes_in(session).next().map(PaneRef::at);
            let Some(first) = first else {
                self.panes.remove_session(session);
                continue;
            };
            if self.panes.session_label(session).is_empty() {
                let terminal = Terminal(list.json_at(self.panes.listed_at(first)));
                self.panes.set_session_label(session, &terminal.space_name());
            }
            done += 1;
        }
    }
}

/// Puts the terminals of a machine where the app has them, which [`add_unplaced`] added. `document` is
/// that of the app, see [`DOCUMENT`]. [`finish`] has to follow. Returns how much there was no room for.
pub(crate) fn place(
    panes: &mut Panes,
    server: ServerId,
    machine: &str,
    document: Json<'_>,
) -> usize {
    let Some(mut placing) = Placing::new(panes, server, machine) else {
        return 0;
    };
    for space in array_at(document, "spaces") {
        // The name is empty if nobody gave it one.
        let name: Title = str_at(space, "name").map_or_default(cut);
        let id = str_at(space, "id").filter(|id| !id.is_empty());
        let session = id.and_then(|id| placing.session(id, &name));
        let Some(session) = session else {
            continue;
        };
        for tab in array_at(space, "tabs") {
            let root = tab.get("root").unwrap_or(Json::NULL);
            placing.take_panes(root, MAX_DEPTH, &mut DocTab { session, tab, listed: None });
        }
    }
    placing.hidden
}

/// Places the terminals that the document does not have by what the server's list says of them. Those that
/// still have no place come last.
pub(crate) fn finish(panes: &mut Panes, server: ServerId, machine: &str, list: &Reader<'_>) {
    let Some(mut placing) = Placing::new(panes, server, machine) else {
        return;
    };
    placing.take_labeled(list);
    let session = placing.unplaced_session();
    placing.panes.move_session_to_end(session);
    placing.finish(list);
}
