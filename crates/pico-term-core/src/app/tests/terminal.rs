//! The open pane.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use pico_term_vt::num::to_u16;
use pico_term_vt::{Terminal, Test, test_list};

use crate::app::PlatformHal;
use crate::app::terminal::{FRAME_MAX_US, FRAME_SILENCE_US, LIVE_DRAW_PAUSE_MAX_US};
use crate::app::{AppMode, NOTICE_US};
use crate::backend;
use crate::font::FontSize;
use crate::key::Key;
use crate::open_pane::{OpenPane, PREVIEW_ECHO_US, PREVIEW_PAUSE_US};
use crate::protocol::RexNotification;
use crate::scrollback::Scrollback;
use crate::selftest::Board;

use super::fakes::{BlobHal, REX, blob, test_hal};
use super::history::open_history;
use super::{ROWS, TestApp, block_on, opened, row_text, test_app, test_pane};

pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
    output_bursts_are_drawn_in_few_frames_and_up_to_the_end,
    frames_are_drawn_when_they_are_complete,
    nothing_is_drawn_in_standby_but_the_news_are_heard,
    lost_output_is_replaced_by_a_snapshot,
    screen_stays_current_while_history_arrives,
    old_servers_show_the_snapshot_while_history_arrives,
    preview_stays_within_heap_budget,
    heap_stays_within_budget,
];

/// Opens a pane with `snapshot` and stops where its history would start. Returns the rest.
fn open_without_history<'a>(app: &mut TestApp, hal: &mut BlobHal, snapshot: &'a [u8]) -> &'a [u8] {
    app.mode = AppMode::Terminal(OpenPane::loading(test_pane(), FontSize::Px8, app.cfg));
    // Records have a tag, a length and a checksum before what they hold. READY is 5.
    let mut end = 10;
    loop {
        let tag = snapshot[end];
        let len = u32::from_le_bytes(snapshot[end + 2..end + 6].try_into().unwrap());
        end += 10 + len as usize;
        if tag == 5 {
            break;
        }
    }
    for chunk in snapshot[..end].chunks(4096) {
        hal.output.push_back(chunk.to_vec());
        assert!(block_on(app.step(hal)));
    }
    assert!(opened(app).is_loading() && opened(app).term().is_some());
    &snapshot[end..]
}

/// Steps until `us` have passed.
fn wait_us(app: &mut TestApp, hal: &mut BlobHal, us: u64) {
    let end = hal.now_us() + us;
    while hal.now_us() < end {
        assert!(block_on(app.step(hal)));
    }
}

fn snapshot_of(text: &str) -> Vec<u8> {
    let mut term = Terminal::new(FontSize::Px8.cols(), FontSize::Px8.rows()).unwrap();
    term.vt_write(text.as_bytes());
    term.encode_snapshot(64 * 1024).unwrap()
}

/// Most of the firmware's 407 KiB heap that a pane may take. Each server connection needs
/// about 24 KiB of the rest.
pub(super) const PANE_HEAP_BUDGET: usize = 112 * 1024;

/// Of a computer: 200 rows of history and the alternate screen, colored like `colored` below.
const BOTH_SCREENS: &[u8] = include_bytes!("../../../assets/selftest/both-screens.snap");

