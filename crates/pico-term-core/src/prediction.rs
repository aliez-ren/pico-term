//! Shows typed text before the server echoes it, like mosh and pocket-term do.
//!
//! This only changes what is drawn, never the terminal. It starts after two echoes in a row were as
//! expected, and anything unexpected ends it, so that a password does not show up.

use pico_term_vt::Terminal;
use pico_term_vt::num::to_u16;

const MAX_LEN: usize = 16;
const ECHOES_NEEDED: u8 = 2;
/// After this long without an echo, the next one has to come first.
const TRUST_US: u64 = 2_000_000;
/// How long to wait for an echo.
const WAIT_US: u64 = 1_000_000;

#[derive(Default)]
pub struct Prediction {
    /// What was typed and not echoed yet, which starts at `x`, `y`.
    typed: [u8; MAX_LEN],
    len: usize,
    x: u16,
    y: u16,
    echoes: u8,
    echoed_at_us: u64,
    typed_at_us: u64,
    shown: bool,
    changed: bool,
}

impl Prediction {
    /// Column, row and text to draw. The cursor is after it.
    #[must_use]
    pub fn shown(&self) -> Option<(u16, u16, &[u8])> {
        (self.shown && self.len > 0).then(|| (self.x, self.y, &self.typed[..self.len]))
    }

    /// Returns whether [`Self::shown`] may have changed since the last call.
    pub fn take_changed(&mut self) -> bool {
        core::mem::take(&mut self.changed)
    }

    pub fn reset(&mut self) {
        self.changed |= self.shown().is_some();
        self.len = 0;
        self.echoes = 0;
    }

    /// `ch` is about to be sent. Anything else that is needs a [`Self::reset`].
    pub fn type_char(&mut self, term: &Terminal, cols: u16, ch: char, now_us: u64) {
        if self.len == 0 {
            let cursor = term.screen().cursor();
            if !cursor.visible || !row_continues_with(term, cursor.x, cursor.y, &[]) {
                return self.reset();
            }
            (self.x, self.y) = (cursor.x, cursor.y);
            self.typed_at_us = now_us;
            self.shown = self.echoes >= ECHOES_NEEDED && now_us - self.echoed_at_us <= TRUST_US;
        }
        let printable = ch == ' ' || ch.is_ascii_graphic();
        if !printable || self.len == MAX_LEN || self.x + to_u16(self.len) + 1 >= cols {
            return self.reset();
        }
        self.typed[self.len] = ch as u8;
        self.len += 1;
        self.changed |= self.shown;
    }

    /// Compares with the terminal, which may have new output.
    pub fn check(&mut self, term: &Terminal, now_us: u64) {
        if self.len == 0 {
            return;
        }
        let cursor = term.screen().cursor();
        let echoed = usize::from(cursor.x.wrapping_sub(self.x));
        if !cursor.visible
            || cursor.y != self.y
            || echoed > self.len
            || !row_continues_with(term, self.x, self.y, &self.typed[..echoed])
            || now_us - self.typed_at_us > WAIT_US
        {
            return self.reset();
        }
        if echoed > 0 {
            self.typed.copy_within(echoed..self.len, 0);
            self.len -= echoed;
            self.x = cursor.x;
            self.echoes = self.echoes.saturating_add(1);
            self.echoed_at_us = now_us;
            self.typed_at_us = now_us;
        }
    }
}

