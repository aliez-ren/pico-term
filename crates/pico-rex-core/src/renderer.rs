//! Zero-framebuffer 320x320 RGB565 strip renderer for ClockworkPi PicoCalc.
//!
//! Strictly aligns every layout row to the compiled font's line height:
//! - Default (`font-chill7`): ChillBitmap 7px, **8 px** line height (`4x8` cell, **40 rows** =
//!   **80x39** terminal + 8 px bottom status bar, 5.0 KiB strip buffer)
//! - Optional (`font-boutique9`): BoutiqueBitmap 9x9, **10 px** line height (`5x10` cell, **32 rows** =
//!   **64x31** terminal with two-pass proportional line fitting + 10 px bottom status bar, 6.25 KiB strip buffer)

use pico_rex_vt::{CursorShape, Rgb, Terminal, VtError};

use crate::config::{
    SRV_ACTION_NEW, SRV_ACTION_SAVE_CONNECT, SRV_ACTION_TAILSCALE, SRV_FIELD_KIND,
    SRV_FIELD_LABELS, SRV_LIST_START, ServerConfigState, ThemeMode, WIFI_ACTION_SAVE,
    WIFI_ACTION_SCAN, WIFI_AP_LIST_START, WIFI_FIELD_LABELS, WifiConfigState,
};
use crate::font::{
    FONT_CELL_W, FONT_KERN_MIN_ADV, FONT_LINE_H, FONT_MIN_SPACE_ADV, FONT_SPACE_ADV,
    FONT_TERM_COLS, is_grid_graphic, is_powerline_sep, is_wide_char, lookup_glyph,
    lookup_terminal_glyph, measure_str_px, terminal_advance,
};
use crate::ime::ImeBarView;
use crate::protocol::{PickerRow, PickerRowKind, ServerConnState};
use crate::tailscale::{TS_LIST_START, TailscalePage, TailscaleState};

pub const SCREEN_W: usize = 320;
pub const SCREEN_H: usize = 320;

/// Strict uniform line height across terminal and all UI layouts:
/// - `font-chill7`: 8 px (40 rows = 320 px)
/// - `font-boutique9`: 10 px (32 rows = 320 px)
pub const LINE_H: usize = FONT_LINE_H;
pub const SCREEN_ROWS: usize = SCREEN_H / LINE_H;

/// Base terminal grid cell size:
/// - `font-chill7`: 4x8 -> 80x39 (wide CJK = 8x8)
/// - `font-boutique9`: 5x10 -> 64x31 (wide CJK = 10x10)
pub const CELL_W: usize = FONT_CELL_W; // 4 (chill7) or 5 (boutique9)
pub const CELL_H: usize = LINE_H;

/// Single status bar at the bottom (`y = SCREEN_H - LINE_H .. SCREEN_H`).
pub const STATUS_BAR_H: usize = LINE_H;
pub const STATUS_BAR_Y: usize = SCREEN_H - STATUS_BAR_H;

pub const TERM_COLS: u16 = FONT_TERM_COLS; // 80 (chill7) or 64 (boutique9)
pub const TERM_ROWS: u16 = ((SCREEN_H - STATUS_BAR_H) / CELL_H) as u16;
pub const TERM_ORIGIN_X: usize = 0;
pub const TERM_ORIGIN_Y: usize = 0;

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
    edit_bg: u16,
    sel_fg: u16,
    sel_dim_fg: u16,
    tree_fg: u16,
    sess_fg: u16,
    tab_fg: u16,
    split_fg: u16,
    pane_fg: u16,
    focus_fg: u16,
    dim_fg: u16,
    new_fg: u16,
    label_fg: u16,
    divider: u16,
    ime_pre_fg: u16,
    ime_sep_fg: u16,
    ime_num_fg: u16,
    notice_bg: u16,
    notice_fg: u16,
    notice_accent: u16,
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
                edit_bg: c(34, 112, 84),
                sel_fg: c(255, 255, 255),
                sel_dim_fg: c(195, 215, 245),
                tree_fg: c(84, 100, 126),
                sess_fg: c(120, 210, 255),
                tab_fg: c(245, 196, 105),
                split_fg: c(180, 155, 255),
                pane_fg: c(232, 238, 248),
                focus_fg: c(95, 230, 155),
                dim_fg: c(132, 146, 172),
                new_fg: c(120, 225, 165),
                label_fg: c(155, 175, 205),
                divider: c(42, 52, 72),
                ime_pre_fg: c(120, 225, 255),
                ime_sep_fg: c(95, 112, 140),
                ime_num_fg: c(140, 205, 255),
                notice_bg: c(230, 168, 46),
                notice_fg: c(14, 17, 24),
                notice_accent: c(255, 214, 102),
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
                edit_bg: c(21, 128, 61),
                sel_fg: c(255, 255, 255),
                sel_dim_fg: c(214, 228, 250),
                tree_fg: c(148, 163, 184),
                sess_fg: c(18, 86, 178),
                tab_fg: c(168, 96, 8),
                split_fg: c(112, 56, 192),
                pane_fg: c(24, 32, 46),
                focus_fg: c(15, 126, 72),
                dim_fg: c(100, 114, 136),
                new_fg: c(15, 126, 72),
                label_fg: c(71, 85, 105),
                divider: c(203, 213, 225),
                ime_pre_fg: c(18, 86, 178),
                ime_sep_fg: c(148, 163, 184),
                ime_num_fg: c(29, 78, 216),
                notice_bg: c(217, 119, 6),
                notice_fg: c(255, 255, 255),
                notice_accent: c(180, 83, 9),
                scroll_track: c(226, 232, 240),
                scroll_thumb: c(59, 130, 246),
            },
        }
    }
}

#[inline]
fn is_light_rgb(c: Rgb) -> bool {
    let luma = u16::from(c.r) * 3 + u16::from(c.g) * 6 + u16::from(c.b);
    luma >= 1280
}