fn frames_are_drawn_when_they_are_complete(board: &Board) {
    let mut app = test_app();
    let term = Terminal::new(FontSize::Px8.cols(), FontSize::Px8.rows()).unwrap();
    app.mode = AppMode::Terminal(OpenPane::showing(term, test_pane(), None));
    app.need_full_redraw = true;
    let mut hal = test_hal(blob(board, [""]));
    // How much is drawn until there is no more output, and for a moment after that.
    let mut run = |hal: &mut BlobHal, output: &[&str]| {
        hal.output.extend(output.iter().map(|part| part.as_bytes().to_vec()));
        let before = hal.display.strips;
        for _ in 0..output.len() + 100 {
            assert!(block_on(app.step(hal)));
        }
        hal.display.strips - before
    };
    assert!(run(&mut hal, &["old"]) > 0);

    // As pi does it: everything once more, from the start.
    assert_eq!(run(&mut hal, &["\x1b[?2026h\x1b[2J\x1b[H\x1b[3J"]), 0);
    assert_eq!(run(&mut hal, &["line\r\n"; 300]), 0);
    let strips = run(&mut hal, &["the end\x1b[?2026l"]);
    assert!((1..=ROWS + 1).contains(&strips), "{strips} strips");

    // One frame right after another does not keep the first one from being drawn.
    hal.display.clock_us += LIVE_DRAW_PAUSE_MAX_US;
    assert!(run(&mut hal, &["\x1b[?2026h", "\r\none\x1b[?2026l", "\x1b[?2026h\r\ntwo"]) > 0);
    // A program that stops in the middle of one does not hide what it said for long.
    hal.display.clock_us += FRAME_SILENCE_US;
    assert!(run(&mut hal, &[]) > 0);
    // Neither does one that never ends it.
    assert_eq!(run(&mut hal, &["\r\nthree"]), 0);
    hal.display.clock_us += FRAME_MAX_US;
    assert!(run(&mut hal, &["\r\nfour"]) > 0);
}

fn output_bursts_are_drawn_in_few_frames_and_up_to_the_end(board: &Board) {
    let mut app = test_app();
    let term = Terminal::new(FontSize::Px8.cols(), FontSize::Px8.rows()).unwrap();
    app.mode = AppMode::Terminal(OpenPane::showing(term, test_pane(), None));
    let mut hal = test_hal(blob(board, [""]));
    let mut step = |hal: &mut BlobHal, full: bool| {
        app.need_full_redraw |= full;
        let before = hal.display.strips;
        assert!(block_on(app.step(hal)));
        hal.display.strips - before
    };
    let frame = step(&mut hal, true);
    assert_eq!(frame, ROWS + 1);

    // 1000 chunks in 1000 ms, half of which goes to frames of one strip per ms.
    hal.output = (0..1000).map(|i| format!("line {i}\r\n").into_bytes()).collect();
    let mut strips = 0;
    while !hal.output.is_empty() {
        strips += step(&mut hal, false);
    }
    assert!((800..1200).contains(&strips), "{strips} strips");

    // The end of the burst shows up without further output.
    for _ in 0..frame {
        step(&mut hal, false);
    }
    assert_eq!(step(&mut hal, false), 0);
    // Without the status bar, whose memory figure may change.
    let screen = |hal: &BlobHal| hal.display.pixels[..ROWS * FontSize::Px8.line_h()].to_vec();
    let shown = screen(&hal);
    assert_eq!(step(&mut hal, true), frame);
    assert!(shown == screen(&hal), "the last frame is out of date");

    // After a quiet moment, output is drawn at once.
    for _ in 0..frame {
        step(&mut hal, false);
    }
    hal.output.push_back(b"x".to_vec());
    assert!(step(&mut hal, false) > 0);
    // A redraw the user asked for does not wait for the pause to end.
    assert_eq!(step(&mut hal, true), frame);
    assert_eq!(step(&mut hal, true), frame);
}

fn nothing_is_drawn_in_standby_but_the_news_are_heard(board: &Board) {
    let mut app = test_app();
    let term = Terminal::new(FontSize::Px8.cols(), FontSize::Px8.rows()).unwrap();
    app.mode = AppMode::Terminal(OpenPane::showing(term, test_pane(), None));
    let mut hal = test_hal(blob(board, [""]));
    assert!(block_on(app.step(&mut hal)));
    let before = hal.display.strips;
    assert!(before > 0);

    hal.standby = true;
    hal.output = (0..100).map(|i| format!("line {i}\r\n").into_bytes()).collect();
    hal.news.push(RexNotification {
        server_id: String::from(REX),
        session_id: String::from("s"),
        block_id: String::from("other"),
        summary: String::from("Done"),
    });
    while !hal.output.is_empty() {
        assert!(block_on(app.step(&mut hal)));
    }
    hal.display.clock_us += 2 * NOTICE_US;
    assert!(block_on(app.step(&mut hal)));
    assert_eq!((hal.display.strips, hal.chimes), (before, 1));

    // Afterwards, everything is drawn at once, with what happened meanwhile.
    hal.standby = false;
    assert!(block_on(app.step(&mut hal)));
    assert_eq!(hal.display.strips, before + ROWS + 1);
    assert_eq!(row_text(&app, to_u16(ROWS) - 2), "line 99");
    assert!(app.notice.is_some());
    wait_us(&mut app, &mut hal, NOTICE_US + 10_000);
    assert!(app.notice.is_none());

    // The same goes for the list.
    app.mode = AppMode::Picker;
    hal.standby = true;
    let before = hal.display.strips;
    app.need_full_redraw = true;
    assert!(block_on(app.step(&mut hal)));
    assert_eq!(hal.display.strips, before);
    hal.standby = false;
    assert!(block_on(app.step(&mut hal)));
    assert!(hal.display.strips > before);
}

