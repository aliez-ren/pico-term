//! The list of agents, by what they are doing.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::backend::machine_of;
use crate::events::ProgramStatus;
use crate::i18n::Text;
use crate::key::Key;
use crate::text;
use crate::tree::{PaneRef, RowId, ServerNode, TreePickerState};
use crate::ui::{Logo, Row, Tone, row_after};

/// The color of a pane's title: what the program in it is doing.
pub(crate) fn pane_tone(pane: PaneRef<'_>) -> Tone {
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

fn status_of(pane: PaneRef<'_>) -> ProgramStatus {
    pane.status().unwrap_or(ProgramStatus::Silent)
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

fn in_group(tree: &TreePickerState, group: ProgramStatus) -> impl Iterator<Item = PaneRef<'_>> {
    tree.panes().filter(move |pane| pane.agent().is_some() && status_of(*pane) == group)
}

/// The panes with agents, as they are listed.
fn listed(tree: &TreePickerState) -> impl Iterator<Item = PaneRef<'_>> {
    GROUPS.iter().flat_map(|&(group, _)| in_group(tree, group))
}

/// Where the pane is: server, session and tab.
fn place(tree: &TreePickerState, pane: PaneRef<'_>) -> String {
    let machine = machine_of(pane.server_id(), pane.session_id());
    let server = tree.servers.iter().find(|server| server.server_id == pane.server_id());
    let server = server.map_or("", ServerNode::name);
    let mut place = String::from(if machine.is_empty() { server } else { machine });
    for label in [pane.session_label(), pane.window_label()] {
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
    selected: Option<RowId>,
    /// Where it was, for when it is gone.
    at: usize,
    /// The first visible row.
    pub(crate) top: usize,
}

impl AgentList {
    fn position(&self, tree: &TreePickerState) -> usize {
        let at = listed(tree).position(|pane| Some(pane.id()) == self.selected);
        at.unwrap_or_else(|| self.at.min(listed(tree).count().saturating_sub(1)))
    }

    pub(crate) fn selected<'a>(&self, tree: &'a TreePickerState) -> Option<PaneRef<'a>> {
        listed(tree).nth(self.position(tree))
    }

    pub(crate) const fn select(&mut self, pane: RowId) {
        self.selected = Some(pane);
    }

    fn select_at(&mut self, tree: &TreePickerState, at: usize) {
        self.at = at;
        if let Some(pane) = listed(tree).nth(at) {
            self.select(pane.id());
        }
    }

    /// Keeps what is shown as selected, so that it still is when the groups change before a key.
    pub(crate) fn settle(&mut self, tree: &TreePickerState) {
        self.select_at(tree, self.position(tree));
    }

    /// Moves the selection. `visible` is how many rows there are on the screen. Returns whether the
    /// key does that.
    pub(crate) fn handle_key(&mut self, key: Key, tree: &TreePickerState, visible: usize) -> bool {
        let at = self.position(tree);
        let count = listed(tree).count();
        let last = count.saturating_sub(1);
        // Each has two rows.
        let page = (visible / 2).saturating_sub(1).max(1);
        let to = match key {
            Key::Up => row_after(at, count, false),
            Key::Down | Key::Tab => row_after(at, count, true),
            Key::PageUp => at.saturating_sub(page),
            Key::PageDown => (at + page).min(last),
            Key::Home => 0,
            Key::End => last,
            _ => return false,
        };
        self.select_at(tree, to);
        true
    }

    /// The rows, and which one is selected.
    pub(crate) fn rows<'a>(&self, tree: &'a TreePickerState) -> (Vec<Row<'a>>, Option<usize>) {
        let selected = self.selected(tree).map(PaneRef::at);
        let mut selected_row = None;
        let mut rows = Vec::new();
        for (group, name) in GROUPS {
            let count = in_group(tree, group).count();
            if count == 0 {
                continue;
            }
            rows.push(Row::new(name).tone(status_tone(group)).badge(format!("{count}"), Tone::Dim));
            for pane in in_group(tree, group) {
                if selected == Some(pane.at()) {
                    selected_row = Some(rows.len());
                }
                let key = tree.hotkey_for_pane(pane.server_id(), pane.block_id());
                let key = key.map_or_else(String::new, |key| format!("F{key}"));
                let (name, folder) = pane.name_and_folder();
                rows.push(Row {
                    logo: Some(Logo::of_pane(pane.agent())),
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
