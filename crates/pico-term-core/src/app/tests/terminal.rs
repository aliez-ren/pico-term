//! The open pane.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering::Relaxed;

use pico_term_vt::memory::{OBJECTS_LEN, OBJECTS_PEAK, overflow};
use pico_term_vt::num::{to_u16, to_u32};
use pico_term_vt::{Terminal, Test, test_list};

use crate::app::PlatformHal;
use crate::app::terminal::{FRAME_MAX_US, FRAME_SILENCE_US, FRAME_US};
use crate::app::{AppMode, NOTICE_US};
use crate::backend;
use crate::events::RexNotification;
use crate::fixed::cut;
use crate::font::FontSize;
use crate::key::Key;
use crate::open_pane::{OpenPane, PREVIEW_ECHO_US, PREVIEW_PAUSE_US};
use crate::psram::{
    HISTORY_PSRAM_AREA, PARKED_PSRAM_AREA, PICOCALC_PSRAM_BYTES, SNAPSHOT_PSRAM_AREA,
};
use crate::scrollback::Scrollback;
use crate::selftest::Board;
use crate::snapshot_stream::{SnapshotAssembler, SnapshotEvent};

use super::fakes::{BlobHal, REX, blob, test_hal};
use super::history::open_history;
use super::{ROWS, TestApp, block_on, opened, row_text, test_app, test_pane};

pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
    output_bursts_are_drawn_in_few_frames_and_up_to_the_end,
    frames_are_drawn_when_they_are_complete,
    keys_are_sent_together_while_the_server_does_not_answer,
    nothing_is_drawn_in_standby_but_the_news_are_heard,
    lost_output_is_replaced_by_a_snapshot,
    screen_stays_current_while_history_arrives,
    old_servers_show_the_snapshot_while_history_arrives,
    preview_fits_the_memory,
    a_colorful_pane_fits_the_memory,
    random_output_fits_the_memory,
];

/// Opens a pane with `snapshot` and stops where its history would start. Returns the rest.
fn open_without_history<'a>(app: &mut TestApp, hal: &mut BlobHal, snapshot: &'a [u8]) -> &'a [u8] {
    app.mode = AppMode::Terminal(OpenPane::loading(test_pane(), FontSize::Px8));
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
        while !hal.output.is_empty() {
            assert!(block_on(app.step(hal)));
        }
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

/// Numbers that look random, but are the same every time.
struct Random(u32);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as usize % end
    }

    /// Something that takes memory in a terminal, or moves what is there.
    fn output(&mut self) -> String {
        let (a, b, c) = (self.below(100), self.below(256), self.below(256));
        let filler = |len: usize| "x".repeat(len);
        match self.below(40) {
            0..8 => (0..20)
                .map(|i| format!("\x1b[38;2;{b};{c};{i};48;5;{};{}m#中", (b + i) % 256, i % 10))
                .collect::<Vec<_>>()
                .concat(),
            8..12 => filler(self.below(300)),
            12..14 => format!("e{}", "\u{301}".repeat(self.below(40))).repeat(20),
            14 => "👩\u{200d}👩\u{200d}👧\u{200d}👦".repeat(a / 4),
            15..18 => "\r\n".repeat(a),
            18 => format!("\x1b[{};{}H", a / 2, b / 3),
            19 => format!("\x1b[{};{}r\x1b[{a}S\x1b[{}T", a / 8, a / 3, a / 2),
            20 => format!("\x1b[{}L\x1b[{}M\x1b[{}@\x1b[{}P", a / 3, a / 4, a, a / 2),
            21 => format!("\x1b[?69h\x1b[{};{}s\x1b[{a}S\x1b[?69l", a / 8, a / 2),
            22 => String::from("\x1b[?1049h"),
            23 => String::from("\x1b[?1049l"),
            24 => String::from(["\x1b[?47h", "\x1b[?47l", "\x1b[?1047h", "\x1b[?1047l"][a % 4]),
            25 => String::from(["\x1b[2J", "\x1b[3J", "\x1b[J", "\x1b[22J"][a % 4]),
            26 if a < 20 => String::from("\x1bc"),
            27 => format!("\x1b]0;{}\x07\x1b]7;file://{}\x07", filler(b * 20), filler(c)),
            28 => format!("\x1b]8;id={a};http://{}\x1b\\link\x1b]8;;\x1b\\", filler(b)),
            29 => (0..a)
                .map(|i| format!("\x1b]4;{i};#0{b:02x}0{c:02x}\x07"))
                .collect::<Vec<_>>()
                .concat(),
            30 => format!("\x1b]4{}\x07", ";1;red;2;?".repeat(b)),
            31 => format!("\x1b]52;c;{}\x07", filler(b * 40)),
            32 => format!("\x1bP+q{}\x1b\\\x1bP$qm\x1b\\", "544e;".repeat(b)),
            33 => format!("\x1b_Ga=T,f=24,s=10,v=10;{}\x1b\\", filler(b * 16)),
            34 => format!("\x1b[?40h\x1b[?3{}", if a < 50 { 'h' } else { 'l' }),
            35 => "\x1b[>31u\x1b7\x1b[?2027h\x1bH\x1b[>4;2m".repeat(a / 10),
            36 => format!("\x1b[{}b\x1b[{a}X\x1b[1;1H", b * 8),
            37 => format!("\x1b]133;A\x07$ \x1b]133;B\x07{}\x1b]133;C\x07", filler(a)),
            38 => String::from("\x1b(0lqqk\x1b(B\x1bM\x1bD\x1bE\x1b#8"),
            // In the middle of something, for a snapshot.
            _ => {
                String::from(["\x1b]0;half", "\x1b[38;2;1", "\x1bPq#0", "\x1b_Gf=100;AAAA"][a % 4])
            }
        }
    }
}

