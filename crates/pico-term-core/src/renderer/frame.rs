//! What the terminal shows on the screen, cell by cell. One core compares it with the terminal and notes
//! where they differ, and the other one draws only that.

use core::ops::Range;
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU32};

use pico_term_vt::num::{to_u16, to_u32};
use pico_term_vt::{CursorInfo, CursorShape, Rgb, RowCells, Screen, Terminal, VtError};

use crate::font::FontSize;
use crate::prediction::Prediction;

use super::is_light_rgb;
use super::terminal::{MAX_ROW_CELLS, RowCell, ink};

const MAX_ROWS: usize = FontSize::Px8.rows() as usize;

/// The upper bits of a character, whose others are apart from this.
const CHAR_SHIFT: u32 = 24;
const CHAR: u32 = 0x1F << CHAR_SHIFT;
const UNDERLINE: u32 = 1 << 29;
/// It takes the next cell as well, whose character is [`COVERED`].
const WIDE: u32 = 1 << 30;
/// The background is that of the terminal, to the last bit.
const DEFAULT_BG: u32 = 1 << 31;

const COVERED: u16 = 0;
const BLANK: u16 = b' ' as u16;

/// How a cell looks: 12 bits each for the color of the text and for the background, and those above.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Look(u32);

/// The background of the terminal, which is the only one that has all of its bits.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct DefaultBg {
    rgb: Rgb,
    /// The color that others have if this is the nearest one that they can have.
    nearest: u32,
    pub(super) rgb565: u16,
}

impl DefaultBg {
    pub(super) const fn new(rgb: Rgb) -> Self {
        Self { rgb, nearest: to_12_bits(rgb), rgb565: rgb.to_rgb565() }
    }
}

/// The nearest color with 4 bits for each part.
const fn to_12_bits(color: Rgb) -> u32 {
    const fn part(part: u8) -> u32 {
        (part as u32 * 15 + 135) >> 8
    }
    part(color.r) << 8 | part(color.g) << 4 | part(color.b)
}

#[expect(clippy::cast_possible_truncation, reason = "it is made of 16 bits")]
const fn to_rgb565(color: u32) -> u16 {
    let (r, g, b) = (color >> 8 & 15, color >> 4 & 15, color & 15);
    ((r << 1 | r >> 3) << 11 | (g << 2 | g >> 2) << 5 | (b << 1 | b >> 3)) as u16
}

impl Look {
    /// Of an empty cell.
    const EMPTY: Self = Self(DEFAULT_BG);

    #[inline]
    pub(super) fn new((fg, bg): (Rgb, Rgb), default_bg: &DefaultBg) -> Self {
        let bg = if bg == default_bg.rgb { DEFAULT_BG } else { to_12_bits(bg) << 12 };
        Self(to_12_bits(fg) | bg)
    }

    /// The same without what a blank does not show.
    const fn of_blank(self) -> Self {
        if self.0 & UNDERLINE == 0 { Self(self.0 & !0xFFF) } else { self }
    }

    /// Text and background, as the display gets them.
    #[inline]
    pub(super) const fn colors(self, default_bg: &DefaultBg) -> (u16, u16) {
        let (fg, bg) = (self.0 & 0xFFF, self.0 >> 12 & 0xFFF);
        // Text in the color of the background has no edge there.
        let fg = if fg == default_bg.nearest { default_bg.rgb565 } else { to_rgb565(fg) };
        let bg = if self.0 & DEFAULT_BG != 0 { default_bg.rgb565 } else { to_rgb565(bg) };
        (fg, bg)
    }
}

/// Where the cursor is, and how it looks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Cursor {
    pub(super) x: u16,
    pub(super) y: u16,
    pub(super) shape: CursorShape,
    pub(super) color: u16,
}

impl Cursor {
    /// If it is visible.
    fn new(info: &CursorInfo, prediction: &Prediction, default_bg: Rgb) -> Option<Self> {
        let x = prediction.shown().map_or(info.x, |(x, _, text)| x + to_u16(text.len()));
        let fallback = if is_light_rgb(default_bg) {
            Rgb { r: 37, g: 99, b: 205 }
        } else {
            Rgb { r: 235, g: 240, b: 255 }
        };
        let color = info.color.unwrap_or(fallback).to_rgb565();
        info.visible.then_some(Self { x, y: info.y, shape: info.shape, color })
    }

    /// A number for all of it but the row.
    fn number(self) -> u64 {
        1 << 63 | (self.shape as u64) << 32 | u64::from(self.color) << 16 | u64::from(self.x)
    }
}

