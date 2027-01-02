//! What is different with herdr-core, and that the rest is not.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use pico_term_vt::memory::overflow;
use pico_term_vt::{Terminal, Test, test_list};
use serde_json::Value;

use crate::agent::Agent;
use crate::app::{AppMode, HalServerInfo, SAVE_WORDS_IDLE_US};
use crate::backend;
use crate::config::{RexServerProfile, ServerId, ServerKind};
use crate::events::{RexNotification, SizeChange};
use crate::fixed::{Words, cut};
use crate::font::FontSize;
use crate::ime::InputMethod;
use crate::key::Key;
use crate::scrollback::{MAX_LINE, Scrollback};
use crate::selftest::Board;
use crate::theme::BUILT_IN;
use crate::tree::{New, PaneEntry, PaneRef, RowId, ServerConnState};
use crate::ui::Tone;

use super::fakes::{BlobHal, HERDR, REX, blob, herdr_line, test_hal};
use super::lists::{SHELL, looks};
use super::{
    PAGE_STEP, ROWS, TestApp, block_on, draw_all, herdr_pane, methods, open_block, opened, press,
    row_text, settle, test_app,
};

pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
    herdr_core_terminals_are_listed_as_in_the_herdr_app,
    herdr_core_sessions_are_made_and_closed_as_in_the_herdr_app,
    herdr_core_pane_shows_output_and_takes_input,
    chosen_words_are_saved_after_the_last_key,
    size_is_taken_back_with_a_key,
    panes_are_alike_on_both_kinds_of_servers,
    herdr_core_history_is_that_of_the_terminal,
    herdr_core_pane_fits_the_memory,
];

/// Two machines with spaces, and one that is off: `t3` ended, `t4` got its label elsewhere, and `t5` has none.
fn herdr_hal(board: &Board) -> BlobHal {
    let mut hal = test_hal(blob(board, [""]));
    hal.saved.servers.push(RexServerProfile::default()).unwrap();
    hal.servers = alloc::vec![HalServerInfo {
        server_id: HERDR,
        label: cut("T"),
        config_idx: Some(0),
        state: ServerConnState::Connected,
    }];
    hal.herdr.terminals = r#"{"hidden_finished":2,"machines":[{"name":"rohan","state":"connected"},{"name":"away","state":"unreachable"}],"terminals":[
            {"address":"t1","name":"build","title":"","cwd":"/","state":"live","foreground":null,"labels":{"herdr.space":"sp1","herdr.tab":"tb1","where":"api / 1"}},
            {"address":"t2","name":null,"title":"","cwd":"/","foreground":{"pid":1,"name":"zsh","argv":[],"cwd":"/Users/me/src"},"labels":{"herdr.space":"sp1","herdr.tab":"tb1","where":"api / 1"}},
            {"address":"t4","name":"log","cwd":"/","labels":{"herdr.space":"sp1"}},
            {"address":"t5","name":"test","cwd":"/","labels":{}},
            {"address":"rohan/t1","title":"Fix it","cwd":"/home/me","foreground":{"name":"node","argv":["node","/usr/bin/claude"],"cwd":"/home/me/web"},"status":{"state":"blocked","kind":"question"},"labels":{"herdr.space":"sp1","herdr.tab":"tb1"}},
            {"address":"rohan/t2","name":"serve","cwd":"/","labels":{"herdr.space":"sp2","herdr.tab":"tb2","where":"docs / site"}}
        ]}"#;
    hal.herdr.documents = alloc::vec![
        (
            "",
            r#"{"spaces":[
                    {"id":"sp0","name":"old","folder":"/","tabs":[{"id":"tb0","name":"","root":{"id":"tb0","type":"row","children":[{"id":"p3","type":"block","content":{"terminal":"t3"}}]}}]},
                    {"id":"sp1","name":"api","folder":"/","new":1,"tabs":[{"id":"tb1","name":"","root":{"id":"tb1","type":"row","children":[
                        {"id":"p2","type":"block","content":{"terminal":"t2"},"size":{"weight":2}},
                        {"id":"s1","type":"column","children":[
                            {"id":"p1","type":"block","title":"make","content":{"terminal":"t1"}},
                            {"id":"p4","type":"block","content":{"mod":"files","props":{"a":[1]}}}]}]}}]}]}"#,
        ),
        (
            "rohan",
            r#"{"spaces":[{"id":"sp1","name":"","folder":"/home/me","tabs":[{"id":"tb1","name":"fix","root":{"id":"tb1","type":"row","children":[{"id":"p1","type":"block","content":{"terminal":"t1"}}]}}]}]}"#,
        ),
    ];
    hal
}

