//! Browsing the history of a terminal.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use pico_term_vt::Rgb;
use pico_term_vt::num::to_u32;

use crate::font::FontSize;
use crate::psram::{PsramStore, SCROLLBACK_PSRAM_AREA};
use crate::text;

pub(crate) const SCROLLBACK_PSRAM_BASE: usize = SCROLLBACK_PSRAM_AREA.start;
pub(crate) const SCROLLBACK_PSRAM_CAP: usize =
    SCROLLBACK_PSRAM_AREA.end - SCROLLBACK_PSRAM_BASE - SCROLLBACK_INDEX_BYTES;
pub(crate) const SCROLLBACK_MAX_LINES: usize = 4096;
/// One line index entry: little-endian `u32` text offset + `u32` byte length.
pub(crate) const SCROLLBACK_INDEX_ENTRY: usize = 8;
pub(crate) const SCROLLBACK_INDEX_BYTES: usize = SCROLLBACK_MAX_LINES * SCROLLBACK_INDEX_ENTRY;
/// History text fetched at a time, going back from the newest line.
pub(crate) const SCROLLBACK_SEGMENT_BYTES: usize = 8 * 1024;
/// Limit for one response, measured as JSON: dense SGR text grows by ~1.4x.
/// Decoding a response briefly needs ~3.5x this much heap.
pub(crate) const SCROLLBACK_MAX_RESPONSE: usize = 12 * 1024;
/// Lines above the visible ones that carry multi-line ANSI styles into the view.
pub(crate) const SCROLLBACK_CONTEXT_LINES: usize = 4;
/// Older lines are fetched in the background while fewer than this many pages remain above the view.
const SCROLLBACK_LOOKAHEAD_PAGES: usize = 4;

/// What the user moves the view by.
#[derive(Clone, Copy)]
pub(crate) enum Scroll {
    Up(usize),
    Down(usize),
    ToOldest,
}

/// Returns the topmost line after `Scroll::Down(by)`, or `None` if that is back at the live screen,
/// which starts at line `live`.
fn scroll_down(top: usize, by: usize, live: usize) -> Option<usize> {
    let stays = if by == 1 { top < live } else { top + by < live };
    stays.then_some(top + by)
}

/// The history that the user browses.
pub(crate) enum Scrollback {
    /// Of a Rex pane, whose terminal has none.
    Text(PsramScrollback),
    /// That of the terminal.
    Lines(LineView),
}

/// The part of a terminal's history that is on our screen (see
/// [`Terminal::lines`](pico_term_vt::Terminal::lines)).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LineView {
    /// It starts with this line.
    Line(u32),
    /// It starts this many lines before the end, or with the oldest line.
    FromEnd(u32),
}

impl LineView {
    pub(crate) const OLDEST: Self = Self::FromEnd(u32::MAX);
    /// Stands for the lines while they arrive. No terminal has that many.
    const UNKNOWN: Range<u32> = 0..u32::MAX / 2;

    /// The view above the live screen.
    pub(crate) fn above_live(font: FontSize) -> Self {
        Self::FromEnd(u32::from(font.rows()) + to_u32(font.page_step()))
    }

    /// Stays at the same line from now on, although output follows.
    pub(crate) fn settle(&mut self, lines: &Range<u32>, font: FontSize) {
        if *self != Self::OLDEST {
            *self = Self::Line(self.top(lines, font));
        }
    }

    pub(crate) fn top(self, lines: &Range<u32>, font: FontSize) -> u32 {
        let last = lines.end.saturating_sub(font.rows().into()).max(lines.start);
        match self {
            Self::Line(line) => line,
            Self::FromEnd(count) => lines.end.saturating_sub(count),
        }
        .clamp(lines.start, last)
    }

    /// `lines` is `None` while they arrive. Returns whether the user goes on browsing.
    pub(crate) fn scroll(
        &mut self,
        scroll: Scroll,
        lines: Option<Range<u32>>,
        font: FontSize,
    ) -> bool {
        let is_known = lines.is_some();
        let lines = lines.unwrap_or(Self::UNKNOWN);
        let top = self.top(&lines, font);
        let top = match scroll {
            Scroll::Up(by) => top.saturating_sub(to_u32(by)).max(lines.start),
            Scroll::Down(by) => {
                let live = lines.end.saturating_sub(font.rows().into());
                match scroll_down(top as usize, by, live as usize) {
                    Some(top) => to_u32(top),
                    None => return false,
                }
            }
            Scroll::ToOldest => {
                *self = Self::OLDEST;
                return true;
            }
        };
        *self = if is_known { Self::Line(top) } else { Self::FromEnd(lines.end - top) };
        true
    }
}