fn lost_output_is_replaced_by_a_snapshot(board: &Board) {
    let live = |text: &str| {
        let mut term = Terminal::new(FontSize::Px8.cols(), FontSize::Px8.rows()).unwrap();
        term.vt_write(text.as_bytes());
        term
    };
    let first_char = |app: &TestApp| row_text(app, 0).chars().next().unwrap();
    let history = || (0..200).map(|i| format!("line {i}\r\n"));
    let mut app = test_app();
    let mut hal = test_hal(blob(board, history()));
    let sb = block_on(open_history(&mut hal, &app)).unwrap();
    assert!(sb.is_some());
    let history = sb.map(Scrollback::Text);
    app.mode = AppMode::Terminal(OpenPane::showing(live("old"), test_pane(), history));
    hal.snapshot_after_loss = Some(live("new").encode_snapshot(64 * 1024).unwrap());

    // Browsing the history goes on undisturbed.
    for _ in 0..5 {
        assert!(block_on(app.step(&mut hal)));
    }
    assert!(hal.snapshot_after_loss.is_some());
    assert_eq!(first_char(&app), 'o');

    if let AppMode::Terminal(open) = &mut app.mode {
        open.leave_history();
    }
    for _ in 0..5 {
        assert!(block_on(app.step(&mut hal)));
    }
    assert!(hal.snapshot_after_loss.is_none());
    assert_eq!(first_char(&app), 'n');
    // Output goes on from there.
    hal.output.push_back(b"\rX".to_vec());
    assert!(block_on(app.step(&mut hal)));
    assert_eq!(first_char(&app), 'X');
}

fn screen_stays_current_while_history_arrives(board: &Board) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, ["\x1b[?1h$ ls\r\nfile\r\n$ \x1b[3;3H"]));
    let snapshot = snapshot_of("$ ");
    let rest = open_without_history(&mut app, &mut hal, &snapshot);
    assert_eq!(row_text(&app, 0), "$");
    wait_us(&mut app, &mut hal, PREVIEW_PAUSE_US + 10_000);
    assert_eq!([0, 1, 2].map(|y| row_text(&app, y)), ["$ ls", "file", "$"]);
    // On the display too, in the same colors as the terminal's own.
    let shown = hal.display.pixels.clone();
    app.need_full_redraw = true;
    assert!(block_on(app.step(&mut hal)));
    assert!(shown == hal.display.pixels, "the display is out of date");
    assert!(opened(&app).preview().unwrap().1);
    let term = opened(&app).term().unwrap();
    let expected = backend::new_terminal(app.theme, FontSize::Px8).unwrap();
    assert_eq!(term.default_colors(), expected.default_colors());
    drop(expected);

    // What is typed shows up soon, and nothing is left of the screen before. Keys follow the
    // modes that the program has now.
    hal.blob = blob(board, ["$ x\x1b[1;4H"]);
    hal.keys.push_back(Key::Up);
    assert!(block_on(app.step(&mut hal)));
    assert_eq!(hal.typed, "\x1bOA");
    wait_us(&mut app, &mut hal, PREVIEW_ECHO_US + 50_000);
    assert_eq!([0, 1, 2].map(|y| row_text(&app, y)), ["$ x", "", ""]);

    // The output that waited applies to the snapshot, not to what was shown meanwhile.
    hal.output.push_back([rest, b"pwd\r\n/root"].concat());
    wait_us(&mut app, &mut hal, 200_000);
    assert!(!opened(&app).is_loading(), "still waiting");
    assert_eq!([0, 1].map(|y| row_text(&app, y)), ["$ pwd", "/root"]);
    let shown = hal.display.pixels.clone();
    app.need_full_redraw = true;
    assert!(block_on(app.step(&mut hal)));
    assert!(shown == hal.display.pixels, "the display is out of date");
}