/// The memory of the terminals is all that a pane gets, whatever its program does. Without the PSRAM
/// for the other screen, there would have to be more of it.
fn random_output_fits_the_memory(board: &Board) {
    let mut psram = board.psram(PICOCALC_PSRAM_BYTES);
    let mut random = Random(4711);
    overflow::take();
    OBJECTS_PEAK.store(0, Relaxed);
    let mut peak = 0;
    for round in 0..4 {
        let font = FontSize::ALL[round % 2];
        let mut term = Terminal::new(font.cols(), font.rows()).unwrap();
        // As herdr-core and Rex have it.
        let keeps_history = round % 4 < 2;
        if keeps_history {
            term.keep_history(HISTORY_PSRAM_AREA).unwrap();
        }
        for i in 0..300 {
            let output = random.output();
            term.vt_write_with(&mut psram, PARKED_PSRAM_AREA, output.as_bytes());
            assert_eq!(overflow::take(), 0, "round {round}, output {i}: {output:?}");
            if i % 16 == 0 && keeps_history && !term.on_alternate_screen() {
                let lines = term.lines();
                let line = lines.start + to_u32(random.below(lines.len()));
                let page = term.load_history(&mut psram, line).unwrap();
                term.screen().line(page.as_ref(), line).unwrap();
            }
            if i % 50 == 49 && !keeps_history {
                drop(term);
                peak = peak.max(OBJECTS_PEAK.load(Relaxed));
                // A server has more memory, and maybe another size.
                let (cols, rows) = [(font.cols(), font.rows()), (100, 45), (30, 10)][i / 50 % 3];
                let mut server = Terminal::new(cols, rows).unwrap();
                (0..40).for_each(|_| server.vt_write(random.output().as_bytes()));
                // Our own encoder cannot be in the middle of a sequence.
                server.vt_write(b"\x18");
                let snapshot = server.encode_snapshot(96 * 1024).unwrap();
                drop(server);
                overflow::take();
                OBJECTS_PEAK.store(0, Relaxed);
                let size = (font.cols(), font.rows());
                let mut assembler = SnapshotAssembler::new(size, SNAPSHOT_PSRAM_AREA);
                let event = assembler.push(&mut psram, &snapshot);
                let Ok(Some(SnapshotEvent::Ready { terminal, .. })) = event else {
                    panic!("round {round}, output {i}: no terminal: {:?}", event.err());
                };
                term = terminal;
            }
            assert_eq!(overflow::take(), 0, "round {round}, after output {i}");
        }
    }
    let peak = peak.max(OBJECTS_PEAK.load(Relaxed));
    // It could be in pieces.
    assert!(peak <= OBJECTS_LEN * 4 / 5, "{peak} bytes of {OBJECTS_LEN}");
}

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
    hal.display.clock_us += FRAME_US;
    assert!(run(&mut hal, &["\x1b[?2026h", "\r\none\x1b[?2026l", "\x1b[?2026h\r\ntwo"]) > 0);
    // Also if all of it comes at once.
    for _ in 0..3 {
        hal.display.clock_us += FRAME_US;
        let next = "\r\nnext\x1b[?2026l\x1b[?2026h";
        assert!(run(&mut hal, &[&next.repeat(3)]) >= 3);
    }
    // A program that stops in the middle of one does not hide what it said for long.
    hal.display.clock_us += FRAME_SILENCE_US;
    assert!(run(&mut hal, &[]) > 0);
    // Neither does one that never ends it.
    assert_eq!(run(&mut hal, &["\r\nthree"]), 0);
    hal.display.clock_us += FRAME_MAX_US;
    assert!(run(&mut hal, &["\r\nfour"]) > 0);
}