/// Depth, label, detail and badge.
type ShownRow<'a> = (u8, Words<'a>, Words<'a>, Words<'a>);

/// Each row but the first, which is the server.
fn rows_below_server(app: &TestApp) -> Vec<ShownRow<'_>> {
    app.tree.rows().skip(1).map(|row| (row.depth, row.label, row.detail, row.badge)).collect()
}

fn herdr_core_terminals_are_listed_as_in_the_herdr_app(board: &Board) {
    let mut hal = herdr_hal(board);
    let mut app = test_app();
    app.init(&mut hal);
    settle(&mut app, &mut hal);
    assert_eq!(
        rows_below_server(&app),
        [
            (1, "api", "", ""),
            (2, "zsh", "~/src", ""),
            (2, "make", "", ""),
            (2, "files", "", "files"),
            (2, "log", "", ""),
            (1, "No session", "", ""),
            (2, "test", "", ""),
            (0, "away", "via T", "Offline"),
            (0, "rohan", "via T", ""),
            (1, "web", "", ""),
            (2, "claude · Fix it", "", ""),
            (1, "docs", "", ""),
            (2, "serve", "", ""),
        ]
        .map(|(depth, label, detail, badge): (_, &str, &str, &str)| {
            (depth, label.into(), detail.into(), badge.into())
        })
    );
    let tabs = app.tree.rows().filter_map(|row| row.tab);
    let tabs: Vec<_> = tabs.map(|tab| (tab.label, tab.goes_on)).collect();
    assert_eq!(tabs, [("", true), ("", false), ("", false), ("fix", false), ("site", false)]);
    let agents = app.tree.panes().map(PaneRef::agent);
    assert!(agents.eq([None, None, None, None, Some(Agent::Claude), None]));
    assert_eq!(looks(&app)[3..5], [SHELL, (true, Tone::Warn)]);
    press(&mut app, &mut hal, "/rohan".chars().map(Key::Char));
    assert_eq!(app.tree.row_count(), 2);
    press(&mut app, &mut hal, [Key::Esc]);
    press(&mut app, &mut hal, "/src".chars().map(Key::Char));
    let found: Vec<_> = app.tree.rows().map(|row| (row.label, row.detail)).collect();
    assert_eq!(found, [("zsh".into(), "~/src  api".into())]);

    // Without the documents, the labels still have the spaces.
    hal.herdr.documents.clear();
    press(&mut app, &mut hal, [Key::Esc]);
    app.read_all_again();
    settle(&mut app, &mut hal);
    let all = app.tree.all();
    let on = |machine| all.sessions_on(HERDR, machine);
    let sessions = on("").chain(on("rohan"));
    let sessions: Vec<_> = sessions
        .map(|at| (all.session_id(at), all.session_label(at), all.panes_in(at).count()))
        .collect();
    let want = [
        ("/sp1", "api", 3),
        ("/", "No session", 1),
        ("rohan/sp1", "web", 1),
        ("rohan/sp2", "docs", 1),
    ];
    assert_eq!(sessions, want);
}

