//! The history of a pane on Rex, read into the PSRAM.

use alloc::format;
use alloc::string::String;

use pico_term_vt::{Rgb, Test, test_list};

use crate::app::AppMode;
use crate::backend;
use crate::psram::PsramStore;
use crate::scrollback::{PsramScrollback, SCROLLBACK_PSRAM_BASE, SCROLLBACK_SEGMENT_BYTES};
use crate::selftest::Board;

use super::fakes::{Blob, BlobHal, blob, test_hal};
use super::{PAGE_STEP, ROWS, TestApp, block_on, test_app, test_pane};

pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
    scrollback_holds_the_newest_lines_of_any_history,
    scrollback_opens_with_only_the_newest_text,
    scrollback_segments_may_start_inside_a_character,
];

pub(super) async fn open_history(
    hal: &mut BlobHal,
    app: &TestApp,
) -> Result<Option<PsramScrollback>, ()> {
    let colors = match &app.mode {
        AppMode::Terminal(open) => open.term().unwrap().default_colors(),
        _ => (Rgb::WHITE, Rgb::BLACK),
    };
    backend::open_scrollback(hal, &test_pane(), colors, app.renderer.font()).await
}

pub(super) fn open(blob: Blob) -> (BlobHal, Option<PsramScrollback>) {
    let mut hal = test_hal(blob);
    hal.psram.write(SCROLLBACK_PSRAM_BASE - 4, b"LIVE");
    hal.psram.write(SCROLLBACK_PSRAM_BASE + 1024 * 1024, b"DICT");
    let app = test_app();
    let sb = block_on(open_history(&mut hal, &app)).unwrap();
    (hal, sb)
}

fn load_all(hal: &mut BlobHal, sb: &mut PsramScrollback) {
    while !sb.complete {
        block_on(backend::load_older_scrollback(hal, &test_pane(), sb)).unwrap();
    }
    let mut guard = [0u8; 4];
    hal.psram.read(SCROLLBACK_PSRAM_BASE - 4, &mut guard);
    assert_eq!(&guard, b"LIVE");
    hal.psram.read(SCROLLBACK_PSRAM_BASE + 1024 * 1024, &mut guard);
    assert_eq!(&guard, b"DICT");
}

/// Returns the number of reads that started inside a character.
fn assert_holds_newest_lines(blob: Blob) -> usize {
    let (mut hal, sb) = open(blob);
    let mut sb = sb.expect("scrollback available");
    load_all(&mut hal, &mut sb);
    let want = hal.blob.newest_lines();
    assert_eq!(sb.line_count, want.len());
    for (i, (start, len)) in want.into_iter().enumerate() {
        // Only this much of a line can be shown.
        let want = hal.blob.read(start, len.min(4096));
        let got = sb.read_line_range(&mut hal.psram, i, i + 1);
        assert!(got[0].as_bytes() == want, "line {i}: {:?}", got[0]);
    }
    hal.reads.iter().filter(|read| !read.1).count()
}

fn scrollback_holds_the_newest_lines_of_any_history(board: &Board) {
    fn numbered(n: usize) -> impl Iterator<Item = String> {
        (1..=n).map(|i| format!("build step {i}\r\n"))
    }
    let text = |text: &str| core::iter::once(String::from(text));
    // Fits in one response, fits the line index, wraps the line index.
    assert_holds_newest_lines(blob(board, (0..45).map(|_| "x\r\n")));
    assert_holds_newest_lines(blob(board, numbered(300)));
    assert_holds_newest_lines(blob(board, numbered(30_000)));
    // Empty lines count, except those after the newest text.
    let gaps = numbered(50).chain(text("\r\n\r\n")).chain(numbered(20)).chain(text("\r\n\r\n"));
    assert_holds_newest_lines(blob(board, gaps));
    // More text than the text area holds, in fewer lines than the index holds.
    assert_holds_newest_lines(blob(board, (0..4000).map(|i| format!("{i:0>398}\r\n"))));
    // A line longer than several segments.
    let long = text(&"ab".repeat(18_000)).chain(text("\r\n"));
    assert_holds_newest_lines(blob(board, numbered(100).chain(long).chain(numbered(100))));
}

fn scrollback_opens_with_only_the_newest_text(board: &Board) {
    let blob = blob(board, (0..40_000).map(|i| format!("build step {i}\r\n")));
    let total = blob.len;
    let (mut hal, sb) = open(blob);
    let mut sb = sb.unwrap();
    assert_eq!(hal.reads.len(), 1, "one read covers the first view");
    assert!(hal.reads[0].0 >= total - SCROLLBACK_SEGMENT_BYTES);
    assert_eq!(sb.top_line, sb.max_top_line() - PAGE_STEP);
    let label = sb.position_label();
    assert!(label.starts_with(&format!("-{PAGE_STEP}/")), "{label}");

    // Loading older text leaves the view where it is.
    let before = sb.read_visible_lines(&mut hal.psram);
    load_all(&mut hal, &mut sb);
    assert_eq!(sb.read_visible_lines(&mut hal.psram), before);
    let last = 4096 - PAGE_STEP;
    let first = last + 1 - ROWS;
    assert_eq!(sb.position_label(), format!("L{first}-{last}/4096"));
    // 4096 lines take ~70 KiB, so the rest of the 700 KiB is never read.
    assert!(hal.reads.len() < 12, "{} reads", hal.reads.len());
}

fn scrollback_segments_may_start_inside_a_character(board: &Board) {
    let line = "40000 编译输出中文测试😀\r\n";
    // Segments are measured from the end, so grow the tail byte by byte across a whole line
    // to make their starts hit every alignment.
    let mut misaligned = 0;
    for pad in 1..=line.len() {
        let text = (0..1200).map(|i| format!("{i} 编译输出中文测试😀\r\n"));
        misaligned +=
            assert_holds_newest_lines(blob(board, text.chain([String::from("x").repeat(pad)])));
    }
    assert!(misaligned > 0, "test must cover reads that start inside a character");
}
