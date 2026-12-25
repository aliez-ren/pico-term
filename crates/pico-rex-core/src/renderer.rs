//! Zero-framebuffer 320x320 RGB565 strip renderer for ClockworkPi PicoCalc.
//!
//! Uses a single 320x12 strip buffer (7,680 bytes) to render both the session/pane
//! picker UI and live `libghostty-vt` terminal rows directly over SPI DMA without
//! allocating a 200 KB full-screen framebuffer.

use embedded_graphics::geometry::{OriginDimensions, Point};
use embedded_graphics::image::GetPixel;
use embedded_graphics::mono_font::MonoFont;
use embedded_graphics::mono_font::ascii::FONT_6X12;
use embedded_graphics::pixelcolor::BinaryColor;
use pico_rex_vt::{CursorInfo, CursorShape, RenderState, Rgb, VtError};

use crate::protocol::PaneEntry;

pub const SCREEN_W: usize = 320;
pub const SCREEN_H: usize = 320;

pub const CELL_W: usize = 6;
pub const CELL_H: usize = 12;

pub const STATUS_BAR_H: usize = 20;
/// 53 * 6 = 318 px (1 px margin left & right)
pub const TERM_COLS: u16 = 53;
/// 25 * 12 = 300 px (+ 20 px status bar = 320 px exact)
pub const TERM_ROWS: u16 = 25;
pub const TERM_ORIGIN_X: usize = 1;
pub const TERM_ORIGIN_Y: usize = 0;

/// Target sink receiving RGB565 horizontal strips (e.g., SPI LCD DMA or simulator window).
pub trait DisplaySink {
    fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]);
}

pub struct StripRenderer {
    /// Reusable strip buffer: max(STATUS_BAR_H, CELL_H) * SCREEN_W = 20 * 320 * 2 = 12.8 KB.
    buf: [u16; SCREEN_W * STATUS_BAR_H],
}

impl Default for StripRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl StripRenderer {
    pub const fn new() -> Self {
        Self {
            buf: [0u16; SCREEN_W * STATUS_BAR_H],
        }
    }

    #[inline]
    fn fill_strip(&mut self, h: usize, color: u16) {
        self.buf[..SCREEN_W * h].fill(color);
    }

    #[inline]
    fn set_px(&mut self, x: usize, y: usize, color: u16) {
        if x < SCREEN_W && y < STATUS_BAR_H {
            self.buf[y * SCREEN_W + x] = color;
        }
    }

    /// Blits a single ASCII glyph from `FONT_6X12` into the strip buffer at `(px, py)`.
    fn draw_char(
        &mut self,
        ch: char,
        px: usize,
        py: usize,
        fg: u16,
        bg: u16,
        bold: bool,
        underline: bool,
    ) {
        let font: &MonoFont<'_> = &FONT_6X12;
        let glyph_idx = font.glyph_mapping.index(ch);
        let glyphs_per_row = font.image.size().width as usize / CELL_W;
        let gx = (glyph_idx % glyphs_per_row) * CELL_W;
        let gy = (glyph_idx / glyphs_per_row) * CELL_H;

        for row in 0..CELL_H {
            let y = py + row;
            if y >= STATUS_BAR_H {
                break;
            }
            let sy = (gy + row) as i32;
            let mut prev_on = false;
            for col in 0..CELL_W {
                let x = px + col;
                if x >= SCREEN_W {
                    break;
                }
                let sx = (gx + col) as i32;
                let on = font.image.pixel(Point::new(sx, sy)) == Some(BinaryColor::On);
                let lit = on || (bold && prev_on) || (underline && row == CELL_H - 1);
                self.buf[y * SCREEN_W + x] = if lit { fg } else { bg };
                prev_on = on;
            }
        }
    }

    fn draw_str(&mut self, text: &str, px: usize, py: usize, fg: u16, bg: u16, bold: bool) {
        let mut x = px;
        for ch in text.chars() {
            if x + CELL_W > SCREEN_W {
                break;
            }
            self.draw_char(ch, x, py, fg, bg, bold, false);
            x += CELL_W;
        }
    }