fn keys_are_sent_together_while_the_server_does_not_answer(board: &Board) {
    let mut app = test_app();
    let term = Terminal::new(FontSize::Px8.cols(), FontSize::Px8.rows()).unwrap();
    app.mode = AppMode::Terminal(OpenPane::showing(term, test_pane(), None));
    let mut hal = test_hal(blob(board, [""]));
    assert!(block_on(app.step(&mut hal)));
    // The app asks twice in each step, as it does so while it draws, too.
    hal.answers_late = 3;
    let mut sent = Vec::new();
    for ch in "abcdefgh".chars() {
        hal.keys.push_back(Key::Char(ch));
        // The screen goes on meanwhile.
        hal.display.clock_us += FRAME_US;
        hal.output.push_back(b"x".to_vec());
        let before = hal.display.strips;
        assert!(block_on(app.step(&mut hal)));
        assert!(hal.display.strips > before);
        sent.push(hal.typed.len());
    }
    assert_eq!(sent, [1, 1, 3, 3, 5, 5, 7, 7]);
    for _ in 0..4 {
        assert!(block_on(app.step(&mut hal)));
    }
    assert_eq!(hal.typed, "abcdefgh");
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

    // 1000 chunks in 1000 ms, and a strip per ms, which is slower than the display.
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
    hal.news.push_back(RexNotification {
        server_id: REX,
        session_id: cut("s"),
        block_id: cut("other"),
        summary: cut("Done"),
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
    let expected = backend::new_terminal(app.renderer.theme(), FontSize::Px8).unwrap();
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

fn preview_fits_the_memory(board: &Board) {
    let word = |i: usize| format!("\x1b[38;5;{};48;5;{}mwo", i % 256, i % 251);
    let line = |y: usize| {
        let end = if y + 1 < ROWS { "\x1b[0m\r\n" } else { "" };
        (0..25).map(|x| word(x * 11 + y * 7)).collect::<String>() + end
    };
    let parts = core::iter::once(String::from("\x1b[?1049h")).chain((0..ROWS).map(line));
    let mut hal = test_hal(blob(board, parts));
    let mut app = test_app();
    overflow::take();
    open_without_history(&mut app, &mut hal, BOTH_SCREENS);
    for _ in 0..3 {
        wait_us(&mut app, &mut hal, PREVIEW_PAUSE_US);
    }
    assert_eq!(overflow::take(), 0);
    assert!(row_text(&app, to_u16(ROWS) - 1).starts_with("wowowo"));
    assert!(!hal.reads.is_empty(), "it came in one piece");
}

fn a_colorful_pane_fits_the_memory(board: &Board) {
    // Each line changes color ten times, like highlighted code.
    let word = |i: usize| format!("\x1b[38;5;{};48;5;{}mword123", i % 256, i % 251);
    let line = |y: usize| (0..10).map(|x| word(x * 11 + y * 7)).collect::<String>() + "\x1b[0m\r\n";
    let mut hal = test_hal(blob(board, (0..5000).map(line)));

    let mut app = test_app();
    overflow::take();
    app.mode = AppMode::Terminal(OpenPane::loading(test_pane(), FontSize::Px8));
    let mut feed = |app: &mut TestApp, bytes: &[u8]| {
        hal.output.push_back(bytes.to_vec());
        while !hal.output.is_empty() {
            assert!(block_on(app.step(&mut hal)));
            assert!(!matches!(app.mode, AppMode::Picker), "left the pane: {:?}", app.toast);
        }
    };
    for chunk in BOTH_SCREENS.chunks(4096) {
        feed(&mut app, chunk);
    }
    assert!(!opened(&app).is_loading() && opened(&app).term().is_some());
    (0..60).for_each(|y| feed(&mut app, line(y).as_bytes()));
    feed(&mut app, b"\x1b[?1049l");
    (0..60).for_each(|y| feed(&mut app, line(y).as_bytes()));
    let mut sb = block_on(open_history(&mut hal, &app)).unwrap().unwrap();
    while !sb.complete {
        block_on(backend::load_older_scrollback(&mut hal, &test_pane(), &mut sb)).unwrap();
    }
    assert_eq!(overflow::take(), 0);
}
