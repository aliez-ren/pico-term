//! Runs on the board. See `scripts/test.sh`.

mod fakes;
pub mod herdr;
pub mod history;
pub mod lists;
pub mod pages;
pub mod terminal;

use alloc::boxed::Box;
use alloc::string::String;

use pico_term_vt::{Test, test_list};

use crate::app::servers::REFRESH_PAUSE_US;
use crate::app::{AppMode, PicoTermApp, frame_end};
use crate::config::{InputMethods, ServerId};
use crate::fixed::cut;
use crate::font::FontSize;
use crate::ime::{DictFile, Ime, InputMethod, SliceDictSource};
use crate::key::Key;
use crate::open_pane::OpenPane;
use crate::panes::{Id, MAX_PANES, Title};
use crate::tree::PaneEntry;

use fakes::{BlobHal, HERDR, REX};

// The tests use this font if they do not say otherwise.
const ROWS: usize = FontSize::Px8.rows() as usize;
const PAGE_STEP: usize = FontSize::Px8.page_step();

pub const TESTS: &[Test] = &test_list![frames_end_where_the_program_says];

fn frames_end_where_the_program_says() {
    for (output, end) in [
        (&b""[..], None),
        (b"what? \x1b[31m?2026l", None),
        (b"?2026l \x1b?2026l", None),
        (b"\x1b[?2026h \x1b[?2026", None),
        (b"\x1b[?2026l", Some(8)),
        (b"\x1b[?2026h? \x1b[?25l\x1b[?2026l\x1b[?2026l", Some(24)),
    ] {
        assert_eq!(frame_end(output), end, "{}", output.escape_ascii());
    }
}

#[expect(clippy::unnecessary_box_pin, reason = "it is not on the stack of the board either")]
fn block_on<F: Future>(fut: F) -> F::Output {
    let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
    match Box::pin(fut).as_mut().poll(&mut cx) {
        core::task::Poll::Ready(out) => out,
        core::task::Poll::Pending => panic!("BlobHal never suspends"),
    }
}

type TestApp = PicoTermApp<SliceDictSource>;

fn test_pane() -> PaneEntry {
    PaneEntry {
        server_id: ServerId::of(""),
        session_id: Id::new(),
        session_label: Title::new(),
        window_id: Id::new(),
        window_label: Title::new(),
        block_id: Id::new(),
        title: Title::new(),
        folder_len: 0,
        agent: None,
        status: None,
        focused: true,
    }
}

fn herdr_pane() -> PaneEntry {
    PaneEntry { server_id: HERDR, block_id: cut("t7"), ..test_pane() }
}

fn opened(app: &TestApp) -> &OpenPane {
    match &app.mode {
        AppMode::Terminal(open) => open,
        _ => panic!("no open pane"),
    }
}

fn row_text(app: &TestApp, y: u16) -> String {
    let screen = opened(app).term().unwrap().screen();
    let mut row = screen.row(y).unwrap();
    let text: String = core::iter::from_fn(|| row.next_cell()).map(|cell| cell.ch).collect();
    String::from(text.trim_end())
}

/// Not on the stack, as it is not there on the board.
fn test_app() -> Box<TestApp> {
    test_app_with(crate::ime::dict::tests::FILES)
}

fn test_app_with(files: &'static [(DictFile, &'static [u8])]) -> Box<TestApp> {
    let dictionaries = SliceDictSource::new(files);
    let ime = Ime::new(dictionaries, crate::ime::userdb::tests::userdb(16));
    Box::new(PicoTermApp::new(ime))
}

/// Steps until nothing is left to read, as long as no key is pressed.
fn settle(app: &mut TestApp, hal: &mut BlobHal) {
    for _ in 0..4 {
        hal.display.clock_us += REFRESH_PAUSE_US;
        assert!(block_on(app.step(hal)));
        // Three questions for each pane, and some more.
        for _ in 0..4 * MAX_PANES {
            if app.reading.is_none() {
                break;
            }
            assert!(block_on(app.step(hal)));
        }
        assert!(app.reading.is_none());
    }
}

fn press(app: &mut TestApp, hal: &mut BlobHal, keys: impl IntoIterator<Item = Key>) {
    hal.keys.extend(keys);
    assert!(block_on(app.step(hal)));
}

fn open_block(app: &TestApp) -> Option<&str> {
    match &app.mode {
        AppMode::Terminal(open) => Some(&open.pane().block_id),
        _ => None,
    }
}

fn open_from_list(app: &mut TestApp, hal: &mut BlobHal, block: &str) {
    let pane = app.tree.find_pane(REX, block).unwrap().entry();
    app.tree.select_pane(&pane);
    press(app, hal, [Key::Enter]);
    assert_eq!(open_block(app), Some(block));
}

/// Goes on until there is nothing more to draw.
fn draw_all(app: &mut TestApp, hal: &mut BlobHal) {
    for _ in 0..50 {
        assert!(block_on(app.step(hal)));
    }
    assert!(hal.output.is_empty());
}

fn methods(methods: &[InputMethod]) -> InputMethods {
    methods.iter().copied().collect()
}
