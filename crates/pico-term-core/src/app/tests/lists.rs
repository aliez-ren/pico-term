//! The list of panes and that of agents.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use pico_term_vt::{Rgb, Test, test_list};

use crate::agents::pane_tone;
use crate::app::pages::Page;
use crate::app::servers::REFRESH_PAUSE_US;
use crate::app::{AppMode, HalServerInfo, LEAVE_US, NOTICE_US, PlatformHal};
use crate::config::{RexServerProfile, ServerId};
use crate::events::{ProgramStatus, RexNotification, StatusChange};
use crate::fixed::cut;
use crate::font::FontSize;
use crate::ime::InputMethod;
use crate::key::Key;
use crate::selftest::Board;
use crate::theme::Theme;
use crate::tree::{MAX_PANES, PaneRef, PickerRowKind, RowId, ServerConnState};
use crate::ui::{Row, Tone};
use crate::{text, words};

use super::fakes::{ANSWER_US, BlobHal, REX, blob, herdr_line, test_hal};
use super::herdr::history_top;
use super::{
    TestApp, block_on, draw_all, herdr_pane, methods, open_block, open_from_list, press, row_text,
    settle, test_app,
};

pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
    panes_are_opened_closed_and_found,
    function_keys_tag_and_switch_panes,
    nobody_has_to_wait_for_a_server,
    sessions_are_closed_after_a_question,
    panes_show_what_programs_do,
    agents_are_listed_by_what_they_do,
    settings_switch_the_font,
    panes_get_the_theme_when_they_open,
    themes_are_shown_before_they_are_chosen,
    only_so_many_panes_are_listed,
];

fn only_so_many_panes_are_listed(board: &Board) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    let other = ServerId::of("10.0.0.7|me|");
    hal.saved.servers.push(RexServerProfile::default()).unwrap();
    hal.rex.tabs = (0..40).map(|tab| format!("t{tab}")).collect();
    hal.servers = [REX, other]
        .map(|id| HalServerInfo {
            server_id: id,
            label: cut("Mac"),
            config_idx: Some(0),
            state: ServerConnState::Connected,
        })
        .to_vec();
    app.init(&mut hal);
    settle(&mut app, &mut hal);
    let hidden = |app: &TestApp| app.tree.servers.iter().map(|srv| srv.hidden).collect::<Vec<_>>();
    let badges = |app: &TestApp| {
        let rows = app.tree.rows().filter(|row| row.depth == 0);
        rows.map(|row| row.badge.to_string()).collect::<Vec<_>>()
    };
    assert_eq!(app.tree.panes().count(), MAX_PANES);
    assert_eq!(hidden(&app).iter().sum::<usize>(), 80 - MAX_PANES);
    assert!(badges(&app).iter().any(|badge| *badge == *text::not_shown(80 - MAX_PANES)));

    // A pane that is made now is one more.
    let mut pane = app.tree.panes().next().unwrap().entry();
    pane.block_id = cut("new");
    app.tree.insert_pane(&pane);
    assert_eq!(app.tree.panes().count(), MAX_PANES);
    assert_eq!(hidden(&app).iter().sum::<usize>(), 81 - MAX_PANES);

    // When a server is gone, the other one has all of its own.
    hal.servers[0].state = ServerConnState::Disconnected;
    settle(&mut app, &mut hal);
    assert_eq!((app.tree.panes().count(), hidden(&app)[1]), (40, 0));
    assert_eq!(badges(&app)[1], "");
}