/// What both cores have at the same time. Each row belongs to the writer until it is `done`, and after that
/// to the reader.
struct Cells {
    /// The lower 16 bits of the characters, and the [`Look`]s.
    text: [[AtomicU16; MAX_ROW_CELLS]; MAX_ROWS],
    looks: [[AtomicU32; MAX_ROW_CELLS]; MAX_ROWS],
    /// Which parts of each row changed: a bit for every few cells, see [`part_len`].
    changed: [AtomicU32; MAX_ROWS],
    /// How many rows of this frame the reader may look at.
    done: AtomicU16,
    /// No more of them come.
    ended: AtomicBool,
}

/// How many cells the bits of [`Cells::changed`] are for. To tell the display where something goes takes as
/// long as one or two cells do, so it would not help to be more exact.
const fn part_len(font: FontSize) -> u16 {
    font.cols().div_ceil(32)
}

impl Cells {
    /// Whether what is drawn there may reach into the next cell. Only that of ASCII surely does not.
    #[inline]
    fn may_reach_out(&self, x: usize, y: usize) -> bool {
        self.text[y][x].load(Relaxed) >= 0x80 || self.looks[y][x].load(Relaxed) & CHAR != 0
    }

    /// Whether what is in the cell before may reach into this one.
    fn may_be_covered(&self, x: usize, y: usize) -> bool {
        matches!(self.text[y][x].load(Relaxed), COVERED | BLANK)
            && self.looks[y][x].load(Relaxed) & CHAR == 0
            && x.checked_sub(1).is_some_and(|x| self.may_reach_out(x, y))
    }
}

/// The screen of the terminal, as it was drawn last.
pub struct Frame {
    cells: Cells,
    /// Of what each row of the terminal showed at that time.
    row_hashes: [u32; MAX_ROWS],
    cursor: Option<Cursor>,
    default_bg: DefaultBg,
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
            cells: Cells {
                text: [const { [const { AtomicU16::new(0) }; MAX_ROW_CELLS] }; MAX_ROWS],
                looks: [const { [const { AtomicU32::new(0) }; MAX_ROW_CELLS] }; MAX_ROWS],
                changed: [const { AtomicU32::new(0) }; MAX_ROWS],
                done: AtomicU16::new(0),
                ended: AtomicBool::new(false),
            },
            row_hashes: [0; MAX_ROWS],
            cursor: None,
            default_bg: DefaultBg::new(Rgb::BLACK),
        }
    }

    /// Starts a frame with what changed since the last one, or with everything.
    pub fn start(
        &mut self,
        font: FontSize,
        term: &Terminal,
        prediction: &Prediction,
        full_redraw: bool,
    ) -> (FrameWriter<'_>, FrameReader<'_>) {
        *self.cells.done.get_mut() = 0;
        *self.cells.ended.get_mut() = false;

        let screen = term.screen();
        let default_bg = DefaultBg::new(screen.default_colors().1);
        let full_redraw = full_redraw || default_bg != self.default_bg;
        self.default_bg = default_bg;
        let cursor = Cursor::new(&screen.cursor(), prediction, default_bg.rgb);
        let cursor_before = core::mem::replace(&mut self.cursor, cursor);
        let cursors = if cursor == cursor_before { [None; 2] } else { [cursor_before, cursor] };
        let (cols, rows) = screen.dims();
        let rows = rows.min(font.rows());
        let writer = FrameWriter {
            cells: &self.cells,
            row_hashes: &mut self.row_hashes,
            next_row: 0,
            rows,
            cols: cols.min(font.cols()).into(),
            screen_cols: font.cols().into(),
            part_len: part_len(font).into(),
            cursor,
            cursors,
            default_bg,
            full_redraw,
            has_changes: false,
        };
        let reader = FrameReader {
            cells: &self.cells,
            next_row: 0,
            cols: font.cols().into(),
            part_len: part_len(font).into(),
            blank_rows: if full_redraw { rows..font.rows() } else { 0..0 },
            default_bg,
            cursor,
        };
        (writer, reader)
    }
}

/// Reads the terminal, which must not change before this is done.
pub struct FrameWriter<'a> {
    cells: &'a Cells,
    row_hashes: &'a mut [u32; MAX_ROWS],
    next_row: u16,
    rows: u16,
    /// Of the terminal, and of the screen.
    cols: usize,
    screen_cols: usize,
    part_len: usize,
    cursor: Option<Cursor>,
    /// The one that has to go, and the one that comes.
    cursors: [Option<Cursor>; 2],
    default_bg: DefaultBg,
    full_redraw: bool,
    has_changes: bool,
}

/// The reader does not wait for more.
impl Drop for FrameWriter<'_> {
    fn drop(&mut self) {
        self.cells.ended.store(true, Release);
    }
}

