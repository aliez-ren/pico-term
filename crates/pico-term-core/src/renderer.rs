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

use crate::font::{FontSize, Glyph, MAX_LINE_H, ui_glyph};
use crate::ime::ImeBarView;
use crate::splash;
use crate::theme::{self, Colors, mix, readable};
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

/// What all screens but the terminal are drawn with, in RGB565. It is made of the colors of a theme, so that
/// it goes with each of them.
#[derive(Clone, Copy)]
struct UiPalette {
    bg: u16,
    text_fg: u16,
    hdr_bg: u16,
    hdr_fg: u16,
    bar_bg: u16,
    /// Keys and what is at the right.
    accent_fg: u16,
    sel_bg: u16,
    sel_fg: u16,
    sel_dim_fg: u16,
    sel_sess_fg: u16,
    sel_good_fg: u16,
    sel_warn_fg: u16,
    sel_bad_fg: u16,
    tree_fg: u16,
    group_fg: u16,
    sess_fg: u16,
    good_fg: u16,
    dim_fg: u16,
    notice_bg: u16,
    notice_fg: u16,
    warn_fg: u16,
    bad_fg: u16,
    scroll_track: u16,
    scroll_thumb: u16,
}

impl UiPalette {
    /// Not with the bright colors, which are shades of gray in themes such as Solarized.
    const fn new(theme: &Colors) -> Self {
        /// The color, as readable on `behind` as it should at `least` be.
        const fn on(behind: Rgb, color: Rgb, least: u32) -> u16 {
            readable(color, behind, least).to_rgb565()
        }
        let Colors { background: bg, foreground, palette, .. } = *theme;
        let [_, red, green, yellow, blue, ..] = palette;
        // Of all that is behind text and not selected, this is the closest to the text.
        let hdr_bg = mix(bg, blue, 15);
        let selection = readable(theme.selection_background, bg, 13);
        let selected = readable(theme.selection_foreground, selection, 45);
        Self {
            bg: bg.to_rgb565(),
            text_fg: on(hdr_bg, foreground, 45),
            hdr_bg: hdr_bg.to_rgb565(),
            hdr_fg: on(hdr_bg, blue, 45),
            bar_bg: mix(bg, blue, 8).to_rgb565(),
            accent_fg: on(hdr_bg, green, 40),
            sel_bg: selection.to_rgb565(),
            sel_fg: selected.to_rgb565(),
            sel_dim_fg: on(selection, mix(selected, selection, 25), 35),
            sel_sess_fg: on(selection, blue, 35),
            sel_good_fg: on(selection, green, 35),
            sel_warn_fg: on(selection, yellow, 35),
            sel_bad_fg: on(selection, red, 35),
            tree_fg: on(hdr_bg, mix(bg, foreground, 38), 17),
            group_fg: on(hdr_bg, mix(bg, foreground, 80), 40),
            sess_fg: on(hdr_bg, blue, 40),
            good_fg: on(hdr_bg, green, 40),
            dim_fg: on(hdr_bg, mix(bg, foreground, 60), 32),
            notice_bg: yellow.to_rgb565(),
            notice_fg: readable(bg, yellow, 45).to_rgb565(),
            warn_fg: on(hdr_bg, yellow, 40),
            bad_fg: on(hdr_bg, red, 40),
            scroll_track: mix(bg, foreground, 10).to_rgb565(),
            scroll_thumb: blue.to_rgb565(),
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
    theme: Colors,
    /// Made of the theme.
    palette: UiPalette,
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
        // Constants, or the compiler makes the whole app on the stack before it moves to its place, which
        // takes more than there is.
        const THEME: Colors = theme::BUILT_IN[0].1;
        const PALETTE: UiPalette = UiPalette::new(&THEME);
        Self {
            buf: [0u16; SCREEN_W * MAX_LINE_H],
            theme: THEME,
            palette: PALETTE,
            font: FontSize::Px8,
        }
    }

    /// The whole screen has to be drawn again after this.
    pub const fn set_theme(&mut self, theme: &Colors) {
        self.theme = *theme;
        self.palette = UiPalette::new(theme);
    }

    #[must_use]
    pub const fn theme(&self) -> &Colors {
        &self.theme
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
    const fn palette(&self) -> UiPalette {
        self.palette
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
        let fg = p.text_fg;
        let accent = p.accent_fg;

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
        let pre_fg = p.sess_fg;
        let sep_fg = p.tree_fg;
        let num_fg = p.hdr_fg;
        let cand_fg = p.text_fg;
        let nav_fg = p.accent_fg;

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
        let name = self.splash_name();
        self.fill_strip(self.palette().bg);
        for line in &mut self.buf.as_chunks_mut::<SCREEN_W>().0[..splash::BAR_H] {
            name.draw_bar_line(done, &mut line[splash::BAR_X..splash::BAR_X + splash::BAR_W]);
        }
        let pixels = &self.buf[..SCREEN_W * splash::BAR_H];
        sink.push_strip(to_u16(splash::BAR_Y), to_u16(splash::BAR_H), pixels);
    }

    /// The name as this draws it.
    #[must_use]
    pub fn splash_name(&self) -> splash::Name {
        splash::Name::new(&self.theme, self.font)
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
        let msg_fg = p.text_fg;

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