fn function_keys_tag_and_switch_panes(board: &Board) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    hal.saved.servers.push(RexServerProfile::default()).unwrap();
    hal.rex.tabs = alloc::vec![String::from("one"), String::from("two"), String::from("three")];
    hal.servers = alloc::vec![HalServerInfo {
        server_id: REX,
        label: cut("Mac"),
        config_idx: Some(0),
        state: ServerConnState::Connected,
    }];
    app.init(&mut hal);
    settle(&mut app, &mut hal);
    let toast = |app: &TestApp| app.toast.as_ref().unwrap().0.clone();
    let badge = |app: &TestApp| app.tree.selected_row().unwrap().badge.to_string();

    // In the list, they only tag, and only panes.
    press(&mut app, &mut hal, [Key::Home, Key::F(6)]);
    assert_eq!((toast(&app), hal.saved.tags.len()), (text::SELECT_TO_TAG.into(), 0));
    for (block, key) in [("three", 6), ("one", 10)] {
        let pane = app.tree.find_pane(REX, block).unwrap().entry();
        app.tree.select_pane(&pane);
        press(&mut app, &mut hal, [Key::F(key)]);
        assert_eq!(
            (toast(&app), badge(&app)),
            (words!("F{key} is now {block}"), format!("F{key}"))
        );
    }
    press(&mut app, &mut hal, [3, 4, 5].map(Key::F));
    assert_eq!((open_block(&app), badge(&app).as_str()), (None, "F10"));

    // In a pane, they switch to what has the tag.
    open_from_list(&mut app, &mut hal, "two");
    for (key, block) in [(6, "three"), (10, "one"), (7, "one")] {
        press(&mut app, &mut hal, [Key::F(key)]);
        assert_eq!(open_block(&app), Some(block));
    }
    assert_eq!(toast(&app), "There is no pane for F7");

    // The ones before and after, all around.
    for (key, block) in [(3, "three"), (3, "two"), (4, "three"), (4, "one")] {
        press(&mut app, &mut hal, [Key::F(key)]);
        assert_eq!(open_block(&app), Some(block));
    }
    // `F5` goes to the one before, and the program does not get it.
    press(&mut app, &mut hal, [Key::F(5)]);
    assert_eq!(open_block(&app), Some("three"));
    assert_eq!(hal.typed, "");

    // Tags are still there after a start. The same key again takes one away.
    press(&mut app, &mut hal, [Key::F(1)]);
    app = test_app();
    app.init(&mut hal);
    settle(&mut app, &mut hal);
    assert_eq!(app.tree.pane_for_hotkey(6).unwrap().block_id(), "three");
    let pane = app.tree.find_pane(REX, "one").unwrap().entry();
    app.tree.select_pane(&pane);
    press(&mut app, &mut hal, [Key::F(10)]);
    assert_eq!((toast(&app).as_str(), badge(&app).as_str()), ("F10 is free again", ""));
    assert_eq!(hal.saved.tags.len(), 1);

    // Alone, there is none before or after.
    hal.rex.tabs = alloc::vec![String::from("one")];
    app.read_all_again();
    settle(&mut app, &mut hal);
    open_from_list(&mut app, &mut hal, "one");
    press(&mut app, &mut hal, [Key::F(4)]);
    assert_eq!((open_block(&app), toast(&app)), (Some("one"), text::NO_OTHER_PANE.into()));
}