impl FrameWriter<'_> {
    /// Goes on up to the end of the next row that looks different. Returns whether there are more rows.
    ///
    /// # Errors
    /// If the terminal cannot give a row.
    pub fn write_row(
        &mut self,
        screen: &Screen<'_>,
        prediction: &Prediction,
    ) -> Result<bool, VtError> {
        while self.next_row < self.rows {
            let y = self.next_row;
            let is_here = |cursor: &Cursor| cursor.y == y;
            let cursor_number = self.cursor.filter(is_here).map_or(0, Cursor::number);
            let predicted = prediction.shown().filter(|&(_, row, _)| row == y);
            let seed = predicted.map_or(cursor_number, |(.., text)| {
                text.iter().fold(cursor_number, |seed, &ch| {
                    (seed ^ u64::from(ch)).wrapping_mul(0x100_0000_01B3)
                })
            });
            // The lower half depends on all of it.
            #[expect(clippy::cast_possible_truncation, reason = "half of it is enough")]
            let hash = screen.row_hash(y, seed)? as u32;
            let mut changed = 0;
            if self.full_redraw || self.row_hashes[usize::from(y)] != hash {
                let predicted = predicted.map(|(x, _, text)| (usize::from(x), text));
                changed = self.write_cells(y.into(), screen.row(y)?, predicted);
                for cursor in self.cursors.iter().flatten().filter(|cursor| is_here(cursor)) {
                    changed |= self.around(cursor.x.into(), y.into());
                }
                self.row_hashes[usize::from(y)] = hash;
            }
            if self.full_redraw {
                changed = u32::MAX;
            }
            self.cells.changed[usize::from(y)].store(changed, Relaxed);
            self.next_row += 1;
            self.cells.done.store(self.next_row, Release);
            if changed != 0 {
                self.has_changes = true;
                break;
            }
        }
        Ok(self.next_row < self.rows)
    }

    /// Whether there is anything to draw.
    #[must_use]
    pub const fn has_changes(&self) -> bool {
        self.has_changes
    }

    /// Replaces the cells of row `y`, with the text that is `predicted` from a column on. Returns which
    /// parts are new.
    fn write_cells(
        &self,
        y: usize,
        mut row: RowCells<'_>,
        predicted: Option<(usize, &[u8])>,
    ) -> u32 {
        let mut changed = 0;
        let (mut look, mut is_covered) = (Look::EMPTY, false);
        let mut x = 0;
        while x < self.cols {
            // Most cells differ from the one before only in the character.
            if predicted.is_none()
                && let Some(ch) = row.next_char()
            {
                changed |= self.write_cell(x, y, ch.into(), look);
                x += 1;
                continue;
            }
            let Some(mut cell) = row.next_cell() else {
                break;
            };
            if let Some((start, text)) = predicted
                && let Some(&ch) = x.checked_sub(start).and_then(|index| text.get(index))
            {
                cell.ch = ch.into();
            }
            if !row.looks_like_last() {
                let colors = ink(cell.fg, cell.bg, cell.bold, cell.faint, cell.invisible);
                look = Look::new(colors, &self.default_bg);
                look.0 |= if cell.underline { UNDERLINE } else { 0 };
            }
            let is_wide = cell.width == 2 && x + 1 < self.cols;
            changed |= match cell.width {
                0 if is_covered => self.write_cell(x, y, COVERED.into(), Look(0)),
                0 => self.write_cell(x, y, BLANK.into(), Look::EMPTY),
                _ if is_wide => self.write_cell(x, y, cell.ch.into(), Look(look.0 | WIDE)),
                _ => self.write_cell(x, y, cell.ch.into(), look),
            };
            is_covered = is_wide;
            x += 1;
        }
        for x in x..self.screen_cols {
            changed |= self.write_cell(x, y, BLANK.into(), Look::EMPTY);
        }
        changed
    }

    /// Replaces a cell. Returns which parts are new.
    #[inline]
    fn write_cell(&self, x: usize, y: usize, ch: u32, look: Look) -> u32 {
        let look = if ch == u32::from(BLANK) { look.of_blank() } else { look };
        let look = look.0 | ch >> 16 << CHAR_SHIFT;
        let text = (ch & 0xFFFF) as u16;
        let (text_cell, look_cell) = (&self.cells.text[y][x], &self.cells.looks[y][x]);
        if text_cell.load(Relaxed) == text && look_cell.load(Relaxed) == look {
            return 0;
        }
        let reached_out = self.cells.may_reach_out(x, y);
        text_cell.store(text, Relaxed);
        look_cell.store(look, Relaxed);
        let next = if reached_out { self.part(x + 1) } else { 0 };
        next | self.around(x, y)
    }

    /// The parts that change with a cell: what is before it may not have any room there now.
    fn around(&self, x: usize, y: usize) -> u32 {
        if x >= self.screen_cols {
            return 0;
        }
        let before = x.checked_sub(1).filter(|&x| self.cells.may_reach_out(x, y));
        let next = if self.cells.may_reach_out(x, y) { self.part(x + 1) } else { 0 };
        self.part(x) | next | before.map_or(0, |x| self.part(x))
    }

    fn part(&self, x: usize) -> u32 {
        // The one after the last cell may have none.
        1_u32.checked_shl(to_u32(x / self.part_len)).unwrap_or(0)
    }
}

