//! The live terminal, and rows of cells in general.

use core::ops::Range;
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize};

use pico_term_vt::num::to_u16;
use pico_term_vt::{CursorShape, HistoryPage, Rgb, RowCells, Screen, Terminal, VtError};

use crate::font::{FontSize, ascii_glyph, glyph};
use crate::prediction::Prediction;

use super::{DisplaySink, StripRenderer, is_light_rgb};

pub(super) const MAX_ROW_CELLS: usize = FontSize::Px8.cols() as usize;

/// A cell in the colors that it is drawn in.
#[derive(Clone, Copy)]
pub(super) struct RowCell {
    pub(super) col: u16,
    pub(super) ch: char,
    pub(super) fg: u16,
    pub(super) bg: u16,
    pub(super) underline: bool,
    pub(super) wide: bool,
    pub(super) is_cursor: bool,
}

impl RowCell {
    pub(super) const BLANK: Self =
        Self { col: 0, ch: ' ', fg: 0, bg: 0, underline: false, wide: false, is_cursor: false };
}

/// Text and background of a cell with these attributes.
#[inline]
pub(super) fn ink(fg: Rgb, bg: Rgb, bold: bool, faint: bool, invisible: bool) -> (u16, u16) {
    let bg_565 = bg.to_rgb565();
    if invisible {
        return (bg_565, bg_565);
    }
    let on_light_bg = is_light_rgb(bg);
    let fg = if bold {
        StripRenderer::brighten_rgb(fg, on_light_bg)
    } else if faint {
        StripRenderer::dim_rgb(fg, on_light_bg)
    } else {
        fg
    };
    (fg.to_rgb565(), bg_565)
}

/// Has room for a screen of colored text. Otherwise the writer has to wait for the reader.
const FRAME_WORDS: usize = 4 * 1024;
/// The most that a row takes: its number and length, and for each cell a place, a style and a
/// character of two words.
const MAX_ROW_WORDS: usize = 2 + MAX_ROW_CELLS * 6;

// What is no character is in the range of the surrogates, with a number in the lower byte.
/// The column of the next cell, if it is not right behind the last one.
const COLUMN: u16 = 0xD900;
/// The next cells look like this: the flags below, and then the text and the background.
const STYLE: u16 = 0xDA00;
/// The last cell comes so many more times.
const REPEAT: u16 = 0xDB00;
/// The upper half of a character above U+FFFF. The lower one follows.
const LARGE: u16 = 0xDC00;

const UNDERLINE: u16 = 1;
const WIDE: u16 = 2;
const CURSOR: u16 = 4;

/// Takes rows of the terminal from the core that has it to the one that draws them, which may start
/// with the first row while the others are still being read.
pub struct Frame {
    /// A ring. Each row has its number, how many words follow, and its cells.
    words: [AtomicU16; FRAME_WORDS],
    /// How many words of this frame were written, in whole rows, and how many of them read.
    written: AtomicUsize,
    read: AtomicUsize,
    /// No more rows come.
    ended: AtomicBool,
    /// Of what each row of the terminal showed when it was last written.
    row_hashes: [u64; FontSize::Px8.rows() as usize],
}

impl Default for Frame {
    fn default() -> Self {
        Self::new()
    }
}

impl Frame {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            words: [const { AtomicU16::new(0) }; FRAME_WORDS],
            written: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
            ended: AtomicBool::new(false),
            row_hashes: [0; FontSize::Px8.rows() as usize],
        }
    }

    /// Starts a frame with the rows that changed since the last one, or with all of them.
    pub fn start(
        &mut self,
        font: FontSize,
        term: &Terminal,
        prediction: &Prediction,
        full_redraw: bool,
    ) -> (FrameWriter<'_>, FrameReader<'_>) {
        *self.written.get_mut() = 0;
        *self.read.get_mut() = 0;
        *self.ended.get_mut() = false;

        let screen = term.screen();
        let (_, default_bg) = screen.default_colors();
        let mut cursor = screen.cursor();
        if let Some((x, _, text)) = prediction.shown() {
            cursor.x = x + to_u16(text.len());
        }
        let fallback_cursor = if is_light_rgb(default_bg) {
            Rgb { r: 37, g: 99, b: 205 }
        } else {
            Rgb { r: 235, g: 240, b: 255 }
        };
        let cursor_color = cursor.color.unwrap_or(fallback_cursor).to_rgb565();
        let (cols, rows) = screen.dims();
        let rows = rows.min(font.rows());
        let writer = FrameWriter {
            words: &self.words,
            written: &self.written,
            read: &self.read,
            ended: &self.ended,
            row_hashes: &mut self.row_hashes,
            at: 0,
            next_row: 0,
            rows,
            cols: cols.min(font.cols()),
            cursor: cursor.visible.then_some((cursor.x, cursor.y)),
            cursor_look: (cursor.shape as u64) << 32 | u64::from(cursor_color) << 16,
            full_redraw,
        };
        let reader = FrameReader {
            words: &self.words,
            written: &self.written,
            read: &self.read,
            ended: &self.ended,
            blank_rows: if full_redraw { rows..font.rows() } else { 0..0 },
            default_bg: default_bg.to_rgb565(),
            cursor_shape: cursor.shape,
            cursor_color,
        };
        (writer, reader)
    }
}