fn old_servers_show_the_snapshot_while_history_arrives(board: &Board) {
    let mut app = test_app();
    // They send the history when asked for the screen.
    let mut hal = test_hal(blob(board, (0..3000).map(|i| format!("line {i}\r\n"))));
    let snapshot = snapshot_of("$ ");
    open_without_history(&mut app, &mut hal, &snapshot);
    for _ in 0..3 {
        wait_us(&mut app, &mut hal, PREVIEW_PAUSE_US);
        hal.keys.push_back(Key::Char('x'));
        assert_eq!([0, 1].map(|y| row_text(&app, y)), ["$", ""]);
    }
    assert_eq!(opened(&app).preview().unwrap().0, u64::MAX);
    assert_eq!(hal.typed, "xx");
}

fn preview_stays_within_heap_budget(board: &Board) {
    let word = |i: usize| format!("\x1b[38;5;{};48;5;{}mwo", i % 256, i % 251);
    let line = |y: usize| {
        let end = if y + 1 < ROWS { "\x1b[0m\r\n" } else { "" };
        (0..25).map(|x| word(x * 11 + y * 7)).collect::<String>() + end
    };
    let parts = core::iter::once(String::from("\x1b[?1049h")).chain((0..ROWS).map(line));
    let mut hal = test_hal(blob(board, parts));
    let mut app = test_app();
    let start = (board.heap_use)().0;
    (board.reset_heap_peak)();
    open_without_history(&mut app, &mut hal, BOTH_SCREENS);
    for _ in 0..3 {
        wait_us(&mut app, &mut hal, PREVIEW_PAUSE_US);
    }
    let peak = (board.heap_use)().1 - start;
    assert!(row_text(&app, to_u16(ROWS) - 1).starts_with("wowowo"));
    assert!(!hal.reads.is_empty(), "it came in one piece");
    assert!(peak <= PANE_HEAP_BUDGET, "{PANE_HEAP_BUDGET} bytes of heap allowed: {peak}");
}

fn heap_stays_within_budget(board: &Board) {
    // Each line changes color ten times, like highlighted code.
    let word = |i: usize| format!("\x1b[38;5;{};48;5;{}mword123", i % 256, i % 251);
    let line = |y: usize| (0..10).map(|x| word(x * 11 + y * 7)).collect::<String>() + "\x1b[0m\r\n";
    let mut hal = test_hal(blob(board, (0..5000).map(line)));

    let start = (board.heap_use)().0;
    (board.reset_heap_peak)();
    let used = || (board.heap_use)().1 - start;
    let mut app = test_app();
    app.mode = AppMode::Terminal(OpenPane::loading(test_pane(), FontSize::Px8, app.cfg));
    let mut feed = |app: &mut TestApp, bytes: &[u8]| {
        hal.output.push_back(bytes.to_vec());
        assert!(block_on(app.step(&mut hal)));
        assert!(!matches!(app.mode, AppMode::Picker), "left the pane: {:?}", app.toast);
    };
    for chunk in BOTH_SCREENS.chunks(4096) {
        feed(&mut app, chunk);
    }
    assert!(!opened(&app).is_loading() && opened(&app).term().is_some());
    let opened = used();
    (0..60).for_each(|y| feed(&mut app, line(y).as_bytes()));
    feed(&mut app, b"\x1b[?1049l");
    (0..60).for_each(|y| feed(&mut app, line(y).as_bytes()));
    let running = used();
    let mut sb = block_on(open_history(&mut hal, &app)).unwrap().unwrap();
    while !sb.complete {
        block_on(backend::load_older_scrollback(&mut hal, &test_pane(), &mut sb)).unwrap();
    }
    let peak = used();

    assert!(
        peak <= PANE_HEAP_BUDGET,
        "{PANE_HEAP_BUDGET} bytes of heap allowed: {opened} opening a pane, {running} with output, {peak} with scrollback"
    );
}