fn herdr_core_sessions_are_made_and_closed_as_in_the_herdr_app(board: &Board) {
    let mut hal = herdr_hal(board);
    let mut app = test_app();
    app.init(&mut hal);
    settle(&mut app, &mut hal);
    let select = |app: &mut TestApp, label: &str, detail: &str| {
        let mut rows = app.tree.rows();
        let at = rows.position(|r| r.label == label && r.detail == detail);
        drop(rows);
        app.tree.selected = at.unwrap();
    };

    // A new tab on the machine of the session, in the folder of the one next to it.
    select(&mut app, "docs", "");
    press(&mut app, &mut hal, [Key::Char('n')]);
    assert_eq!(open_block(&app), Some("rohan/t90"));
    let started = &hal.herdr.started[0];
    assert_eq!((&started["on"], &started["cwd"]), (&"rohan".into(), &"/of/rohan/t2".into()));
    assert_eq!(started["labels"], serde_json::json!({"herdr.space": "sp2", "herdr.seen": "0"}));
    let place = |app: &TestApp, block: &str| {
        let pane = app.tree.find_pane(HERDR, block).unwrap();
        (String::from(pane.session_id()), String::from(pane.window_id()))
    };
    let before = place(&app, "rohan/t90");
    press(&mut app, &mut hal, [Key::F(1)]);
    settle(&mut app, &mut hal);
    assert_eq!(place(&app, "rohan/t90"), before);

    // A new session: on the server, on the other machine, and in the folder of a terminal
    // without one.
    select(&mut app, "T", "");
    press(&mut app, &mut hal, [Key::Char('n')]);
    assert_eq!(open_block(&app), Some("t91"));
    assert_eq!(hal.herdr.started[1]["labels"]["herdr.space"], "sp:t91");
    assert_eq!(hal.herdr.started[1]["cwd"], Value::Null);
    press(&mut app, &mut hal, [Key::F(1)]);
    select(&mut app, "rohan", "via T");
    press(&mut app, &mut hal, [Key::Char('n')]);
    assert_eq!(open_block(&app), Some("rohan/t92"));
    assert_eq!(
        (&hal.herdr.started[2]["on"], &hal.herdr.started[2]["cwd"]),
        (&"rohan".into(), &Value::Null)
    );
    assert_eq!(hal.herdr.started[2]["labels"]["herdr.space"], "sp:t92");
    press(&mut app, &mut hal, [Key::F(1)]);
    select(&mut app, "test", "");
    press(&mut app, &mut hal, [Key::Char('n'), Key::F(1)]);
    assert_eq!(hal.herdr.started[3]["cwd"], "/of/t5");
    settle(&mut app, &mut hal);
    assert_eq!(place(&app, "t91").0, "/sp:t91");
    assert_eq!(place(&app, "rohan/t92").0, "rohan/sp:t92");
    assert_eq!(place(&app, "t93").0, "/sp:t93");

    // Folding a machine hides what is on it, until one of its panes is selected.
    select(&mut app, "rohan", "via T");
    press(&mut app, &mut hal, [Key::Enter]);
    assert_eq!(app.tree.selected_row().unwrap().badge, "3 sessions");
    assert_eq!(app.tree.selected + 1, app.tree.row_count());
    let pane = app.tree.find_pane(HERDR, "rohan/t1").unwrap().entry();
    app.tree.select_pane(&pane);
    assert_eq!(app.tree.selected_row().unwrap().label, "claude · Fix it");

    // A new pane in a tab of the app, and in one that the app does not know yet.
    for (near, made, tab) in [("t1", "t94", "tb1"), ("rohan/t90", "rohan/t95", "adopt:tb:t90")] {
        let pane = app.tree.find_pane(HERDR, near).unwrap().entry();
        app.tree.select_pane(&pane);
        press(&mut app, &mut hal, [Key::Char('n')]);
        assert_eq!(open_block(&app), Some(made));
        let started = hal.herdr.started.last().unwrap();
        assert_eq!(
            (&started["labels"]["herdr.tab"], &started["cwd"]),
            (&tab.into(), &format!("/of/{near}").into())
        );
        assert_eq!(place(&app, made), place(&app, near));
        press(&mut app, &mut hal, [Key::F(1)]);
        settle(&mut app, &mut hal);
        assert_eq!(place(&app, made), place(&app, near));
    }

    // Closing a pane, and all of a session but nothing else.
    select(&mut app, "make", "");
    press(&mut app, &mut hal, [Key::Char('x'), Key::Enter]);
    assert_eq!(hal.herdr.killed, ["t1"]);
    select(&mut app, "docs", "");
    press(&mut app, &mut hal, [Key::Char('x'), Key::Enter]);
    assert_eq!(hal.herdr.killed, ["t1", "rohan/t2", "rohan/t90", "rohan/t95"]);
    settle(&mut app, &mut hal);
    assert!(!app.tree.rows().any(|row| row.label == "docs"));
    select(&mut app, "No session", "");
    press(&mut app, &mut hal, [Key::Char('x'), Key::Enter]);
    assert_eq!(hal.herdr.killed.len(), 4);

    // Without sessions, the machine itself is next, not the one below.
    for session in ["/sp1", "/", "/sp:t91", "/sp:t93"] {
        let selected = app.tree.rows().position(|row| row.session_id.as_deref() == Some(session));
        app.tree.selected = selected.unwrap();
        app.tree.remove_session(HERDR, session);
    }
    assert_eq!(app.tree.selected, 0);
    assert_eq!(app.tree.row(1).unwrap().label, "away");

    // The folder of a pane may be gone.
    let new = New::Tab { server_id: HERDR, session_id: cut("/sp1") };
    let made = backend::create_shell_pane(&mut hal, &new, Some("gone"), FontSize::Px8);
    assert_eq!(block_on(made).unwrap().block_id, "t96");
    assert_eq!(hal.herdr.started[6]["cwd"], Value::Null);
}

