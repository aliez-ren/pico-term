//! Zero-framebuffer 320x320 RGB565 strip renderer for ClockworkPi PicoCalc.
//!
//! Every screen is made of lines of [`FontSize::line_h`] pixels on a strict grid of
//! [`FontSize::cell_w`]: the terminal, and the status bar in the last line. What is drawn outside of
//! the terminal has its place in cells, too. Only glyphs, QR codes and what is thinner than a cell
//! are drawn in pixels.

mod frame;
mod history;
mod terminal;
#[cfg(feature = "selftest")]
pub mod tests;
mod view;

pub use frame::{Frame, FrameReader, FrameWriter};
pub use history::TextHistory;

use core::ops::Range;

use pico_term_vt::num::{to_u8, to_u16};
use pico_term_vt::{CursorShape, Rgb, join};

use crate::agent::Agent;
use crate::config::ThemeMode;
use crate::font::{FontSize, Glyph, MAX_LINE_H, ui_glyph};
use crate::ime::ImeBarView;
use crate::splash;
use crate::ui::fit;

pub(crate) use terminal::scroll_thumb;

pub const SCREEN_W: usize = 320;
pub const SCREEN_H: usize = 320;

/// Target sink receiving RGB565 horizontal strips (SPI LCD DMA).
pub trait DisplaySink {
    fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]);

    /// Whether it has [`Self::push_part`].
    const TAKES_PARTS: bool = false;

    /// Only the columns `x` of a strip, for which `rgb565` has all of them. They are not on the screen
    /// already, as far as the caller knows.
    fn push_part(&mut self, x: Range<u16>, y: u16, height: u16, rgb565: &[u16]) {
        debug_assert_eq!(usize::from(x.end - x.start), SCREEN_W);
        self.push_strip(y, height, rgb565);
    }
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

/// Draws `WIDTH` pixels of each row of a glyph from column `px` on, as `PAIRS` times two and maybe one
/// more. The compiler knows how many there are, which makes this several times as fast.
#[inline]
fn draw_pairs<const PAIRS: usize, const WIDTH: usize>(
    buf: &mut [u16],
    glyph: &Glyph,
    px: usize,
    pairs: &[[u16; 2]; 4],
) {
    let lines = buf.as_chunks_mut::<SCREEN_W>().0;
    for (line, &bits) in lines.iter_mut().zip(glyph) {
        let Some(to) = line[px..].first_chunk_mut::<WIDTH>() else {
            return;
        };
        let (to, rest) = to.as_chunks_mut::<2>();
        for (at, to) in to.iter_mut().enumerate().take(PAIRS) {
            *to = pairs[usize::from(bits >> (14 - 2 * at)) & 3];
        }
        if let [last] = rest {
            *last = pairs[usize::from(bits >> (14 - 2 * PAIRS)) & 3][0];
        }
    }
}

pub struct StripRenderer {
    /// One line. Only its first `SCREEN_W * line_h` pixels are in use.
    buf: [u16; SCREEN_W * MAX_LINE_H],
    theme: ThemeMode,
    font: FontSize,
}

impl Default for StripRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl StripRenderer {
    #[must_use]
    pub const fn new() -> Self {
        Self { buf: [0u16; SCREEN_W * MAX_LINE_H], theme: ThemeMode::Dark, font: FontSize::Px8 }
    }

    pub fn set_theme(&mut self, theme: ThemeMode) {
        self.theme = theme;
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
        sink.push_strip(to_u16(row * line_h), to_u16(line_h), &self.buf[..SCREEN_W * line_h]);
    }

