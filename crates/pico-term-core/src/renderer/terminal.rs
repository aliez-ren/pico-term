//! The live terminal, and rows of cells in general.

use core::ops::Range;

use pico_term_vt::num::to_u16;
use pico_term_vt::{CursorShape, HistoryPage, Rgb, RowCells, Terminal, VtError};

use crate::font::{FontSize, glyph};
use crate::prediction::Prediction;

use super::{DisplaySink, StripRenderer, is_light_rgb};

pub(super) const MAX_ROW_CELLS: usize = FontSize::Px8.cols() as usize;

#[derive(Clone, Copy)]
#[expect(clippy::struct_excessive_bools, reason = "independent text attributes")]
pub(super) struct RowCell {
    pub(super) col: u16,
    pub(super) ch: char,
    pub(super) fg: Rgb,
    pub(super) bg: Rgb,
    pub(super) bold: bool,
    pub(super) faint: bool,
    pub(super) underline: bool,
    pub(super) invisible: bool,
    pub(super) wide: bool,
    pub(super) is_cursor: bool,
}

impl RowCell {
    pub(super) const BLANK: Self = Self {
        col: 0,
        ch: ' ',
        fg: Rgb { r: 0, g: 0, b: 0 },
        bg: Rgb { r: 0, g: 0, b: 0 },
        bold: false,
        faint: false,
        underline: false,
        invisible: false,
        wide: false,
        is_cursor: false,
    };
}

/// Reads the first `max_cols` columns of a row, with the text that is `predicted` from a column on.
fn read_cells<'a>(
    mut row: RowCells<'_>,
    max_cols: u16,
    predicted: Option<(u16, &[u8])>,
    cursor_x: Option<u16>,
    cells: &'a mut [RowCell; MAX_ROW_CELLS],
) -> &'a [RowCell] {
    let mut n_cells = 0;
    for col in 0..max_cols {
        let Some(mut cell) = row.next_cell() else {
            break;
        };
        if let Some((start, text)) = predicted
            && let Some(&ch) = col.checked_sub(start).and_then(|i| text.get(usize::from(i)))
        {
            cell.ch = ch.into();
        }
        if cell.width == 0 || n_cells == MAX_ROW_CELLS {
            continue;
        }
        let wide = cell.width == 2 && col + 1 < max_cols;
        cells[n_cells] = RowCell {
            col,
            ch: cell.ch,
            fg: cell.fg,
            bg: cell.bg,
            bold: cell.bold,
            faint: cell.faint,
            underline: cell.underline,
            invisible: cell.invisible,
            wide,
            is_cursor: cursor_x.is_some_and(|x| x == col || (wide && x == col + 1)),
        };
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
    /// Renders the terminal rows that changed since the last call (or all).
    ///
    /// Returns how many rows it drew.
    ///
    /// # Errors
    /// If the terminal cannot give a row.
    pub fn draw_terminal<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        term: &Terminal,
        prediction: &Prediction,
        full_redraw: bool,
    ) -> Result<usize, VtError> {
        let screen = term.screen();
        let (_, default_bg) = screen.default_colors();
        let default_bg_565 = default_bg.to_rgb565();
        let mut cursor = screen.cursor();
        let predicted = prediction.shown();
        if let Some((x, _, text)) = predicted {
            cursor.x = x + to_u16(text.len());
        }
        let fallback_cursor = if is_light_rgb(default_bg) {
            Rgb { r: 37, g: 99, b: 205 }
        } else {
            Rgb { r: 235, g: 240, b: 255 }
        };
        let cursor_color = cursor.color.unwrap_or(fallback_cursor).to_rgb565();

        let (cols, rows) = screen.dims();
        let max_cols = cols.min(self.font.cols());
        let screen_rows = self.font.rows();
        let max_rows = rows.min(screen_rows);

        let mut row_cells = [RowCell::BLANK; MAX_ROW_CELLS];
        let mut drawn = 0;

        for y in 0..max_rows {
            let cursor_look = if cursor.visible && cursor.y == y {
                1 << 63
                    | (cursor.shape as u64) << 32
                    | u64::from(cursor_color) << 16
                    | u64::from(cursor.x)
            } else {
                0
            };
            let predicted = predicted.filter(|&(_, row, _)| row == y);
            let seed = predicted.map_or(cursor_look, |(.., text)| {
                text.iter().fold(cursor_look, |seed, &ch| {
                    (seed ^ u64::from(ch)).wrapping_mul(0x100_0000_01B3)
                })
            });
            let hash = screen.row_hash(y, seed)?;
            if !full_redraw && self.row_hashes[y as usize] == hash {
                continue;
            }
            self.row_hashes[y as usize] = hash;
            drawn += 1;

            let predicted = predicted.map(|(x, _, text)| (x, text));
            let cursor_x = (cursor.visible && cursor.y == y).then_some(cursor.x);
            let cells = read_cells(screen.row(y)?, max_cols, predicted, cursor_x, &mut row_cells);
            self.fill_strip(default_bg_565);
            self.render_row(cells, default_bg, cursor.shape, cursor_color);
            self.push_row(sink, y.into());
        }

        if full_redraw && max_rows < screen_rows {
            self.fill_strip(default_bg_565);
            for y in max_rows..screen_rows {
                self.push_row(sink, y.into());
            }
        }

        Ok(drawn)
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
        let (_, default_bg) = screen.default_colors();
        let mut row_cells = [RowCell::BLANK; MAX_ROW_CELLS];
        for (row, line) in (first_row..).zip(lines) {
            let cells = screen.line(page, line)?;
            let cells = read_cells(cells, self.font.cols(), None, None, &mut row_cells);
            self.fill_strip(default_bg.to_rgb565());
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
        default_bg: Rgb,
        cursor_shape: CursorShape,
        cursor_color: u16,
    ) {
        let mut cells = cells.iter().peekable();
        while let Some(c) = cells.next() {
            if c.ch == ' ' && c.bg == default_bg && !c.is_cursor && !c.underline {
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
            let x = usize::from(c.col) * self.font.cell_w();
            let width = self.font.cell_w() * if c.wide || spread.is_some() { 2 } else { 1 };
            let (fg, bg) = Self::resolve_cell_colors(c, cursor_shape, cursor_color);
            self.draw_bitmap(&spread.unwrap_or(g.rows), x, width, fg, bg, c.underline);
            if c.is_cursor {
                self.draw_cursor_overlay(x, width, cursor_shape, cursor_color);
            }
        }
    }

    #[inline]
    fn resolve_cell_colors(
        cell: &RowCell,
        cursor_shape: CursorShape,
        cursor_color: u16,
    ) -> (u16, u16) {
        let bg_565 = cell.bg.to_rgb565();
        if cell.is_cursor && cursor_shape == CursorShape::Block {
            return (bg_565, cursor_color);
        }
        let mut fg_rgb = cell.fg;
        let on_light_bg = is_light_rgb(cell.bg);
        if cell.bold {
            fg_rgb = Self::brighten_rgb(fg_rgb, on_light_bg);
        } else if cell.faint {
            fg_rgb = Self::dim_rgb(fg_rgb, on_light_bg);
        }
        let fg = if cell.invisible { bg_565 } else { fg_rgb.to_rgb565() };
        (fg, bg_565)
    }
}