fn herdr_core_pane_shows_output_and_takes_input(board: &Board) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    block_on(app.open_pane(&mut hal, herdr_pane())).unwrap();
    let attached = hal.herdr.attached.pop().unwrap();
    assert_eq!(attached["terminal"], "t7");
    assert_eq!((&attached["cols"], &attached["rows"]), (&80.into(), &39.into()));
    assert_eq!(attached["display"]["bg"], "#0e1118");

    // What painted the screen of a shell in herdr-core 0.1.23, shortened.
    let paint = b"\x18\x1b[!p\x1b[?1049l\x1b[H\x1b[2J\x1b[3g\x1b[9G\x1bH\x1b[H\x1b[0m\x1b[38;5;1mline 99\x1b[0m\r\nsh-3.2$ \x1b[2;9H\x1b[0m\x1b[?9001l";
    hal.output.extend(paint.chunks(7).map(<[u8]>::to_vec));
    hal.keys = [Key::Char('l'), Key::Char('s'), Key::Enter].into();
    assert!(block_on(app.step(&mut hal)));
    assert_eq!(hal.herdr.input, b"ls\r");
    // In the pane, a key goes through the input methods.
    app.ime.set_methods(methods(&[InputMethod::Zhuyin, InputMethod::Japanese]));
    hal.herdr.input.clear();
    hal.keys = [Key::Ctrl(' '), Key::Ctrl(' ')].into();
    hal.keys.extend("neko ".chars().map(Key::Char).chain([
        Key::Enter,
        Key::Ctrl(' '),
        Key::Char('a'),
    ]));
    assert!(block_on(app.step(&mut hal)));
    assert_eq!(hal.herdr.input, "猫a".as_bytes());
    while !hal.output.is_empty() {
        assert!(block_on(app.step(&mut hal)));
    }
    assert_eq!(row_text(&app, 0), "line 99");
    assert_eq!(row_text(&app, 1), "sh-3.2$");
    // Red is that of our theme.
    let cell = opened(&app).term().unwrap().screen().row(0).unwrap().next_cell().unwrap();
    assert_eq!((cell.fg.r, cell.fg.g, cell.fg.b), (0xe0, 0x60, 0x60));
}

/// The card would hold up the next keys.
fn chosen_words_are_saved_after_the_last_key(board: &Board) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    block_on(app.open_pane(&mut hal, herdr_pane())).unwrap();
    app.ime.set_methods(methods(&[InputMethod::Pinyin]));
    press(&mut app, &mut hal, [Key::Ctrl(' ')]);
    let word = || "zhongwen ".chars().map(Key::Char);
    press(&mut app, &mut hal, word());
    assert_eq!(hal.herdr.input, "中文".as_bytes());
    for idle in [SAVE_WORDS_IDLE_US / 2, SAVE_WORDS_IDLE_US - 1000] {
        hal.display.clock_us = app.last_key_us + idle;
        assert!(block_on(app.step(&mut hal)));
        assert_eq!(hal.word_saves, 0);
        // Another key starts the wait again, whatever it is.
        press(&mut app, &mut hal, [Key::Down]);
    }
    hal.display.clock_us = app.last_key_us + SAVE_WORDS_IDLE_US;
    for _ in 0..3 {
        assert!(block_on(app.step(&mut hal)));
        assert_eq!((hal.word_saves, app.ime.userdb().is_dirty()), (1, false));
    }
    // One that was just chosen is not lost if the app ends.
    press(&mut app, &mut hal, word());
    block_on(app.shutdown(&mut hal));
    assert_eq!((hal.word_saves, app.ime.userdb().is_dirty()), (2, false));
}

/// It is the same on both kinds of servers.
fn size_is_taken_back_with_a_key(board: &Board) {
    for pane in [herdr_pane(), PaneEntry { server_id: REX, ..herdr_pane() }] {
        take_size_back(board, &pane);
    }
}