    /// The same for some `cells` of a line that changed.
    fn push_cells<D: DisplaySink>(&self, sink: &mut D, row: usize, cells: Range<usize>) {
        let (line_h, cell_w) = (self.font.line_h(), self.font.cell_w());
        let x = to_u16(cells.start * cell_w)..to_u16(cells.end * cell_w);
        sink.push_part(x, to_u16(row * line_h), to_u16(line_h), &self.buf[..SCREEN_W * line_h]);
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
        // This is faster than one pixel at a time.
        let (pieces, rest) = self.buf[..SCREEN_W * self.font.line_h()].as_chunks_mut::<16>();
        pieces.fill([color; 16]);
        rest.fill(color);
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

    /// Draws `width` pixels of a glyph at `px`.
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
        let line_h = self.font.line_h();
        let buf = &mut self.buf[..SCREEN_W * line_h];
        // Two pixels at a time, by the bits of both.
        let pairs = [[bg, bg], [bg, fg], [fg, bg], [fg, fg]];
        match max_w {
            4 => draw_pairs::<2, 4>(buf, glyph, px, &pairs),
            5 => draw_pairs::<2, 5>(buf, glyph, px, &pairs),
            8 => draw_pairs::<4, 8>(buf, glyph, px, &pairs),
            10 => draw_pairs::<5, 10>(buf, glyph, px, &pairs),
            _ => {
                for (line, &bits) in buf.as_chunks_mut::<SCREEN_W>().0.iter_mut().zip(glyph) {
                    for (x, pixel) in line[px..px + max_w].iter_mut().enumerate() {
                        *pixel = if bits << x >> 15 == 0 { bg } else { fg };
                    }
                }
            }
        }
        if underline {
            let base = (line_h - 1) * SCREEN_W + px;
            self.buf[base..base + max_w].fill(fg);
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
            let is_mark = |&next: &char| next >= '\u{300}' && self.font.char_cells(next) == 0;
            let mut ch = ch;
            while let Some(mark) = chars.next_if(is_mark) {
                ch = join(ch, mark.into());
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
            let num_ch = (b'1' + to_u8(i)) as char;
            let mut num_buf = [0u8; 4];
            let num_s = if view.numbered { num_ch.encode_utf8(&mut num_buf) } else { " " };
            let item_end = col + self.font.text_cells(num_s) + self.font.text_cells(cand);
            if item_end > limit && i > 0 {
                break;
            }
            let (num_fg, cand_fg, bg) = if Some(i) == view.highlighted {
                (p.sel_fg, p.sel_fg, p.sel_bg)
            } else {
                (num_fg, cand_fg, bg)
            };
            // Characters have a blank column at their right, and here one at the left, too.
            let cell_w = self.font.cell_w();
            self.fill_rect_x(col * cell_w - 1, item_end.min(limit) * cell_w, bg);
            col = self.draw_text(num_s, col, limit, num_fg, bg);
            col = self.draw_text(cand, col, limit, cand_fg, bg) + 1;
        }

        if view.has_prev_page {
            self.draw_text("<", end - 2, end, nav_fg, bg);
        }
        if view.has_next_page {
            self.draw_text(">", end - 1, end, nav_fg, bg);
        }

        self.push_row(sink, self.font.screen_rows() - 1);
    }

    /// Draws the start screen, with what is going on and the name as it is at `ms`. The last line is
    /// left alone.
    pub fn draw_splash<D: DisplaySink>(&mut self, sink: &mut D, message: &str, ms: u32) {
        let p = self.palette();
        let name = self.splash_name();
        let message_row = self.splash_top() + splash::ROWS + 2;
        for row in 0..self.font.screen_rows() - 1 {
            self.fill_splash_row(&name, row, ms);
            if row == message_row {
                self.draw_centered(message, p.dim_fg, p.bg);
            }
            self.push_row(sink, row);
        }
    }

    /// Draws only the name on the start screen again, as it is at `ms`.
    pub fn draw_splash_name<D: DisplaySink>(&mut self, sink: &mut D, ms: u32) {
        let name = self.splash_name();
        let top = self.splash_top();
        for row in top..top + splash::ROWS {
            self.fill_splash_row(&name, row, ms);
            self.push_row(sink, row);
        }
    }

    /// Draws the bar below the message of the start screen, with `done` of its [`splash::BAR_W`]
    /// pixels full.
    pub fn draw_splash_bar<D: DisplaySink>(&mut self, sink: &mut D, done: usize) {
        self.fill_strip(self.palette().bg);
        for line in &mut self.buf.as_chunks_mut::<SCREEN_W>().0[..splash::BAR_H] {
            splash::draw_bar_line(done, &mut line[splash::BAR_X..splash::BAR_X + splash::BAR_W]);
        }
        let pixels = &self.buf[..SCREEN_W * splash::BAR_H];
        sink.push_strip(to_u16(splash::BAR_Y), to_u16(splash::BAR_H), pixels);
    }

    /// The name as this draws it.
    #[must_use]
    pub fn splash_name(&self) -> splash::Name {
        splash::Name::new(self.theme, self.font, self.palette().bg)
    }

    /// The first line of the name. It is in the middle together with the message.
    #[must_use]
    pub const fn splash_top(&self) -> usize {
        (self.font.screen_rows() - 1 - (splash::ROWS + 3)) / 2
    }

    /// Fills the line with the background and what is on it of the name.
    fn fill_splash_row(&mut self, name: &splash::Name, row: usize, ms: u32) {
        self.fill_strip(self.palette().bg);
        let Some(row) = row.checked_sub(self.splash_top()).filter(|&row| row < splash::ROWS) else {
            return;
        };
        let left = (SCREEN_W - name.width()) / 2;
        let lines = self.buf.as_chunks_mut::<SCREEN_W>().0;
        for (y, line) in lines[..self.font.line_h()].iter_mut().enumerate() {
            name.draw_line(row, y, ms, &mut line[left..]);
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
        let msg_fg = p.pane_fg;

        let end = self.cols() - 1;

        // Row 0: Header strip
        self.fill_strip(p.hdr_bg);
        self.draw_text(header, 1, end, p.hdr_fg, p.hdr_bg);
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
}