pub struct StripRenderer {
    /// Single 8- or 10-pixel-tall RGB565 strip buffer (5.0 KiB or 6.25 KiB).
    buf: [u16; SCREEN_W * LINE_H],
    theme: ThemeMode,
    /// What each terminal row on the display was drawn from (see `Screen::row_hash`).
    row_hashes: [u64; TERM_ROWS as usize],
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
            buf: [0u16; SCREEN_W * LINE_H],
            theme: ThemeMode::Dark,
            row_hashes: [0; TERM_ROWS as usize],
        }
    }

    pub fn set_theme(&mut self, theme: ThemeMode) {
        self.theme = theme;
    }

    #[must_use]
    pub const fn theme(&self) -> ThemeMode {
        self.theme
    }

    #[inline]
    fn palette(&self) -> UiPalette {
        UiPalette::for_theme(self.theme)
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
        for row in 0..LINE_H {
            let base = row * SCREEN_W;
            self.buf[base + start..base + end].fill(color);
        }
    }

    #[inline]
    fn set_px(&mut self, x: usize, y: usize, color: u16) {
        if x < SCREEN_W && y < LINE_H {
            self.buf[y * SCREEN_W + x] = color;
        }
    }

    #[inline]
    fn brighten_rgb(c: Rgb, on_light_bg: bool) -> Rgb {
        if on_light_bg {
            Rgb {
                r: c.r.saturating_sub(35),
                g: c.g.saturating_sub(35),
                b: c.b.saturating_sub(35),
            }
        } else {
            Rgb {
                r: c.r.saturating_add(45),
                g: c.g.saturating_add(45),
                b: c.b.saturating_add(45),
            }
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

    /// Blits a glyph of `width` pixels (`1..=16`) at `(px, 0..LINE_H)`.
    #[inline]
    fn draw_bitmap(
        &mut self,
        rows: &[u16; LINE_H],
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
        for (row, &bits) in rows.iter().enumerate() {
            let base = row * SCREEN_W + px;
            if underline && row == LINE_H - 1 {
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
        match shape {
            CursorShape::Bar => {
                for cy in 0..LINE_H {
                    self.set_px(px, cy, color);
                }
            }
            CursorShape::Underline => {
                for cx in 0..w {
                    self.set_px(px + cx, LINE_H - 1, color);
                }
            }
            CursorShape::HollowBlock => {
                for cx in 0..w {
                    self.set_px(px + cx, 0, color);
                    self.set_px(px + cx, LINE_H - 1, color);
                }
                for cy in 0..LINE_H {
                    self.set_px(px, cy, color);
                    self.set_px(px + w - 1, cy, color);
                }
            }
            CursorShape::Block => {}
        }
    }

    /// Draws proportional UI text strictly inside the 8-pixel strip (`y = 0..8`).
    fn draw_ui_str(&mut self, text: &str, mut px: usize, max_x: usize, fg: u16, bg: u16) -> usize {
        for ch in text.chars() {
            let g = lookup_glyph(ch);
            let adv = g.advance as usize;
            if px + adv > max_x {
                break;
            }
            self.draw_bitmap(&g.rows, px, adv, fg, bg, false);
            px += adv;
        }
        px
    }

    /// Renders the bottom status bar at `y = STATUS_BAR_Y..SCREEN_H`.
    pub fn draw_status_bar<D: DisplaySink>(&mut self, sink: &mut D, left: &str, right: &str) {
        let p = self.palette();
        let bg = p.bar_bg;
        let fg = p.bar_fg;
        let accent = p.bar_accent;

        self.fill_strip(bg);

        let right_w = measure_str_px(right);
        let right_x = SCREEN_W.saturating_sub(right_w + 3);
        let left_limit = right_x.saturating_sub(4);

        self.draw_ui_str(left, 3, left_limit, fg, bg);
        if right_w + 6 < SCREEN_W {
            self.draw_ui_str(right, right_x, SCREEN_W - 2, accent, bg);
        }

        sink.push_strip(STATUS_BAR_Y as u16, STATUS_BAR_H as u16, &self.buf);
    }

    /// Reuses the bottom status bar (`y = STATUS_BAR_Y..SCREEN_H`) to highlight a Rex server
    /// notification with its quick-jump `F2..F10` badge.
    pub fn draw_notice_status_bar<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        badge: &str,
        message: &str,
        right: &str,
    ) {
        let p = self.palette();
        self.fill_strip(p.bar_bg);

        let right_w = if right.is_empty() {
            0
        } else {
            measure_str_px(right)
        };
        let right_x = SCREEN_W.saturating_sub(right_w + 3);
        let msg_limit = if right_w > 0 {
            right_x.saturating_sub(4)
        } else {
            SCREEN_W - 2
        };

        let badge_w = measure_str_px(badge);
        let pill_end = (badge_w + 5).min(msg_limit);
        self.fill_rect_x(1, pill_end, p.notice_bg);
        let _ = self.draw_ui_str(badge, 3, pill_end, p.notice_fg, p.notice_bg);

        let msg_x = pill_end + 4;
        if msg_x < msg_limit {
            self.draw_ui_str(message, msg_x, msg_limit, p.bar_fg, p.bar_bg);
        }
        if right_w > 0 && right_w + 6 < SCREEN_W {
            self.draw_ui_str(right, right_x, SCREEN_W - 2, p.notice_accent, p.bar_bg);
        }

        sink.push_strip(STATUS_BAR_Y as u16, STATUS_BAR_H as u16, &self.buf);
    }

    /// Reuses the exact same bottom status bar (`y = STATUS_BAR_Y..SCREEN_H`) to display
    /// active Chinese Pinyin preedit + pixel-fitted candidates (`1词 2词 ...`).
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

        // Right page arrows (`<` / `>`) reserve
        let arrow_w = measure_str_px("<").max(measure_str_px(">")).max(5);
        let nav_reserve = if view.has_prev_page || view.has_next_page {
            arrow_w * 2 + 3
        } else {
            2
        };
        let max_cand_x = SCREEN_W.saturating_sub(nav_reserve);

        // Preedit pinyin on the left
        let mut x = self.draw_ui_str(&view.preedit_display, 2, max_cand_x, pre_fg, bg);
        x = self.draw_ui_str("|", x + 2, max_cand_x, sep_fg, bg) + 2;

        // Pixel-fitted candidates (1..=5)
        for (i, cand) in view.candidates.iter().enumerate() {
            let num_ch = (b'1' + (i as u8)) as char;
            let mut num_buf = [0u8; 4];
            let num_s = num_ch.encode_utf8(&mut num_buf);
            let item_w = measure_str_px(num_s) + measure_str_px(&cand.text);
            if x + item_w + 2 > max_cand_x && i > 0 {
                break;
            }
            if i == view.highlighted {
                self.fill_rect_x(x.saturating_sub(1), (x + item_w + 1).min(max_cand_x), hi_bg);
                x = self.draw_ui_str(num_s, x, max_cand_x, hi_fg, hi_bg);
                x = self.draw_ui_str(&cand.text, x, max_cand_x, hi_fg, hi_bg);
                x += 4;
            } else {
                x = self.draw_ui_str(num_s, x, max_cand_x, num_fg, bg);
                x = self.draw_ui_str(&cand.text, x, max_cand_x, cand_fg, bg);
                x += 4;
            }
        }

        if view.has_prev_page {
            self.draw_ui_str(
                "<",
                SCREEN_W.saturating_sub(arrow_w * 2 + 2),
                SCREEN_W,
                nav_fg,
                bg,
            );
        }
        if view.has_next_page {
            self.draw_ui_str(">", SCREEN_W.saturating_sub(arrow_w + 1), SCREEN_W, nav_fg, bg);
        }

        sink.push_strip(STATUS_BAR_Y as u16, STATUS_BAR_H as u16, &self.buf);
    }

    /// Renders a clean full-screen status / progress splash (used during RP2350 hardware boot,
    /// Wi-Fi joining, DHCP, and SSH/WS handshakes) without any spurious picker rows.
    pub fn draw_status_screen<D: DisplaySink>(&mut self, sink: &mut D, header: &str, message: &str) {
        let p = self.palette();
        let bg = p.bg;
        let hdr_bg = p.hdr_bg;
        let hdr_fg = p.hdr_fg;
        let msg_fg = p.pane_fg;

        // Row 0: Header strip
        self.fill_strip(hdr_bg);
        self.draw_ui_str(header, 3, SCREEN_W - 2, hdr_fg, hdr_bg);
        sink.push_strip(TERM_ORIGIN_Y as u16, LINE_H as u16, &self.buf);

        // Rows 1..(SCREEN_ROWS - 1): clean background with centered-top status message at row 2
        let visible_rows = (SCREEN_H - STATUS_BAR_H - LINE_H) / LINE_H;
        for row in 0..visible_rows {
            let y = (TERM_ORIGIN_Y + LINE_H + row * LINE_H) as u16;
            self.fill_strip(bg);
            if row == 1 && !message.is_empty() {
                self.draw_ui_str(message, 6, SCREEN_W - 4, msg_fg, bg);
            }
            sink.push_strip(y, LINE_H as u16, &self.buf);
        }
    }

    /// Renders the hierarchical tree picker (`Session -> Tab/Window -> Layer/Split -> Block/Pane`)
    /// below the top status bar (`y = 8..320`: 1 header row + 38 tree rows, 8 px each).
    pub fn draw_tree_picker<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        header: &str,
        status_msg: &str,
        rows: &[PickerRow],
        selected: usize,
    ) {
        let p = self.palette();
        let bg = p.bg;
        let hdr_bg = p.hdr_bg;
        let hdr_fg = p.hdr_fg;
        let sel_bg = p.sel_bg;
        let sel_fg = p.sel_fg;
        let tree_fg = p.tree_fg;
        let sess_fg = p.sess_fg;
        let tab_fg = p.tab_fg;
        let split_fg = p.split_fg;
        let pane_fg = p.pane_fg;
        let focus_fg = p.focus_fg;
        let dim_fg = p.dim_fg;
        let new_fg = p.new_fg;

        // Row 1: 8px Header strip (y = 8..16, directly below top status bar)
        self.fill_strip(hdr_bg);
        self.draw_ui_str(header, 3, SCREEN_W - 2, hdr_fg, hdr_bg);
        sink.push_strip(TERM_ORIGIN_Y as u16, LINE_H as u16, &self.buf);

        // Rows 2..40: 38 visible tree rows (y = 16..320, 8px each).
        let visible_rows = (SCREEN_H - STATUS_BAR_H - LINE_H) / LINE_H; // 38
        let selected = if rows.is_empty() {
            0
        } else {
            selected.min(rows.len() - 1)
        };
        let scroll = if selected >= visible_rows {
            selected - visible_rows + 1
        } else {
            0
        };

        for vis_r in 0..visible_rows {
            let y = (TERM_ORIGIN_Y + LINE_H + vis_r * LINE_H) as u16;
            let idx = scroll + vis_r;
            if let Some(row) = rows.get(idx) {
                let is_sel = idx == selected;
                let rbg = if is_sel { sel_bg } else { bg };
                let branch_col = if is_sel { sel_fg } else { tree_fg };
                let badge_col = if is_sel {
                    sel_fg
                } else if matches!(row.kind, PickerRowKind::Pane(_)) && row.badge.starts_with('F') {
                    focus_fg
                } else {
                    dim_fg
                };
                self.fill_strip(rbg);

                // Right-aligned badge (counts / active star / flavor + short block id)
                let badge_w = if row.badge.is_empty() {
                    0
                } else {
                    measure_str_px(&row.badge) + 4
                };
                let right_limit = SCREEN_W.saturating_sub(badge_w + 2);
                if !row.badge.is_empty() && badge_w + 16 < SCREEN_W {
                    let bx = SCREEN_W - measure_str_px(&row.badge) - 3;
                    self.draw_ui_str(&row.badge, bx, SCREEN_W - 2, badge_col, rbg);
                }

                // Compact half-width (`CELL_W`) tree connectors + 2px breathing gap so
                // vertical `│` bars align across rows without colliding into `▾` / `○` / `●`.
                let indent_px = CELL_W + 2;
                let mut x = 2usize;
                for &cont in &row.ancestor_cont {
                    if cont && x + indent_px <= right_limit {
                        let g = lookup_glyph('│');
                        self.draw_bitmap(&g.rows, x, CELL_W, branch_col, rbg, false);
                    }
                    x += indent_px;
                }
                if row.depth > 0 && x + indent_px <= right_limit {
                    let corner = if row.is_last { '└' } else { '├' };
                    let g0 = lookup_glyph(corner);
                    self.draw_bitmap(&g0.rows, x, CELL_W, branch_col, rbg, false);
                    x += indent_px;
                }

                // Fold chevron for expandable nodes (`▾` expanded / `▸` collapsed)
                let chev_step = CELL_W + 1;
                if row.has_children && x + chev_step <= right_limit {
                    let chev = if row.collapsed { "▸" } else { "▾" };
                    let ccol = if is_sel { sel_fg } else { dim_fg };
                    self.draw_ui_str(chev, x, right_limit, ccol, rbg);
                    x += chev_step;
                }

                // Type badge + label styled by Rex hierarchy level
                match &row.kind {
                    PickerRowKind::Server { state, .. } => {
                        let (icon, icon_col, text_col) = match state {
                            ServerConnState::Connected => (
                                "◆",
                                if is_sel { sel_fg } else { focus_fg },
                                if is_sel { sel_fg } else { hdr_fg },
                            ),
                            ServerConnState::Connecting => (
                                "◈",
                                if is_sel { sel_fg } else { sess_fg },
                                if is_sel { sel_fg } else { sess_fg },
                            ),
                            ServerConnState::Disconnected => (
                                "◇",
                                if is_sel { sel_fg } else { dim_fg },
                                if is_sel { sel_fg } else { dim_fg },
                            ),
                            ServerConnState::Error(_) => (
                                "◇",
                                if is_sel { sel_fg } else { tab_fg },
                                if is_sel { sel_fg } else { dim_fg },
                            ),
                        };
                        let nx = self.draw_ui_str(icon, x, right_limit, icon_col, rbg);
                        self.draw_ui_str(&row.label, nx + 2, right_limit, text_col, rbg);
                    }
                    PickerRowKind::Session { .. } => {
                        let fg = if is_sel { sel_fg } else { sess_fg };
                        let nx = self.draw_ui_str("S", x, right_limit, fg, rbg);
                        self.draw_ui_str(&row.label, nx + 3, right_limit, fg, rbg);
                    }
                    PickerRowKind::Tab { active, .. } => {
                        let fg = if is_sel { sel_fg } else { tab_fg };
                        let tag = if *active { "T*" } else { "T" };
                        let nx = self.draw_ui_str(tag, x, right_limit, fg, rbg);
                        self.draw_ui_str(&row.label, nx + 3, right_limit, fg, rbg);
                    }
                    PickerRowKind::Layer { kind, .. } => {
                        let fg = if is_sel { sel_fg } else { split_fg };
                        let tag = if kind == "tiled" { "L" } else { "F" };
                        let nx = self.draw_ui_str(tag, x, right_limit, fg, rbg);
                        self.draw_ui_str(&row.label, nx + 3, right_limit, fg, rbg);
                    }
                    PickerRowKind::Split { horizontal, .. } => {
                        let fg = if is_sel { sel_fg } else { split_fg };
                        let tag = if *horizontal { "H" } else { "V" };
                        let nx = self.draw_ui_str(tag, x, right_limit, fg, rbg);
                        self.draw_ui_str(&row.label, nx + 3, right_limit, fg, rbg);
                    }
                    PickerRowKind::Pane(pane) => {
                        let dot_col = if is_sel {
                            sel_fg
                        } else if pane.focused {
                            focus_fg
                        } else {
                            dim_fg
                        };
                        let text_col = if is_sel { sel_fg } else { pane_fg };
                        let dot = if pane.focused { "●" } else { "○" };
                        let nx = self.draw_ui_str(dot, x, right_limit, dot_col, rbg);
                        self.draw_ui_str(&row.label, nx + 2, right_limit, text_col, rbg);
                    }
                    PickerRowKind::Block { .. } => {
                        let fg = if is_sel { sel_fg } else { dim_fg };
                        let nx = self.draw_ui_str("·", x, right_limit, fg, rbg);
                        self.draw_ui_str(&row.label, nx + 2, right_limit, fg, rbg);
                    }
                    PickerRowKind::NewShell { .. } => {
                        let fg = if is_sel { sel_fg } else { new_fg };
                        self.draw_ui_str(&row.label, x + 2, right_limit, fg, rbg);
                    }
                }
            } else {
                self.fill_strip(bg);
                if vis_r == 2 && !status_msg.is_empty() && rows.len() <= 1 {
                    self.draw_ui_str(status_msg, 6, SCREEN_W - 2, dim_fg, bg);
                }
            }
            sink.push_strip(y, LINE_H as u16, &self.buf);
        }
    }

    /// Renders the terminal rows that changed since the last call (or all) using a unified two-pass
    /// proportional line-fitting layout shared across all compiled fonts:
    /// - Grid graphics (Box/Block/Braille) stay pinned to `col * CELL_W`
    /// - Right-aligned text runs pull smoothly into preceding blank gaps so they never clip
    /// - Overflowing dense text runs gently tighten word spaces (and 1px blank glyph margins)
    ///   so full `TERM_COLS` lines fit cleanly inside `320 px` on both `80x39` and `64x31`.
    ///
    /// Returns how many rows it drew.
    pub fn draw_terminal<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        term: &Terminal,
        full_redraw: bool,
    ) -> Result<usize, VtError> {
        let screen = term.screen();
        let (_, default_bg) = screen.default_colors();
        let default_bg_565 = default_bg.to_rgb565();
        let cursor = screen.cursor();
        let fallback_cursor = if is_light_rgb(default_bg) {
            Rgb { r: 37, g: 99, b: 205 }
        } else {
            Rgb { r: 235, g: 240, b: 255 }
        };
        let cursor_color = cursor.color.unwrap_or(fallback_cursor).to_rgb565();

        let (cols, rows) = screen.dims();
        let max_cols = cols.min(TERM_COLS);
        let max_rows = rows.min(TERM_ROWS);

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
            let hash = screen.row_hash(y, cursor_look)?;
            if !full_redraw && self.row_hashes[y as usize] == hash {
                continue;
            }
            self.row_hashes[y as usize] = hash;
            drawn += 1;

            let mut cells = screen.row(y)?;
            let mut n_cells = 0usize;
            let mut x: u16 = 0;
            let mut skip_spacer = false;

            while let Some(cell) = cells.next_cell() {
                if x >= max_cols {
                    break;
                }
                if skip_spacer {
                    skip_spacer = false;
                    x += 1;
                    continue;
                }
                let wide = !is_grid_graphic(cell.ch)
                    && cell.ch != ' '
                    && is_wide_char(cell.ch)
                    && (x + 1 < max_cols);
                let is_cursor = cursor.visible
                    && cursor.y == y
                    && (cursor.x == x || (wide && cursor.x == x + 1));

                if n_cells < MAX_ROW_CELLS {
                    row_cells[n_cells] = RowCell {
                        col: x,
                        ch: cell.ch,
                        fg: cell.fg,
                        bg: cell.bg,
                        bold: cell.bold,
                        faint: cell.faint,
                        underline: cell.underline,
                        invisible: cell.invisible,
                        wide,
                        is_cursor,
                    };
                    n_cells += 1;
                }
                if wide {
                    skip_spacer = true;
                }
                x += 1;
            }

            self.fill_strip(default_bg_565);
            self.render_fitted_row(
                &row_cells[..n_cells],
                default_bg,
                cursor.shape,
                cursor_color,
                SCREEN_W,
            );

            let screen_y = (TERM_ORIGIN_Y + (y as usize) * CELL_H) as u16;
            sink.push_strip(screen_y, LINE_H as u16, &self.buf);
        }

        if full_redraw && max_rows < TERM_ROWS {
            self.fill_strip(default_bg_565);
            for y in max_rows..TERM_ROWS {
                let screen_y = (TERM_ORIGIN_Y + (y as usize) * CELL_H) as u16;
                sink.push_strip(screen_y, LINE_H as u16, &self.buf);
            }
        }

        Ok(drawn)
    }

    /// Unified two-pass row renderer used by both `draw_terminal` and `draw_scrollback`.
    fn render_fitted_row(
        &mut self,
        cells: &[RowCell],
        default_bg: Rgb,
        cursor_shape: CursorShape,
        cursor_color: u16,
        max_x: usize,
    ) {
        let mut i = 0usize;
        let mut pen_x: usize = TERM_ORIGIN_X;
        let mut prev_bg = default_bg;
        let mut preceded_by_gap = false;
        let mut gap_min_x: usize = 0;

        let is_plain_text = |c: &RowCell| !is_grid_graphic(c.ch) && c.ch != ' ';
        let is_blank_space = |c: &RowCell| c.ch == ' ' && c.bg == default_bg;

        while i < cells.len() {
            let c = cells[i];
            let grid_x = TERM_ORIGIN_X + (c.col as usize) * CELL_W;

            // 1. Grid-pinned graphic (Box Drawing, Block Elements, Braille, Powerline separators, etc.)
            if is_grid_graphic(c.ch) {
                preceded_by_gap = false;
                let (fg, bg) = Self::resolve_cell_colors(&c, cursor_shape, cursor_color);
                if grid_x > pen_x && prev_bg != default_bg {
                    // Fill any proportional-text slack before a grid graphic:
                    // - matching background (`prev_bg == c.bg`) for colored bars / left Powerline caps
                    // - matching foreground (`prev_bg == c.fg`) for right Powerline separators (``/``/``/``)
                    if prev_bg == c.bg || (is_powerline_sep(c.ch) && prev_bg == c.fg) {
                        self.fill_rect_x(pen_x, grid_x.min(max_x), prev_bg.to_rgb565());
                    }
                }
                pen_x = grid_x.min(max_x);
                let w = CELL_W.min(max_x.saturating_sub(pen_x));
                if w > 0 {
                    let g = lookup_terminal_glyph(c.ch, false);
                    self.draw_bitmap(&g.rows, pen_x, w, fg, bg, c.underline);
                    if c.is_cursor {
                        self.draw_cursor_overlay(pen_x, w, cursor_shape, cursor_color);
                    }
                    pen_x += w;
                }
                prev_bg = c.bg;
                i += 1;
                continue;
            }

            // 2. Colored space (part of a highlighted bar or colored block)
            if c.ch == ' ' && c.bg != default_bg {
                preceded_by_gap = false;
                let (_, bg) = Self::resolve_cell_colors(&c, cursor_shape, cursor_color);
                if prev_bg == c.bg {
                    let target = (grid_x + CELL_W).max(pen_x).min(max_x);
                    if target > pen_x {
                        self.fill_rect_x(pen_x, target, bg);
                    }
                    if c.is_cursor {
                        let cw = target.saturating_sub(pen_x).max(CELL_W).min(max_x.saturating_sub(pen_x));
                        self.draw_cursor_overlay(pen_x, cw, cursor_shape, cursor_color);
                    }
                    pen_x = target;
                } else {
                    pen_x = grid_x.min(max_x);
                    let end = (pen_x + CELL_W).min(max_x);
                    if end > pen_x {
                        self.fill_rect_x(pen_x, end, bg);
                        if c.is_cursor {
                            self.draw_cursor_overlay(pen_x, end - pen_x, cursor_shape, cursor_color);
                        }
                    }
                    pen_x = end;
                }
                prev_bg = c.bg;
                i += 1;
                continue;
            }

            // 3. Default-background blank space run
            if is_blank_space(&c) {
                let mut j = i + 1;
                while j < cells.len() && is_blank_space(&cells[j]) {
                    j += 1;
                }
                let gap_len = j - i;

                // Render cursor if it sits inside this blank run
                for cell in &cells[i..j] {
                    if cell.is_cursor {
                        let cx = if gap_len == 1 && cell.col > 0 {
                            pen_x.min(max_x)
                        } else {
                            (TERM_ORIGIN_X + (cell.col as usize) * CELL_W).min(max_x)
                        };
                        let cw = if gap_len == 1 && cell.col > 0 {
                            FONT_SPACE_ADV as usize
                        } else {
                            CELL_W
                        }
                        .min(max_x.saturating_sub(cx));
                        if cw > 0 {
                            if cursor_shape == CursorShape::Block {
                                self.fill_rect_x(cx, cx + cw, cursor_color);
                            } else {
                                self.draw_cursor_overlay(cx, cw, cursor_shape, cursor_color);
                            }
                        }
                    }
                }

                if j == cells.len() {
                    break;
                }

                if i == 0 {
                    // Preserve left-margin indentation on the exact column grid
                    pen_x = (TERM_ORIGIN_X + (cells[j].col as usize) * CELL_W).min(max_x);
                    preceded_by_gap = false;
                } else if gap_len >= 2 {
                    // Inter-column / right-alignment blank spring: let next text segment pull left if needed
                    gap_min_x = (pen_x + FONT_SPACE_ADV as usize).min(max_x);
                    preceded_by_gap = true;
                } else {
                    pen_x = (pen_x + FONT_SPACE_ADV as usize).min(max_x);
                    preceded_by_gap = false;
                }
                prev_bg = default_bg;
                i = j;
                continue;
            }

            // 4. Contiguous proportional text segment (printable glyphs + single inter-word spaces)
            let seg_start = i;
            let mut seg_end = i + 1;
            while seg_end < cells.len() {
                if is_plain_text(&cells[seg_end])
                    || (is_blank_space(&cells[seg_end])
                        && seg_end + 1 < cells.len()
                        && is_plain_text(&cells[seg_end + 1]))
                {
                    seg_end += 1;
                } else {
                    break;
                }
            }

            // Determine hard right boundary `limit_x` so text never overwrites a following box border
            let mut look = seg_end;
            while look < cells.len() && is_blank_space(&cells[look]) {
                look += 1;
            }
            let limit_x = if look < cells.len()
                && (is_grid_graphic(cells[look].ch)
                    || (cells[look].ch == ' '
                        && cells[look].bg != default_bg
                        && cells[look].bg != cells[seg_end - 1].bg))
            {
                (TERM_ORIGIN_X + (cells[look].col as usize) * CELL_W).min(max_x)
            } else {
                max_x
            };

            // Pass 1: measure natural proportional width & compression capacity
            let mut natural_px = 0usize;
            let mut num_spaces = 0usize;
            let mut num_shavable = 0usize;
            for cell in &cells[seg_start..seg_end] {
                if cell.ch == ' ' {
                    natural_px += FONT_SPACE_ADV as usize;
                    num_spaces += 1;
                } else {
                    let adv = terminal_advance(cell.ch, cell.wide) as usize;
                    natural_px += adv;
                    if !cell.wide && adv >= FONT_KERN_MIN_ADV as usize {
                        num_shavable += 1;
                    }
                }
            }

            // Place segment: if preceded by an inter-column blank gap and overflowing `limit_x`,
            // pull start_x smoothly left into the blank gap (eliminates right-edge clipping!).
            let start_x = if preceded_by_gap {
                let desired = grid_x.max(gap_min_x).min(max_x);
                if desired + natural_px > limit_x {
                    limit_x.saturating_sub(natural_px).max(gap_min_x)
                } else {
                    desired
                }
            } else {
                pen_x
            };

            let avail = limit_x.saturating_sub(start_x);
            let mut excess = natural_px.saturating_sub(avail);

            let max_sp_save =
                num_spaces * (FONT_SPACE_ADV as usize).saturating_sub(FONT_MIN_SPACE_ADV as usize);
            let sp_save = excess.min(max_sp_save);
            excess -= sp_save;

            let kern_save = excess.min(num_shavable);

            // Pass 2: draw segment with evenly distributed space/margin adjustment (only when excess > 0)
            pen_x = start_x;
            let mut sp_acc = 0usize;
            let mut kern_acc = 0usize;
            let sp_step_max = (FONT_SPACE_ADV as usize).saturating_sub(FONT_MIN_SPACE_ADV as usize);

            for cell in &cells[seg_start..seg_end] {
                if pen_x >= limit_x {
                    break;
                }
                if cell.ch == ' ' {
                    let mut sp_w = FONT_SPACE_ADV as usize;
                    if sp_save > 0 && num_spaces > 0 {
                        // Distribute `sp_save` pixels evenly across `num_spaces`
                        let base_cut = sp_save / num_spaces;
                        let rem_cut = sp_save % num_spaces;
                        let mut cut = base_cut;
                        sp_acc += rem_cut;
                        if sp_acc >= num_spaces {
                            sp_acc -= num_spaces;
                            cut += 1;
                        }
                        sp_w = sp_w.saturating_sub(cut.min(sp_step_max));
                    }
                    let draw_w = sp_w.min(limit_x.saturating_sub(pen_x));
                    if cell.is_cursor && draw_w > 0 {
                        if cursor_shape == CursorShape::Block {
                            self.fill_rect_x(pen_x, pen_x + draw_w, cursor_color);
                        } else {
                            self.draw_cursor_overlay(pen_x, draw_w, cursor_shape, cursor_color);
                        }
                    }
                    pen_x += draw_w;
                    prev_bg = cell.bg;
                    continue;
                }

                let g = lookup_terminal_glyph(cell.ch, cell.wide);
                let mut adv = g.advance as usize;
                if kern_save > 0 && !cell.wide && adv >= FONT_KERN_MIN_ADV as usize && num_shavable > 0 {
                    kern_acc += kern_save;
                    if kern_acc >= num_shavable {
                        kern_acc -= num_shavable;
                        adv -= 1;
                    }
                }
                let draw_w = adv.min(limit_x.saturating_sub(pen_x));
                let (fg, bg) = Self::resolve_cell_colors(cell, cursor_shape, cursor_color);
                if draw_w > 0 {
                    self.draw_bitmap(&g.rows, pen_x, draw_w, fg, bg, cell.underline);
                    if cell.is_cursor {
                        self.draw_cursor_overlay(pen_x, draw_w, cursor_shape, cursor_color);
                    }
                    pen_x += draw_w;
                }
                prev_bg = cell.bg;
            }

            preceded_by_gap = false;
            i = seg_end;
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
        let fg = if cell.invisible {
            bg_565
        } else {
            fg_rgb.to_rgb565()
        };
        (fg, bg_565)
    }
}