fn take_size_back(board: &Board, pane: &PaneEntry) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    let font = app.renderer.font();
    hal.herdr.lines = 3;
    let mut live = Terminal::new(font.cols(), font.rows()).unwrap();
    live.vt_write(b"line 0");
    hal.rex.snapshot = live.encode_snapshot(64 * 1024).unwrap();
    drop(live);
    // How often the output was opened, and the size taken.
    let count = |hal: &BlobHal| match pane.server_id.kind() {
        ServerKind::Rex => (hal.rex.opened, hal.rex.sizes.len()),
        // One does the other.
        ServerKind::HerdrCore => (hal.herdr.attached.len(), hal.herdr.attached.len()),
    };
    let input = |hal: &mut BlobHal| {
        core::mem::take(&mut hal.typed)
            + &String::from_utf8(core::mem::take(&mut hal.herdr.input)).unwrap()
    };
    let resized = |block_id: &str, cols, rows| SizeChange {
        pane: RowId::new(pane.server_id, block_id),
        cols,
        rows,
    };
    let foreign = resized(&pane.block_id, 132, 50);
    let ours = resized(&pane.block_id, font.cols(), font.rows());

    block_on(app.open_pane(&mut hal, pane.clone())).unwrap();
    // Of taking it over.
    hal.sizes.push_back(ours);
    draw_all(&mut app, &mut hal);
    assert_eq!(count(&hal), (1, 1));

    // Other panes may have any size.
    let before = hal.display.strips;
    hal.sizes.push_back(resized("other", 132, 50));
    draw_all(&mut app, &mut hal);
    assert!(!opened(&app).has_foreign_size());
    assert_eq!(hal.display.strips, before);

    // Only the bar is drawn, once, and nothing is taken back without a key.
    hal.sizes.push_back(foreign);
    draw_all(&mut app, &mut hal);
    assert!(opened(&app).has_foreign_size());
    assert_eq!(hal.display.strips - before, 1);
    assert_eq!(count(&hal), (1, 1));

    // The key itself does not get to the program, but the next ones do.
    hal.keys = [Key::Enter, Key::Char('l'), Key::Char('s')].into();
    assert!(block_on(app.step(&mut hal)));
    assert_eq!(count(&hal), (2, 2));
    assert_eq!(input(&mut hal), "");
    hal.sizes.push_back(ours);
    draw_all(&mut app, &mut hal);
    assert!(!opened(&app).has_foreign_size());
    assert_eq!(input(&mut hal), "ls");
    assert_eq!(count(&hal), (2, 2));
    assert_eq!(row_text(&app, 0), "line 0");

    // What was being composed is still finished, and gets to the program.
    app.ime.set_methods(methods(&[InputMethod::Japanese]));
    hal.keys = [Key::Ctrl(' ')].into();
    hal.keys.extend("neko ".chars().map(Key::Char));
    assert!(block_on(app.step(&mut hal)));
    hal.sizes.push_back(foreign);
    hal.keys = [Key::Enter].into();
    assert!(block_on(app.step(&mut hal)));
    assert_eq!(input(&mut hal), "猫");
    assert_eq!(count(&hal), (3, 3));
    draw_all(&mut app, &mut hal);

    // If the size comes back by itself, only the screen is read again. That it is another one meanwhile
    // changes nothing.
    hal.herdr.unattached = Some(foreign);
    hal.sizes.push_back(foreign);
    draw_all(&mut app, &mut hal);
    hal.sizes.push_back(ours);
    draw_all(&mut app, &mut hal);
    // Of taking it over.
    hal.sizes.push_back(ours);
    draw_all(&mut app, &mut hal);
    assert!(!opened(&app).has_foreign_size());
    assert_eq!(count(&hal).0, 4);
    assert_eq!(hal.rex.sizes.len(), if pane.server_id == REX { 3 } else { 0 });
    assert!(hal.rex.sizes.iter().all(|size| *size == (80, 39)));

    // The keys that leave the pane still do.
    hal.sizes.push_back(foreign);
    hal.keys = [Key::F(1)].into();
    assert!(block_on(app.step(&mut hal)));
    assert!(matches!(app.mode, AppMode::Picker));
}