/// Reads the terminal, which must not change before this is done.
pub struct FrameWriter<'a> {
    words: &'a [AtomicU16; FRAME_WORDS],
    written: &'a AtomicUsize,
    read: &'a AtomicUsize,
    ended: &'a AtomicBool,
    row_hashes: &'a mut [u64; FontSize::Px8.rows() as usize],
    /// Where the next word goes.
    at: usize,
    next_row: u16,
    rows: u16,
    cols: u16,
    /// Its column and row, if it is visible.
    cursor: Option<(u16, u16)>,
    /// A number for its shape and color, without the lowest 16 bits.
    cursor_look: u64,
    full_redraw: bool,
}

/// The reader does not wait for more.
impl Drop for FrameWriter<'_> {
    fn drop(&mut self) {
        self.ended.store(true, Release);
    }
}

impl FrameWriter<'_> {
    /// Writes the next row, if there is one and room for it. Returns whether to call this again.
    ///
    /// # Errors
    /// If the terminal cannot give a row.
    pub fn write_row(
        &mut self,
        screen: &Screen<'_>,
        prediction: &Prediction,
    ) -> Result<bool, VtError> {
        if !self.has_room() {
            return Ok(true);
        }
        while self.next_row < self.rows {
            let y = self.next_row;
            let cursor_x = self.cursor.and_then(|(x, row)| (row == y).then_some(x));
            let cursor_look = cursor_x.map_or(0, |x| 1 << 63 | self.cursor_look | u64::from(x));
            let predicted = prediction.shown().filter(|&(_, row, _)| row == y);
            let seed = predicted.map_or(cursor_look, |(.., text)| {
                text.iter().fold(cursor_look, |seed, &ch| {
                    (seed ^ u64::from(ch)).wrapping_mul(0x100_0000_01B3)
                })
            });
            let hash = screen.row_hash(y, seed)?;
            self.next_row += 1;
            let shown = &mut self.row_hashes[usize::from(y)];
            if self.full_redraw || *shown != hash {
                *shown = hash;
                let start = self.at;
                self.push(y);
                self.push(0);
                self.push_cells(screen.row(y)?, predicted.map(|(x, _, text)| (x, text)), cursor_x);
                let len = to_u16(self.at - start - 2);
                self.words[(start + 1) % FRAME_WORDS].store(len, Relaxed);
                self.written.store(self.at, Release);
                break;
            }
        }
        Ok(self.next_row < self.rows)
    }

    /// Whether there is anything to draw.
    #[must_use]
    pub const fn has_written(&self) -> bool {
        self.at > 0
    }

    /// Whether [`Self::write_row`] can write one.
    #[must_use]
    pub fn has_room(&self) -> bool {
        FRAME_WORDS - (self.at - self.read.load(Acquire)) >= MAX_ROW_WORDS
    }

    fn push(&mut self, word: u16) {
        self.words[self.at % FRAME_WORDS].store(word, Relaxed);
        self.at += 1;
    }

    /// Adds the cells of a row, with the text that is `predicted` from a column on.
    fn push_cells(
        &mut self,
        mut row: RowCells<'_>,
        predicted: Option<(u16, &[u8])>,
        cursor_x: Option<u16>,
    ) {
        let mut next_col = 0;
        let mut style = None;
        // The last cell, and how often it came after that.
        let mut last: Option<(char, u16)> = None;
        let mut col = 0;
        while col < self.cols {
            // Most cells differ from the one before only in the character.
            if predicted.is_none()
                && cursor_x.is_none_or(|x| x != col && x + 1 != col)
                && let Some(ch) = row.next_char()
            {
                self.push_char(ch, &mut last);
                col += 1;
                next_col = col;
                continue;
            }
            let Some(mut cell) = row.next_cell() else {
                break;
            };
            let this_col = col;
            col += 1;
            if let Some((start, text)) = predicted
                && let Some(&ch) =
                    this_col.checked_sub(start).and_then(|index| text.get(usize::from(index)))
            {
                cell.ch = ch.into();
            }
            if cell.width == 0 {
                continue;
            }
            let wide = cell.width == 2 && col < self.cols;
            let is_cursor = cursor_x.is_some_and(|x| x == this_col || (wide && x == col));
            let (fg, bg) = match style {
                Some((_, fg, bg)) if row.looks_like_last() => (fg, bg),
                _ => ink(cell.fg, cell.bg, cell.bold, cell.faint, cell.invisible),
            };
            let flags = u16::from(cell.underline) * UNDERLINE
                + u16::from(wide) * WIDE
                + u16::from(is_cursor) * CURSOR;
            let new_style = Some((flags, fg, bg));
            if this_col != next_col {
                self.push(COLUMN | this_col);
                last = None;
            }
            if style != new_style {
                style = new_style;
                self.push(STYLE | flags);
                self.push(fg);
                self.push(bg);
                last = None;
            }
            self.push_char(cell.ch, &mut last);
            next_col = this_col + if wide { 2 } else { 1 };
        }
    }

    /// Adds a character that looks like the `last` one, if there is one, and is right behind it.
    #[inline]
    fn push_char(&mut self, ch: char, last: &mut Option<(char, u16)>) {
        if let Some((last, times)) = last
            && *last == ch
        {
            if *times > 0 {
                self.at -= 1;
            }
            *times += 1;
            let word = REPEAT | *times;
            self.push(word);
            return;
        }
        let code = u32::from(ch);
        if let Ok(code) = u16::try_from(code) {
            self.push(code);
        } else {
            self.push(LARGE | (code >> 16) as u16);
            self.push((code & 0xFFFF) as u16);
        }
        *last = Some((ch, 0));
    }
}

