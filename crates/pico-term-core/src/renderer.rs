//! Zero-framebuffer 320x320 RGB565 strip renderer for ClockworkPi PicoCalc.
//!
//! Every screen is made of lines of [`FontSize::line_h`] pixels on a strict grid of
//! [`FontSize::cell_w`]: the terminal, and the status bar in the last line. What is drawn outside of
//! the terminal has its place in cells, too. Only glyphs, QR codes and what is thinner than a cell
//! are drawn in pixels.

use core::ops::Range;

use pico_term_vt::{
    CursorShape, HistoryPage, Rgb, RowCells, Terminal, VtError, char_width, grapheme_width,
};

use crate::agent::{Agent, server_logo, shell_logo};
use crate::config::ThemeMode;
use crate::font::{FontSize, Glyph, MAX_LINE_H, glyph, ui_glyph};
use crate::ime::ImeBarView;
use crate::prediction::Prediction;
use crate::splash;
use crate::tailscale::Qr;
use crate::ui::{Bar, Battery, Field, Hint, Logo, Row, Tone, View, fit, scroll_to, view_rows};

pub const SCREEN_W: usize = 320;
pub const SCREEN_H: usize = 320;

/// Target sink receiving RGB565 horizontal strips (SPI LCD DMA).
pub trait DisplaySink {
    fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]);
}

/// Theme-aware RGB565 palette shared by all PicoCalc UI screens.
#[derive(Clone, Copy)]
struct UiPalette {
    bg: u16,
    hdr_bg: u16,
    hdr_fg: u16,
    bar_bg: u16,
    bar_fg: u16,
    bar_accent: u16,
    sel_bg: u16,
    sel_fg: u16,
    sel_dim_fg: u16,
    tree_fg: u16,
    group_fg: u16,
    sess_fg: u16,
    pane_fg: u16,
    good_fg: u16,
    dim_fg: u16,
    ime_pre_fg: u16,
    ime_sep_fg: u16,
    ime_num_fg: u16,
    notice_bg: u16,
    notice_fg: u16,
    warn_fg: u16,
    bad_fg: u16,
    scroll_track: u16,
    scroll_thumb: u16,
}

impl UiPalette {
    fn for_theme(theme: ThemeMode) -> Self {
        let c = |r, g, b| Rgb { r, g, b }.to_rgb565();
        match theme {
            ThemeMode::Dark => Self {
                bg: c(14, 17, 24),
                hdr_bg: c(28, 38, 60),
                hdr_fg: c(140, 205, 255),
                bar_bg: c(22, 28, 42),
                bar_fg: c(225, 235, 248),
                bar_accent: c(120, 220, 175),
                sel_bg: c(44, 92, 168),
                sel_fg: c(255, 255, 255),
                sel_dim_fg: c(195, 215, 245),
                tree_fg: c(84, 100, 126),
                group_fg: c(180, 190, 208),
                sess_fg: c(120, 210, 255),
                pane_fg: c(232, 238, 248),
                good_fg: c(95, 230, 155),
                dim_fg: c(132, 146, 172),
                ime_pre_fg: c(120, 225, 255),
                ime_sep_fg: c(95, 112, 140),
                ime_num_fg: c(140, 205, 255),
                notice_bg: c(230, 168, 46),
                notice_fg: c(14, 17, 24),
                warn_fg: c(255, 214, 102),
                bad_fg: c(255, 128, 118),
                scroll_track: c(28, 36, 52),
                scroll_thumb: c(100, 185, 255),
            },
            ThemeMode::Light => Self {
                bg: c(248, 250, 252),
                hdr_bg: c(226, 234, 244),
                hdr_fg: c(22, 72, 148),
                bar_bg: c(230, 236, 244),
                bar_fg: c(24, 32, 46),
                bar_accent: c(15, 118, 78),
                sel_bg: c(37, 99, 205),
                sel_fg: c(255, 255, 255),
                sel_dim_fg: c(214, 228, 250),
                tree_fg: c(148, 163, 184),
                group_fg: c(62, 74, 96),
                sess_fg: c(18, 86, 178),
                pane_fg: c(24, 32, 46),
                good_fg: c(15, 126, 72),
                dim_fg: c(100, 114, 136),
                ime_pre_fg: c(18, 86, 178),
                ime_sep_fg: c(148, 163, 184),
                ime_num_fg: c(29, 78, 216),
                notice_bg: c(217, 119, 6),
                notice_fg: c(255, 255, 255),
                warn_fg: c(180, 83, 9),
                bad_fg: c(200, 30, 40),
                scroll_track: c(226, 232, 240),
                scroll_thumb: c(59, 130, 246),
            },
        }
    }
}

/// Takes the text up to the next newline off the front, or as much of it as fits in `cells`.
fn take_line<'a>(text: &mut &'a str, cells: usize, font: FontSize) -> &'a str {
    let mut taken = 0;
    let end = text.char_indices().find(|&(_, ch)| {
        taken += font.char_cells(ch);
        ch == '\n' || taken > cells
    });
    let (line, rest) = text.split_at(end.map_or(text.len(), |(at, _)| at));
    *text = rest.strip_prefix('\n').unwrap_or(rest);
    line
}

/// From 0 to 2550.
#[inline]
fn luma(c: Rgb) -> u16 {
    u16::from(c.r) * 3 + u16::from(c.g) * 6 + u16::from(c.b)
}

#[inline]
fn is_light_rgb(c: Rgb) -> bool {
    luma(c) >= 1280
}

/// The color of a logo in a list. The lightest ones would hardly show on the light theme.
fn logo_color(agent: Agent, theme: ThemeMode) -> Rgb {
    let color = agent.color();
    if theme == ThemeMode::Dark || luma(color) < 1500 {
        return color;
    }
    let darker = |part: u8| part / 3 * 2;
    Rgb { r: darker(color.r), g: darker(color.g), b: darker(color.b) }
}

pub struct StripRenderer {
    /// One line. Only its first `SCREEN_W * line_h` pixels are in use.
    buf: [u16; SCREEN_W * MAX_LINE_H],
    theme: ThemeMode,
    font: FontSize,
    /// What each terminal row on the display was drawn from (see `Screen::row_hash`).
    row_hashes: [u64; FontSize::Px8.rows() as usize],
}