/// What the user and the program notice of a pane: the pixels, the input, and the beeps.
type Noticed = (&'static str, u64, String, usize);

/// The program in the pane wrote `lines` lines, and the server has them.
fn set_lines(hal: &mut BlobHal, lines: usize) {
    hal.herdr.lines = lines;
    let mut live = backend::new_terminal(&BUILT_IN[0].1, FontSize::Px8).unwrap();
    for chunk in hal.herdr.paint(0) {
        live.vt_write(&chunk);
    }
    // There is no room for the last one, too.
    hal.rex.snapshot = Vec::new();
    hal.rex.snapshot = live.encode_snapshot(64 * 1024).unwrap();
    hal.blob.len = 0;
    for i in 0..lines {
        write!(hal.blob, "{}{}", if i > 0 { "\r\n" } else { "" }, herdr_line(i)).unwrap();
    }
}

/// The first line on the screen while browsing the history.
fn first_line(app: &TestApp, hal: &mut BlobHal) -> String {
    let Some(Scrollback::Text(sb)) = opened(app).scrollback() else {
        return history_top(app, hal);
    };
    let mut buf = [0; MAX_LINE];
    let line = sb.read_line(&mut hal.psram, sb.top_line, &mut buf);
    String::from(line.split(['m', '\x1b']).nth(2).unwrap())
}

/// Uses a pane in all ways that a user can. What differs between the servers is only what is
/// named here.
fn use_pane(board: &Board, server_id: ServerId) -> Vec<Noticed> {
    let mut noticed = Vec::new();
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    let pane = PaneEntry { server_id, title: cut("shell"), ..herdr_pane() };
    let mut look = |step, app: &mut TestApp, hal: &mut BlobHal, keys: &[Key]| {
        hal.keys.extend(keys.iter().copied());
        assert!(block_on(app.step(hal)));
        while !hal.output.is_empty() {
            assert!(block_on(app.step(hal)));
        }
        draw_all(app, hal);
        let pixels = hal.display.pixels.iter().fold(0, |hash: u64, strip| {
            (hash ^ strip).wrapping_mul(0x100_0000_01B3).rotate_left(7)
        });
        let input = core::mem::take(&mut hal.typed)
            + &String::from_utf8(core::mem::take(&mut hal.herdr.input)).unwrap();
        noticed.push((step, pixels, input, core::mem::take(&mut hal.beeps)));
    };
    let line = |i: usize| format!("line {i}");
    // herdr-core has a blank line between the history and the screen.
    let blank = usize::from(server_id == HERDR);
    let top = 1000 - ROWS;

    set_lines(&mut hal, 1000);
    block_on(app.enter_pane(&mut hal, pane.clone()));
    look("open", &mut app, &mut hal, &[]);
    assert_eq!([0, 38].map(|y| row_text(&app, y)), [line(top), line(999)]);
    look("type", &mut app, &mut hal, &[Key::Char('l'), Key::Char('s'), Key::Enter]);
    hal.output.push_back(b"\x1b[?1h\x1b[2J\x1b[H$ ls\r\nfile\x07".to_vec());
    look("output", &mut app, &mut hal, &[]);
    assert_eq!([0, 1].map(|y| row_text(&app, y)), ["$ ls", "file"]);
    look("cursor keys", &mut app, &mut hal, &[Key::Up, Key::Ctrl('c')]);

    // The history. Its place in it, and so what the screen shows, is off by that line.
    hal.loses_output = true;
    look("lost output", &mut app, &mut hal, &[]);
    assert_eq!(row_text(&app, 38), line(999));
    assert!(block_on(async {
        hal.keys.push_back(Key::PageUp);
        app.step(&mut hal).await
    }));
    assert_eq!(first_line(&app, &mut hal), line(top + blank - PAGE_STEP));
    // herdr-core sends it again with the older history.
    hal.output.push_back(format!("\r\n{}\x1b[39;9H", herdr_line(1000)).into_bytes());
    hal.herdr.lines += 1;
    draw_all(&mut app, &mut hal);
    assert_eq!(first_line(&app, &mut hal), line(top + blank - PAGE_STEP));
    for (key, first) in [
        (Key::Up, top + blank - PAGE_STEP - 1),
        (Key::Home, 0),
        (Key::PageDown, PAGE_STEP),
        (Key::Char('j'), PAGE_STEP + 1),
    ] {
        hal.keys.push_back(key);
        for _ in 0..100 {
            assert!(block_on(app.step(&mut hal)));
        }
        assert_eq!(first_line(&app, &mut hal), line(first), "{key:?}");
    }
    look("leave the history", &mut app, &mut hal, &[Key::Esc]);
    assert_eq!(row_text(&app, 38), line(1000));
    look("type in the history", &mut app, &mut hal, &[Key::PageUp, Key::Char('x')]);

    // A program with the whole screen scrolls by itself.
    assert!(block_on(app.step(&mut hal)));
    hal.keys.push_back(Key::PageUp);
    draw_all(&mut app, &mut hal);
    hal.output.push_back(b"\x1b[?1049h\x1b[Hvim".to_vec());
    hal.rex.on_alternate = true;
    look("whole screen", &mut app, &mut hal, &[]);
    look("scroll there", &mut app, &mut hal, &[Key::PageUp]);
    hal.output.push_back(b"\x1b[?1049l".to_vec());
    hal.rex.on_alternate = false;
    look("leave that", &mut app, &mut hal, &[]);

    let news = |block_id: &str| RexNotification {
        server_id,
        session_id: cut(""),
        block_id: cut(block_id),
        summary: cut("done"),
    };
    hal.news = [news("t7"), news("t8")].into();
    look("notifications", &mut app, &mut hal, &[]);

    // Without history, the program gets the key.
    set_lines(&mut hal, 20);
    look("back to the list", &mut app, &mut hal, &[Key::F(1)]);
    block_on(app.enter_pane(&mut hal, pane.clone()));
    look("no history", &mut app, &mut hal, &[]);
    look("scroll there", &mut app, &mut hal, &[Key::PageUp]);

    hal.ended = true;
    look("end", &mut app, &mut hal, &[]);
    assert!(matches!(app.mode, AppMode::Picker));
    hal.ended = false;
    block_on(app.enter_pane(&mut hal, pane.clone()));
    look("open again", &mut app, &mut hal, &[]);
    hal.unreachable = true;
    look("type to nobody", &mut app, &mut hal, &[Key::Char('x')]);
    assert!(matches!(app.mode, AppMode::Picker));
    block_on(app.enter_pane(&mut hal, pane));
    look("open nothing", &mut app, &mut hal, &[]);
    assert!(matches!(app.mode, AppMode::Picker));
    noticed
}

fn panes_are_alike_on_both_kinds_of_servers(board: &Board) {
    let (rex, herdr) = (use_pane(board, REX), use_pane(board, HERDR));
    let steps = rex.iter().zip(&herdr);
    let different: Vec<_> = steps.filter(|(rex, herdr)| rex != herdr).collect();
    assert!(different.is_empty(), "{different:?}");
    let input: Vec<&str> =
        rex.iter().map(|step| step.2.as_str()).filter(|input| !input.is_empty()).collect();
    assert_eq!(input, ["ls\r", "\x1bOA\x03", "x", "\x1b[5~", "\x1b[5~"]);
    assert_eq!(rex.iter().map(|step| step.3).sum::<usize>(), 1);
}

/// The text of the topmost line of the history on the screen.
pub(super) fn history_top(app: &TestApp, hal: &mut BlobHal) -> String {
    let term = opened(app).term().unwrap();
    let Some(Scrollback::Lines(view)) = opened(app).scrollback() else {
        panic!("not browsing");
    };
    let line = view.top(&term.lines(), app.renderer.font());
    let page = term.load_history(&mut hal.psram, line).unwrap();
    let screen = term.screen();
    let mut cells = screen.line(page.as_ref(), line).unwrap();
    let text: String = core::iter::from_fn(|| cells.next_cell()).map(|cell| cell.ch).collect();
    String::from(text.trim_end())
}

fn herdr_core_history_is_that_of_the_terminal(board: &Board) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    let line = |i: usize| format!("line {i}");
    let press = |app: &mut TestApp, hal: &mut BlobHal, key| {
        hal.keys.push_back(key);
        assert!(block_on(app.step(hal)));
    };
    // Until nothing more happens.
    let settle = |app: &mut TestApp, hal: &mut BlobHal| {
        for _ in 0..2 {
            assert!(block_on(app.step(hal)));
            while !hal.output.is_empty() {
                assert!(block_on(app.step(hal)));
            }
        }
    };
    let asked = |hal: &BlobHal| -> Vec<u64> {
        hal.herdr.attached.iter().map(|request| request["history"].as_u64().unwrap()).collect()
    };
    hal.herdr.lines = 3000;
    let top = 3000 - ROWS;
    block_on(app.open_pane(&mut hal, herdr_pane())).unwrap();
    // The history is not seen on its way.
    let strips = hal.display.strips;
    while hal.output.len() > 1 {
        assert!(block_on(app.step(&mut hal)));
    }
    assert!(hal.display.strips <= strips + 1, "{} strips", hal.display.strips - strips);
    settle(&mut app, &mut hal);
    assert_eq!((row_text(&app, 0), row_text(&app, 38)), (line(top), line(2999)));

    // A blank line is between the history and the screen.
    press(&mut app, &mut hal, Key::PageUp);
    assert_eq!(history_top(&app, &mut hal), line(top + 1 - PAGE_STEP));
    // Output does not move the view.
    for i in 3000..3100 {
        hal.output.push_back(format!("\r\n{}", herdr_line(i)).into_bytes());
    }
    hal.herdr.lines += 100;
    settle(&mut app, &mut hal);
    assert_eq!(history_top(&app, &mut hal), line(top + 1 - PAGE_STEP));
    for page in 2..=7 {
        press(&mut app, &mut hal, Key::PageUp);
        settle(&mut app, &mut hal);
        assert_eq!(history_top(&app, &mut hal), line(top + 1 - page * PAGE_STEP));
    }
    assert_eq!(asked(&hal), [150]);

    // Older history replaces it. The keys pressed meanwhile count.
    press(&mut app, &mut hal, Key::PageUp);
    assert_eq!(history_top(&app, &mut hal), line(top - 150));
    assert!(block_on(app.step(&mut hal)));
    assert_eq!(asked(&hal), [150, 1000]);
    press(&mut app, &mut hal, Key::Up);
    settle(&mut app, &mut hal);
    assert_eq!(history_top(&app, &mut hal), line(top - 151));
    assert_eq!(asked(&hal), [150, 1000]);

    press(&mut app, &mut hal, Key::Home);
    settle(&mut app, &mut hal);
    assert_eq!(asked(&hal), [150, 1000, 4096]);
    assert_eq!(history_top(&app, &mut hal), line(0));
    press(&mut app, &mut hal, Key::Up);
    settle(&mut app, &mut hal);
    assert_eq!(asked(&hal).len(), 3, "there is no more to fetch");
    press(&mut app, &mut hal, Key::PageDown);
    assert_eq!(history_top(&app, &mut hal), line(PAGE_STEP));
    press(&mut app, &mut hal, Key::Esc);
    settle(&mut app, &mut hal);
    assert_eq!(row_text(&app, 38), line(3099));

    // PageDown gets back to the live screen.
    press(&mut app, &mut hal, Key::PageUp);
    history_top(&app, &mut hal);
    press(&mut app, &mut hal, Key::PageDown);
    assert!(!opened(&app).is_browsing());

    // A program that takes the whole screen ends browsing, and gets the key.
    press(&mut app, &mut hal, Key::PageUp);
    hal.output.push_back(b"\x1b[?1049h".to_vec());
    settle(&mut app, &mut hal);
    assert!(!opened(&app).is_browsing());
    assert_eq!(hal.herdr.input, b"");
    press(&mut app, &mut hal, Key::PageUp);
    assert_eq!(hal.herdr.input, b"\x1b[5~");
    // So does one without history.
    hal.herdr.lines = 20;
    block_on(app.open_pane(&mut hal, herdr_pane())).unwrap();
    settle(&mut app, &mut hal);
    press(&mut app, &mut hal, Key::PageUp);
    assert_eq!(hal.herdr.input, b"\x1b[5~\x1b[5~");
}

fn herdr_core_pane_fits_the_memory(board: &Board) {
    let word = |i: usize| format!("\x1b[38;5;{};48;5;{}mword123", i % 256, i % 251);
    let line = |y: usize| (0..10).map(|x| word(x * 11 + y * 7)).collect::<String>() + "\x1b[0m";
    let mut hal = test_hal(blob(board, [""]));
    let mut app = test_app();
    overflow::take();
    block_on(app.open_pane(&mut hal, herdr_pane())).unwrap();
    hal.output.push_back(b"\x1b[?9001l".to_vec());
    for y in 0..160 {
        if y == 80 {
            hal.keys.push_back(Key::PageUp);
            assert!(block_on(app.step(&mut hal)));
            assert!(history_top(&app, &mut hal).starts_with("word123word123"));
            hal.output.push_back(b"\x1b[?1049h\x1b[H".to_vec());
        }
        hal.output.push_back((line(y) + "\r\n").into_bytes());
        assert!(block_on(app.step(&mut hal)));
    }
    while !hal.output.is_empty() {
        assert!(block_on(app.step(&mut hal)));
    }
    assert!(row_text(&app, 0).starts_with("word123word123"));
    assert_eq!(overflow::take(), 0);
}