/// What [`StripRenderer::draw_frame`](super::StripRenderer::draw_frame) draws.
pub struct FrameReader<'a> {
    cells: &'a Cells,
    next_row: u16,
    cols: usize,
    part_len: usize,
    /// Rows below those of the terminal.
    pub(super) blank_rows: Range<u16>,
    pub(super) default_bg: DefaultBg,
    pub(super) cursor: Option<Cursor>,
}

/// The parts of a row that changed, from left to right.
pub(super) struct Changes {
    pub(super) y: u16,
    parts: u32,
    /// The first cell that was not drawn yet.
    next: usize,
}

impl Changes {
    pub(super) const fn is_empty(&self) -> bool {
        self.parts == 0
    }

    pub(super) const fn take_whole_row(&mut self) {
        self.parts = u32::MAX;
    }
}

impl FrameReader<'_> {
    /// No more rows come than there are.
    pub(super) fn has_ended(&self) -> bool {
        self.cells.ended.load(Acquire)
    }

    /// The next row, if it is there.
    pub(super) fn next_row(&mut self) -> Option<Changes> {
        let y = self.next_row;
        (y < self.cells.done.load(Acquire)).then(|| {
            self.next_row += 1;
            Changes { y, parts: self.cells.changed[usize::from(y)].load(Relaxed), next: 0 }
        })
    }

    /// The next cells of a row to draw. If something reaches into or out of the part that changed, that has
    /// all of it. Also the cells for [`StripRenderer::render_row`](super::StripRenderer::render_row), maybe
    /// with the one after them, as what is before that has to know.
    pub(super) fn next_cells<'a>(
        &self,
        changes: &mut Changes,
        row_cells: &'a mut [RowCell; MAX_ROW_CELLS],
    ) -> Option<(Range<usize>, &'a [RowCell])> {
        let y = usize::from(changes.y);
        let mut cells = loop {
            if changes.parts == 0 {
                return None;
            }
            let first = changes.parts.trailing_zeros();
            let end = first + (changes.parts >> first).trailing_ones();
            changes.parts &= u32::MAX.checked_shl(end).unwrap_or(0);
            let start = (first as usize * self.part_len).max(changes.next);
            let end = (end as usize * self.part_len).min(self.cols);
            if start < end {
                break start..end;
            }
        };
        if self.cells.may_be_covered(cells.start, y) {
            cells.start -= 1;
        }
        let mut to_read = cells.clone();
        if cells.end < self.cols && self.cells.may_reach_out(cells.end - 1, y) {
            to_read.end += 1;
            if self.cells.may_be_covered(cells.end, y) {
                cells.end += 1;
            }
        }
        changes.next = cells.end;
        let count = self.read(y, to_read, row_cells);
        Some((cells, &row_cells[..count]))
    }

    fn read(&self, y: usize, cells: Range<usize>, to: &mut [RowCell; MAX_ROW_CELLS]) -> usize {
        let cursor = self.cursor.filter(|cursor| usize::from(cursor.y) == y);
        let cursor_x = cursor.map(|cursor| usize::from(cursor.x));
        // Most look like the one before.
        let mut last = Look::EMPTY;
        let mut colors = last.colors(&self.default_bg);
        let texts = self.cells.text[y][cells.clone()].iter();
        let looks = self.cells.looks[y][cells.clone()].iter();
        let mut count = 0;
        for (x, (text, look)) in cells.zip(texts.zip(looks)) {
            let (text, bits) = (text.load(Relaxed), look.load(Relaxed));
            let look = Look(bits & !CHAR);
            let code = (bits & CHAR) >> CHAR_SHIFT << 16 | u32::from(text);
            if code == u32::from(COVERED) {
                continue;
            }
            if look != last {
                last = look;
                colors = look.colors(&self.default_bg);
            }
            let wide = bits & WIDE != 0;
            to[count] = RowCell {
                col: to_u16(x),
                ch: char::from_u32(code).unwrap_or(' '),
                fg: colors.0,
                bg: colors.1,
                underline: bits & UNDERLINE != 0,
                wide,
                is_cursor: cursor_x.is_some_and(|at| at == x || wide && at == x + 1),
            };
            count += 1;
        }
        count
    }
}