/// One that does not answer any more.
fn nobody_has_to_wait_for_a_server(board: &Board) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    hal.saved.servers.push(RexServerProfile::default()).unwrap();
    hal.rex.tabs = alloc::vec![String::from("one"), String::from("two")];
    hal.servers = alloc::vec![HalServerInfo {
        server_id: REX,
        label: cut("Mac"),
        config_idx: Some(0),
        state: ServerConnState::Connected,
    }];
    app.init(&mut hal);
    settle(&mut app, &mut hal);
    let toast = |app: &TestApp| app.toast.as_ref().map(|toast| toast.0.clone());
    let select = |app: &mut TestApp| {
        let pane = app.tree.find_pane(REX, "two").unwrap().entry();
        app.tree.select_pane(&pane);
    };

    // The user can go back to the list, and what was typed for the pane does nothing there.
    for (key, shows_agents) in [(Key::Esc, false), (Key::F(1), false), (Key::F(2), true)] {
        app.shows_agents = false;
        select(&mut app);
        hal.hangs = true;
        let start = hal.now_us();
        press(&mut app, &mut hal, [Key::Enter, Key::Char('x'), Key::Enter, key, Key::Home]);
        assert_eq!((open_block(&app), app.shows_agents, toast(&app)), (None, shows_agents, None));
        assert!(app.closing.is_none() && hal.keys.is_empty());
        // The keys after that are for the list.
        assert_eq!(app.tree.selected == 0, !shows_agents);
        assert!(hal.now_us() - start < 100_000, "{key:?}");
        hal.hangs = false;
    }
    app.shows_agents = false;
    assert_eq!(hal.rex.opened, 0);

    // Without that, the pane gets the keys, or the user hears that it does not open.
    select(&mut app);
    press(&mut app, &mut hal, [Key::Enter, Key::Char('l'), Key::Char('s')]);
    draw_all(&mut app, &mut hal);
    assert_eq!((open_block(&app), &*hal.typed), (Some("two"), "ls"));
    press(&mut app, &mut hal, [Key::F(1)]);
    hal.hangs = true;
    press(&mut app, &mut hal, [Key::Enter]);
    assert_eq!((open_block(&app), toast(&app)), (None, Some(text::could_not_open("two"))));

    // Nor does it take long to leave a pane, even with something that was typed there.
    hal.hangs = false;
    for keys in [&[Key::F(1)][..], &[Key::Char('y'), Key::F(1)]] {
        press(&mut app, &mut hal, [Key::Enter]);
        assert_eq!(open_block(&app), Some("two"));
        hal.hangs = true;
        press(&mut app, &mut hal, [Key::Char('x')]);
        let start = hal.now_us();
        press(&mut app, &mut hal, keys.iter().copied());
        assert_eq!(open_block(&app), None);
        assert!(hal.now_us() - start < 2 * LEAVE_US);
        hal.hangs = false;
    }
    assert_eq!(toast(&app), Some(words!("two: {}", text::LOST_CONNECTION)));

    // The list stays as it was until all of the new one is there.
    settle(&mut app, &mut hal);
    hal.rex.tabs.push(String::from("three"));
    app.read_all_again();
    hal.display.clock_us += REFRESH_PAUSE_US;
    press(&mut app, &mut hal, []);
    let mut steps = 0;
    while app.reading.is_some() {
        assert_eq!(app.tree.panes().count(), 2);
        press(&mut app, &mut hal, []);
        steps += 1;
    }
    // One for each question.
    assert_eq!((app.tree.panes().count(), steps), (3, 2 + 2 * 3 + 1));
    // It can be used meanwhile, and a pane that opens needs the memory of what was read so far.
    app.read_all_again();
    hal.display.clock_us += REFRESH_PAUSE_US;
    hal.hangs = true;
    let start = hal.now_us();
    press(&mut app, &mut hal, []);
    for selected in [0, 1, 2] {
        press(&mut app, &mut hal, [if selected == 0 { Key::Home } else { Key::Down }]);
        assert_eq!((app.reading.is_some(), app.tree.selected), (true, selected));
    }
    assert!(hal.now_us() - start < 200_000);
    hal.hangs = false;
    open_from_list(&mut app, &mut hal, "three");
    assert!(app.reading.is_none());
    press(&mut app, &mut hal, [Key::F(1)]);
    settle(&mut app, &mut hal);
    assert_eq!(app.tree.panes().count(), 3);
}