/// `L1-39/200` for lines 1 to 39, `-39/200+` if there are older ones than these 200: line numbers
/// count from the oldest one.
pub(crate) fn position_label(shown: Range<usize>, count: usize, complete: bool) -> String {
    if complete {
        format!("L{}-{}/{count}", shown.start + 1, shown.end)
    } else {
        format!("-{}/{count}+", count - shown.end)
    }
}

/// Scrollback text fetched on demand, newest part first: `PageUp` shows a screen after a few KiB
/// however long the history is, and older text follows as the user scrolls towards it. Both the
/// text and its line index live in PSRAM, so browsing costs no heap beyond the lines on screen.
#[expect(clippy::struct_excessive_bools, reason = "independent facts about the history")]
pub struct PsramScrollback {
    pub(crate) base_addr: usize,
    /// Server result to read older text from (`None` if the whole history came at once).
    pub(crate) blob_id: Option<u64>,
    /// Length of the history text on the server.
    pub(crate) total: usize,
    /// Text offset stored at `base_addr`. Older text does not fit and is never fetched.
    pub(crate) window_start: usize,
    /// Text from here to `total` is in PSRAM.
    pub(crate) loaded_from: usize,
    /// End of the newest line that is not indexed yet.
    pub(crate) line_end: usize,
    /// `scan_from .. line_end` holds no line break.
    pub(crate) scan_from: usize,
    /// Ring slot of the oldest indexed line.
    pub(crate) first_line: usize,
    /// Indexed lines (at most the newest `SCROLLBACK_MAX_LINES`).
    pub(crate) line_count: usize,
    /// All the lines that fit are indexed.
    pub(crate) complete: bool,
    /// The server stopped answering, so older text stays unavailable.
    pub(crate) stalled: bool,
    /// Home was pressed: keep loading, then show the oldest line.
    pub(crate) to_oldest: bool,
    /// Topmost visible line index (`0 ..= max_top`).
    pub top_line: usize,
    /// Default `(fg, bg)` of the live terminal.
    pub(crate) default_colors: (Rgb, Rgb),
    /// `Terminal::joins_characters` of the live terminal.
    pub(crate) joins_characters: bool,
    pub(crate) font: FontSize,
}

impl PsramScrollback {
    pub(crate) fn new(
        base_addr: usize,
        total: usize,
        blob_id: Option<u64>,
        default_colors: (Rgb, Rgb),
        font: FontSize,
    ) -> Self {
        Self {
            base_addr,
            blob_id,
            total,
            window_start: total.saturating_sub(SCROLLBACK_PSRAM_CAP),
            loaded_from: total,
            line_end: total,
            scan_from: total,
            first_line: 0,
            line_count: 0,
            complete: false,
            stalled: false,
            to_oldest: false,
            top_line: 0,
            default_colors,
            joins_characters: false,
            font,
        }
    }

    pub(crate) fn text_addr(&self, offset: usize) -> usize {
        self.base_addr + (offset - self.window_start)
    }

    pub(crate) fn index_addr(&self, line: usize) -> usize {
        let slot = (self.first_line + line) % SCROLLBACK_MAX_LINES;
        self.base_addr + SCROLLBACK_PSRAM_CAP + slot * SCROLLBACK_INDEX_ENTRY
    }

    /// Stores text that starts at `offset`, dropping what lies outside the window.
    pub(crate) fn store_text<P: PsramStore>(&self, psram: &mut P, offset: usize, text: &[u8]) {
        let n = text.len().min(self.total.saturating_sub(offset));
        psram.write(self.text_addr(offset), &text[..n]);
    }

    /// Indexes the line `start .. end` in front of the others.
    pub(crate) fn push_older_line<P: PsramStore>(
        &mut self,
        psram: &mut P,
        start: usize,
        mut end: usize,
    ) {
        if end > start {
            let mut last = [0u8; 1];
            psram.read(self.text_addr(end - 1), &mut last);
            if last[0] == b'\r' {
                end -= 1;
            }
        }
        // Skip the empty lines after the newest text.
        if self.line_count == 0 && end == start {
            return;
        }
        if self.line_count == SCROLLBACK_MAX_LINES {
            self.complete = true;
            return;
        }
        self.first_line = (self.first_line + SCROLLBACK_MAX_LINES - 1) % SCROLLBACK_MAX_LINES;
        let mut entry = [0u8; SCROLLBACK_INDEX_ENTRY];
        entry[..4].copy_from_slice(&to_u32(start - self.window_start).to_le_bytes());
        entry[4..].copy_from_slice(&to_u32(end - start).to_le_bytes());
        psram.write(self.index_addr(0), &entry);
        self.line_count += 1;
        // Keep showing the same text.
        self.top_line += 1;
    }