impl Default for StripRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl StripRenderer {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buf: [0u16; SCREEN_W * MAX_LINE_H],
            theme: ThemeMode::Dark,
            font: FontSize::Px8,
            row_hashes: [0; FontSize::Px8.rows() as usize],
        }
    }

    pub fn set_theme(&mut self, theme: ThemeMode) {
        self.theme = theme;
    }

    #[must_use]
    pub const fn theme(&self) -> ThemeMode {
        self.theme
    }

    /// The whole screen has to be drawn again after this.
    pub fn set_font(&mut self, font: FontSize) {
        self.font = font;
    }

    #[must_use]
    pub const fn font(&self) -> FontSize {
        self.font
    }

    /// Sends the line to the display.
    fn push_row<D: DisplaySink>(&self, sink: &mut D, row: usize) {
        let line_h = self.font.line_h();
        sink.push_strip((row * line_h) as u16, line_h as u16, &self.buf[..SCREEN_W * line_h]);
    }

    #[inline]
    fn palette(&self) -> UiPalette {
        UiPalette::for_theme(self.theme)
    }

    /// Cells in a line.
    #[inline]
    fn cols(&self) -> usize {
        usize::from(self.font.cols())
    }

    #[inline]
    fn fill_strip(&mut self, color: u16) {
        self.buf.fill(color);
    }

    #[inline]
    fn fill_rect_x(&mut self, x0: usize, x1: usize, color: u16) {
        let start = x0.min(SCREEN_W);
        let end = x1.min(SCREEN_W);
        if start >= end {
            return;
        }
        for row in 0..self.font.line_h() {
            let base = row * SCREEN_W;
            self.buf[base + start..base + end].fill(color);
        }
    }

    fn fill_cells(&mut self, start: usize, end: usize, color: u16) {
        let cell_w = self.font.cell_w();
        self.fill_rect_x(start * cell_w, end * cell_w, color);
    }

    /// Draws a line's part of a scroll bar.
    fn fill_scroll_bar(&mut self, is_thumb: bool) {
        let p = self.palette();
        self.fill_rect_x(
            SCREEN_W - 2,
            SCREEN_W,
            if is_thumb { p.scroll_thumb } else { p.scroll_track },
        );
    }

    #[inline]
    fn set_px(&mut self, x: usize, y: usize, color: u16) {
        if x < SCREEN_W && y < self.font.line_h() {
            self.buf[y * SCREEN_W + x] = color;
        }
    }

    #[inline]
    fn brighten_rgb(c: Rgb, on_light_bg: bool) -> Rgb {
        if on_light_bg {
            Rgb { r: c.r.saturating_sub(35), g: c.g.saturating_sub(35), b: c.b.saturating_sub(35) }
        } else {
            Rgb { r: c.r.saturating_add(45), g: c.g.saturating_add(45), b: c.b.saturating_add(45) }
        }
    }

    #[inline]
    fn dim_rgb(c: Rgb, on_light_bg: bool) -> Rgb {
        if on_light_bg {
            Rgb {
                r: c.r.saturating_add((255u8.saturating_sub(c.r)) >> 1),
                g: c.g.saturating_add((255u8.saturating_sub(c.g)) >> 1),
                b: c.b.saturating_add((255u8.saturating_sub(c.b)) >> 1),
            }
        } else {
            Rgb {
                r: (c.r >> 1).saturating_add(c.r >> 2),
                g: (c.g >> 1).saturating_add(c.g >> 2),
                b: (c.b >> 1).saturating_add(c.b >> 2),
            }
        }
    }

    /// Blits `width` pixels (`1..=16`) of a glyph at `px`.
    #[inline]
    fn draw_bitmap(
        &mut self,
        glyph: &Glyph,
        px: usize,
        width: usize,
        fg: u16,
        bg: u16,
        underline: bool,
    ) {
        let max_w = width.min(SCREEN_W.saturating_sub(px));
        if max_w == 0 {
            return;
        }
        let bit_w = max_w.min(16);
        let line_h = self.font.line_h();
        for (row, &bits) in glyph[..line_h].iter().enumerate() {
            let base = row * SCREEN_W + px;
            if underline && row == line_h - 1 {
                self.buf[base..base + max_w].fill(fg);
                continue;
            }
            if bits == 0 {
                self.buf[base..base + max_w].fill(bg);
                continue;
            }
            let dst = &mut self.buf[base..base + max_w];
            let mut mask = 0x8000u16;
            for px_out in &mut dst[..bit_w] {
                *px_out = if (bits & mask) != 0 { fg } else { bg };
                mask >>= 1;
            }
            if max_w > bit_w {
                dst[bit_w..].fill(bg);
            }
        }
    }

    /// Draws cursor overlay (bar, underline, or hollow block) at `[px .. px + width]`.
    fn draw_cursor_overlay(&mut self, px: usize, width: usize, shape: CursorShape, color: u16) {
        let w = width.min(SCREEN_W.saturating_sub(px));
        if w == 0 {
            return;
        }
        let line_h = self.font.line_h();
        match shape {
            CursorShape::Bar => {
                for cy in 0..line_h {
                    self.set_px(px, cy, color);
                }
            }
            CursorShape::Underline => {
                for cx in 0..w {
                    self.set_px(px + cx, line_h - 1, color);
                }
            }
            CursorShape::HollowBlock => {
                for cx in 0..w {
                    self.set_px(px + cx, 0, color);
                    self.set_px(px + cx, line_h - 1, color);
                }
                for cy in 0..line_h {
                    self.set_px(px, cy, color);
                    self.set_px(px + w - 1, cy, color);
                }
            }
            CursorShape::Block => {}
        }
    }

    /// Draws a glyph that is `cells` wide.
    fn draw_glyph(&mut self, glyph: &Glyph, col: usize, cells: usize, fg: u16, bg: u16) {
        let cell_w = self.font.cell_w();
        self.draw_bitmap(glyph, col * cell_w, cells * cell_w, fg, bg, false);
    }

    /// Draws as much of the text as fits before the cell `end`, and returns the one after it.
    fn draw_text(&mut self, text: &str, mut col: usize, end: usize, fg: u16, bg: u16) -> usize {
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            let mut cells = self.font.char_cells(ch);
            if col + cells > end {
                break;
            }
            let mut g = ui_glyph(ch, self.font);
            // Our own icons can be two cells wide.
            if let Some(spread) = g.spread
                && col + 2 <= end
                && chars.next_if_eq(&' ').is_some()
            {
                g.rows = spread;
                cells = 2;
            }
            self.draw_glyph(&g.rows, col, cells, fg, bg);
            col += cells;
        }
        col
    }

    /// Renders the bottom status bar in the last line.
    pub fn draw_status_bar<D: DisplaySink>(&mut self, sink: &mut D, left: &str, right: &str) {
        let p = self.palette();
        let bg = p.bar_bg;
        let fg = p.bar_fg;
        let accent = p.bar_accent;

        self.fill_strip(bg);

        let start = self.draw_right(right, self.cols() - 1, accent, bg);
        self.draw_text(left, 1, start.saturating_sub(1), fg, bg);

        self.push_row(sink, self.font.screen_rows() - 1);
    }

    /// Reuses the exact same bottom status bar (the last line) to display
    /// what is being typed + fitted candidates (`1词 2词 ...`).
    pub fn draw_ime_status_bar<D: DisplaySink>(&mut self, sink: &mut D, view: &ImeBarView<'_>) {
        let p = self.palette();
        let bg = p.bar_bg;
        let pre_fg = p.ime_pre_fg;
        let sep_fg = p.ime_sep_fg;
        let hi_bg = p.sel_bg;
        let hi_fg = p.sel_fg;
        let num_fg = p.ime_num_fg;
        let cand_fg = p.bar_fg;
        let nav_fg = p.bar_accent;

        self.fill_strip(bg);

        let end = self.cols() - 1;
        // The arrows to the other pages are at the end, after a blank.
        let has_arrows = view.has_prev_page || view.has_next_page;
        let limit = if has_arrows { end - 3 } else { end };

        // Preedit on the left
        let mut col = self.draw_text(&view.preedit_display, 1, limit, pre_fg, bg);
        col = self.draw_text("|", col + 1, limit, sep_fg, bg) + 1;

        // Fitted candidates (1..=5)
        for (i, cand) in view.candidates.iter().enumerate() {
            let num_ch = (b'1' + (i as u8)) as char;
            let mut num_buf = [0u8; 4];
            let num_s = if view.numbered { num_ch.encode_utf8(&mut num_buf) } else { " " };
            let item_end = col + self.font.text_cells(num_s) + self.font.text_cells(&cand.text);
            if item_end > limit && i > 0 {
                break;
            }
            let (num_fg, cand_fg, bg) = if Some(i) == view.highlighted {
                (hi_fg, hi_fg, hi_bg)
            } else {
                (num_fg, cand_fg, bg)
            };
            // Characters have a blank column at their right, and here one at the left, too.
            let cell_w = self.font.cell_w();
            self.fill_rect_x(col * cell_w - 1, item_end.min(limit) * cell_w, bg);
            col = self.draw_text(num_s, col, limit, num_fg, bg);
            col = self.draw_text(&cand.text, col, limit, cand_fg, bg) + 1;
        }

        if view.has_prev_page {
            self.draw_text("<", end - 2, end, nav_fg, bg);
        }
        if view.has_next_page {
            self.draw_text(">", end - 1, end, nav_fg, bg);
        }

        self.push_row(sink, self.font.screen_rows() - 1);
    }

    /// Draws the start screen, with what is going on and the name as it is at `ms` (see
    /// [`splash::level`]). The last line is left alone.
    pub fn draw_splash<D: DisplaySink>(&mut self, sink: &mut D, message: &str, ms: u64) {
        let p = self.palette();
        let message_row = self.splash_top() + splash::ROWS + 2;
        for row in 0..self.font.screen_rows() - 1 {
            self.fill_splash_row(row, ms);
            if row == message_row {
                self.draw_centered(message, p.dim_fg, p.bg);
            }
            self.push_row(sink, row);
        }
    }

    /// Draws only the name on the start screen again, as it is at `ms`.
    pub fn draw_splash_name<D: DisplaySink>(&mut self, sink: &mut D, ms: u64) {
        let top = self.splash_top();
        for row in top..top + splash::ROWS {
            self.fill_splash_row(row, ms);
            self.push_row(sink, row);
        }
    }

    /// The first line of the name. It is in the middle together with the message.
    const fn splash_top(&self) -> usize {
        (self.font.screen_rows() - 1 - (splash::ROWS + 3)) / 2
    }

    /// Fills the line with the background and what is on it of the name.
    fn fill_splash_row(&mut self, row: usize, ms: u64) {
        self.fill_strip(self.palette().bg);
        let Some(row) = row.checked_sub(self.splash_top()).filter(|&row| row < splash::ROWS) else {
            return;
        };
        let colors = splash::colors(self.theme);
        let bg = splash::background(self.theme);
        let left = (self.cols() - splash::COLS) / 2;
        for col in (0..splash::COLS).filter(|&col| splash::is_letter(col, row)) {
            let level = splash::level(col, row, ms);
            let rows = glyph(splash::character(level), false, self.font).rows;
            self.draw_glyph(&rows, left + col, 1, colors[level], bg);
        }
    }

    fn draw_centered(&mut self, text: &str, fg: u16, bg: u16) {
        let cols = self.cols();
        let text = fit(text, cols - 2, self.font);
        self.draw_text(&text, (cols - self.font.text_cells(&text)) / 2, cols, fg, bg);
    }

    /// Draws a screen of text with a header, such as the report of a crash.
    pub fn draw_status_screen<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        header: &str,
        message: &str,
    ) {
        let p = self.palette();
        let bg = p.bg;
        let hdr_bg = p.hdr_bg;
        let hdr_fg = p.hdr_fg;
        let msg_fg = p.pane_fg;

        let end = self.cols() - 1;

        // Row 0: Header strip
        self.fill_strip(hdr_bg);
        self.draw_text(header, 1, end, hdr_fg, hdr_bg);
        self.push_row(sink, 0);

        // Rows 1..(screen_rows - 1): clean background with the message from row 2
        let mut message = message;
        let visible_rows = self.font.screen_rows() - 2;
        for row in 0..visible_rows {
            self.fill_strip(bg);
            if row >= 1 {
                let line = take_line(&mut message, end - 1, self.font);
                self.draw_text(line, 1, end, msg_fg, bg);
            }
            self.push_row(sink, 1 + row);
        }
    }

    /// Renders the terminal rows that changed since the last call (or all).
    ///
    /// Returns how many rows it drew.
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
            cursor.x = x + text.len() as u16;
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
    fn push_history_row<D: DisplaySink>(&mut self, sink: &mut D, row: usize, thumb: &Range<usize>) {
        self.fill_scroll_bar(thumb.contains(&row));
        self.push_row(sink, row);
    }

    /// Draws the cells of a row over the default background.
    fn render_row(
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

const MAX_ROW_CELLS: usize = FontSize::Px8.cols() as usize;

#[derive(Clone, Copy)]
#[expect(clippy::struct_excessive_bools, reason = "independent text attributes")]
struct RowCell {
    col: u16,
    ch: char,
    fg: Rgb,
    bg: Rgb,
    bold: bool,
    faint: bool,
    underline: bool,
    invisible: bool,
    wide: bool,
    is_cursor: bool,
}

impl RowCell {
    const BLANK: Self = Self {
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

/// Adds blank cells from `col` up to `to_col` or the end of the longest row.
fn push_blanks(
    cells: &mut [RowCell; MAX_ROW_CELLS],
    n_cells: &mut usize,
    col: &mut usize,
    to_col: usize,
    fg: Rgb,
    bg: Rgb,
) {
    while *col < to_col.min(MAX_ROW_CELLS) && *n_cells < MAX_ROW_CELLS {
        cells[*n_cells] = RowCell { col: *col as u16, fg, bg, ..RowCell::BLANK };
        *n_cells += 1;
        *col += 1;
    }
}

/// Active ANSI SGR style tracked while rendering `format: "vt"` scrollback lines.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "independent text attributes")]
struct AnsiStyle {
    fg: Option<Rgb>,
    bg: Option<Rgb>,
    bold: bool,
    faint: bool,
    underline: bool,
    inverse: bool,
}

fn ansi_256_color(idx: u8, light_theme: bool) -> Rgb {
    const ANSI16_DARK: [(u8, u8, u8); 16] = [
        (24, 28, 36),    // 0 black
        (224, 96, 96),   // 1 red
        (110, 215, 130), // 2 green
        (235, 195, 95),  // 3 yellow
        (105, 165, 245), // 4 blue
        (205, 135, 235), // 5 magenta
        (95, 210, 220),  // 6 cyan
        (215, 222, 234), // 7 white
        (115, 128, 148), // 8 bright black (gray)
        (255, 128, 128), // 9 bright red
        (145, 242, 165), // 10 bright green
        (255, 225, 130), // 11 bright yellow
        (140, 195, 255), // 12 bright blue
        (232, 165, 255), // 13 bright magenta
        (135, 238, 248), // 14 bright cyan
        (250, 252, 255), // 15 bright white
    ];
    const ANSI16_LIGHT: [(u8, u8, u8); 16] = [
        (36, 41, 47),    // 0 black
        (207, 34, 46),   // 1 red
        (17, 99, 41),    // 2 green
        (154, 103, 0),   // 3 yellow
        (9, 105, 218),   // 4 blue
        (130, 80, 223),  // 5 magenta
        (27, 124, 131),  // 6 cyan
        (110, 119, 129), // 7 white (mid gray on light bg)
        (87, 96, 106),   // 8 bright black
        (164, 14, 38),   // 9 bright red
        (26, 127, 55),   // 10 bright green
        (125, 78, 0),    // 11 bright yellow
        (33, 139, 255),  // 12 bright blue
        (164, 117, 249), // 13 bright magenta
        (49, 146, 170),  // 14 bright cyan
        (140, 149, 159), // 15 bright white
    ];
    if idx < 16 {
        let table = if light_theme { &ANSI16_LIGHT } else { &ANSI16_DARK };
        let (r, g, b) = table[idx as usize];
        return Rgb { r, g, b };
    }
    if idx < 232 {
        const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
        let n = idx - 16;
        let r = LEVELS[(n / 36) as usize];
        let g = LEVELS[((n / 6) % 6) as usize];
        let b = LEVELS[(n % 6) as usize];
        return Rgb { r, g, b };
    }
    let v = 8u8.saturating_add((idx - 232).saturating_mul(10));
    Rgb { r: v, g: v, b: v }
}

fn apply_sgr_params(style: &mut AnsiStyle, params_str: &str, light_theme: bool) {
    if params_str.is_empty() {
        *style = AnsiStyle::default();
        return;
    }
    // Parse semicolon/colon-separated numeric tokens into a small fixed stack buffer.
    let mut nums = [0u16; 16];
    let mut count = 0usize;
    for tok in params_str.split([';', ':']) {
        if count >= nums.len() {
            break;
        }
        let val = tok.parse::<u16>().unwrap_or(0);
        nums[count] = val;
        count += 1;
    }
    let mut i = 0usize;
    while i < count {
        match nums[i] {
            0 => *style = AnsiStyle::default(),
            1 => style.bold = true,
            2 => style.faint = true,
            4 => style.underline = true,
            7 => style.inverse = true,
            22 => {
                style.bold = false;
                style.faint = false;
            }
            24 => style.underline = false,
            27 => style.inverse = false,
            30..=37 => style.fg = Some(ansi_256_color((nums[i] - 30) as u8, light_theme)),
            39 => style.fg = None,
            40..=47 => style.bg = Some(ansi_256_color((nums[i] - 40) as u8, light_theme)),
            49 => style.bg = None,
            90..=97 => style.fg = Some(ansi_256_color((nums[i] - 90 + 8) as u8, light_theme)),
            100..=107 => style.bg = Some(ansi_256_color((nums[i] - 100 + 8) as u8, light_theme)),
            38 | 48 => {
                let is_fg = nums[i] == 38;
                if i + 2 < count && nums[i + 1] == 5 {
                    let c = ansi_256_color(nums[i + 2].min(255) as u8, light_theme);
                    if is_fg {
                        style.fg = Some(c);
                    } else {
                        style.bg = Some(c);
                    }
                    i += 2;
                } else if i + 4 < count && nums[i + 1] == 2 {
                    // Handle both `38;2;r;g;b` and ITU `38:2::r:g:b` (extra colorspace id)
                    let (r_idx, step) = if i + 5 < count && params_str.contains(':') {
                        (i + 3, 5)
                    } else {
                        (i + 2, 4)
                    };
                    let c = Rgb {
                        r: nums[r_idx].min(255) as u8,
                        g: nums[r_idx + 1].min(255) as u8,
                        b: nums[r_idx + 2].min(255) as u8,
                    };
                    if is_fg {
                        style.fg = Some(c);
                    } else {
                        style.bg = Some(c);
                    }
                    i += step;
                }
            }
            _ => {}
        }
        i += 1;
    }
}

/// The length of the escape sequence at the start of `text`, or `None` if there is none. Those that
/// start with `ESC [` also have parameters and a last byte, which is 0 for others.
fn escape_sequence(text: &str) -> Option<(usize, &str, u8)> {
    let mut chars = text.strip_prefix('\x1B')?.chars();
    let kind = chars.next()?;
    let rest = chars.as_str();
    let start = text.len() - rest.len();
    Some(match kind {
        '[' => match rest.bytes().position(|b| (0x40..=0x7E).contains(&b)) {
            Some(n) => (start + n + 1, &rest[..n], rest.as_bytes()[n]),
            None => (text.len(), "", 0),
        },
        ']' => {
            let bell = rest.find('\x07').map(|n| n + 1);
            let end = rest[..bell.unwrap_or(rest.len())].find("\x1B\\").map(|n| n + 2);
            (end.or(bell).map_or(text.len(), |n| start + n), "", 0)
        }
        _ => (start, "", 0),
    })
}

/// Scans a single VT line solely to advance `style` across ANSI SGR sequences.
fn advance_ansi_style(line: &str, style: &mut AnsiStyle, light_theme: bool) {
    let mut rest = line;
    while let Some(at) = rest.find('\x1B') {
        let Some((len, params, last)) = escape_sequence(&rest[at..]) else {
            break;
        };
        if last == b'm' {
            apply_sgr_params(style, params, light_theme);
        }
        rest = &rest[at + len..];
    }
}

impl StripRenderer {
    /// Renders a read-only colored scrollback viewport read from PSRAM (`format: "vt"`),
    /// preserving ANSI 16/256/TrueColor SGR styles, with a 2px right-edge scrollbar thumb.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_scrollback<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        context_lines: &[alloc::string::String],
        visible_lines: &[alloc::string::String],
        top_line: usize,
        total_lines: usize,
        default_fg: Rgb,
        default_bg: Rgb,
        joins_characters: bool,
    ) {
        let default_bg_565 = default_bg.to_rgb565();
        let light_theme = is_light_rgb(default_bg);

        let rows = usize::from(self.font.rows());

        // Seed ANSI style from a few lines immediately preceding the visible viewport.
        let mut style = AnsiStyle::default();
        for ctx in context_lines {
            advance_ansi_style(ctx, &mut style, light_theme);
        }

        let thumb = scroll_thumb(top_line, total_lines, rows);

        for r in 0..rows {
            self.fill_strip(default_bg_565);
            if let Some(line) = visible_lines.get(r) {
                self.draw_ansi_scrollback_line(
                    line,
                    &mut style,
                    default_fg,
                    default_bg,
                    joins_characters,
                );
            }
            self.push_history_row(sink, r, &thumb);
        }
    }

    fn draw_ansi_scrollback_line(
        &mut self,
        line: &str,
        style: &mut AnsiStyle,
        default_fg: Rgb,
        default_bg: Rgb,
        joins_characters: bool,
    ) {
        let mut row_cells = [RowCell::BLANK; MAX_ROW_CELLS];
        let mut n_cells = 0usize;
        let bytes = line.as_bytes();
        let mut i = 0usize;
        let mut col: usize = 0;

        while i < bytes.len() {
            if let Some((len, params, last)) = escape_sequence(&line[i..]) {
                match last {
                    b'm' => apply_sgr_params(style, params, is_light_rgb(default_bg)),
                    // The server moves the cursor over cells that were never written
                    // instead of sending spaces. They have no style.
                    b'C' => {
                        let n = params.parse::<usize>().unwrap_or(1).max(1);
                        let to = col.saturating_add(n);
                        push_blanks(
                            &mut row_cells,
                            &mut n_cells,
                            &mut col,
                            to,
                            default_fg,
                            default_bg,
                        );
                    }
                    _ => {}
                }
                i += len;
                continue;
            }

            let Some(ch) = line[i..].chars().next() else {
                break;
            };

            if ch == '\t' {
                i += 1;
                let next_col = (col + 8) & !7;
                let bg = style.bg.unwrap_or(default_bg);
                push_blanks(&mut row_cells, &mut n_cells, &mut col, next_col, default_fg, bg);
                continue;
            }
            // Like the terminal did.
            let (len, width) = if joins_characters && !ch.is_control() {
                grapheme_width(&line[i..])
            } else {
                (ch.len_utf8(), char_width(ch))
            };
            i += len;
            if width == 0 {
                continue;
            }
            if col >= usize::from(self.font.cols()) || n_cells >= MAX_ROW_CELLS {
                // Keep scanning so trailing SGR resets still update `style`.
                continue;
            }

            let mut fg_rgb = style.fg.unwrap_or(default_fg);
            let mut bg_rgb = style.bg.unwrap_or(default_bg);
            if style.inverse {
                core::mem::swap(&mut fg_rgb, &mut bg_rgb);
            }
            let wide = width == 2;
            row_cells[n_cells] = RowCell {
                col: col as u16,
                ch,
                fg: fg_rgb,
                bg: bg_rgb,
                bold: style.bold,
                faint: style.faint,
                underline: style.underline,
                invisible: false,
                wide,
                is_cursor: false,
            };
            n_cells += 1;
            col += if wide { 2 } else { 1 };
        }

        self.render_row(&row_cells[..n_cells], default_bg, CursorShape::Block, 0);
    }
}

/// The screens described in [`ui`](crate::ui). Text begins one cell from the edge.
impl StripRenderer {
    const fn tone(p: &UiPalette, tone: Tone) -> u16 {
        match tone {
            Tone::Text => p.pane_fg,
            Tone::Dim => p.dim_fg,
            Tone::Title => p.hdr_fg,
            Tone::Group => p.group_fg,
            Tone::Session => p.sess_fg,
            Tone::Good => p.good_fg,
            Tone::Warn => p.warn_fg,
            Tone::Bad => p.bad_fg,
            Tone::Line => p.tree_fg,
        }
    }

    /// Draws the text so that it ends before the cell `end`, and returns where it begins.
    fn draw_right(&mut self, text: &str, end: usize, fg: u16, bg: u16) -> usize {
        let start = end.saturating_sub(self.font.text_cells(text));
        self.draw_text(text, start, end, fg, bg);
        start
    }

    /// Draws the text, shortened if it does not fit before the cell `end`. Returns the one after it.
    fn draw_fitted(&mut self, text: &str, col: usize, end: usize, fg: u16, bg: u16) -> usize {
        self.draw_text(&fit(text, end.saturating_sub(col), self.font), col, end, fg, bg)
    }

    /// Draws a list with the lines above and below it. `top` is its first visible row, which follows
    /// the selected one.
    pub fn draw_view<D: DisplaySink>(&mut self, sink: &mut D, view: &View<'_>, top: &mut usize) {
        let visible = view_rows(self.font);
        let total = view.rows.len();
        match view.selected {
            Some(selected) => scroll_to(top, selected, visible, total),
            None => *top = (*top).min(total.saturating_sub(visible)),
        }
        self.draw_header(sink, &view.title, view.hints);

        let p = self.palette();
        let labels = view.rows.iter().filter(|row| row.field.is_some());
        let longest = labels.map(|row| self.font.text_cells(&row.label)).max().unwrap_or(0);
        // Between it and the label is room for an arrow.
        let field_col = longest + 5;
        let thumb = (visible * visible).checked_div(total).unwrap_or(0).max(1);
        let thumb_at = (*top * (visible - thumb.min(visible)))
            .checked_div(total.saturating_sub(visible))
            .unwrap_or(0);
        for at in 0..visible {
            let idx = *top + at;
            if let Some(row) = view.rows.get(idx) {
                let first = if row.continues { idx.checked_sub(1) } else { Some(idx) };
                let selected = view.selected.is_some() && view.selected == first;
                self.draw_view_row(row, selected, field_col);
            } else {
                self.fill_strip(p.bg);
            }
            if total > visible {
                self.fill_scroll_bar((thumb_at..thumb_at + thumb).contains(&at));
            }
            self.push_row(sink, 1 + at);
        }

        let info = (&*view.info, view.info_tone);
        self.draw_footer(sink, info, (&view.status, view.status_tone), view.battery);
    }

    /// Draws the title and the keys after it in the first line, as many as fit.
    fn draw_header<D: DisplaySink>(&mut self, sink: &mut D, title: &str, hints: &[Hint<'_>]) {
        let p = self.palette();
        let end = self.cols() - 1;
        self.fill_strip(p.hdr_bg);
        let mut col = self.draw_text(title, 1, end, p.hdr_fg, p.hdr_bg) + 2;
        for (key, does) in hints {
            let does = does.get();
            let cells = self.font.text_cells(key) + 1 + self.font.text_cells(does);
            if col + cells > end {
                continue;
            }
            col = self.draw_text(key, col, end, p.bar_accent, p.hdr_bg) + 1;
            col = self.draw_text(does, col, end, p.bar_fg, p.hdr_bg) + 2;
        }
        self.push_row(sink, 0);
    }

    /// Draws the information in the last line, then the status and the battery at the right. What
    /// leaves no room for the whole information is left out: first the status, then the battery.
    fn draw_footer<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        (info, info_tone): (&str, Tone),
        (status, status_tone): (&str, Tone),
        battery: Option<Battery>,
    ) {
        let p = self.palette();
        let font = self.font;
        let mut end = self.cols() - 1;
        self.fill_strip(p.bar_bg);

        let mut col = 1;
        if !info.is_empty() {
            col = self.draw_fitted(info, col, end, Self::tone(&p, info_tone), p.bar_bg) + 2;
        }
        if let Some(battery) = battery {
            let percent = alloc::format!("{}%", battery.percent);
            let start = end.saturating_sub(font.text_cells(&percent) + 3);
            if start >= col {
                let tone = if battery.is_low() { Tone::Warn } else { Tone::Dim };
                self.draw_right(&percent, end, Self::tone(&p, tone), p.bar_bg);
                let mut icon = [0; 5];
                let len = battery.icon().encode_utf8(&mut icon).len();
                // The icon takes the blank.
                icon[len] = b' ';
                let icon = core::str::from_utf8(&icon[..=len]).unwrap_or_default();
                self.draw_text(icon, start, end, Self::tone(&p, battery.tone()), p.bar_bg);
                end = start.saturating_sub(2);
            }
        }
        let room = end.saturating_sub(col);
        if info.is_empty() || font.text_cells(status) <= room {
            self.draw_right(&fit(status, room, font), end, Self::tone(&p, status_tone), p.bar_bg);
        }
        self.push_row(sink, font.screen_rows() - 1);
    }

    /// Draws the logo in two cells.
    fn draw_logo(&mut self, logo: Logo, col: usize, fg: u16, bg: u16) {
        let glyph = match logo {
            Logo::Agent(agent) => agent.logo(self.font),
            Logo::Shell => shell_logo(self.font),
            Logo::Server(kind, _) => server_logo(kind, self.font),
        };
        self.draw_glyph(&glyph, col, 2, fg, bg);
    }

    fn draw_view_row(&mut self, row: &Row<'_>, selected: bool, field_col: usize) {
        let p = self.palette();
        let bg = if selected { p.sel_bg } else { p.bg };
        let color = |tone: Tone| match tone {
            Tone::Dim | Tone::Line if selected => p.sel_dim_fg,
            _ if selected => p.sel_fg,
            _ => Self::tone(&p, tone),
        };
        // For what differs only in color. The selection is dark in both themes.
        let vivid = |tone: Tone| match tone {
            Tone::Good | Tone::Warn | Tone::Bad | Tone::Session if selected => {
                Self::tone(&UiPalette::for_theme(ThemeMode::Dark), tone)
            }
            _ => color(tone),
        };
        self.fill_strip(bg);
        let mut limit = self.cols() - 1;
        if !row.badge.is_empty() {
            limit = self.draw_right(&row.badge, limit, color(row.badge_tone), bg) - 1;
        }
        if !row.note.is_empty() {
            let note = fit(&row.note, self.cols() / 4, self.font);
            limit = self.draw_right(&note, limit, color(Tone::Dim), bg) - 1;
        }

        let mut col = 1;
        if let Some((above, is_last)) = row.tree {
            // The lines are full-width, so that they meet those of the rows above and below.
            let lines = above.iter().map(|&goes_on| if goes_on { '│' } else { ' ' });
            let below = row.goes_on.map(|goes_on| if goes_on { '┬' } else { '─' });
            for line in lines.chain([if is_last { '└' } else { '├' }]).chain(below) {
                let g = ui_glyph(line, self.font).rows;
                self.draw_glyph(&g, col, 2, color(Tone::Line), bg);
                col += 2;
            }
        }
        if let Some((icon, tone)) = row.icon {
            let mut text = [0; 5];
            let len = icon.encode_utf8(&mut text).len();
            // Icons that can be two cells wide take the blank.
            text[len] = b' ';
            let text = core::str::from_utf8(&text[..=len]).unwrap_or_default();
            self.draw_text(text, col, limit, vivid(tone), bg);
            col += 2;
        }
        if col > 1 {
            col += 1;
        }
        if let Some(logo) = row.logo {
            let fg = match logo {
                Logo::Agent(_) if selected => p.sel_fg,
                Logo::Agent(agent) => logo_color(agent, self.theme).to_rgb565(),
                Logo::Shell => color(Tone::Dim),
                Logo::Server(_, tone) => vivid(tone),
            };
            self.draw_logo(logo, col, fg, bg);
            col += 3;
        }
        let label_col = col;
        // The title of a pane has the color of its status.
        let label_fg = match row.logo {
            Some(Logo::Agent(_) | Logo::Shell) => vivid(row.tone),
            _ => color(row.tone),
        };
        col = self.draw_fitted(&row.label, col, limit, label_fg, bg);
        if let Some(field) = &row.field {
            self.draw_field(field, selected, field_col, limit);
        } else if !row.detail.is_empty() && col + 6 <= limit {
            // The folder of a pane and the server of a machine belong to the label.
            let gap = match row.logo {
                _ if col == label_col => 0,
                Some(_) => 1,
                None => 2,
            };
            self.draw_fitted(&row.detail, col + gap, limit, color(Tone::Dim), bg);
        }
    }

    fn draw_field(&mut self, field: &Field<'_>, selected: bool, col: usize, limit: usize) {
        let p = self.palette();
        let Some(cursor) = field.cursor else {
            let (fg, bg) = if selected { (p.sel_fg, p.sel_bg) } else { (p.pane_fg, p.bg) };
            let limit = if field.fixed { limit } else { limit - 3 };
            let end = self.draw_fitted(&field.value, col, limit, fg, bg);
            if selected && !field.fixed {
                self.draw_text("←", col - 3, col, fg, bg);
                self.draw_text("→", end + 1, self.cols(), fg, bg);
            }
            return;
        };

        // What is typed is on the background of the page. Its end is in view, or the cursor.
        self.fill_cells(col - 1, self.cols(), p.bg);
        if field.value.is_empty() {
            self.draw_fitted(field.placeholder, col, limit, p.dim_fg, p.bg);
        }
        let font = self.font;
        let widths = || field.value.chars().map(|ch| font.char_cells(ch));
        let mut left: usize = widths().take(cursor + 1).sum();
        let mut hidden = 0;
        for width in widths() {
            if left < limit - col {
                break;
            }
            left -= width;
            hidden += 1;
        }
        let mut col = col;
        for (at, ch) in field.value.chars().chain([' ']).enumerate().skip(hidden) {
            let cells = font.char_cells(ch);
            let is_cursor = at == cursor;
            if col + cells > limit || at > cursor && ch == ' ' && at == field.value.chars().count()
            {
                break;
            }
            let (fg, bg) = if is_cursor { (p.bg, p.pane_fg) } else { (p.pane_fg, p.bg) };
            // An empty field shows its placeholder behind the cursor.
            let ch = if field.value.is_empty() {
                field.placeholder.chars().next().unwrap_or(' ')
            } else {
                ch
            };
            let g = ui_glyph(ch, self.font).rows;
            self.draw_glyph(&g, col, cells, fg, bg);
            col += cells;
        }
    }

    /// Draws the status bar of a terminal in the last line.
    pub fn draw_bar<D: DisplaySink>(&mut self, sink: &mut D, bar: &Bar<'_>) {
        let p = self.palette();
        self.fill_strip(p.bar_bg);
        let mut col = 1;
        if !bar.chip.is_empty() {
            let (fg, bg) = match bar.chip_tone {
                Tone::Warn => (p.notice_fg, p.notice_bg),
                _ => (p.sel_fg, p.sel_bg),
            };
            let end = self.font.text_cells(bar.chip) + 2;
            self.fill_cells(0, end, bg);
            self.draw_text(bar.chip, 1, end, fg, bg);
            col = end + 1;
        }
        let mut limit = self.cols() - 1;
        for (logo, text, tone) in bar.right {
            let logo_cells = match logo {
                Some(_) if text.is_empty() => 2,
                Some(_) => 3,
                None => 0,
            };
            let start = limit.saturating_sub(logo_cells + self.font.text_cells(text));
            // The text keeps more than a third of the line.
            if logo.is_none() && text.is_empty() || start <= col + self.cols() / 3 {
                continue;
            }
            let fg = if *tone == Tone::Text { p.bar_fg } else { Self::tone(&p, *tone) };
            if let Some(logo) = *logo {
                self.draw_logo(logo, start, fg, p.bar_bg);
            }
            self.draw_right(text, limit, fg, p.bar_bg);
            limit = start - 1;
        }
        self.draw_fitted(bar.text, col, limit, p.bar_fg, p.bar_bg);
        self.push_row(sink, self.font.screen_rows() - 1);
    }

    /// Draws a QR code between a header and the link it stands for.
    pub fn draw_qr<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        (title, info): (&str, &str),
        (qr, url): (&Qr, &str),
        hints: &[Hint<'_>],
    ) {
        let p = self.palette();
        let line_h = self.font.line_h();
        // Below it are two lines for the link, and what to do.
        let lines = self.font.screen_rows() - 4;
        self.draw_header(sink, title, hints);

        // Phones want four light modules on each side.
        let modules = qr.size + 8;
        let area = lines * line_h;
        // Like `▀` and `▄`, a cell has two modules, one above the other. Only the code of a very long
        // link needs smaller ones.
        let cell_w = self.font.cell_w();
        let scale = cell_w.min(area / modules);
        // The light area is made of whole cells.
        let width = (modules * scale).next_multiple_of(cell_w);
        let height = (modules * scale).next_multiple_of(line_h);
        let left = (SCREEN_W - width) / 2 / cell_w * cell_w;
        let above = (area - height) / 2 / line_h * line_h;
        for line in 0..lines {
            self.fill_strip(p.bg);
            for y in 0..line_h {
                let Some(code_y) = (line * line_h + y).checked_sub(above).filter(|&y| y < height)
                else {
                    continue;
                };
                for x in 0..width {
                    let dark =
                        qr.dark((x / scale).wrapping_sub(4), (code_y / scale).wrapping_sub(4));
                    self.set_px(left + x, y, if dark { 0x0000 } else { 0xFFFF });
                }
            }
            self.push_row(sink, 1 + line);
        }
        // The link is longer than a line only for a control server of one's own.
        let mut rest = url;
        for row in 1 + lines..3 + lines {
            self.fill_strip(p.bg);
            let text = take_line(&mut rest, self.cols() - 2, self.font);
            let col = (self.cols() - self.font.text_cells(text)) / 2;
            self.draw_text(text, col, self.cols(), p.dim_fg, p.bg);
            self.push_row(sink, row);
        }
        self.draw_footer(sink, (info, Tone::Warn), ("", Tone::Dim), None);
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::i18n::Text;
    use crate::ui::BarItem;
    use alloc::vec::Vec;
    use pico_term_vt::Terminal;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        no_black_gap_after_narrow_text_in_colored_bar,
        ime_status_bar_reuses_bottom_strip_only,
        input_method_bar_is_on_the_grid,
        scrollback_renders_ansi_truecolor_and_256_colors,
        scrollback_shows_cursor_moves_as_blank_cells,
        escape_sequences_end_where_they_should,
        text_and_backgrounds_keep_to_the_grid,
        only_symbols_without_a_narrow_glyph_take_a_blank,
        blocks_keep_to_their_cells,
        widths_are_those_of_the_terminal,
        theme_mode_switches_picker_and_status_bar_palette,
        message_breaks_at_newlines_and_the_edge,
        views_keep_to_the_grid,
        headers_have_the_title_and_the_keys,
        footers_make_room_for_information,
        qr_code_is_on_the_grid,
        bars_show_who_waits,
        fields_scroll_to_the_cursor,
    ];

    fn message_breaks_at_newlines_and_the_edge() {
        for font in FontSize::ALL {
            let mut text = "short\n\n0123456789\n01234567890测";
            let mut lines = Vec::new();
            while !text.is_empty() {
                lines.push(take_line(&mut text, 10, font));
            }
            assert_eq!(lines, ["short", "", "0123456789", "0123456789", "0测"]);
            assert_eq!(take_line(&mut text, 10, font), "");
        }
    }

    /// The pixels of the first line.
    struct CaptureSink {
        row0: alloc::vec::Vec<u16>,
    }

    impl CaptureSink {
        const fn new() -> Self {
            Self { row0: alloc::vec::Vec::new() }
        }
    }

    impl DisplaySink for CaptureSink {
        fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
            assert_eq!(rgb565.len(), SCREEN_W * usize::from(height));
            if y == 0 {
                self.row0 = rgb565.to_vec();
            }
        }
    }

    fn renderer(font: FontSize) -> StripRenderer {
        let mut renderer = StripRenderer::new();
        renderer.set_font(font);
        renderer
    }

    /// Draws the first line of a terminal without its cursor. Returns that and the background.
    fn draw_line(font: FontSize, output: &str) -> (alloc::vec::Vec<u16>, u16) {
        let mut term = Terminal::new(font.cols(), font.rows()).unwrap();
        term.vt_write(b"\x1b[?25l");
        term.vt_write(output.as_bytes());
        let mut sink = CaptureSink::new();
        renderer(font).draw_terminal(&mut sink, &term, &Prediction::default(), true).unwrap();
        (sink.row0, term.default_colors().1.to_rgb565())
    }

    fn no_black_gap_after_narrow_text_in_colored_bar() {
        for font in FontSize::ALL {
            let (row, _) = draw_line(font, "\x1b[48;2;30;50;70m hi        \x1b[0m");
            let bar_bg = Rgb { r: 30, g: 50, b: 70 }.to_rgb565();
            // No ink of these letters is in the last line of pixels.
            let bottom = &row[(font.line_h() - 1) * SCREEN_W..];
            assert_eq!(bottom[..11 * font.cell_w()], alloc::vec![bar_bg; 11 * font.cell_w()]);
            assert_ne!(bottom[11 * font.cell_w()], bar_bg);
        }
    }

    fn ime_status_bar_reuses_bottom_strip_only() {
        use crate::ime::{Ime, ImeAction, SliceDictSource, UserDb};
        use crate::key::Key;

        struct BarSink {
            strips: alloc::vec::Vec<(u16, u16, usize)>,
        }
        impl DisplaySink for BarSink {
            fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
                self.strips.push((y, height, rgb565.len()));
            }
        }

        let mut ime = Ime::<SliceDictSource>::new(None, UserDb::new(32));
        assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::Consumed);
        for c in "zhongwen".chars() {
            assert_eq!(ime.handle_key(Key::Char(c)), ImeAction::Consumed);
        }
        let view = ime.bar_view().expect("IME bar view");
        assert_ne!(view.candidates.len(), 0);

        for font in FontSize::ALL {
            let mut sink = BarSink { strips: alloc::vec::Vec::new() };
            renderer(font).draw_ime_status_bar(&mut sink, &view);
            let line_h = font.line_h();
            assert_eq!(
                sink.strips,
                alloc::vec![((SCREEN_H - line_h) as u16, line_h as u16, SCREEN_W * line_h)]
            );
        }
    }

    fn input_method_bar_is_on_the_grid() {
        use crate::ime::{Ime, SliceDictSource, UserDb};
        use crate::key::Key;

        for font in FontSize::ALL {
            let palette = renderer(font).palette();
            let mut ime = Ime::<SliceDictSource>::new(None, UserDb::new(32));
            ime.set_font(font);
            for key in [Key::Ctrl(' '), Key::Char('s'), Key::Char('h'), Key::Char('i')] {
                ime.handle_key(key);
            }
            // The first page has no arrow to the left.
            for arrows in [" >", "<>", "<>"] {
                let view = ime.bar_view().unwrap();
                let mut line = LastLine(Vec::new());
                renderer(font).draw_ime_status_bar(&mut line, &view);

                let numbered = view.candidates.iter().enumerate();
                let candidates: Vec<_> =
                    numbered.map(|(at, it)| alloc::format!("{}{}", at + 1, it.text)).collect();
                let text = alloc::format!(" {} | {}", view.preedit_display, candidates.join(" "));
                let cols = usize::from(font.cols());
                let blanks = cols - font.text_cells(&text) - 3;
                let text = alloc::format!("{text}{:blanks$}{arrows} ", "");
                let mut same = renderer(font);
                same.fill_strip(palette.bar_bg);
                same.draw_text(&text, 0, cols, palette.bar_fg, palette.bar_bg);
                let is_drawn = |pixel: &u16| ![palette.bar_bg, palette.sel_bg].contains(pixel);
                assert!(
                    line.0.iter().map(is_drawn).eq(same.buf[..line.0.len()].iter().map(is_drawn)),
                    "{text}"
                );
                ime.handle_key(Key::Char('='));
            }
        }
    }

    fn scrollback_renders_ansi_truecolor_and_256_colors() {
        let mut renderer = StripRenderer::new();
        let mut sink = CaptureSink::new();
        let default_fg = Rgb { r: 220, g: 220, b: 220 };
        let default_bg = Rgb { r: 0, g: 0, b: 0 };
        // Full block `█` with TrueColor RGB (240, 114, 54) on row 0
        let lines = alloc::vec![alloc::string::String::from("\x1b[38;2;240;114;54m█\x1b[0m")];
        renderer.draw_scrollback(&mut sink, &[], &lines, 0, 1, default_fg, default_bg, true);
        let expected = Rgb { r: 240, g: 114, b: 54 }.to_rgb565();
        assert_eq!(sink.row0[0], expected);
    }

    fn escape_sequences_end_where_they_should() {
        for (text, expected) in [
            ("\x1B[1;31mred", Some((7, "1;31", b'm'))),
            ("\x1B[mred", Some((3, "", b'm'))),
            ("\x1B[1;31", Some((6, "", 0))),
            ("\x1B]0;title\x07red\x1B\\", Some((10, "", 0))),
            ("\x1B]0;標題\x1B\\red\x07", Some((12, "", 0))),
            ("\x1B]0;title", Some((9, "", 0))),
            ("\x1B7red", Some((2, "", 0))),
            // The rest has to begin with a whole character.
            ("\x1B紅red", Some((4, "", 0))),
            ("\x1B", None),
            ("red\x1B[m", None),
        ] {
            assert_eq!(escape_sequence(text), expected, "{text:?}");
        }
    }

    fn scrollback_shows_cursor_moves_as_blank_cells() {
        fn draw(line: &str) -> alloc::vec::Vec<u16> {
            let mut sink = CaptureSink::new();
            let lines = [alloc::string::String::from(line)];
            StripRenderer::new().draw_scrollback(
                &mut sink,
                &[],
                &lines,
                0,
                1,
                Rgb::WHITE,
                Rgb::BLACK,
                true,
            );
            sink.row0
        }
        for (moves, spaces) in [
            ("\x1b[6Cfn\x1b[1Crun(\x1b[C&self)", "      fn run( &self)"),
            // Skipped cells do not take the current background.
            ("\x1b[44ma\x1b[3Cb", "\x1b[44ma\x1b[0m   \x1b[44mb"),
            // A move past the end of the row.
            ("ab\x1b[999Cc", "ab"),
        ] {
            assert!(draw(moves) == draw(spaces), "{moves:?} looks different from {spaces:?}");
        }
        assert_ne!(draw("\x1b[6Cfn"), draw("fn"));
    }

    fn text_and_backgrounds_keep_to_the_grid() {
        let blue = Rgb { r: 40, g: 90, b: 160 }.to_rgb565();
        for font in FontSize::ALL {
            let cell_w = font.cell_w();
            // The last columns are on the screen, whatever is before them.
            let line = alloc::format!("中WWii{}h", " ".repeat(usize::from(font.cols()) - 7));
            let (row, bg) = draw_line(font, &line);
            for (cell, ch) in [
                (0, '中'),
                (2, 'W'),
                (3, 'W'),
                (4, 'i'),
                (5, 'i'),
                (usize::from(font.cols()) - 1, 'h'),
            ] {
                let cells = char_width(ch);
                let glyph = glyph(ch, cells == 2, font).rows;
                for y in 0..font.line_h() {
                    for x in 0..cells * cell_w {
                        let lit = row[y * SCREEN_W + cell * cell_w + x] != bg;
                        assert_eq!(lit, glyph[y] << x & 0x8000 != 0, "{ch:?} at {x}, {y}");
                    }
                }
            }
            // A powerline pill has no gaps around its text.
            let (row, bg) = draw_line(
                font,
                "\x1b[38;2;40;90;160m\u{E0B6}\x1b[48;2;40;90;160;38;2;255;255;255mhi\x1b[0;38;2;40;90;160m\u{E0B0}\x1b[0m",
            );
            let bottom = &row[(font.line_h() - 1) * SCREEN_W..];
            assert_eq!(bottom[cell_w..3 * cell_w], alloc::vec![blue; 2 * cell_w]);
            let middle = &row[font.line_h() / 2 * SCREEN_W..];
            assert!(!middle[cell_w..4 * cell_w - 1].contains(&bg));
        }
    }

    fn cell_pixels(row: &[u16], font: FontSize, x: usize) -> alloc::vec::Vec<u16> {
        let cell_w = font.cell_w();
        row.chunks(SCREEN_W).flat_map(|line| &line[x * cell_w..][..cell_w]).copied().collect()
    }

    fn only_symbols_without_a_narrow_glyph_take_a_blank() {
        for font in FontSize::ALL {
            let second_cell = |output: &str| cell_pixels(&draw_line(font, output).0, font, 1);
            for symbol in "½①".chars() {
                let output = |next| alloc::format!("{symbol}{next}");
                // The font's glyph takes the blank. Without one, it keeps to its cell.
                assert_ne!(second_cell(&output(" ")), second_cell("  "), "{symbol:?}");
                for next in ["a", "\x1b[44m "] {
                    let blank = alloc::format!(" {next}");
                    assert_eq!(second_cell(&output(next)), second_cell(&blank), "{symbol:?}");
                }
            }
            // Those that we draw for one cell keep to it.
            for symbol in "─╮●○→—\u{F07B}".chars() {
                for next in [" ", "a"] {
                    let output = |symbol| alloc::format!("{symbol}{next}");
                    assert_eq!(
                        second_cell(&output(symbol)),
                        second_cell(&output(' ')),
                        "{symbol:?}"
                    );
                }
            }
        }
    }

    fn blocks_keep_to_their_cells() {
        for font in FontSize::ALL {
            let second_cell = |output: &str| cell_pixels(&draw_line(font, output).0, font, 1);
            for block in '\u{2580}'..='\u{259F}' {
                for next in ["", " ", "a"] {
                    let output = alloc::format!("{block}{next}");
                    let blank = alloc::format!(" {next}");
                    assert_eq!(second_cell(&output), second_cell(&blank), "{block:?}");
                }
            }
        }
    }

    fn widths_are_those_of_the_terminal() {
        let scrollback = |font, line: &str| {
            let lines = alloc::vec![alloc::string::String::from(line)];
            let mut sink = CaptureSink::new();
            renderer(font).draw_scrollback(
                &mut sink,
                &[],
                &lines,
                0,
                1,
                Rgb::WHITE,
                Rgb::BLACK,
                true,
            );
            sink.row0
        };
        for font in FontSize::ALL {
            for draw in
                [&|line: &str| draw_line(font, line).0, &|line: &str| scrollback(font, line)]
                    as [&dyn Fn(&str) -> alloc::vec::Vec<u16>; 2]
            {
                let cell = |line: &str, x| cell_pixels(&draw(line), font, x);
                // Narrow and wide emoji do not hide or move what is after them.
                assert_eq!(cell("⏱x", 1), cell(" x", 1));
                assert_eq!(cell("⚪x", 2), cell("  x", 2));
                assert_ne!(cell("⚪x", 1), cell("  x", 1));
                // At the end of the text, too.
                assert_eq!(cell("①", 1), cell("① ", 1));
                assert_ne!(cell("①", 1), cell("  ", 1));
                assert_eq!(cell("\x1b[?2027h❤\u{FE0F}x", 2), cell("  x", 2));
            }
        }
    }

    fn theme_mode_switches_picker_and_status_bar_palette() {
        let mut renderer = StripRenderer::new();
        let mut dark_sink = CaptureSink::new();
        renderer.draw_status_screen(&mut dark_sink, "HDR", "");

        renderer.set_theme(ThemeMode::Light);
        let mut light_sink = CaptureSink::new();
        renderer.draw_status_screen(&mut light_sink, "HDR", "");

        // Far-right background pixel of row 0 header strip switches from dark navy to light tint.
        assert_eq!(dark_sink.row0[SCREEN_W - 1], Rgb { r: 28, g: 38, b: 60 }.to_rgb565());
        assert_eq!(light_sink.row0[SCREEN_W - 1], Rgb { r: 226, g: 234, b: 244 }.to_rgb565());
    }

    /// Keeps the first lines of the screen: all of it would not fit in memory.
    struct Screen(Vec<u16>);

    impl Screen {
        /// The background and what else is in a cell of the line.
        fn cell(&self, font: FontSize, line: usize, cell: usize) -> Vec<u16> {
            let (cell_w, line_h) = (font.cell_w(), font.line_h());
            let row = |y: usize| {
                let start = (line * line_h + y) * SCREEN_W + cell * cell_w;
                &self.0[start..start + cell_w]
            };
            (0..line_h).flat_map(row).copied().collect()
        }

        fn is_blank(&self, font: FontSize, line: usize, cell: usize) -> bool {
            let pixels = self.cell(font, line, cell);
            pixels.iter().all(|&pixel| pixel == pixels[0])
        }
    }

    impl DisplaySink for Screen {
        fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
            assert_eq!(rgb565.len(), usize::from(height) * SCREEN_W);
            let start = usize::from(y) * SCREEN_W;
            if let Some(kept) = self.0.get_mut(start..start + rgb565.len()) {
                kept.copy_from_slice(rgb565);
            }
        }
    }

    fn draw(font: FontSize, view: &View<'_>, top: &mut usize) -> Screen {
        let mut screen = Screen(alloc::vec![0; SCREEN_W * 5 * font.line_h()]);
        renderer(font).draw_view(&mut screen, view, top);
        screen
    }

    fn view(rows: Vec<Row<'_>>, selected: Option<usize>) -> View<'_> {
        View {
            title: "T".into(),
            status: "".into(),
            status_tone: Tone::Dim,
            battery: None,
            rows,
            selected,
            info: "".into(),
            info_tone: Tone::Dim,
            hints: &[],
        }
    }

    fn qr_code_is_on_the_grid() {
        const LIGHT: u16 = 0xFFFF;
        for font in FontSize::ALL {
            let (cell_w, line_h) = (font.cell_w(), font.line_h());
            let draw = |link: &str| {
                let qr = Qr::new(link).unwrap();
                let mut screen = Screen(alloc::vec![0; SCREEN_W * SCREEN_H]);
                renderer(font).draw_qr(&mut screen, ("T", ""), (&qr, link), &[]);
                (qr, screen)
            };
            let first_light = |screen: &Screen| {
                let at =
                    screen.0[SCREEN_W * line_h..].iter().position(|&pixel| pixel == LIGHT).unwrap();
                (at % SCREEN_W, at / SCREEN_W + line_h)
            };

            let (qr, screen) = draw("https://login.tailscale.com/a/0123456789ab");
            let (left, top) = first_light(&screen);
            assert_eq!((left % cell_w, top % line_h), (0, 0));
            // Each half of a cell is one module, also in the light area around the code.
            let modules = qr.size + 8;
            for row in 0..modules.next_multiple_of(2) {
                for col in 0..modules {
                    let dark = qr.dark(col.wrapping_sub(4), row.wrapping_sub(4));
                    let expected = if dark { 0x0000 } else { LIGHT };
                    for y in 0..cell_w {
                        let start = (top + row * cell_w + y) * SCREEN_W + left + col * cell_w;
                        assert!(
                            screen.0[start..start + cell_w].iter().all(|&pixel| pixel == expected)
                        );
                    }
                }
            }

            // The link is in the middle below it.
            let cols = usize::from(font.cols());
            let is_drawn = |cell: &usize| !screen.is_blank(font, font.screen_rows() - 3, *cell);
            let before = (0..cols).find(is_drawn).unwrap();
            let after = cols - 1 - (0..cols).rfind(is_drawn).unwrap();
            assert!(before > 1 && before.abs_diff(after) <= 1, "{before}, {after}");

            // The largest code fits, too, and starts at a cell.
            let (_, screen) = draw(&"x".repeat(271));
            let (left, top) = first_light(&screen);
            assert_eq!((left % cell_w, top % line_h), (0, 0));
        }
    }

    fn views_keep_to_the_grid() {
        for font in FontSize::ALL {
            let last = usize::from(font.cols()) - 2;
            let long = "x".repeat(200);
            let logo = Some(Logo::Shell);
            let rows = alloc::vec![
                Row { tree: Some((&[true, false], true)), ..Row::new("x").icon('●', Tone::Good) },
                Row { note: "n".into(), ..Row::new(long.as_str()).badge("F2", Tone::Good) },
                Row { logo, ..Row::new("x").tone(Tone::Good).detail("y").badge("z", Tone::Dim) },
                Row { logo, ..Row::new("").detail("y") },
            ];
            let screen = draw(font, &view(rows, None), &mut 0);
            // A line down, a gap, a corner, a dot, then the label.
            let blank: Vec<_> = (0..13).map(|cell| screen.is_blank(font, 1, cell)).collect();
            assert!(blank[0] && !blank[1] && blank[3] && blank[4] && !blank[5]);
            assert!(!blank[7] && blank[9] && !blank[10] && blank[11] && blank[12]);
            // Long labels leave a gap before what is on the right.
            assert!(!screen.is_blank(font, 2, last) && screen.is_blank(font, 2, last - 2));
            assert!(!screen.is_blank(font, 2, last - 3) && screen.is_blank(font, 2, last - 4));
            assert!(screen.is_blank(font, 2, last + 1));
            // A logo of two cells, then the label and what follows it, or that alone.
            assert!(
                !screen.is_blank(font, 3, 1)
                    && !screen.is_blank(font, 3, 2)
                    && screen.is_blank(font, 3, 3)
            );
            assert!(screen.is_blank(font, 3, 5) && !screen.is_blank(font, 3, 6));
            assert_eq!(screen.cell(font, 4, 4), screen.cell(font, 3, 6));
            // Only the label has the color of the row.
            let palette = renderer(font).palette();
            let has = |cell: usize, color: u16| screen.cell(font, 3, cell).contains(&color);
            assert!(has(1, palette.dim_fg) && has(4, palette.good_fg) && has(6, palette.dim_fg));

            // The line goes on to what is below a row, unless that is hidden.
            let row = |above, goes_on| Row { tree: Some((above, true)), goes_on, ..Row::new("x") };
            let rows =
                alloc::vec![row(&[], Some(true)), row(&[false], None), row(&[], Some(false))];
            let screen = draw(font, &view(rows, None), &mut 0);
            let stem =
                |line: usize, y: usize| screen.cell(font, line, 3)[(y + 1) * font.cell_w() - 1];
            let bottom = font.line_h() - 1;
            assert_eq!(
                [stem(1, bottom), stem(2, 0), stem(3, bottom)],
                [palette.tree_fg, palette.tree_fg, palette.bg]
            );
            assert!(
                [1, 3]
                    .iter()
                    .all(|&line| screen.is_blank(font, line, 5) && !screen.is_blank(font, line, 6))
            );
            // The second line of a row is selected with it.
            let second = || Row { continues: true, ..Row::new("") };
            let rows = alloc::vec![Row::new(""), second(), Row::new(""), second()];
            let screen = draw(font, &view(rows, Some(2)), &mut 0);
            let cells = [1, 2, 3, 4].map(|row| screen.cell(font, row, 9));
            assert!(cells[0] == cells[1] && cells[1] != cells[2] && cells[2] == cells[3]);

            let mut top = 0;
            let rows = (0..200).map(|i| Row::new(alloc::format!("{i}"))).collect();
            draw(font, &view(rows, Some(150)), &mut top);
            assert_eq!(top, 152 - view_rows(font));
        }
    }

    fn headers_have_the_title_and_the_keys() {
        for font in FontSize::ALL {
            let palette = renderer(font).palette();
            let cols = usize::from(font.cols());
            let end = cols - 1;
            let long = "K".repeat(cols);
            // Those that do not fit are left out.
            let hints: &[Hint<'_>] =
                &[("A", Text::name("b")), (&long, Text::name("c")), ("D", Text::name("e"))];
            let screen = draw(font, &View { hints, ..view(Vec::new(), None) }, &mut 0);
            let cells = |color: u16| {
                (0..end)
                    .filter(|&cell| screen.cell(font, 0, cell).contains(&color))
                    .collect::<Vec<_>>()
            };
            assert_eq!(cells(palette.hdr_fg), [1]);
            assert_eq!(cells(palette.bar_accent), [4, 9]);
            assert_eq!(cells(palette.bar_fg), [6, 11]);
        }
    }

    fn footers_make_room_for_information() {
        for font in FontSize::ALL {
            let palette = renderer(font).palette();
            let cols = usize::from(font.cols());
            let footer = |info: &str, charging: bool| {
                let view = View {
                    status: "net".into(),
                    status_tone: Tone::Session,
                    battery: Some(Battery { percent: 50, charging }),
                    info: info.into(),
                    info_tone: Tone::Warn,
                    ..view(Vec::new(), None)
                };
                let mut line = LastLine(Vec::new());
                renderer(font).draw_view(&mut line, &view, &mut 0);
                Screen(line.0)
            };
            // Which cells of the line have this color.
            let cells = |screen: &Screen, color: u16| {
                (0..cols)
                    .filter(|&cell| screen.cell(font, 0, cell).contains(&color))
                    .collect::<Vec<_>>()
            };
            let end = cols - 1;

            // Only the icon tells that the battery is charged.
            let icon = [end - 6, end - 5];
            let percent = [end - 3, end - 2, end - 1];
            let charging = footer("", true);
            assert_eq!(cells(&charging, palette.good_fg), icon);
            assert_eq!(cells(&charging, palette.dim_fg), percent);
            assert_eq!(cells(&charging, palette.sess_fg), [end - 11, end - 10, end - 9]);
            let idle = footer("", false);
            assert_eq!(cells(&idle, palette.good_fg), [] as [usize; 0]);
            assert_eq!(cells(&idle, palette.dim_fg), [&icon[..], &percent[..]].concat());

            // Information, network and battery, with two cells between them.
            let room = cols - 2;
            for (len, network, battery) in [
                (room - 2 - 3 - 2 - 6, true, true),
                (room - 2 - 3 - 2 - 6 + 1, false, true),
                (room - 2 - 6, false, true),
                (room, false, false),
            ] {
                let screen = footer(&"x".repeat(len), true);
                assert_eq!(cells(&screen, palette.warn_fg), (1..=len).collect::<Vec<_>>());
                assert_eq!(cells(&screen, palette.sess_fg).is_empty(), !network);
                assert_eq!(cells(&screen, palette.good_fg).is_empty(), !battery);
            }
        }
    }

    /// Keeps the line that was drawn last.
    struct LastLine(Vec<u16>);

    impl DisplaySink for LastLine {
        fn push_strip(&mut self, _y: u16, _height: u16, rgb565: &[u16]) {
            self.0 = rgb565.to_vec();
        }
    }

    fn bars_show_who_waits() {
        for font in FontSize::ALL {
            let last = usize::from(font.cols()) - 2;
            let palette = renderer(font).palette();
            let logo = Some(Logo::Agent(Agent::Claude));
            let is_drawn = |right: &[BarItem<'_>], cell: usize| {
                let bar = Bar { chip: "", chip_tone: Tone::Session, text: "x", right };
                let mut line = LastLine(Vec::new());
                renderer(font).draw_bar(&mut line, &bar);
                Screen(line.0).cell(font, 0, cell).contains(&palette.warn_fg)
            };
            // With a key after it, and without one.
            for (key, at) in [("F7", last - 4), ("", last - 1)] {
                let right = [(None, "", Tone::Dim), (logo, key, Tone::Warn)];
                let drawn = [at - 1, at, at + 1, at + 2].map(|cell| is_drawn(&right, cell));
                assert_eq!(drawn, [false, true, true, false]);
            }
            // Each one takes two cells, with one between them.
            let icon = |text| (None, text, Tone::Warn);
            let items = ["\u{F241} ", "\u{F0928} ", "⇪", "", "中"].map(icon);
            let right = [&items[..], &[(logo, "", Tone::Warn)]].concat();
            let cells =
                (last - 14..=last + 1).map(|cell| if is_drawn(&right, cell) { '#' } else { ' ' });
            assert_eq!(cells.collect::<alloc::string::String>(), " ## ## ## ## ## ");
        }
    }

    fn fields_scroll_to_the_cursor() {
        for font in FontSize::ALL {
            let text = "a".repeat(150) + "b";
            let shown = |text: &str, cursor: usize| {
                let field = Field {
                    value: text.into(),
                    placeholder: "hint",
                    cursor: Some(cursor),
                    fixed: false,
                };
                let row = Row { field: Some(field), ..Row::new("Host") };
                let screen = draw(font, &view(alloc::vec![row], Some(0)), &mut 0);
                // The label takes four cells, and five are around it.
                let cells = 9..usize::from(font.cols()) - 1;
                cells.map(|cell| screen.cell(font, 1, cell)).collect::<Vec<_>>()
            };
            let background = renderer(font).palette().bg;
            let is_blank = |cell: &Vec<u16>| cell.iter().all(|&pixel| pixel == background);
            let at_end = shown(&text, 151);
            let end = at_end.iter().rposition(|cell| !is_blank(cell)).unwrap();
            // The cursor is a full cell after the last character.
            assert!(at_end[end].iter().all(|&pixel| pixel == at_end[end][0]));
            assert_ne!(at_end[end - 1], at_end[end - 2]);
            let at_start = shown(&text, 0);
            assert_ne!(at_start[0], at_start[1]);
            assert_eq!(at_start[1], at_start[2]);
            // The hint is there until something is typed.
            assert!(!is_blank(&shown("", 0)[3]));
            assert!(is_blank(&shown("x", 1)[3]));
        }
    }
}