/// Whether row `y` has `text` at column `x`, and nothing after it.
fn row_continues_with(term: &Terminal, x: u16, y: u16, text: &[u8]) -> bool {
    let screen = term.screen();
    let Ok(mut cells) = screen.row(y) else {
        return false;
    };
    let mut text = text.iter();
    core::iter::from_fn(|| cells.next_cell())
        .skip(x.into())
        .all(|cell| cell.ch == text.next().map_or(' ', |&ch| ch.into()))
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::renderer::{DisplaySink, Frame, StripRenderer};
    use alloc::boxed::Box;
    use alloc::vec::Vec;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        text_shows_before_its_echo_after_two_echoes,
        shown_text_looks_like_its_echo,
        unechoed_text_never_shows,
        text_goes_away_when_something_else_comes,
    ];

    const COLS: u16 = 20;

    fn terminal(output: &str) -> Terminal {
        let mut term = Terminal::new(COLS, 4).unwrap();
        term.vt_write(output.as_bytes());
        term
    }

    /// Types `text`, with the echo of each character before the next.
    fn type_with_echo(p: &mut Prediction, term: &mut Terminal, text: &str) {
        for ch in text.chars() {
            p.type_char(term, COLS, ch, 0);
            term.vt_write(ch.encode_utf8(&mut [0; 4]).as_bytes());
            p.check(term, 0);
        }
    }

    fn text_shows_before_its_echo_after_two_echoes() {
        let mut term = terminal("$ ");
        let mut p = Prediction::default();
        p.type_char(&term, COLS, 'l', 0);
        assert_eq!(p.shown(), None);
        p.reset();
        type_with_echo(&mut p, &mut term, "ls");
        for ch in " -a".chars() {
            p.type_char(&term, COLS, ch, 0);
        }
        assert!(p.take_changed());
        assert_eq!(p.shown(), Some((4, 0, &b" -a"[..])));
        // Part of it comes.
        term.vt_write(b" -");
        p.check(&term, 0);
        assert_eq!(p.shown(), Some((6, 0, &b"a"[..])));
        term.vt_write(b"a");
        p.check(&term, 0);
        assert_eq!(p.shown(), None);
        // Not up to the edge, where the line may wrap.
        for ch in "0123456789".chars() {
            p.type_char(&term, COLS, ch, 0);
        }
        assert_eq!(p.shown(), Some((7, 0, &b"0123456789"[..])));
        p.type_char(&term, COLS, 'x', 0);
        p.type_char(&term, COLS, 'x', 0);
        p.type_char(&term, COLS, 'x', 0);
        assert_eq!(p.shown(), None);
    }

    fn shown_text_looks_like_its_echo() {
        /// And how many rows were drawn.
        struct Row0(Vec<u16>, usize);
        impl DisplaySink for Row0 {
            fn push_strip(&mut self, y: u16, _: u16, rgb565: &[u16]) {
                self.1 += 1;
                if y == 0 {
                    self.0 = rgb565.to_vec();
                }
            }
        }
        let mut term = terminal("$ ");
        let mut p = Prediction::default();
        type_with_echo(&mut p, &mut term, "ls");
        let mut renderer = StripRenderer::new();
        let mut row = Row0(Vec::new(), 0);
        let mut frame = Box::new(Frame::new());
        renderer.draw_terminal(&mut row, &mut frame, &term, &p, true).unwrap();
        let before = row.0.clone();
        for ch in " -a".chars() {
            p.type_char(&term, COLS, ch, 0);
        }
        row.1 = 0;
        assert_eq!(renderer.draw_terminal(&mut row, &mut frame, &term, &p, false), Ok(true));
        assert_eq!(row.1, 1);
        let shown = row.0.clone();
        assert_ne!(shown, before);
        term.vt_write(b" -a");
        p.check(&term, 0);
        renderer.draw_terminal(&mut row, &mut frame, &term, &p, true).unwrap();
        assert_eq!(row.0, shown);
    }

    fn unechoed_text_never_shows() {
        let mut term = terminal("$ ");
        let mut p = Prediction::default();
        type_with_echo(&mut p, &mut term, "su");
        // Enter
        p.reset();
        term.vt_write(b"\r\nPassword: ");
        for now in 0..20 {
            p.type_char(&term, COLS, 'x', now * 200_000);
            assert_eq!(p.shown(), None);
            p.check(&term, now * 200_000);
        }
        // Nor after a while, without Enter.
        let mut term = terminal("$ ");
        let mut p = Prediction::default();
        type_with_echo(&mut p, &mut term, "ab");
        p.type_char(&term, COLS, 'c', TRUST_US + 1);
        assert_eq!(p.shown(), None);
    }

    fn text_goes_away_when_something_else_comes() {
        for output in ["*", "\x1b[H", "\r\n", "\x1b[?25l", "abc"] {
            let mut term = terminal("$ ");
            let mut p = Prediction::default();
            type_with_echo(&mut p, &mut term, "ls");
            p.type_char(&term, COLS, 'a', 0);
            assert!(p.shown().is_some() && p.take_changed());
            term.vt_write(output.as_bytes());
            p.check(&term, 0);
            assert!(p.shown().is_none() && p.take_changed());
            // It has to earn trust again.
            p.type_char(&term, COLS, 'a', 0);
            assert_eq!(p.shown(), None);
        }
        // The echo does not come.
        let mut term = terminal("$ ");
        let mut p = Prediction::default();
        type_with_echo(&mut p, &mut term, "ls");
        p.type_char(&term, COLS, 'a', 0);
        p.check(&term, WAIT_US);
        assert!(p.shown().is_some());
        p.check(&term, WAIT_US + 1);
        assert_eq!(p.shown(), None);
    }
}