/// What [`StripRenderer::draw_frame`] draws.
pub struct FrameReader<'a> {
    words: &'a [AtomicU16; FRAME_WORDS],
    written: &'a AtomicUsize,
    read: &'a AtomicUsize,
    ended: &'a AtomicBool,
    /// Rows below those of the terminal.
    blank_rows: Range<u16>,
    default_bg: u16,
    cursor_shape: CursorShape,
    cursor_color: u16,
}

impl FrameReader<'_> {
    /// The number and the cells of the next row, if one is there.
    fn next_row<'a>(
        &self,
        cells: &'a mut [RowCell; MAX_ROW_CELLS],
    ) -> Option<(u16, &'a [RowCell])> {
        let start = self.read.load(Relaxed);
        if self.written.load(Acquire) == start {
            return None;
        }
        let word = |at: usize| self.words[at % FRAME_WORDS].load(Relaxed);
        let y = word(start);
        let mut at = start + 2;
        let end = at + usize::from(word(start + 1));
        let mut cell = RowCell::BLANK;
        let mut n_cells = 0;
        while at < end {
            let next = word(at);
            let low = next & 0xFF;
            at += 1;
            let mut times = 1;
            match next & 0xFF00 {
                COLUMN => {
                    cell.col = low;
                    continue;
                }
                STYLE => {
                    cell.underline = low & UNDERLINE != 0;
                    cell.wide = low & WIDE != 0;
                    cell.is_cursor = low & CURSOR != 0;
                    (cell.fg, cell.bg) = (word(at), word(at + 1));
                    at += 2;
                    continue;
                }
                REPEAT => times = low,
                LARGE => {
                    let code = u32::from(low) << 16 | u32::from(word(at));
                    cell.ch = char::from_u32(code).unwrap_or(' ');
                    at += 1;
                }
                _ => cell.ch = char::from_u32(next.into()).unwrap_or(' '),
            }
            for _ in 0..times {
                if let Some(to) = cells.get_mut(n_cells) {
                    *to = cell;
                    n_cells += 1;
                }
                cell.col += if cell.wide { 2 } else { 1 };
            }
        }
        self.read.store(end, Release);
        Some((y, &cells[..n_cells]))
    }
}

/// Reads the first `max_cols` columns of a row of the history.
fn read_cells<'a>(
    mut row: RowCells<'_>,
    max_cols: u16,
    cells: &'a mut [RowCell; MAX_ROW_CELLS],
) -> &'a [RowCell] {
    let mut n_cells = 0;
    for col in 0..max_cols {
        let Some(cell) = row.next_cell() else {
            break;
        };
        if cell.width == 0 || n_cells == MAX_ROW_CELLS {
            continue;
        }
        let (fg, bg) = ink(cell.fg, cell.bg, cell.bold, cell.faint, cell.invisible);
        let wide = cell.width == 2 && col + 1 < max_cols;
        cells[n_cells] =
            RowCell { col, ch: cell.ch, fg, bg, underline: cell.underline, wide, is_cursor: false };
        n_cells += 1;
    }
    &cells[..n_cells]
}

/// The rows of the scroll bar's thumb when line `top` of `total` is the first one on the screen.
pub(crate) fn scroll_thumb(top: usize, total: usize, rows: usize) -> Range<usize> {
    if total <= rows {
        return 0..rows;
    }
    let len = (rows * rows / total).clamp(2, rows);
    let max_top = total - rows;
    let start = top.min(max_top) * (rows - len) / max_top;
    start..start + len
}