#[expect(clippy::too_many_lines, reason = "one story, from the first pane to the last")]
fn panes_are_opened_closed_and_found(board: &Board) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    hal.saved.servers.push(RexServerProfile::default()).unwrap();
    hal.rex.tabs = alloc::vec![String::from("one"), String::from("two"), String::from("three")];
    hal.servers = alloc::vec![HalServerInfo {
        server_id: REX,
        label: cut("Mac"),
        config_idx: Some(0),
        state: ServerConnState::Connecting,
    }];
    app.init(&mut hal);
    settle(&mut app, &mut hal);
    assert_eq!(app.tree.row_count(), 1);
    hal.servers[0].state = ServerConnState::Connected;
    settle(&mut app, &mut hal);
    assert_eq!(app.tree.panes().count(), 3);

    // `F1` goes back and forth between the list and the last pane.
    open_from_list(&mut app, &mut hal, "two");
    press(&mut app, &mut hal, [Key::F(1)]);
    assert_eq!(app.tree.selected_row().unwrap().label, "two");
    press(&mut app, &mut hal, [Key::F(1)]);
    assert_eq!(open_block(&app), Some("two"));
    // `F5` does between two panes, unless there is something new.
    press(&mut app, &mut hal, [Key::F(4)]);
    for block in ["two", "three", "two"] {
        press(&mut app, &mut hal, [Key::F(5)]);
        assert_eq!(open_block(&app), Some(block));
    }
    let news = |block: &str| RexNotification {
        server_id: REX,
        session_id: cut("s"),
        block_id: cut(block),
        summary: cut("Done"),
    };
    hal.news = [news("one"), news("two"), news("one")].into();
    press(&mut app, &mut hal, []);
    assert_eq!((app.notice.as_ref().unwrap().0.block_id.as_str(), hal.chimes), ("one", 1));
    press(&mut app, &mut hal, [Key::F(5)]);
    assert_eq!((open_block(&app), &app.notice), (Some("one"), &None));
    // It is only said for a while.
    hal.news = [news("two")].into();
    press(&mut app, &mut hal, []);
    assert!(app.notice.is_some());
    hal.display.clock_us += NOTICE_US;
    press(&mut app, &mut hal, []);
    assert_eq!(app.notice, None);

    // Finding shows only what matches, and the keys are letters.
    press(&mut app, &mut hal, [Key::F(1)]);
    press(&mut app, &mut hal, "/ThR".chars().map(Key::Char));
    assert_eq!(app.tree.row_count(), 1);
    press(&mut app, &mut hal, [Key::Enter]);
    assert_eq!((open_block(&app), &app.tree.filter), (Some("three"), &None));

    // The input methods work there, too, and draw only the last line.
    app.ime.set_methods(methods(&[InputMethod::Japanese]));
    press(&mut app, &mut hal, [Key::F(1), Key::Char('/'), Key::Ctrl(' ')]);
    // The list is read again after a pane was open.
    settle(&mut app, &mut hal);
    for key in "neko ".chars().map(Key::Char) {
        let before = hal.display.strips;
        press(&mut app, &mut hal, [key]);
        assert_eq!(hal.display.strips - before, 1);
    }
    assert_eq!((app.tree.filter.as_deref(), app.tree.row_count()), (Some(""), 3));
    press(&mut app, &mut hal, [Key::Enter]);
    assert_eq!((app.tree.filter.as_deref(), app.tree.row_count()), (Some("猫"), 0));
    // `Esc` drops what is being written first, then what to find.
    press(&mut app, &mut hal, [Key::Char('a'), Key::Esc]);
    assert_eq!((app.tree.filter.as_deref(), app.ime.is_composing()), (Some("猫"), false));
    press(&mut app, &mut hal, [Key::Esc]);
    assert_eq!(app.tree.filter, None);
    // Elsewhere in the list, keys are commands.
    press(&mut app, &mut hal, "/one".chars().map(Key::Char));
    assert!(app.ime.is_composing());
    press(&mut app, &mut hal, [Key::Esc, Key::Esc, Key::Char('/'), Key::Ctrl(' ')]);
    assert_eq!(app.ime.method(), None);
    press(&mut app, &mut hal, [Key::Esc]);
    open_from_list(&mut app, &mut hal, "three");

    // Closing needs an answer.
    press(&mut app, &mut hal, [Key::F(1), Key::Char('x'), Key::Esc]);
    assert_eq!(hal.rex.tabs.len(), 3);
    press(&mut app, &mut hal, [Key::Char('x'), Key::Enter]);
    assert_eq!(hal.rex.tabs, ["one", "two"]);
    assert_eq!(app.tree.selected_row().unwrap().label, "two");

    // A new pane comes into the tab of the selected one.
    press(&mut app, &mut hal, [Key::Char('n')]);
    assert_eq!(open_block(&app), Some("split"));
    press(&mut app, &mut hal, [Key::F(1)]);
    for _ in 0..2 {
        assert_eq!(app.tree.find_pane(REX, "split").unwrap().window_id(), "w-two");
        assert_eq!(app.tree.selected_row().unwrap().label, "split");
        settle(&mut app, &mut hal);
    }
    press(&mut app, &mut hal, [Key::Char('x'), Key::Enter]);
    assert_eq!((hal.rex.splits.len(), hal.rex.tabs.len()), (0, 2));

    // A new tab comes into the session of the selected one.
    press(&mut app, &mut hal, [Key::Left]);
    assert!(app.tree.selected_row().unwrap().is_real_session());
    press(&mut app, &mut hal, [Key::Char('n')]);
    assert_eq!(open_block(&app), Some("new"));
    press(&mut app, &mut hal, [Key::F(1)]);
    settle(&mut app, &mut hal);
    assert_eq!(app.tree.panes().count(), 3);

    // A pane comes back by itself after the network does.
    open_from_list(&mut app, &mut hal, "one");
    hal.network_lost = true;
    assert!(!block_on(app.step(&mut hal)));
    block_on(app.shutdown(&mut hal));
    hal.network_lost = false;
    app.init(&mut hal);
    settle(&mut app, &mut hal);
    assert_eq!(open_block(&app), Some("one"));

    hal.servers[0].state = ServerConnState::Error(cut("refused"));
    press(&mut app, &mut hal, [Key::F(1)]);
    assert_eq!(app.toast.as_ref().unwrap().0, "Mac: refused");
    assert_eq!(app.tree.row_count(), 1);

    // Nothing new can be made on it, and `C` does nothing.
    press(&mut app, &mut hal, [Key::Home, Key::Char('c')]);
    assert!(matches!(app.mode, AppMode::Picker));
    press(&mut app, &mut hal, [Key::Char('n')]);
    assert!(matches!(app.mode, AppMode::Picker));
    assert_eq!(app.toast.as_ref().unwrap().0, "Not connected");
    assert_eq!(app.tree.selected, 0);
}