const MAX_ROW_CELLS: usize = 80;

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

/// Adds blank cells from `col` up to `to_col` or the end of the row.
fn push_blanks(
    cells: &mut [RowCell; MAX_ROW_CELLS],
    n_cells: &mut usize,
    col: &mut usize,
    to_col: usize,
    fg: Rgb,
    bg: Rgb,
) {
    while *col < to_col.min(TERM_COLS as usize) && *n_cells < MAX_ROW_CELLS {
        cells[*n_cells] = RowCell {
            col: *col as u16,
            fg,
            bg,
            ..RowCell::BLANK
        };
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

/// Scans a single VT line solely to advance `style` across ANSI SGR sequences.
fn advance_ansi_style(line: &str, style: &mut AnsiStyle, light_theme: bool) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == 0x1B && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'[' => {
                    let start = i + 2;
                    let mut j = start;
                    while j < bytes.len() && !(0x40..=0x7E).contains(&bytes[j]) {
                        j += 1;
                    }
                    if j < bytes.len()
                        && bytes[j] == b'm'
                        && let Ok(params) = core::str::from_utf8(&bytes[start..j])
                    {
                        apply_sgr_params(style, params, light_theme);
                    }
                    i = (j + 1).min(bytes.len());
                    continue;
                }
                b']' => {
                    let mut j = i + 2;
                    while j < bytes.len() {
                        if bytes[j] == 0x07 {
                            j += 1;
                            break;
                        }
                        if bytes[j] == 0x1B && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                            j += 2;
                            break;
                        }
                        j += 1;
                    }
                    i = j;
                    continue;
                }
                _ => {
                    i += 2;
                    continue;
                }
            }
        }
        i += 1;
    }
}

