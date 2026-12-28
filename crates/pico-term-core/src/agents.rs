//! The list of agents, by what they are doing.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::backend::machine_of;
use crate::config::ServerId;
use crate::events::ProgramStatus;
use crate::i18n::Text;
use crate::key::Key;
use crate::text;
use crate::tree::{PaneEntry, TreePickerState};
use crate::ui::{Logo, Row, Tone, row_after};

/// The color of a pane's title: what the program in it is doing.
pub(crate) fn pane_tone(pane: &PaneEntry) -> Tone {
    status_tone(status_of(pane))
}

const fn status_tone(status: ProgramStatus) -> Tone {
    match status {
        ProgramStatus::Working => Tone::Good,
        ProgramStatus::Blocked => Tone::Warn,
        ProgramStatus::Error => Tone::Bad,
        ProgramStatus::Done => Tone::Session,
        ProgramStatus::Idle => Tone::Text,
        ProgramStatus::Silent => Tone::Group,
    }
}

fn status_of(pane: &PaneEntry) -> ProgramStatus {
    pane.status.unwrap_or(ProgramStatus::Silent)
}

/// The groups from top to bottom: what the user may have to look at comes first.
const GROUPS: [(ProgramStatus, Text); 6] = [
    (ProgramStatus::Blocked, text::AGENTS_WAITING),
    (ProgramStatus::Error, text::NOTICE_ERROR),
    (ProgramStatus::Done, text::NOTICE_DONE),
    (ProgramStatus::Working, text::AGENTS_WORKING),
    (ProgramStatus::Idle, text::AGENTS_IDLE),
    (ProgramStatus::Silent, text::AGENTS_SILENT),
];

fn in_group(panes: &[PaneEntry], group: ProgramStatus) -> impl Iterator<Item = &PaneEntry> {
    panes.iter().filter(move |pane| pane.agent.is_some() && status_of(pane) == group)
}

/// The panes with agents, as they are listed.
fn listed(panes: &[PaneEntry]) -> Vec<&PaneEntry> {
    GROUPS.iter().flat_map(|&(group, _)| in_group(panes, group)).collect()
}

/// Where the pane is: server, session and tab.
fn place(tree: &TreePickerState, pane: &PaneEntry) -> String {
    let machine = machine_of(pane.server_id, &pane.session_id);
    let server = tree.servers.iter().find(|server| server.server_id == pane.server_id);
    let server = server.and_then(|server| server.label.split(" · ").next()).unwrap_or_default();
    let mut place = String::from(if machine.is_empty() { server } else { machine });
    for label in [&pane.session_label, &pane.window_label] {
        if !place.is_empty() && !label.is_empty() {
            place.push_str(" · ");
        }
        place.push_str(label);
    }
    place
}

/// Which agent is selected. That stays the same one when it gets into another group.
#[derive(Default)]
pub(crate) struct AgentList {
    /// Server and block.
    selected: Option<(ServerId, String)>,
    /// Where it was, for when it is gone.
    at: usize,
    /// The first visible row.
    pub(crate) top: usize,
}

impl AgentList {
    fn position(&self, listed: &[&PaneEntry]) -> usize {
        let is_it = |pane: &&PaneEntry| {
            let selected = self.selected.as_ref();
            selected
                .is_some_and(|(server, block)| *server == pane.server_id && *block == pane.block_id)
        };
        listed.iter().position(is_it).unwrap_or_else(|| self.at.min(listed.len().saturating_sub(1)))
    }

    pub(crate) fn selected<'a>(&self, panes: &'a [PaneEntry]) -> Option<&'a PaneEntry> {
        let listed = listed(panes);
        listed.get(self.position(&listed)).copied()
    }

    pub(crate) fn select(&mut self, pane: &PaneEntry) {
        self.selected = Some((pane.server_id, pane.block_id.clone()));
    }

    fn select_at(&mut self, listed: &[&PaneEntry], at: usize) {
        self.at = at;
        if let Some(pane) = listed.get(at) {
            self.select(pane);
        }
    }

    /// Keeps what is shown as selected, so that it still is when the groups change before a key.
    pub(crate) fn settle(&mut self, panes: &[PaneEntry]) {
        let listed = listed(panes);
        self.select_at(&listed, self.position(&listed));
    }

    /// Moves the selection. `visible` is how many rows there are on the screen. Returns whether the
    /// key does that.
    pub(crate) fn handle_key(&mut self, key: Key, panes: &[PaneEntry], visible: usize) -> bool {
        let listed = listed(panes);
        let at = self.position(&listed);
        let last = listed.len().saturating_sub(1);
        // Each has two rows.
        let page = (visible / 2).saturating_sub(1).max(1);
        let to = match key {
            Key::Up => row_after(at, listed.len(), false),
            Key::Down | Key::Tab => row_after(at, listed.len(), true),
            Key::PageUp => at.saturating_sub(page),
            Key::PageDown => (at + page).min(last),
            Key::Home => 0,
            Key::End => last,
            _ => return false,
        };
        self.select_at(&listed, to);
        true
    }

    /// The rows, and which one is selected.
    pub(crate) fn rows<'a>(&self, tree: &'a TreePickerState) -> (Vec<Row<'a>>, Option<usize>) {
        let panes = &tree.ordered_panes;
        let selected = self.selected(panes);
        let mut selected_row = None;
        let mut rows = Vec::new();
        for (group, name) in GROUPS {
            let count = in_group(panes, group).count();
            if count == 0 {
                continue;
            }
            rows.push(Row::new(name).tone(status_tone(group)).badge(format!("{count}"), Tone::Dim));
            for pane in in_group(panes, group) {
                if selected.is_some_and(|selected| core::ptr::eq(selected, pane)) {
                    selected_row = Some(rows.len());
                }
                let key = tree.hotkey_for_pane(pane.server_id, &pane.block_id);
                let key = key.map_or_else(String::new, |key| format!("F{key}"));
                let (name, folder) = pane.name_and_folder();
                rows.push(Row {
                    logo: Some(Logo::of_pane(pane.agent)),
                    ..Row::new(name).tone(pane_tone(pane)).detail(folder).badge(key, Tone::Good)
                });
                // In line with the title, which comes after the logo.
                let place = format!("   {}", place(tree, pane));
                rows.push(Row { continues: true, ..Row::new(place).tone(Tone::Dim) });
            }
        }
        if rows.is_empty() {
            rows.push(Row::new(text::NO_AGENTS).tone(Tone::Dim));
        }
        (rows, selected_row)
    }
}