fn sessions_are_closed_after_a_question(board: &Board) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    hal.saved.servers.push(RexServerProfile::default()).unwrap();
    hal.rex.tabs = alloc::vec![String::from("one"), String::from("two")];
    hal.rex.others = alloc::vec!["empty", "last"];
    hal.servers = alloc::vec![HalServerInfo {
        server_id: REX,
        label: cut("Mac"),
        config_idx: Some(0),
        state: ServerConnState::Connected,
    }];
    app.init(&mut hal);
    settle(&mut app, &mut hal);
    let selected = |app: &TestApp| app.tree.selected_row().unwrap().label.to_string();

    // A server is nothing to close.
    press(&mut app, &mut hal, [Key::Home, Key::Char('x')]);
    assert!(app.closing.is_none());

    press(&mut app, &mut hal, [Key::Down, Key::Char('x'), Key::Esc]);
    assert_eq!(hal.rex.closed, [""; 0]);
    press(&mut app, &mut hal, [Key::Char('x'), Key::Enter]);
    assert_eq!(hal.rex.closed, ["s"]);
    assert_eq!(app.tree.panes().count(), 0);
    // The next one takes its place, then the one above, then the server.
    assert_eq!(selected(&app), "empty");
    press(&mut app, &mut hal, [Key::End, Key::Char('x'), Key::Enter]);
    assert_eq!(hal.rex.closed, ["s", "last"]);
    assert_eq!(selected(&app), "empty");
    // `N` makes the first one in what is empty. This server refuses.
    press(&mut app, &mut hal, [Key::Char('n')]);
    assert_eq!(app.toast.as_ref().unwrap().0, "Could not start a new tab");
    press(&mut app, &mut hal, [Key::Char('x'), Key::Enter]);
    assert_eq!(selected(&app), "Mac");
    press(&mut app, &mut hal, [Key::Char('n')]);
    assert_eq!(app.toast.as_ref().unwrap().0, "Could not start a new session");
    settle(&mut app, &mut hal);
    assert_eq!((app.tree.row_count(), &*app.tree.row(0).unwrap().badge), (1, "No sessions"));
}

/// Whether there is an agent, and the color of the title.
type Look = (bool, Tone);

pub(super) const SHELL: Look = (false, Tone::Group);

pub(super) fn look(pane: PaneRef<'_>) -> Look {
    (pane.agent().is_some(), pane_tone(pane))
}

pub(super) fn looks(app: &TestApp) -> Vec<Look> {
    app.tree.panes().map(look).collect()
}

