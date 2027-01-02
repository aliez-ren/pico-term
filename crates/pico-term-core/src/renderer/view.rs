//! The screens described in [`ui`](crate::ui). Text begins one cell from the edge.

use crate::agent::{server_logo, shell_logo};
use crate::font::ui_glyph;
use crate::tailscale::Qr;
use crate::theme::readable;
use crate::ui::{
    Bar, Battery, Field, Hint, Logo, Row, Rows, Tone, View, fit, scroll_to, view_rows,
};
use crate::words;

use super::{DisplaySink, SCREEN_W, StripRenderer, UiPalette, take_line};

/// The screens described in [`ui`](crate::ui). Text begins one cell from the edge.
impl StripRenderer {
    pub(super) const fn tone(p: &UiPalette, tone: Tone) -> u16 {
        match tone {
            Tone::Text => p.text_fg,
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
    pub(super) fn draw_right(&mut self, text: &str, end: usize, fg: u16, bg: u16) -> usize {
        let start = end.saturating_sub(self.font.text_cells(text));
        self.draw_text(text, start, end, fg, bg);
        start
    }

    /// Draws the text, shortened if it does not fit before the cell `end`. Returns the one after it.
    fn draw_fitted(&mut self, text: &str, col: usize, end: usize, fg: u16, bg: u16) -> usize {
        self.draw_text(&fit(text, end.saturating_sub(col), self.font), col, end, fg, bg)
    }

    /// Draws a list with the lines above and below it. `make` makes the view and gives away its rows, the
    /// same ones each time. `top` is its first visible row, which follows the selected one.
    pub fn draw_view<'a, D: DisplaySink>(
        &mut self,
        sink: &mut D,
        make: &dyn Fn(Rows<'_, 'a>) -> View<'a>,
        top: &mut usize,
    ) {
        let visible = view_rows(self.font);
        let (mut total, mut longest) = (0, 0);
        let view = make(&mut |row| {
            total += 1;
            if row.field.is_some() {
                longest = longest.max(self.font.text_cells(&row.label));
            }
        });
        match view.selected {
            Some(selected) => scroll_to(top, selected, visible, total),
            None => *top = (*top).min(total.saturating_sub(visible)),
        }
        self.draw_header(sink, &view.title, view.hints);

        let p = self.palette();
        // Between it and the label is room for an arrow.
        let field_col = longest + 5;
        let thumb = (visible * visible).checked_div(total).unwrap_or(0).max(1);
        let thumb_at = (*top * (visible - thumb.min(visible)))
            .checked_div(total.saturating_sub(visible))
            .unwrap_or(0);
        let mut idx = 0_usize;
        make(&mut |row| {
            if let Some(at) = idx.checked_sub(*top).filter(|at| *at < visible) {
                let first = if row.continues { idx.checked_sub(1) } else { Some(idx) };
                let selected = view.selected.is_some() && view.selected == first;
                self.draw_view_row(&row, selected, field_col);
                if total > visible {
                    self.fill_scroll_bar((thumb_at..thumb_at + thumb).contains(&at));
                }
                self.push_row(sink, 1 + at);
            }
            idx += 1;
        });
        for at in total.saturating_sub(*top).min(visible)..visible {
            self.fill_strip(p.bg);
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
            col = self.draw_text(key, col, end, p.accent_fg, p.hdr_bg) + 1;
            col = self.draw_text(does, col, end, p.text_fg, p.hdr_bg) + 2;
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
            let percent = words!("{}%", battery.percent);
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
        // For what differs only in color.
        let vivid = |tone: Tone| match tone {
            Tone::Good if selected => p.sel_good_fg,
            Tone::Warn if selected => p.sel_warn_fg,
            Tone::Bad if selected => p.sel_bad_fg,
            Tone::Session if selected => p.sel_sess_fg,
            _ => color(tone),
        };
        self.fill_strip(bg);
        let mut limit = self.cols() - 1;
        if !row.badge.is_empty() {
            limit = self.draw_right(&row.badge, limit, color(row.badge_tone), bg) - 1;
        }
        if row.palette {
            let start = limit - self.theme.palette.len();
            for (col, color) in (start..).zip(self.theme.palette) {
                self.fill_cells(col, col + 1, color.to_rgb565());
            }
            limit = start - 1;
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
                Logo::Agent(agent) => {
                    // Some would hardly show on a background that is as light or as dark.
                    readable(agent.color(), self.theme.background, 25).to_rgb565()
                }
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
            let (fg, bg) = if selected { (p.sel_fg, p.sel_bg) } else { (p.text_fg, p.bg) };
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
            let (fg, bg) = if is_cursor { (p.bg, p.text_fg) } else { (p.text_fg, p.bg) };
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
            let fg = if *tone == Tone::Text { p.text_fg } else { Self::tone(&p, *tone) };
            if let Some(logo) = *logo {
                self.draw_logo(logo, start, fg, p.bar_bg);
            }
            self.draw_right(text, limit, fg, p.bar_bg);
            limit = start - 1;
        }
        self.draw_fitted(bar.text, col, limit, p.text_fg, p.bar_bg);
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
