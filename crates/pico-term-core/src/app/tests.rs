//! Runs on the board. See `scripts/test.sh`.

mod fakes;
pub mod herdr;
pub mod history;
pub mod lists;
pub mod pages;
pub mod terminal;

use alloc::string::String;

use crate::app::servers::REFRESH_PAUSE_US;
use crate::app::{AppConfig, AppMode, PicoTermApp};
use crate::font::FontSize;
use crate::ime::Ime;
use crate::key::Key;
use crate::open_pane::OpenPane;
use crate::protocol::PaneEntry;

use fakes::{BlobHal, HERDR, REX};

// The tests use this font if they do not say otherwise.
const ROWS: usize = FontSize::Px8.rows() as usize;

const PAGE_STEP: usize = FontSize::Px8.page_step();

fn block_on<F: Future>(fut: F) -> F::Output {
    let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
    match core::pin::pin!(fut).poll(&mut cx) {
        core::task::Poll::Ready(out) => out,
        core::task::Poll::Pending => panic!("BlobHal never suspends"),
    }
}

type TestApp = PicoTermApp<crate::ime::SliceDictSource>;

fn test_pane() -> PaneEntry {
    PaneEntry {
        server_id: String::new(),
        session_id: String::new(),
        session_label: String::new(),
        window_id: String::new(),
        window_label: String::new(),
        block_id: String::new(),
        creator_name: String::new(),
        title: String::new(),
        folder_len: 0,
        agent: None,
        status: None,
        focused: true,
    }
}

fn herdr_pane() -> PaneEntry {
    PaneEntry { server_id: String::from(HERDR), block_id: String::from("t7"), ..test_pane() }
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

fn test_app() -> TestApp {
    let ime = Ime::new(None, crate::ime::UserDb::new(16));
    PicoTermApp::new(ime, AppConfig::default())
}

/// Steps until nothing is left to read, as long as no key is pressed.
fn settle(app: &mut TestApp, hal: &mut BlobHal) {
    for _ in 0..4 {
        hal.display.clock_us += REFRESH_PAUSE_US;
        assert!(block_on(app.step(hal)));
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
    let pane = app.tree.find_pane(REX, block).unwrap().clone();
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