    /// Indexes the lines in text just stored from `from` up to the previous `loaded_from`.
    /// `oldest` tells that no older text will follow.
    pub(crate) fn index_loaded<P: PsramStore>(&mut self, psram: &mut P, from: usize, oldest: bool) {
        self.loaded_from = from;
        let mut block = [0u8; 256];
        while self.scan_from > from && !self.complete {
            let n = block.len().min(self.scan_from - from);
            let start = self.scan_from - n;
            psram.read(self.text_addr(start), &mut block[..n]);
            for i in (0..n).rev().filter(|&i| block[i] == b'\n') {
                self.push_older_line(psram, start + i + 1, self.line_end);
                self.line_end = start + i;
            }
            self.scan_from = start;
        }
        if oldest && !self.complete {
            // A window that starts inside the text starts inside a line, too: leave that one out.
            if self.window_start == 0 {
                self.push_older_line(psram, 0, self.line_end);
            }
            self.complete = true;
        }
    }

    /// Returns `(text offset, byte length)` of an indexed line.
    pub(crate) fn line<P: PsramStore>(&self, psram: &mut P, line: usize) -> (usize, usize) {
        let mut e = [0u8; SCROLLBACK_INDEX_ENTRY];
        psram.read(self.index_addr(line), &mut e);
        (
            u32::from_le_bytes([e[0], e[1], e[2], e[3]]) as usize,
            u32::from_le_bytes([e[4], e[5], e[6], e[7]]) as usize,
        )
    }

    pub fn line_count(&self) -> usize {
        self.line_count
    }

    pub fn max_top_line(&self) -> usize {
        self.line_count.saturating_sub(self.font.rows().into())
    }

    /// Returns whether the user goes on browsing.
    pub(crate) fn scroll(&mut self, scroll: Scroll) -> bool {
        self.to_oldest = false;
        match scroll {
            Scroll::Up(by) => self.top_line = self.top_line.saturating_sub(by),
            Scroll::Down(by) => match scroll_down(self.top_line, by, self.max_top_line()) {
                Some(top) => self.top_line = top,
                None => return false,
            },
            Scroll::ToOldest => {
                self.top_line = 0;
                self.to_oldest = !self.complete && !self.stalled;
            }
        }
        true
    }

    /// Whether older text should be fetched now.
    pub(crate) fn wants_older(&self) -> bool {
        !self.complete
            && !self.stalled
            && (self.to_oldest
                || self.top_line < SCROLLBACK_LOOKAHEAD_PAGES * self.font.page_step())
    }

    /// Lines that will be available once everything is loaded, judging by the text so far.
    pub(crate) fn estimated_line_count(&self) -> usize {
        let loaded = self.total - self.loaded_from;
        if self.complete || loaded == 0 {
            return self.line_count;
        }
        let window = (self.total - self.window_start) as u64;
        let lines = self.line_count as u64 * window / loaded as u64;
        usize::try_from(lines).unwrap_or(usize::MAX).clamp(self.line_count, SCROLLBACK_MAX_LINES)
    }

    pub(crate) fn position_label(&self) -> String {
        let last = (self.top_line + usize::from(self.font.rows())).min(self.line_count);
        if self.to_oldest && !self.complete {
            // Loading ends when either the line index or the text area is full.
            let loaded = (self.total - self.loaded_from) * 100 / (self.total - self.window_start);
            let lines = self.line_count * 100 / SCROLLBACK_MAX_LINES;
            text::history_loading(loaded.max(lines))
        } else {
            position_label(self.top_line..last, self.line_count, self.complete)
        }
    }

    pub(crate) fn read_line_range<P: PsramStore>(
        &self,
        psram: &mut P,
        start: usize,
        end: usize,
    ) -> Vec<String> {
        let end = end.min(self.line_count);
        let start = start.min(end);
        let mut out = Vec::with_capacity(end - start);
        let mut buf = Vec::new();
        for line in start..end {
            let (off, len) = self.line(psram, line);
            // Allow up to 4 KiB per line so TrueColor ANSI SGR rows render untruncated.
            let n = len.min(4096);
            buf.resize(n, 0);
            if n > 0 {
                psram.read(self.base_addr + off, &mut buf);
                out.push(String::from_utf8_lossy(&buf).into_owned());
            } else {
                out.push(String::new());
            }
        }
        out
    }

    /// Reads the lines immediately preceding `top_line` to carry multi-line ANSI styles.
    pub(crate) fn read_context_lines<P: PsramStore>(&self, psram: &mut P) -> Vec<String> {
        let start = self.top_line.saturating_sub(SCROLLBACK_CONTEXT_LINES);
        self.read_line_range(psram, start, self.top_line)
    }

    pub(crate) fn read_visible_lines<P: PsramStore>(&self, psram: &mut P) -> Vec<String> {
        self.read_line_range(psram, self.top_line, self.top_line + usize::from(self.font.rows()))
    }
}
