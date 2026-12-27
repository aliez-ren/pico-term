//! Terminal history kept in PSRAM while the user browses it.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use pico_term_vt::Rgb;

use crate::font::FontSize;
use crate::herdr::Growth;
use crate::psram::PsramStore;
use crate::text;

pub(crate) const SCROLLBACK_PSRAM_BASE: usize = 3 * 1024 * 1024;
pub(crate) const SCROLLBACK_PSRAM_CAP: usize = 1024 * 1024 - SCROLLBACK_INDEX_BYTES;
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
    /// How to get older text from a server that cannot continue where it stopped.
    pub(crate) growth: Option<Growth>,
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
            growth: None,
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
    pub(crate) fn push_older_line<P: PsramStore>(&mut self, psram: &mut P, start: usize, mut end: usize) {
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
        entry[..4].copy_from_slice(&((start - self.window_start) as u32).to_le_bytes());
        entry[4..].copy_from_slice(&((end - start) as u32).to_le_bytes());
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

    /// Whether older text should be fetched now.
    pub(crate) fn wants_older(&self) -> bool {
        !self.complete
            && !self.stalled
            && (self.to_oldest || self.top_line < SCROLLBACK_LOOKAHEAD_PAGES * self.font.page_step())
    }

    /// Lines that will be available once everything is loaded, judging by the text so far.
    pub(crate) fn estimated_line_count(&self) -> usize {
        let loaded = self.total - self.loaded_from;
        if self.complete || loaded == 0 {
            return self.line_count;
        }
        let window = (self.total - self.window_start) as u64;
        let lines = self.line_count as u64 * window / loaded as u64;
        (lines as usize).clamp(self.line_count, SCROLLBACK_MAX_LINES)
    }

    pub(crate) fn position_label(&self) -> String {
        let last = (self.top_line + usize::from(self.font.rows())).min(self.line_count);
        if self.complete {
            format!("L{}-{}/{}", self.top_line + 1, last, self.line_count)
        } else if self.to_oldest && self.growth.is_some() {
            text::HISTORY_LOADING.into()
        } else if self.to_oldest {
            // Loading ends when either the line index or the text area is full.
            let loaded = (self.total - self.loaded_from) * 100 / (self.total - self.window_start);
            let lines = self.line_count * 100 / SCROLLBACK_MAX_LINES;
            text::history_loading(loaded.max(lines))
        } else {
            // Line numbers count from the oldest line, which is not known yet.
            format!("-{}/{}+", self.line_count - last, self.line_count)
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