impl StripRenderer {
    /// Renders a read-only colored scrollback viewport read from PSRAM (`format: "vt"`),
    /// preserving ANSI 16/256/TrueColor SGR styles, box/block graphics, and dynamic text
    /// alignment, with a 2px right-edge scrollbar thumb.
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
    ) {
        let p = self.palette();
        let default_bg_565 = default_bg.to_rgb565();
        let track_col = p.scroll_track;
        let thumb_col = p.scroll_thumb;
        let light_theme = is_light_rgb(default_bg);

        let rows = TERM_ROWS as usize;
        let max_text_x = SCREEN_W - 2;

        // Seed ANSI style from a few lines immediately preceding the visible viewport.
        let mut style = AnsiStyle::default();
        for ctx in context_lines {
            advance_ansi_style(ctx, &mut style, light_theme);
        }

        // Compute scrollbar thumb span in rows (0..rows)
        let (thumb_start, thumb_end) = if total_lines <= rows {
            (0, rows)
        } else {
            let thumb_rows = ((rows * rows) / total_lines).clamp(2, rows);
            let max_top = total_lines - rows;
            let start = ((top_line.min(max_top)) * (rows - thumb_rows)) / max_top.max(1);
            (start, start + thumb_rows)
        };

        for r in 0..rows {
            self.fill_strip(default_bg_565);
            if let Some(line) = visible_lines.get(r) {
                self.draw_ansi_scrollback_line(
                    line,
                    &mut style,
                    default_fg,
                    default_bg,
                    max_text_x,
                );
            }
            let bar_col = if r >= thumb_start && r < thumb_end {
                thumb_col
            } else {
                track_col
            };
            self.fill_rect_x(SCREEN_W - 2, SCREEN_W, bar_col);
            let screen_y = (TERM_ORIGIN_Y + r * CELL_H) as u16;
            sink.push_strip(screen_y, LINE_H as u16, &self.buf);
        }
    }

    fn draw_ansi_scrollback_line(
        &mut self,
        line: &str,
        style: &mut AnsiStyle,
        default_fg: Rgb,
        default_bg: Rgb,
        max_x: usize,
    ) {
        let mut row_cells = [RowCell::BLANK; MAX_ROW_CELLS];
        let mut n_cells = 0usize;
        let bytes = line.as_bytes();
        let mut i = 0usize;
        let mut col: usize = 0;

        while i < bytes.len() {
            if bytes[i] == 0x1B && i + 1 < bytes.len() {
                match bytes[i + 1] {
                    b'[' => {
                        let start = i + 2;
                        let mut j = start;
                        while j < bytes.len() && !(0x40..=0x7E).contains(&bytes[j]) {
                            j += 1;
                        }
                        let params = core::str::from_utf8(&bytes[start..j]).unwrap_or("");
                        match bytes.get(j) {
                            Some(b'm') => {
                                apply_sgr_params(style, params, is_light_rgb(default_bg));
                            }
                            // The server moves the cursor over cells that were never written
                            // instead of sending spaces. They have no style.
                            Some(b'C') => {
                                let n = params.parse::<usize>().unwrap_or(1).max(1);
                                let to = col.saturating_add(n);
                                push_blanks(&mut row_cells, &mut n_cells, &mut col, to, default_fg, default_bg);
                            }
                            _ => {}
                        }
                        i = (j + 1).min(bytes.len());
                        continue;
                    }
                    b']' => {
                        let mut j = i + 2;
                        while j < bytes.len() {
                            if bytes[j] == 0x07 {
                                j += 1;
                                break;
                            }
                            if bytes[j] == 0x1B && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                                j += 2;
                                break;
                            }
                            j += 1;
                        }
                        i = j;
                        continue;
                    }
                    _ => {
                        i += 2;
                        continue;
                    }
                }
            }

            let Some(ch) = line[i..].chars().next() else {
                break;
            };
            i += ch.len_utf8();

            if ch == '\t' {
                let next_col = (col + 8) & !7;
                let bg = style.bg.unwrap_or(default_bg);
                push_blanks(&mut row_cells, &mut n_cells, &mut col, next_col, default_fg, bg);
                continue;
            }
            if (ch as u32) < 0x20
                || ch == '\x7F'
                || matches!(ch, '\u{200B}'..='\u{200F}' | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}')
            {
                continue;
            }
            if col >= TERM_COLS as usize || n_cells >= MAX_ROW_CELLS {
                // Keep scanning so trailing SGR resets still update `style`.
                continue;
            }

            let mut fg_rgb = style.fg.unwrap_or(default_fg);
            let mut bg_rgb = style.bg.unwrap_or(default_bg);
            if style.inverse {
                core::mem::swap(&mut fg_rgb, &mut bg_rgb);
            }
            let wide = !is_grid_graphic(ch) && ch != ' ' && is_wide_char(ch);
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

        self.render_fitted_row(
            &row_cells[..n_cells],
            default_bg,
            CursorShape::Block,
            0,
            max_x,
        );
    }

    /// Renders the Wi-Fi configuration page (`W`):
    /// Row 0 header, Row 1 Wi-Fi status, Row 2 divider,
    /// Rows 3..4 SSID/Pass, Rows 5..6 Save/Scan, Row 7 feedback, Row 8 AP header,
    /// Rows `9..(SCREEN_ROWS - 1)` scrollable scanned Wi-Fi APs, last row bottom status bar.
    pub fn draw_wifi_config<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        state: &WifiConfigState,
        net_status: &str,
        storage_tag: &str,
    ) {
        let p = self.palette();
        let bg = p.bg;
        let hdr_bg = p.hdr_bg;
        let hdr_fg = p.hdr_fg;
        let sel_bg = p.sel_bg;
        let edit_bg = p.edit_bg;
        let sel_fg = p.sel_fg;
        let label_fg = p.label_fg;
        let val_fg = p.pane_fg;
        let dim_fg = p.dim_fg;
        let sel_dim_fg = p.sel_dim_fg;
        let save_fg = p.new_fg;
        let scan_fg = p.sess_fg;
        let warn_fg = p.tab_fg;
        let divider = p.divider;

        // Row 0: Header
        self.fill_strip(hdr_bg);
        self.draw_ui_str("WIFI CONFIGURATION", 3, SCREEN_W - 2, hdr_fg, hdr_bg);
        sink.push_strip(0, LINE_H as u16, &self.buf);

        // Row 1: Current Wi-Fi status
        self.fill_strip(bg);
        let x = self.draw_ui_str("Wi-Fi:", 4, SCREEN_W - 2, label_fg, bg);
        self.draw_ui_str(net_status, x + 4, SCREEN_W - 2, scan_fg, bg);
        sink.push_strip(LINE_H as u16, LINE_H as u16, &self.buf);

        // Row 2: Thin horizontal divider
        self.fill_strip(bg);
        for px in 4..(SCREEN_W - 4) {
            self.set_px(px, LINE_H / 2, divider);
        }
        sink.push_strip((2 * LINE_H) as u16, LINE_H as u16, &self.buf);

        // Rows 3..4: Wi-Fi SSID & Password
        let colon_x = if LINE_H >= 10 { 80 } else { 74 };
        let val_x = colon_x + 8;
        for (idx, label) in WIFI_FIELD_LABELS.iter().enumerate() {
            let y = ((3 + idx) * LINE_H) as u16;
            let is_sel = state.selected == idx;
            let is_edit = is_sel && state.editing;
            let rbg = if is_edit {
                edit_bg
            } else if is_sel {
                sel_bg
            } else {
                bg
            };
            let lfg = if is_sel { sel_fg } else { label_fg };
            let vfg = if is_sel { sel_fg } else { val_fg };
            self.fill_strip(rbg);

            let marker = if is_edit { "*" } else if is_sel { ">" } else { " " };
            self.draw_ui_str(marker, 2, 12, lfg, rbg);
            self.draw_ui_str(label, 10, colon_x, lfg, rbg);
            self.draw_ui_str(":", colon_x, val_x - 2, lfg, rbg);

            let raw = state.field_value(idx);
            let display_val: alloc::string::String = if raw.is_empty() && !is_edit {
                alloc::string::String::from("(empty)")
            } else if WifiConfigState::is_secret_field(idx) && !is_edit {
                alloc::string::String::from("*").repeat(raw.chars().count().min(20))
            } else if is_edit {
                alloc::format!("{raw}_")
            } else {
                alloc::string::String::from(raw)
            };
            let val_col = if raw.is_empty() && !is_edit {
                if is_sel { sel_dim_fg } else { dim_fg }
            } else {
                vfg
            };
            self.draw_ui_str(&display_val, val_x, SCREEN_W - 3, val_col, rbg);
            sink.push_strip(y, LINE_H as u16, &self.buf);
        }

        // Row 5: [ Save & Connect Wi-Fi ]
        {
            let is_sel = state.selected == WIFI_ACTION_SAVE;
            let rbg = if is_sel { sel_bg } else { bg };
            let fg = if is_sel { sel_fg } else { save_fg };
            self.fill_strip(rbg);
            let marker = if is_sel { ">" } else { " " };
            self.draw_ui_str(marker, 2, 12, fg, rbg);
            self.draw_ui_str("[ Save & Connect Wi-Fi ]", 12, SCREEN_W - 2, fg, rbg);
            sink.push_strip((5 * LINE_H) as u16, LINE_H as u16, &self.buf);
        }

        // Row 6: [ Scan Wi-Fi Networks ]
        {
            let is_sel = state.selected == WIFI_ACTION_SCAN;
            let rbg = if is_sel { sel_bg } else { bg };
            let fg = if is_sel { sel_fg } else { scan_fg };
            self.fill_strip(rbg);
            let marker = if is_sel { ">" } else { " " };
            self.draw_ui_str(marker, 2, 12, fg, rbg);
            self.draw_ui_str("[ Scan Wi-Fi Networks ]", 12, SCREEN_W - 2, fg, rbg);
            sink.push_strip((6 * LINE_H) as u16, LINE_H as u16, &self.buf);
        }

        // Row 7: Feedback / status message
        self.fill_strip(bg);
        if !state.status_msg.is_empty() {
            self.draw_ui_str(&state.status_msg, 4, SCREEN_W - 2, warn_fg, bg);
        }
        sink.push_strip((7 * LINE_H) as u16, LINE_H as u16, &self.buf);

        // Row 8: Nearby Wi-Fi section header
        self.fill_strip(bg);
        let ap_hdr = if state.scanned_aps.is_empty() {
            "Nearby Wi-Fi: (select Scan above)"
        } else {
            "Nearby Wi-Fi (Enter to fill SSID):"
        };
        self.draw_ui_str(ap_hdr, 4, SCREEN_W - 2, dim_fg, bg);
        sink.push_strip((8 * LINE_H) as u16, LINE_H as u16, &self.buf);

        // Rows 9..(SCREEN_ROWS - 1): scrollable scanned AP rows (30 on 8px, 22 on 10px)
        let ap_visible = SCREEN_ROWS.saturating_sub(10);
        let ap_sel = state.selected.checked_sub(WIFI_AP_LIST_START);
        let ap_scroll = match ap_sel {
            Some(i) if i >= ap_visible => i - ap_visible + 1,
            _ => 0,
        };
        for r in 0..ap_visible {
            let y = ((9 + r) * LINE_H) as u16;
            let ap_idx = ap_scroll + r;
            if let Some(ap) = state.scanned_aps.get(ap_idx) {
                let is_sel = ap_sel == Some(ap_idx);
                let rbg = if is_sel { sel_bg } else { bg };
                let fg = if is_sel { sel_fg } else { val_fg };
                let rssi_fg = if is_sel {
                    sel_fg
                } else if ap.rssi >= -60 {
                    save_fg
                } else if ap.rssi >= -75 {
                    warn_fg
                } else {
                    dim_fg
                };
                self.fill_strip(rbg);
                let rssi_txt = alloc::format!("{}dBm", ap.rssi);
                let rssi_w = measure_str_px(&rssi_txt);
                let rssi_x = SCREEN_W.saturating_sub(rssi_w + 3);
                let marker = if is_sel { ">" } else { " " };
                self.draw_ui_str(marker, 4, 14, fg, rbg);
                self.draw_ui_str(&ap.ssid, 14, rssi_x.saturating_sub(4), fg, rbg);
                self.draw_ui_str(&rssi_txt, rssi_x, SCREEN_W - 2, rssi_fg, rbg);
            } else {
                self.fill_strip(bg);
            }
            sink.push_strip(y, LINE_H as u16, &self.buf);
        }

        // Last row: Bottom status bar
        let left_hint = if state.editing {
            "Type text  Ent:Next  Ctrl+U:Clr  Esc:Done"
        } else if state.mandatory {
            "Ent:Edit/Run  ↑↓:Move  (Save to join Wi-Fi)"
        } else {
            "Ent:Edit/Run  Esc:Back  ↑↓:Move"
        };
        self.draw_status_bar(sink, left_hint, storage_tag);
    }

    /// Renders the Rex Server Connection & Alias page (`C`):
    /// Row 0 header, Row 1 active server, Row 2 divider,
    /// Rows 3..7 Alias/Host/SSH User/SSH Pass/Server, Rows 8..10 Save/New/Tailscale, Row 11 feedback,
    /// Row 12 Saved Servers header, Rows `13..(SCREEN_ROWS - 1)` saved servers, last row bottom bar.
    pub fn draw_server_config<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        state: &ServerConfigState,
        current_server: &str,
        storage_tag: &str,
    ) {
        let p = self.palette();
        let bg = p.bg;
        let hdr_bg = p.hdr_bg;
        let hdr_fg = p.hdr_fg;
        let sel_bg = p.sel_bg;
        let edit_bg = p.edit_bg;
        let sel_fg = p.sel_fg;
        let label_fg = p.label_fg;
        let val_fg = p.pane_fg;
        let dim_fg = p.dim_fg;
        let sel_dim_fg = p.sel_dim_fg;
        let save_fg = p.new_fg;
        let scan_fg = p.sess_fg;
        let warn_fg = p.tab_fg;
        let divider = p.divider;

        // Row 0: Header
        self.fill_strip(hdr_bg);
        let hdr = if state.editing_server_idx.is_some() {
            "REX SERVER CONFIG (EDIT)"
        } else {
            "REX SERVER CONFIG (NEW)"
        };
        self.draw_ui_str(hdr, 3, SCREEN_W - 2, hdr_fg, hdr_bg);
        sink.push_strip(0, LINE_H as u16, &self.buf);

        // Row 1: Active server status
        self.fill_strip(bg);
        let x = self.draw_ui_str("Current:", 4, SCREEN_W - 2, label_fg, bg);
        self.draw_ui_str(current_server, x + 4, SCREEN_W - 2, scan_fg, bg);
        sink.push_strip(LINE_H as u16, LINE_H as u16, &self.buf);

        // Row 2: Thin horizontal divider
        self.fill_strip(bg);
        for px in 4..(SCREEN_W - 4) {
            self.set_px(px, LINE_H / 2, divider);
        }
        sink.push_strip((2 * LINE_H) as u16, LINE_H as u16, &self.buf);

        // Rows 3..7: Alias, Host, SSH User, SSH Pass, Server
        let colon_x = if LINE_H >= 10 { 80 } else { 74 };
        let val_x = colon_x + 8;
        for (idx, label) in SRV_FIELD_LABELS.iter().enumerate() {
            let y = ((3 + idx) * LINE_H) as u16;
            let is_sel = state.selected == idx;
            let is_edit = is_sel && state.editing;
            let rbg = if is_edit {
                edit_bg
            } else if is_sel {
                sel_bg
            } else {
                bg
            };
            let lfg = if is_sel { sel_fg } else { label_fg };
            let vfg = if is_sel { sel_fg } else { val_fg };
            self.fill_strip(rbg);

            let marker = if is_edit { "*" } else if is_sel { ">" } else { " " };
            self.draw_ui_str(marker, 2, 12, lfg, rbg);
            self.draw_ui_str(label, 10, colon_x, lfg, rbg);
            self.draw_ui_str(":", colon_x, val_x - 2, lfg, rbg);

            let raw = state.field_value(idx);
            let display_val: alloc::string::String = if raw.is_empty() && !is_edit {
                let placeholder = match idx {
                    0 => "(optional alias)",
                    1 => "(IP[:port] / ws://...)",
                    _ => "(empty)",
                };
                alloc::string::String::from(placeholder)
            } else if ServerConfigState::is_secret_field(idx) && !is_edit {
                alloc::string::String::from("*").repeat(raw.chars().count().min(20))
            } else if is_edit {
                alloc::format!("{raw}_")
            } else {
                alloc::string::String::from(raw)
            };
            let val_col = if raw.is_empty() && !is_edit {
                if is_sel { sel_dim_fg } else { dim_fg }
            } else {
                vfg
            };
            self.draw_ui_str(&display_val, val_x, SCREEN_W - 3, val_col, rbg);
            sink.push_strip(y, LINE_H as u16, &self.buf);
        }

        // Row 8: [ Save & Connect ]
        {
            let is_sel = state.selected == SRV_ACTION_SAVE_CONNECT;
            let rbg = if is_sel { sel_bg } else { bg };
            let fg = if is_sel { sel_fg } else { save_fg };
            self.fill_strip(rbg);
            let marker = if is_sel { ">" } else { " " };
            self.draw_ui_str(marker, 2, 12, fg, rbg);
            self.draw_ui_str("[ Save & Connect ]", 12, SCREEN_W - 2, fg, rbg);
            sink.push_strip((8 * LINE_H) as u16, LINE_H as u16, &self.buf);
        }

        // Row 9: [ + New Server ]
        {
            let is_sel = state.selected == SRV_ACTION_NEW;
            let rbg = if is_sel { sel_bg } else { bg };
            let fg = if is_sel { sel_fg } else { scan_fg };
            self.fill_strip(rbg);
            let marker = if is_sel { ">" } else { " " };
            self.draw_ui_str(marker, 2, 12, fg, rbg);
            self.draw_ui_str("[ + New Server ]", 12, SCREEN_W - 2, fg, rbg);
            sink.push_strip((9 * LINE_H) as u16, LINE_H as u16, &self.buf);
        }

        // Row 10: [ Tailscale ]
        {
            let is_sel = state.selected == SRV_ACTION_TAILSCALE;
            let rbg = if is_sel { sel_bg } else { bg };
            let fg = if is_sel { sel_fg } else { scan_fg };
            self.fill_strip(rbg);
            let marker = if is_sel { ">" } else { " " };
            self.draw_ui_str(marker, 2, 12, fg, rbg);
            let label = if state.cfg.tailscale {
                "[ Tailscale: On ]"
            } else {
                "[ Tailscale: Off ]"
            };
            self.draw_ui_str(label, 12, SCREEN_W - 2, fg, rbg);
            sink.push_strip((10 * LINE_H) as u16, LINE_H as u16, &self.buf);
        }

        // Row 11: Feedback / status message
        self.fill_strip(bg);
        if !state.status_msg.is_empty() {
            self.draw_ui_str(&state.status_msg, 4, SCREEN_W - 2, warn_fg, bg);
        }
        sink.push_strip((11 * LINE_H) as u16, LINE_H as u16, &self.buf);

        // Row 12: Saved Servers header
        self.fill_strip(bg);
        let list_hdr = if state.cfg.servers.is_empty() {
            "Saved Servers: (none yet — save above)"
        } else {
            "Saved Servers (Ent:Connect  E:Edit  D:Del):"
        };
        self.draw_ui_str(list_hdr, 4, SCREEN_W - 2, dim_fg, bg);
        sink.push_strip((12 * LINE_H) as u16, LINE_H as u16, &self.buf);

        // Rows 13..(SCREEN_ROWS - 1): scrollable saved server rows (26 on 8px, 18 on 10px)
        let srv_visible = SCREEN_ROWS.saturating_sub(14);
        let srv_sel = state.selected.checked_sub(SRV_LIST_START);
        let srv_scroll = match srv_sel {
            Some(i) if i >= srv_visible => i - srv_visible + 1,
            _ => 0,
        };
        for r in 0..srv_visible {
            let y = ((13 + r) * LINE_H) as u16;
            let srv_idx = srv_scroll + r;
            if let Some(srv) = state.cfg.servers.get(srv_idx) {
                let is_sel = srv_sel == Some(srv_idx);
                let is_active = srv_idx == state.cfg.active_server;
                let rbg = if is_sel { sel_bg } else { bg };
                let fg = if is_sel { sel_fg } else { val_fg };
                let icon_col = if is_sel {
                    sel_fg
                } else if is_active {
                    save_fg
                } else {
                    dim_fg
                };
                let ep_col = if is_sel { sel_dim_fg } else { dim_fg };
                self.fill_strip(rbg);

                let ep = srv.endpoint_label();
                let ep_w = measure_str_px(&ep);
                let ep_x = SCREEN_W.saturating_sub(ep_w + 3);
                let marker = if is_sel { ">" } else { " " };
                let icon = if is_active { "◆" } else { "◇" };
                self.draw_ui_str(marker, 2, 10, fg, rbg);
                let nx = self.draw_ui_str(icon, 10, 20, icon_col, rbg);
                self.draw_ui_str(srv.display_name(), nx + 2, ep_x.saturating_sub(4), fg, rbg);
                if ep_w + 24 < SCREEN_W {
                    self.draw_ui_str(&ep, ep_x, SCREEN_W - 2, ep_col, rbg);
                }
            } else {
                self.fill_strip(bg);
            }
            sink.push_strip(y, LINE_H as u16, &self.buf);
        }

        // Last row: Bottom status bar
        let left_hint = if state.editing {
            "Type text  Ent:Next  Ctrl+U:Clr  Esc:Done"
        } else if state.selected == SRV_FIELD_KIND {
            "Ent:Rex / herdr-core  ↑↓:Move"
        } else if state.selected >= SRV_LIST_START {
            if state.mandatory {
                "Ent:Conn  E:Edit  D:Del  W:WiFi"
            } else {
                "Ent:Conn  E:Edit  D:Del  Esc:Back"
            }
        } else if state.mandatory {
            "Ent:Edit/Run  W:WiFi  ↑↓:Move"
        } else {
            "Ent:Edit/Run  Esc:Back  ↑↓:Move"
        };
        self.draw_status_bar(sink, left_hint, storage_tag);
    }

    /// Renders the Tailscale page: either the QR code to log in with, or
    /// Row 0 header, Row 1 status, Row 2 divider, Rows 3..5 actions, Row 6 what went wrong,
    /// Row 7 device list header, Rows `8..(SCREEN_ROWS - 1)` devices, last row bottom bar.
    pub fn draw_tailscale<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        page: &TailscalePage,
        storage_tag: &str,
    ) {
        let p = self.palette();
        let bg = p.bg;
        let mut row = 0;
        let mut push = |this: &mut Self| {
            sink.push_strip((row * LINE_H) as u16, LINE_H as u16, &this.buf);
            row += 1;
        };

        self.fill_strip(p.hdr_bg);
        self.draw_ui_str("TAILSCALE", 3, SCREEN_W - 2, p.hdr_fg, p.hdr_bg);
        push(self);

        let (status, status_fg) = match &page.view.state {
            _ if !page.is_on() => ("Off", p.dim_fg),
            TailscaleState::Off => ("Starting...", p.sess_fg),
            TailscaleState::Starting(doing) => (doing.as_str(), p.sess_fg),
            TailscaleState::Login(_) => ("Scan this to approve the device", p.tab_fg),
            TailscaleState::Approval => ("Logged in. An administrator has to approve it", p.tab_fg),
            TailscaleState::Ready(address) => (address.as_str(), p.focus_fg),
            TailscaleState::Failed(error) => (error.as_str(), p.tab_fg),
        };
        self.fill_strip(bg);
        let x = self.draw_ui_str("Status:", 4, SCREEN_W - 2, p.label_fg, bg);
        self.draw_ui_str(status, x + 4, SCREEN_W - 2, status_fg, bg);
        push(self);

        self.fill_strip(bg);
        for px in 4..(SCREEN_W - 4) {
            self.set_px(px, LINE_H / 2, p.divider);
        }
        push(self);

        if let (true, Some(qr), TailscaleState::Login(url)) = (page.is_on(), &page.qr, &page.view.state) {
            // Phones want four light modules on each side.
            let modules = qr.size + 8;
            let area = (SCREEN_ROWS - 7) * LINE_H;
            let scale = area / modules;
            let left = (SCREEN_W - modules * scale) / 2;
            for strip in 0..SCREEN_ROWS - 7 {
                self.fill_strip(bg);
                for y in 0..LINE_H {
                    let module_y = (strip * LINE_H + y) / scale;
                    if module_y >= modules {
                        break;
                    }
                    for x in 0..modules * scale {
                        let dark = qr.dark((x / scale).wrapping_sub(4), module_y.wrapping_sub(4));
                        self.set_px(left + x, y, if dark { 0x0000 } else { 0xFFFF });
                    }
                }
                push(self);
            }
            // The link is longer than a line only for a control server of one's own.
            let split = url
                .char_indices()
                .map(|(at, _)| at)
                .take_while(|&at| measure_str_px(&url[..at]) <= SCREEN_W - 8)
                .last()
                .filter(|_| measure_str_px(url) > SCREEN_W - 8)
                .unwrap_or(url.len());
            for text in [&url[..split], &url[split..], ""] {
                self.fill_strip(bg);
                self.draw_ui_str(text, 4, SCREEN_W - 2, p.dim_fg, bg);
                push(self);
            }
            self.draw_status_bar(sink, "Esc:Back (goes on)  X:Turn off", storage_tag);
            return;
        }

        let actions = [
            (
                if page.is_on() { "[ Turn Off ]" } else { "[ Turn On ]" },
                p.new_fg,
            ),
            (
                if matches!(page.view.state, TailscaleState::Failed(_)) {
                    "[ Try Again ]"
                } else {
                    "[ Refresh Devices ]"
                },
                p.sess_fg,
            ),
            (
                if page.confirming {
                    "[ Enter again: forget this login ]"
                } else {
                    "[ Log In as a New Device ]"
                },
                if page.confirming { p.tab_fg } else { p.sess_fg },
            ),
        ];
        for (idx, (label, color)) in actions.into_iter().enumerate() {
            let is_sel = page.selected == idx;
            let rbg = if is_sel { p.sel_bg } else { bg };
            let fg = if is_sel { p.sel_fg } else { color };
            self.fill_strip(rbg);
            if idx < page.total_items() {
                self.draw_ui_str(if is_sel { ">" } else { " " }, 2, 12, fg, rbg);
                self.draw_ui_str(label, 12, SCREEN_W - 2, fg, rbg);
            }
            push(self);
        }

        self.fill_strip(bg);
        if page.is_on() {
            self.draw_ui_str(&page.view.note, 4, SCREEN_W - 2, p.tab_fg, bg);
        }
        push(self);

        self.fill_strip(bg);
        let list_hdr = if !page.is_on() {
            "Reach servers anywhere, as 100.x.y.z"
        } else if page.view.devices.is_empty() {
            "Devices: (none yet)"
        } else {
            "Devices (Enter to add a server):"
        };
        self.draw_ui_str(list_hdr, 4, SCREEN_W - 2, p.dim_fg, bg);
        push(self);

        let visible = SCREEN_ROWS - 9;
        let selected = page.selected.checked_sub(TS_LIST_START);
        let scroll = selected.map_or(0, |i| (i + 1).saturating_sub(visible));
        for r in scroll..scroll + visible {
            let is_sel = selected == Some(r);
            let rbg = if is_sel { p.sel_bg } else { bg };
            self.fill_strip(rbg);
            if let Some(device) = page.view.devices.get(r).filter(|_| page.is_on()) {
                let (fg, dot_fg) = match (is_sel, device.online) {
                    (true, _) => (p.sel_fg, p.sel_fg),
                    (_, true) => (p.pane_fg, p.focus_fg),
                    (_, false) => (p.dim_fg, p.dim_fg),
                };
                let address = alloc::format!("{}", device.address);
                let address_x = SCREEN_W.saturating_sub(measure_str_px(&address) + 3);
                self.draw_ui_str(if is_sel { ">" } else { " " }, 2, 10, fg, rbg);
                let icon = if device.online { "◆" } else { "◇" };
                let x = self.draw_ui_str(icon, 10, 20, dot_fg, rbg);
                self.draw_ui_str(&device.name, x + 2, address_x.saturating_sub(4), fg, rbg);
                let address_fg = if is_sel { p.sel_dim_fg } else { p.dim_fg };
                self.draw_ui_str(&address, address_x, SCREEN_W - 2, address_fg, rbg);
            }
            push(self);
        }
        self.draw_status_bar(sink, "Ent:Run/Use  Esc:Back  ↑↓:Move", storage_tag);
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use pico_rex_vt::Terminal;
    use pico_rex_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        no_black_gap_after_narrow_text_in_colored_bar,
        ime_status_bar_reuses_bottom_strip_only,
        scrollback_renders_ansi_truecolor_and_256_colors,
        scrollback_shows_cursor_moves_as_blank_cells,
        right_aligned_segment_pulls_into_blank_gap_without_clipping,
        powerline_pill_has_no_black_gap_before_right_separator,
        theme_mode_switches_picker_and_status_bar_palette,
    ];

    struct CaptureSink {
        row0: [u16; SCREEN_W * LINE_H],
    }

    impl DisplaySink for CaptureSink {
        fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
            if y == TERM_ORIGIN_Y as u16 && height == LINE_H as u16 {
                self.row0.copy_from_slice(rgb565);
            }
        }
    }

    fn no_black_gap_after_narrow_text_in_colored_bar() {
        let mut term = Terminal::new(TERM_COLS, TERM_ROWS).unwrap();
        term.vt_write(b"\x1b[48;2;30;50;70m hi        \x1b[0m");

        let mut renderer = StripRenderer::new();
        let mut sink = CaptureSink {
            row0: [0u16; SCREEN_W * LINE_H],
        };
        renderer.draw_terminal(&mut sink, &term, true).unwrap();

        let bar_bg = Rgb { r: 30, g: 50, b: 70 }.to_rgb565();
        // Bottom scanline has no glyph ink for 'h'/'i'; every pixel in 0..32 must be bar_bg!
        for x in 0..32 {
            assert_eq!(
                sink.row0[(LINE_H - 1) * SCREEN_W + x],
                bar_bg,
                "unexpected gap pixel at x={x}: got {:#06x}, expected {bar_bg:#06x}",
                sink.row0[(LINE_H - 1) * SCREEN_W + x]
            );
        }
    }

    fn ime_status_bar_reuses_bottom_strip_only() {
        use crate::ime::{ImeAction, PinyinIme, UserDb};
        use crate::key::Key;

        struct BarSink {
            strips: alloc::vec::Vec<(u16, u16, usize)>,
        }
        impl DisplaySink for BarSink {
            fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
                self.strips.push((y, height, rgb565.len()));
            }
        }

        let mut ime = PinyinIme::new_builtin(UserDb::new(32));
        assert_eq!(ime.handle_key(Key::CapsLock), ImeAction::Consumed);
        for c in "zhongwen".chars() {
            assert_eq!(ime.handle_key(Key::Char(c)), ImeAction::Consumed);
        }
        let view = ime.bar_view().expect("IME bar view");
        assert_ne!(view.candidates.len(), 0);

        let mut renderer = StripRenderer::new();
        let mut sink = BarSink {
            strips: alloc::vec::Vec::new(),
        };
        renderer.draw_ime_status_bar(&mut sink, &view);
        assert_eq!(
            sink.strips,
            alloc::vec![(STATUS_BAR_Y as u16, LINE_H as u16, SCREEN_W * LINE_H)]
        );
    }

    fn scrollback_renders_ansi_truecolor_and_256_colors() {
        let mut renderer = StripRenderer::new();
        let mut sink = CaptureSink {
            row0: [0u16; SCREEN_W * LINE_H],
        };
        let default_fg = Rgb { r: 220, g: 220, b: 220 };
        let default_bg = Rgb { r: 0, g: 0, b: 0 };
        // Full block `█` with TrueColor RGB (240, 114, 54) on row 0
        let lines = alloc::vec![alloc::string::String::from("\x1b[38;2;240;114;54m█\x1b[0m")];
        renderer.draw_scrollback(&mut sink, &[], &lines, 0, 1, default_fg, default_bg);
        let expected = Rgb { r: 240, g: 114, b: 54 }.to_rgb565();
        assert_eq!(sink.row0[0], expected);
    }

    fn scrollback_shows_cursor_moves_as_blank_cells() {
        fn draw(line: &str) -> alloc::vec::Vec<u16> {
            let mut sink = CaptureSink {
                row0: [0u16; SCREEN_W * LINE_H],
            };
            let lines = [alloc::string::String::from(line)];
            StripRenderer::new().draw_scrollback(&mut sink, &[], &lines, 0, 1, Rgb::WHITE, Rgb::BLACK);
            sink.row0.to_vec()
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

    fn right_aligned_segment_pulls_into_blank_gap_without_clipping() {
        let mut term = Terminal::new(TERM_COLS, TERM_ROWS).unwrap();
        let left = "? for shortcuts";
        // Wide right-aligned run whose natural proportional width exceeds `right.len() * CELL_W`
        // on both `chill7` (4px cell) and `boutique9` (5px cell), exercising gap pull-left.
        let right = "WWWWWWWWWW · Gemini Neon · high";
        let pad = (TERM_COLS as usize).saturating_sub(left.chars().count() + right.chars().count());
        let line = alloc::format!("{left}{}{right}", " ".repeat(pad));
        term.vt_write(line.as_bytes());

        let mut renderer = StripRenderer::new();
        let mut sink = CaptureSink {
            row0: [0u16; SCREEN_W * LINE_H],
        };
        renderer.draw_terminal(&mut sink, &term, true).unwrap();

        // The final 'h' of "high" must have lit foreground pixels near the right edge (`310..320`),
        // proving the right-aligned segment pulled cleanly into the gap instead of clipping.
        let (_, default_bg) = term.default_colors();
        let bg_565 = default_bg.to_rgb565();
        let mut lit_cols = 0usize;
        for x in (SCREEN_W - 10)..SCREEN_W {
            if (0..LINE_H).any(|r| sink.row0[r * SCREEN_W + x] != bg_565) {
                lit_cols += 1;
            }
        }
        assert!(
            lit_cols >= 3,
            "expected final 'h' of right-aligned 'high' to render cleanly near x=310..320 (lit_cols={lit_cols})"
        );
    }

    fn powerline_pill_has_no_black_gap_before_right_separator() {
        let mut term = Terminal::new(TERM_COLS, TERM_ROWS).unwrap();
        // Pill with narrow text ("hi") inside colored background followed by Powerline right cap ``
        // (fg = pill blue, bg = default) and a Powerline right triangle `` transitioning to green.
        let prompt = "\x1b[38;2;40;90;160m\u{E0B6}\x1b[48;2;40;90;160;38;2;255;255;255mhi\x1b[48;2;50;140;90;38;2;40;90;160m\u{E0B0}\x1b[48;2;50;140;90;38;2;255;255;255m!\x1b[0;38;2;50;140;90m\u{E0B4}\x1b[0m";
        term.vt_write(prompt.as_bytes());

        let mut renderer = StripRenderer::new();
        let mut sink = CaptureSink {
            row0: [0u16; SCREEN_W * LINE_H],
        };
        renderer.draw_terminal(&mut sink, &term, true).unwrap();

        let (_, default_bg) = term.default_colors();
        let default_bg_565 = default_bg.to_rgb565();
        let blue = Rgb { r: 40, g: 90, b: 160 }.to_rgb565();
        let green = Rgb { r: 50, g: 140, b: 90 }.to_rgb565();

        // Mid-scanline from col 1 (start of "hi") up to the tip of `` at col 3 must have zero default_bg gaps
        let mid_y = LINE_H / 2;
        for x in CELL_W..(CELL_W * 4) {
            let px = sink.row0[mid_y * SCREEN_W + x];
            assert_ne!(
                px, default_bg_565,
                "unexpected black gap in blue Powerline segment at x={x}"
            );
        }
        // Check blue filled the slack right before `` (at x = CELL_W * 3 - 1) on bottom scanline
        assert_eq!(sink.row0[(LINE_H - 1) * SCREEN_W + (CELL_W * 3 - 1)], blue);
        // Check green filled the slack right before `` (at x = CELL_W * 5 - 1) on bottom scanline
        assert_eq!(sink.row0[(LINE_H - 1) * SCREEN_W + (CELL_W * 5 - 1)], green);
    }

    fn theme_mode_switches_picker_and_status_bar_palette() {
        let mut renderer = StripRenderer::new();
        let mut dark_sink = CaptureSink {
            row0: [0u16; SCREEN_W * LINE_H],
        };
        renderer.draw_status_screen(&mut dark_sink, "HDR", "");

        renderer.set_theme(ThemeMode::Light);
        let mut light_sink = CaptureSink {
            row0: [0u16; SCREEN_W * LINE_H],
        };
        renderer.draw_status_screen(&mut light_sink, "HDR", "");

        // Far-right background pixel of row 0 header strip switches from dark navy to light tint.
        assert_eq!(
            dark_sink.row0[SCREEN_W - 1],
            Rgb { r: 28, g: 38, b: 60 }.to_rgb565()
        );
        assert_eq!(
            light_sink.row0[SCREEN_W - 1],
            Rgb { r: 226, g: 234, b: 244 }.to_rgb565()
        );
    }
}