    /// Renders the 20px bottom status bar at `y = 300..320`.
    pub fn draw_status_bar<D: DisplaySink>(&mut self, sink: &mut D, left: &str, right: &str) {
        let bg = Rgb { r: 24, g: 30, b: 44 }.to_rgb565();
        let border = Rgb { r: 64, g: 130, b: 220 }.to_rgb565();
        let fg = Rgb { r: 220, g: 230, b: 245 }.to_rgb565();
        let accent = Rgb { r: 120, g: 210, b: 170 }.to_rgb565();

        self.fill_strip(STATUS_BAR_H, bg);
        self.buf[..SCREEN_W].fill(border);

        self.draw_str(left, 4, 4, fg, bg, true);
        let right_w = right.chars().count() * CELL_W;
        if right_w + 8 < SCREEN_W {
            self.draw_str(right, SCREEN_W - right_w - 4, 4, accent, bg, false);
        }

        sink.push_strip(
            (SCREEN_H - STATUS_BAR_H) as u16,
            STATUS_BAR_H as u16,
            &self.buf[..SCREEN_W * STATUS_BAR_H],
        );
    }

    /// Renders the interactive Session/Window/Pane picker screen (320x300 area).
    pub fn draw_picker<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        header: &str,
        status_msg: &str,
        panes: &[PaneEntry],
        selected: usize,
    ) {
        let bg = Rgb { r: 14, g: 17, b: 24 }.to_rgb565();
        let hdr_bg = Rgb { r: 28, g: 36, b: 56 }.to_rgb565();
        let hdr_fg = Rgb { r: 140, g: 200, b: 255 }.to_rgb565();
        let sel_bg = Rgb { r: 44, g: 92, b: 168 }.to_rgb565();
        let sel_fg = Rgb { r: 255, g: 255, b: 255 }.to_rgb565();
        let item_fg = Rgb { r: 210, g: 218, b: 230 }.to_rgb565();
        let dim_fg = Rgb { r: 130, g: 145, b: 168 }.to_rgb565();
        let new_fg = Rgb { r: 120, g: 225, b: 165 }.to_rgb565();

        // Header strip (y = 0..20)
        self.fill_strip(STATUS_BAR_H, hdr_bg);
        self.draw_str(header, 6, 4, hdr_fg, hdr_bg, true);
        sink.push_strip(0, STATUS_BAR_H as u16, &self.buf[..SCREEN_W * STATUS_BAR_H]);

        // List rows (y = 20..300 => 280px => 14 rows of 20px each).
        // Index `panes.len()` is always the "+ New Shell Pane" action item.
        let visible_rows = 14usize;
        let total_items = panes.len() + 1;
        let selected = selected.min(total_items - 1);
        let scroll = if selected >= visible_rows {
            selected - visible_rows + 1
        } else {
            0
        };

        for row in 0..visible_rows {
            let y = (STATUS_BAR_H + row * STATUS_BAR_H) as u16;
            let idx = scroll + row;
            if let Some(pane) = panes.get(idx) {
                let is_sel = idx == selected;
                let rbg = if is_sel { sel_bg } else { bg };
                let rfg = if is_sel { sel_fg } else { item_fg };
                self.fill_strip(STATUS_BAR_H, rbg);
                let marker = if is_sel { ">" } else { " " };
                self.draw_str(marker, 4, 4, rfg, rbg, true);
                self.draw_str(&pane.session_label, 14, 4, dim_fg, rbg, false);
                let sep_x = 14 + pane.session_label.chars().count().min(14) * CELL_W + 4;
                if sep_x + 12 < SCREEN_W {
                    self.draw_str("/", sep_x, 4, dim_fg, rbg, false);
                    self.draw_str(&pane.title, sep_x + 8, 4, rfg, rbg, is_sel);
                }
            } else if idx == panes.len() {
                let is_sel = idx == selected;
                let rbg = if is_sel { sel_bg } else { bg };
                let rfg = if is_sel { sel_fg } else { new_fg };
                self.fill_strip(STATUS_BAR_H, rbg);
                let marker = if is_sel { ">" } else { " " };
                self.draw_str(marker, 4, 4, rfg, rbg, true);
                self.draw_str("+ New Shell Pane", 14, 4, rfg, rbg, true);
            } else {
                self.fill_strip(STATUS_BAR_H, bg);
                if row == 2 && !status_msg.is_empty() && panes.is_empty() {
                    self.draw_str(status_msg, 10, 4, dim_fg, bg, false);
                }
            }
            sink.push_strip(y, STATUS_BAR_H as u16, &self.buf[..SCREEN_W * STATUS_BAR_H]);
        }
    }

    /// Renders dirty (or all) terminal rows from `RenderState` into the 320x300 area.
    pub fn draw_terminal<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        rs: &mut RenderState,
        full_redraw: bool,
    ) -> Result<(), VtError> {
        let (_, default_bg) = rs.default_colors();
        let default_bg_565 = default_bg.to_rgb565();
        let cursor: CursorInfo = rs.cursor();
        let cursor_color = cursor
            .color
            .unwrap_or(Rgb {
                r: 235,
                g: 240,
                b: 255,
            })
            .to_rgb565();

        let (cols, rows) = rs.dims();
        let max_rows = rows.min(TERM_ROWS);

        rs.visit_rows(!full_redraw, |y, cells| {
            if y >= max_rows {
                return;
            }
            self.fill_strip(CELL_H, default_bg_565);

            let mut x: u16 = 0;
            while let Some(cell) = cells.next_cell() {
                if x >= TERM_COLS || x >= cols {
                    break;
                }
                let px = TERM_ORIGIN_X + (x as usize) * CELL_W;
                let is_cursor = cursor.visible && cursor.x == x && cursor.y == y;

                let (fg, bg) = if is_cursor && cursor.shape == CursorShape::Block {
                    (cell.bg.to_rgb565(), cursor_color)
                } else {
                    let fg = if cell.invisible {
                        cell.bg.to_rgb565()
                    } else {
                        cell.fg.to_rgb565()
                    };
                    (fg, cell.bg.to_rgb565())
                };

                self.draw_char(cell.ch, px, 0, fg, bg, cell.bold, cell.underline);

                if is_cursor {
                    match cursor.shape {
                        CursorShape::Bar => {
                            for cy in 0..CELL_H {
                                self.set_px(px, cy, cursor_color);
                            }
                        }
                        CursorShape::Underline => {
                            for cx in 0..CELL_W {
                                self.set_px(px + cx, CELL_H - 1, cursor_color);
                                self.set_px(px + cx, CELL_H - 2, cursor_color);
                            }
                        }
                        CursorShape::HollowBlock => {
                            for cx in 0..CELL_W {
                                self.set_px(px + cx, 0, cursor_color);
                                self.set_px(px + cx, CELL_H - 1, cursor_color);
                            }
                            for cy in 0..CELL_H {
                                self.set_px(px, cy, cursor_color);
                                self.set_px(px + CELL_W - 1, cy, cursor_color);
                            }
                        }
                        CursorShape::Block => {}
                    }
                }
                x += 1;
            }

            let screen_y = (TERM_ORIGIN_Y + (y as usize) * CELL_H) as u16;
            sink.push_strip(screen_y, CELL_H as u16, &self.buf[..SCREEN_W * CELL_H]);
        })?;

        // If terminal has fewer rows than TERM_ROWS on full redraw, clear remaining strip area.
        if full_redraw && max_rows < TERM_ROWS {
            self.fill_strip(CELL_H, default_bg_565);
            for y in max_rows..TERM_ROWS {
                let screen_y = (TERM_ORIGIN_Y + (y as usize) * CELL_H) as u16;
                sink.push_strip(screen_y, CELL_H as u16, &self.buf[..SCREEN_W * CELL_H]);
            }
        }

        rs.clean()?;
        Ok(())
    }
}
