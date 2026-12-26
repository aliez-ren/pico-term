//! Draws the screens strip by strip.
use alloc::{boxed::Box, vec};
use pico_rex_core::font::lookup_glyph;
use pico_rex_core::renderer::{DisplaySink, LINE_H, SCREEN_H, SCREEN_W};
use qrcodegen_no_heap::{QrCode, QrCodeEcc, Version};

pub const BG: u16 = 0x0000;
pub const FG: u16 = 0xFFFF;
pub const DIM: u16 = 0x9CD3;
pub const GOOD: u16 = 0x4FEA;
pub const BAD: u16 = 0xFBAE;
pub const SELECTED: u16 = 0x2A6B;

pub struct Canvas {
    buf: Box<[u16]>,
    top: usize,
}

impl Canvas {
    pub fn new() -> Self {
        Self {
            buf: vec![0; SCREEN_W * LINE_H].into_boxed_slice(),
            top: 0,
        }
    }

    pub fn draw(&mut self, sink: &mut impl DisplaySink, paint: impl Fn(&mut Self)) {
        for top in (0..SCREEN_H).step_by(LINE_H) {
            self.top = top;
            self.buf.fill(BG);
            paint(self);
            sink.push_strip(top as u16, LINE_H as u16, &self.buf);
        }
    }

    pub fn rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: u16) {
        let (from, to) = (y.max(self.top), (y + h).min(self.top + LINE_H));
        for row in from..to {
            let base = (row - self.top) * SCREEN_W;
            self.buf[base + x.min(SCREEN_W)..base + (x + w).min(SCREEN_W)].fill(color);
        }
    }

    /// Draws one line and returns where it ends.
    pub fn text(&mut self, mut x: usize, y: usize, scale: usize, color: u16, text: &str) -> usize {
        for ch in text.chars() {
            let glyph = lookup_glyph(ch);
            let advance = glyph.advance as usize;
            if y < self.top + LINE_H && y + LINE_H * scale > self.top {
                for (row, bits) in glyph.rows.iter().enumerate() {
                    for col in (0..advance).filter(|col| bits & (0x8000 >> col) != 0) {
                        self.rect(x + col * scale, y + row * scale, scale, scale, color);
                    }
                }
            }
            x += advance * scale;
        }
        x
    }

    /// Draws text broken at the right edge, and returns the line below it.
    pub fn wrapped(
        &mut self,
        x: usize,
        mut y: usize,
        scale: usize,
        color: u16,
        text: &str,
    ) -> usize {
        let mut rest = text;
        while !rest.is_empty() {
            let (mut width, mut end, mut space) = (0, rest.len(), None);
            for (at, ch) in rest.char_indices() {
                width += lookup_glyph(ch).advance as usize * scale;
                if x + width > SCREEN_W - 6 {
                    end = space.unwrap_or(at);
                    break;
                }
                if ch == ' ' {
                    space = Some(at);
                }
            }
            self.text(x, y, scale, color, &rest[..end]);
            y += (LINE_H + 2) * scale;
            rest = rest[end..].trim_start();
        }
        y
    }

    pub fn header(&mut self, title: &str, right: &str) {
        self.rect(0, 0, SCREEN_W, 24, 0x2945);
        self.text(6, 5, 2, FG, title);
        let width: usize = right
            .chars()
            .map(|ch| lookup_glyph(ch).advance as usize)
            .sum();
        self.text(SCREEN_W - 6 - width, 9, 1, DIM, right);
    }

    pub fn footer(&mut self, text: &str) {
        self.text(6, SCREEN_H - 12, 1, DIM, text);
    }

    /// Draws a QR code with its quiet zone, centered, and returns the line below it.
    pub fn qr(&mut self, code: &Qr, y: usize, max: usize) -> usize {
        let modules = code.size + 8;
        let scale = max / modules;
        let side = modules * scale;
        let left = (SCREEN_W - side) / 2;
        self.rect(left, y, side, side, 0xFFFF);
        for row in 0..code.size {
            let top = y + (row + 4) * scale;
            if top >= self.top + LINE_H || top + scale <= self.top {
                continue;
            }
            for col in (0..code.size).filter(|&col| code.dark(col, row)) {
                self.rect(left + (col + 4) * scale, top, scale, scale, 0x0000);
            }
        }
        y + side
    }
}

/// A QR code's modules, one bit each.
pub struct Qr {
    pub size: usize,
    bits: Box<[u8]>,
}

impl Qr {
    /// Enough for 271 bytes.
    const MAX: Version = Version::new(10);

    pub fn new(text: &str) -> Option<Self> {
        let mut work = vec![0; Self::MAX.buffer_len()];
        let mut out = vec![0; Self::MAX.buffer_len()];
        let code = QrCode::encode_text(
            text,
            &mut work,
            &mut out,
            QrCodeEcc::Low,
            Version::MIN,
            Self::MAX,
            None,
            true,
        )
        .ok()?;
        let size = code.size() as usize;
        let mut bits = vec![0; (size * size).div_ceil(8)].into_boxed_slice();
        for at in 0..size * size {
            if code.get_module((at % size) as i32, (at / size) as i32) {
                bits[at / 8] |= 1 << (at % 8);
            }
        }
        Some(Self { size, bits })
    }

    fn dark(&self, col: usize, row: usize) -> bool {
        let at = row * self.size + col;
        self.bits[at / 8] >> (at % 8) & 1 != 0
    }
}