impl StripRenderer {
    /// Draws the rows of `frame` that were written, and the others, too, if this `waits` for them. That
    /// is only for when another core writes them.
    pub fn draw_frame<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        frame: &mut FrameReader<'_>,
        waits: bool,
    ) {
        let mut row_cells = [RowCell::BLANK; MAX_ROW_CELLS];
        loop {
            // Before looking for a row: afterwards, there may have come one.
            let has_ended = !waits || frame.ended.load(Acquire);
            if let Some((y, cells)) = frame.next_row(&mut row_cells) {
                self.fill_strip(frame.default_bg);
                self.render_row(cells, frame.default_bg, frame.cursor_shape, frame.cursor_color);
                self.push_new_row(sink, y.into());
            } else if has_ended {
                break;
            } else {
                core::hint::spin_loop();
            }
        }
        let blank_rows = core::mem::take(&mut frame.blank_rows);
        if !blank_rows.is_empty() {
            self.fill_strip(frame.default_bg);
            for y in blank_rows {
                self.push_row(sink, y.into());
            }
        }
    }

    /// Draws the rows that changed since the last call with this `frame`, or all of them. Returns
    /// whether there were any.
    ///
    /// # Errors
    /// If the terminal cannot give a row.
    #[cfg(feature = "selftest")]
    pub fn draw_terminal<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        frame: &mut Frame,
        term: &Terminal,
        prediction: &Prediction,
        full_redraw: bool,
    ) -> Result<bool, VtError> {
        let (mut writer, mut reader) = frame.start(self.font, term, prediction, full_redraw);
        while writer.write_row(&term.screen(), prediction)? {
            if !writer.has_room() {
                self.draw_frame(sink, &mut reader, false);
            }
        }
        self.draw_frame(sink, &mut reader, false);
        Ok(writer.has_written())
    }

    /// Draws some of the terminal's `lines`, all of them in `page` or else in the terminal, from
    /// this row on. `thumb` is what [`scroll_thumb`] returned.
    pub(crate) fn draw_lines<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        term: &Terminal,
        page: Option<&HistoryPage>,
        lines: Range<u32>,
        first_row: usize,
        thumb: &Range<usize>,
    ) -> Result<(), VtError> {
        let screen = term.screen();
        let default_bg = screen.default_colors().1.to_rgb565();
        let mut row_cells = [RowCell::BLANK; MAX_ROW_CELLS];
        for (row, line) in (first_row..).zip(lines) {
            let cells = read_cells(screen.line(page, line)?, self.font.cols(), &mut row_cells);
            self.fill_strip(default_bg);
            self.render_row(cells, default_bg, CursorShape::Block, 0);
            self.push_history_row(sink, row, thumb);
        }
        Ok(())
    }

    /// Draws a row with the scroll bar at its end.
    pub(super) fn push_history_row<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        row: usize,
        thumb: &Range<usize>,
    ) {
        self.fill_scroll_bar(thumb.contains(&row));
        self.push_row(sink, row);
    }

    /// Draws the cells of a row over the default background.
    pub(super) fn render_row(
        &mut self,
        cells: &[RowCell],
        default_bg: u16,
        cursor_shape: CursorShape,
        cursor_color: u16,
    ) {
        let mut cells = cells.iter().peekable();
        while let Some(c) = cells.next() {
            if c.ch == ' ' && c.bg == default_bg && !c.is_cursor && !c.underline {
                continue;
            }
            let x = usize::from(c.col) * self.font.cell_w();
            let (fg, bg) = if c.is_cursor && cursor_shape == CursorShape::Block {
                (c.bg, cursor_color)
            } else {
                (c.fg, c.bg)
            };
            if !c.wide
                && !c.is_cursor
                && let Some(rows) = ascii_glyph(c.ch, self.font)
            {
                self.draw_bitmap(rows, x, self.font.cell_w(), fg, bg, c.underline);
                continue;
            }
            let g = glyph(c.ch, c.wide, self.font);
            // Scrollback has no cells after its text.
            let ends_text = c.col + 1 < self.font.cols() && c.bg == default_bg && !c.underline;
            let spread = g.spread.filter(|_| {
                !c.is_cursor
                    && match cells.peek() {
                        None => ends_text,
                        Some(_) => cells
                            .next_if(|next| {
                                next.ch == ' '
                                    && next.bg == c.bg
                                    && next.underline == c.underline
                                    && !next.is_cursor
                            })
                            .is_some(),
                    }
            });
            let width = self.font.cell_w() * if c.wide || spread.is_some() { 2 } else { 1 };
            let rows = spread.as_ref().unwrap_or(&g.rows);
            self.draw_bitmap(rows, x, width, fg, bg, c.underline);
            if c.is_cursor {
                self.draw_cursor_overlay(x, width, cursor_shape, cursor_color);
            }
        }
    }
}