fn panes_show_what_programs_do(board: &Board) {
    const WORKING: Look = (true, Tone::Good);
    const WAITING: Look = (true, Tone::Warn);
    const RESTING: Look = (true, Tone::Text);
    let mut hal = test_hal(blob(board, [""]));
    hal.saved.servers.push(RexServerProfile::default()).unwrap();
    hal.rex.tabs = ["one", "two", "three"].map(String::from).into();
    hal.rex.agents = alloc::vec![("one", "blocked"), ("two", "working")];
    hal.servers = alloc::vec![HalServerInfo {
        server_id: REX,
        label: cut("Mac"),
        config_idx: Some(0),
        state: ServerConnState::Connected,
    }];
    let mut app = test_app();
    app.init(&mut hal);
    settle(&mut app, &mut hal);
    assert_eq!(looks(&app), [WAITING, WORKING, SHELL]);
    assert_eq!(hal.rex.asked, 3);

    // Events keep it up to date, also in the rows and when the list is read again.
    let change = |block: &str, status| StatusChange { pane: RowId::new(REX, block), status };
    hal.statuses = [
        change("one", ProgramStatus::Error),
        change("two", ProgramStatus::Done),
        // Not an agent.
        change("three", ProgramStatus::Working),
        // Not a pane.
        change("gone", ProgramStatus::Working),
    ]
    .into();
    press(&mut app, &mut hal, []);
    let want = [(true, Tone::Bad), (true, Tone::Session), (false, Tone::Good)];
    assert_eq!(looks(&app), want);
    let in_rows = app.tree.rows().filter_map(|row| match row.kind {
        PickerRowKind::Pane(pane) => Some(look(pane)),
        _ => None,
    });
    assert!(in_rows.eq(want));
    app.read_all_again();
    settle(&mut app, &mut hal);
    assert_eq!((looks(&app), hal.rex.asked), (want.to_vec(), 3));

    // A new pane is asked, and all of them are after the server was away.
    hal.rex.tabs.push(String::from("four"));
    hal.rex.agents.push(("four", "working"));
    app.read_all_again();
    settle(&mut app, &mut hal);
    assert_eq!((looks(&app)[3], hal.rex.asked), (WORKING, 4));
    hal.servers[0].state = ServerConnState::Disconnected;
    settle(&mut app, &mut hal);
    hal.servers[0].state = ServerConnState::Connected;
    settle(&mut app, &mut hal);
    assert_eq!(looks(&app), [WAITING, WORKING, SHELL, WORKING]);
    assert_eq!(hal.rex.asked, 8);

    // `F5` goes round those that wait, and only then to the pane before.
    hal.statuses =
        [change("two", ProgramStatus::Idle), change("four", ProgramStatus::Blocked)].into();
    press(&mut app, &mut hal, []);
    assert_eq!(looks(&app), [WAITING, RESTING, SHELL, WAITING]);
    open_from_list(&mut app, &mut hal, "two");
    for block in ["four", "one", "four"] {
        press(&mut app, &mut hal, [Key::F(5)]);
        assert_eq!(open_block(&app), Some(block));
    }
    hal.statuses = [change("one", ProgramStatus::Silent)].into();
    press(&mut app, &mut hal, [Key::F(1)]);
    assert_eq!(looks(&app)[0], (true, Tone::Group));
    open_from_list(&mut app, &mut hal, "two");
    for block in ["four", "two"] {
        press(&mut app, &mut hal, [Key::F(5)]);
        assert_eq!(open_block(&app), Some(block));
    }
}

/// The color, label and badge.
type AgentRow = (Tone, String, String);

fn all_agent_rows(app: &TestApp) -> (Vec<Row<'_>>, Option<usize>) {
    let mut rows = Vec::new();
    let selected = app.agents.rows(&app.tree, &mut |row| rows.push(row));
    (rows, selected)
}

/// The rows without the second lines, and which one is selected.
fn agent_rows(app: &TestApp) -> (Vec<AgentRow>, Option<usize>) {
    let (rows, selected) = all_agent_rows(app);
    let selected = selected.map(|at| rows[..at].iter().filter(|row| !row.continues).count());
    let rows = rows.iter().filter(|row| !row.continues);
    let row = |row: &Row<'_>| (row.tone, row.label.to_string(), row.badge.to_string());
    (rows.map(row).collect(), selected)
}

