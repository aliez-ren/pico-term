//! The live terminal, and rows of cells in general.

use core::ops::Range;

use pico_term_vt::{CursorShape, HistoryPage, Rgb, RowCells, Terminal, VtError};

use crate::font::{FontSize, ascii_glyph, glyph};
#[cfg(feature = "selftest")]
use crate::prediction::Prediction;

#[cfg(feature = "selftest")]
use super::Frame;
use super::frame::{DefaultBg, FrameReader, Look};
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
pub(super) fn ink(fg: Rgb, bg: Rgb, bold: bool, faint: bool, invisible: bool) -> (Rgb, Rgb) {
    let on_light_bg = is_light_rgb(bg);
    let fg = if invisible {
        bg
    } else if bold {
        StripRenderer::brighten_rgb(fg, on_light_bg)
    } else if faint {
        StripRenderer::dim_rgb(fg, on_light_bg)
    } else {
        fg
    };
    (fg, bg)
}

/// Reads the first `max_cols` columns of a row of the history.
fn read_cells<'a>(
    mut row: RowCells<'_>,
    max_cols: u16,
    default_bg: &DefaultBg,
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
        let colors = ink(cell.fg, cell.bg, cell.bold, cell.faint, cell.invisible);
        let (fg, bg) = Look::new(colors, default_bg).colors(default_bg);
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
    /// Draws the changes of `frame` that are there, and the others, too, if this `waits` for them. That is
    /// only for when another core finds them.
    pub fn draw_frame<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        frame: &mut FrameReader<'_>,
        waits: bool,
    ) {
        let default_bg = frame.default_bg.rgb565;
        let (shape, color) =
            frame.cursor.map_or((CursorShape::Block, 0), |cursor| (cursor.shape, cursor.color));
        let mut row_cells = [RowCell::BLANK; MAX_ROW_CELLS];
        loop {
            // Before looking for a row: afterwards, there may have come one.
            let has_ended = !waits || frame.has_ended();
            if let Some(mut changes) = frame.next_row() {
                if !changes.is_empty() && !D::TAKES_PARTS {
                    changes.take_whole_row();
                }
                while let Some((cells, to_render)) = frame.next_cells(&mut changes, &mut row_cells)
                {
                    self.fill_cells(cells.start, cells.end, default_bg);
                    self.render_row(to_render, default_bg, shape, color);
                    self.push_cells(sink, changes.y.into(), cells);
                }
            } else if has_ended {
                break;
            } else {
                core::hint::spin_loop();
            }
        }
        let blank_rows = core::mem::take(&mut frame.blank_rows);
        if !blank_rows.is_empty() {
            self.fill_strip(default_bg);
            for y in blank_rows {
                self.push_row(sink, y.into());
            }
        }
    }

    /// Draws what changed since the last call with this `frame`, or everything. Returns whether there was
    /// anything.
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
        while writer.write_row(&term.screen(), prediction)? {}
        self.draw_frame(sink, &mut reader, false);
        Ok(writer.has_changes())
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
        let default_bg = DefaultBg::new(screen.default_colors().1);
        let mut row_cells = [RowCell::BLANK; MAX_ROW_CELLS];
        for (row, line) in (first_row..).zip(lines) {
            let line = screen.line(page, line)?;
            let cells = read_cells(line, self.font.cols(), &default_bg, &mut row_cells);
            self.fill_strip(default_bg.rgb565);
            self.render_row(cells, default_bg.rgb565, CursorShape::Block, 0);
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