fn agents_are_listed_by_what_they_do(board: &Board) {
    let mut hal = test_hal(blob(board, [""]));
    hal.saved.servers.push(RexServerProfile::default()).unwrap();
    hal.rex.tabs = ["one", "two", "three", "four"].map(String::from).into();
    hal.servers = alloc::vec![HalServerInfo {
        server_id: REX,
        label: cut("Mac · 10.0.0.6"),
        config_idx: Some(0),
        state: ServerConnState::Connected,
    }];
    let mut app = test_app();
    app.init(&mut hal);
    settle(&mut app, &mut hal);
    press(&mut app, &mut hal, [Key::F(2), Key::Down, Key::Enter, Key::Char('x'), Key::F(6)]);
    assert_eq!(
        agent_rows(&app),
        (alloc::vec![(Tone::Dim, "No agent is running".into(), String::new())], None)
    );
    assert_eq!(app.toast.as_ref().unwrap().0, text::SELECT_TO_TAG.get());

    let change = |block: &str, status| StatusChange { pane: RowId::new(REX, block), status };
    hal.rex.agents = alloc::vec![("one", "working"), ("two", "blocked"), ("four", "working")];
    hal.statuses = [
        change("one", ProgramStatus::Working),
        change("two", ProgramStatus::Blocked),
        change("four", ProgramStatus::Working),
    ]
    .into();
    app.read_all_again();
    settle(&mut app, &mut hal);
    let row = |tone, label: &str, badge: &str| (tone, label.into(), badge.into());
    let want = alloc::vec![
        row(Tone::Warn, "Waiting for you", "1"),
        row(Tone::Warn, "two", ""),
        row(Tone::Good, "Working", "2"),
        row(Tone::Good, "one", ""),
        row(Tone::Good, "four", ""),
    ];
    assert_eq!(agent_rows(&app), (want, Some(1)));
    let (rows, _) = all_agent_rows(&app);
    assert_eq!((rows[2].continues, rows[2].label.trim()), (true, "Mac · work · two"));

    // The selection goes along into another group.
    press(&mut app, &mut hal, [Key::Down, Key::F(8)]);
    hal.statuses =
        [change("one", ProgramStatus::Idle), change("two", ProgramStatus::Silent)].into();
    press(&mut app, &mut hal, []);
    let want = alloc::vec![
        row(Tone::Good, "Working", "1"),
        row(Tone::Good, "four", ""),
        row(Tone::Text, "Idle", "1"),
        row(Tone::Text, "one", "F8"),
        row(Tone::Group, "Unknown", "1"),
        row(Tone::Group, "two", ""),
    ];
    assert_eq!(agent_rows(&app), (want, Some(3)));
    assert_eq!(app.tree.pane_for_hotkey(8).unwrap().block_id(), "one");

    // The first one comes after the last. `F2` goes back and forth, as `F1` does.
    press(&mut app, &mut hal, [Key::Down, Key::Down, Key::Enter]);
    assert_eq!(open_block(&app), Some("four"));
    press(&mut app, &mut hal, [Key::F(2)]);
    assert_eq!((open_block(&app), agent_rows(&app).1, hal.typed.as_str()), (None, Some(1), ""));
    press(&mut app, &mut hal, [Key::F(2)]);
    assert_eq!(open_block(&app), Some("four"));
    press(&mut app, &mut hal, [Key::F(1)]);
    assert!(!app.shows_agents && app.tree.selected_row().unwrap().label == "four");

    // What is closed is the agent, not what is selected in the tree.
    press(&mut app, &mut hal, [Key::Home, Key::F(2), Key::End, Key::Char('x'), Key::Enter]);
    assert_eq!(hal.rex.tabs, ["one", "three", "four"]);
    assert_eq!(agent_rows(&app).1, Some(3));
    press(&mut app, &mut hal, [Key::Esc]);
    assert!(!app.shows_agents);
}

/// Nothing is sent when it is switched, so that takes no time, also if no server answers.
fn panes_get_the_theme_when_they_open(board: &Board) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    hal.rex.tabs = ["b1", "b2"].map(String::from).to_vec();
    hal.herdr.terminals = r#"{"terminals":[]}"#;
    hal.saved.servers.push(RexServerProfile::default()).unwrap();
    hal.servers.push(HalServerInfo {
        server_id: REX,
        label: cut("Mac"),
        config_idx: Some(0),
        state: ServerConnState::Connected,
    });
    app.init(&mut hal);
    settle(&mut app, &mut hal);
    for (keys, theme, background) in [
        (
            &[Key::Char('s'), Key::Enter, Key::Down, Key::Enter, Key::Esc][..],
            "Pico Light",
            "#f8fafc",
        ),
        (&[Key::Char('s'), Key::Enter, Key::Up, Key::Enter, Key::Esc], "Pico Dark", "#0e1118"),
    ] {
        let before = hal.display.clock_us;
        hal.hangs = true;
        for &key in keys {
            press(&mut app, &mut hal, [key]);
        }
        assert_eq!(hal.saved.theme.name, theme);
        assert_eq!(*app.renderer.theme(), hal.saved.theme.colors);
        assert!(hal.display.clock_us - before < ANSWER_US);
        assert_eq!(hal.rex.backgrounds, [""; 0]);
        hal.hangs = false;
        settle(&mut app, &mut hal);

        // Only the one that opens.
        open_from_list(&mut app, &mut hal, "b2");
        assert_eq!(core::mem::take(&mut hal.rex.backgrounds), [background]);
        press(&mut app, &mut hal, [Key::F(1)]);
        block_on(app.open_pane(&mut hal, herdr_pane())).unwrap();
        assert_eq!(hal.herdr.attached.pop().unwrap()["display"]["bg"], background);
        press(&mut app, &mut hal, [Key::F(1)]);
        assert!(matches!(app.mode, AppMode::Picker));
    }
}

fn themes_are_shown_before_they_are_chosen(board: &Board) {
    /// A page that opens gets the next key only in the next step.
    fn press_each(app: &mut TestApp, hal: &mut BlobHal, keys: &[Key]) {
        for &key in keys {
            press(app, hal, [key]);
        }
    }
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    let ours = hal.saved.theme.clone();
    hal.themes = [
        ("Mine", "background = #102030\nforeground = #ffffff\n"),
        ("Notes.txt", "Nothing about colors\n"),
        ("Nord", "background = #010203\nforeground = #ffffff\n"),
    ]
    .to_vec();
    let background = |app: &TestApp| app.renderer.theme().background;
    let rgb = |r, g, b| Rgb { r, g, b };

    // `Notes.txt` is the last one, and no theme.
    press_each(&mut app, &mut hal, &[Key::Char('s'), Key::Enter, Key::End, Key::Enter]);
    assert_eq!((app.renderer.theme(), &hal.saved.theme, hal.saves), (&ours.colors, &ours, 0));
    // The one before it shows at once, and is gone again without `Enter`.
    press_each(&mut app, &mut hal, &[Key::Up]);
    assert_eq!((background(&app), &hal.saved.theme), (rgb(0x10, 0x20, 0x30), &ours));
    press_each(&mut app, &mut hal, &[Key::Esc]);
    assert!(matches!(app.page(), Some(Page::Settings(_))));
    assert_eq!((app.renderer.theme(), hal.saves), (&ours.colors, 0));

    press_each(&mut app, &mut hal, &[Key::Enter, Key::End, Key::Up, Key::Enter]);
    assert!(matches!(app.page(), Some(Page::Settings(_))));
    assert_eq!((hal.saved.theme.name.as_str(), hal.saves), ("Mine", 1));
    assert_eq!(hal.saved.theme.colors.background, rgb(0x10, 0x20, 0x30));
    // It is the one that is selected when the page opens again.
    press_each(&mut app, &mut hal, &[Key::Enter, Key::Down, Key::Up, Key::F(1)]);
    assert_eq!(*app.renderer.theme(), hal.saved.theme.colors);

    // A file on the card takes the place of one that is built in.
    hal.saved.theme = Theme::named(cut("Monokai Pro"));
    while hal.saved.theme.name != "Nord" {
        press_each(
            &mut app,
            &mut hal,
            &[Key::Char('s'), Key::Enter, Key::Down, Key::Enter, Key::Esc],
        );
    }
    assert_eq!(background(&app), rgb(1, 2, 3));
}

fn settings_switch_the_font(board: &Board) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    for (font, size, cell) in
        [(FontSize::Px10, (64_u16, 31_u16), [5, 10]), (FontSize::Px8, (80, 39), [4, 8])]
    {
        app.mode = AppMode::Picker;
        for key in [Key::Char('s'), Key::Down] {
            press(&mut app, &mut hal, [key]);
        }
        let before = hal.display.strips;
        press(&mut app, &mut hal, [Key::Enter]);
        assert_eq!(app.renderer.font(), font);
        assert_eq!(hal.saved.font, font);
        assert_eq!(hal.display.strips - before, font.screen_rows());

        block_on(app.open_pane(&mut hal, herdr_pane())).unwrap();
        let attached = hal.herdr.attached.pop().unwrap();
        assert_eq!((&attached["cols"], &attached["rows"]), (&size.0.into(), &size.1.into()));
        assert_eq!(attached["display"]["cell"], serde_json::json!(cell));
        hal.output.push_back(b"\x1b[999;999Hx\x1b[?9001l".to_vec());
        assert!(block_on(app.step(&mut hal)));
        assert_eq!(row_text(&app, size.1 - 1).len(), usize::from(size.0));

        // History pages are as long as the screen.
        for i in 0..100 {
            hal.output.push_back(format!("\r\n{}", herdr_line(i)).into_bytes());
            assert!(block_on(app.step(&mut hal)));
        }
        hal.keys.push_back(Key::PageUp);
        let before = hal.display.strips;
        assert!(block_on(app.step(&mut hal)));
        assert_eq!(hal.display.strips - before, font.screen_rows());
        let above_live = usize::from(size.1) + font.page_step();
        assert_eq!(history_top(&app, &mut hal), format!("line {}", 100 - above_live));
    }
}
