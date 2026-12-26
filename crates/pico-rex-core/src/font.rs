//! The two sizes of the monospaced Fusion Pixel Font.
//!
//! Every character takes one or two cells of a strict grid, as many as the terminal says:
//! - 8 px: `4x8` cells, `8x8` for CJK, an `80x39` terminal
//! - 10 px: `5x10` cells, `10x10` for CJK, a `64x31` terminal
//!
//! `scripts/build-fonts.py` makes the font data and describes its format. The font has box
//! drawing, blocks, arrows and other symbols only two cells wide, but programs give them one in a
//! terminal. There the font's glyph is drawn if a blank follows (see [`CharGlyph::spread`]).
//! Otherwise it is one that is drawn here, or a box if there is none. The same goes for what the
//! font does not have. Outside of a terminal, [`ui_glyph`] is as wide as the font has it.

// Glyphs that look the same stay on lines of their own, in the order of their code points.
#![allow(clippy::match_same_arms)]

use serde::{Deserialize, Serialize};

use pico_rex_vt::char_width;

use crate::renderer::SCREEN_W;

/// Height of a line in the larger size.
pub const MAX_LINE_H: usize = 10;

/// Which size of the font is in use, and with it the grid of the terminal. `F` on the homepage
/// switches it, and `CONFIG.JSN` keeps it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FontSize {
    #[default]
    #[serde(rename = "8px")]
    Px8,
    #[serde(rename = "10px")]
    Px10,
}

impl FontSize {
    pub const ALL: [Self; 2] = [Self::Px8, Self::Px10];

    #[must_use]
    pub const fn toggle(self) -> Self {
        match self {
            Self::Px8 => Self::Px10,
            Self::Px10 => Self::Px8,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Px8 => "8px",
            Self::Px10 => "10px",
        }
    }

    /// Height of a line, and width of a full-width character.
    #[must_use]
    pub const fn line_h(self) -> usize {
        match self {
            Self::Px8 => 8,
            Self::Px10 => 10,
        }
    }

    #[must_use]
    pub const fn cell_w(self) -> usize {
        self.line_h() / 2
    }

    /// Pixels that the character takes outside of a terminal: as many as the font says.
    #[must_use]
    pub fn char_w(self, ch: char) -> usize {
        if is_too_wide(ch, self) {
            self.line_h()
        } else {
            char_width(ch) * self.cell_w()
        }
    }

    /// Pixels that the text takes outside of a terminal.
    #[must_use]
    pub fn text_w(self, text: &str) -> usize {
        text.chars().map(|ch| self.char_w(ch)).sum()
    }

    /// Lines on the screen, with the status bar.
    #[must_use]
    pub const fn screen_rows(self) -> usize {
        SCREEN_W / self.line_h()
    }

    /// Columns of the terminal.
    #[must_use]
    pub const fn cols(self) -> u16 {
        (SCREEN_W / self.cell_w()) as u16
    }

    /// Rows of the terminal: all but the status bar.
    #[must_use]
    pub const fn rows(self) -> u16 {
        self.screen_rows() as u16 - 1
    }

    /// Lines that `PageUp` and `PageDown` scroll by.
    #[must_use]
    pub const fn page_step(self) -> usize {
        self.rows() as usize / 2
    }

    /// Where the characters start in `data`.
    const fn glyphs_at(self) -> usize {
        match self {
            Self::Px8 => const { glyphs_start(Self::Px8.data()) },
            Self::Px10 => const { glyphs_start(Self::Px10.data()) },
        }
    }

    const fn data(self) -> &'static [u8] {
        match self {
            Self::Px8 => include_bytes!("../assets/fusion_8px.bin"),
            Self::Px10 => include_bytes!("../assets/fusion_10px.bin"),
        }
    }
}

/// `FontSize::line_h` rows of pixels, with the leftmost one in the highest bit.
pub type Glyph = [u16; MAX_LINE_H];

const PAGE_TABLE_LEN: usize = 768;
const PAGE_LEN: usize = 2 + 2 * PAGE_BITS;
/// A bit for each character of a page.
const PAGE_BITS: usize = 32;

const fn glyphs_start(data: &[u8]) -> usize {
    let mut at = PAGE_TABLE_LEN;
    let mut i = 0;
    while i < PAGE_TABLE_LEN {
        if data[i] != 0 {
            at += PAGE_LEN;
        }
        i += 1;
    }
    at
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CharGlyph {
    pub rows: Glyph,
    /// What to draw instead when there is a blank after the character, over that, too: the font's
    /// glyph if that is wider than the terminal gives it. Some of our icons are also 5 px wide, one
    /// more than a cell of the 8 px font.
    pub spread: Option<Glyph>,
}

/// The character for a terminal, which gives it two cells if it `is_wide`, and one otherwise.
#[must_use]
pub fn glyph(ch: char, is_wide: bool, size: FontSize) -> CharGlyph {
    if let Some(&rows) = ASCII_GLYPHS[size as usize].get((ch as usize).wrapping_sub(ASCII_FIRST)) {
        return CharGlyph { rows, spread: None };
    }
    let font = font_glyph(ch, size);
    if let Some((rows, is_full_width)) = font
        && (is_wide || !is_full_width)
    {
        return CharGlyph { rows, spread: None };
    }
    // Borders are common, and `drawn_glyph` looks through all of its symbols first.
    let rows = font
        .and_then(|(full, _)| left_half(ch, full, size))
        .or_else(|| drawn_glyph(ch, size))
        .unwrap_or_else(|| missing_glyph(is_wide, size));
    let spread = match font {
        Some((full, _)) => Some(full),
        None => (!is_wide && rows.iter().any(|row| row << size.cell_w() != 0)).then_some(rows),
    };
    CharGlyph { rows, spread }
}

/// The character for text outside of a terminal, `FontSize::char_w` pixels wide.
#[must_use]
pub fn ui_glyph(ch: char, size: FontSize) -> CharGlyph {
    match font_glyph(ch, size) {
        Some((rows, _)) => CharGlyph { rows, spread: None },
        None => glyph(ch, char_width(ch) == 2, size),
    }
}

/// Whether the font has the character in two cells only, while it takes one in a terminal.
fn is_too_wide(ch: char, size: FontSize) -> bool {
    char_width(ch) == 1 && font_glyph(ch, size).is_some_and(|(_, is_full_width)| is_full_width)
}

/// Box drawing and shades for one cell: the left half of the font's glyph, so that they meet those
/// that are drawn in full. Vertical lines are at the right edge of the cell.
fn left_half(ch: char, full: Glyph, size: FontSize) -> Option<Glyph> {
    if !matches!(ch, '\u{2500}'..='\u{2570}' | '\u{2574}'..='\u{257F}' | '░' | '▒' | '▓') {
        return None;
    }
    let mut rows = full.map(|row| row & !(0xFFFF >> size.cell_w()));
    // The curve is in the right half. Without it the vertical line goes up to the horizontal one.
    let middle = size.cell_w();
    let vertical = 1 << (16 - size.cell_w());
    match ch {
        '╭' => rows[middle + 1..size.line_h()].fill(vertical),
        '╰' => rows[..middle].fill(vertical),
        _ => {}
    }
    Some(rows)
}

const ASCII_FIRST: usize = 0x20;

/// Printable ASCII, which makes up most terminal output, ready to use. Unpacking a character takes
/// longer than drawing it.
static ASCII_GLYPHS: [[Glyph; 0x7F - ASCII_FIRST]; 2] =
    [ascii_glyphs(FontSize::Px8), ascii_glyphs(FontSize::Px10)];

const fn ascii_glyphs(size: FontSize) -> [Glyph; 0x7F - ASCII_FIRST] {
    let mut glyphs = [[0; MAX_LINE_H]; 0x7F - ASCII_FIRST];
    let mut i = 0;
    while i < glyphs.len() {
        match font_glyph((ASCII_FIRST + i) as u8 as char, size) {
            Some((rows, false)) => glyphs[i] = rows,
            _ => panic!("the font has no half-width glyph"),
        }
        i += 1;
    }
    glyphs
}

/// Reads the character from the font, and whether it is full-width.
const fn font_glyph(ch: char, size: FontSize) -> Option<(Glyph, bool)> {
    const fn u32_at(data: &[u8], at: usize) -> u32 {
        u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
    }

    let data = size.data();
    let cp = ch as usize;
    if cp >> 8 >= PAGE_TABLE_LEN || data[cp >> 8] == 0 {
        return None;
    }
    let page = PAGE_TABLE_LEN + (data[cp >> 8] as usize - 1) * PAGE_LEN;
    let present = page + 2;
    let (word, bit) = ((cp & 0xFF) / 32 * 4, 1 << (cp % 32));
    let here = u32_at(data, present + word);
    if here & bit == 0 {
        return None;
    }
    let mut index = u16::from_le_bytes([data[page], data[page + 1]]) as usize;
    index += (here & (bit - 1)).count_ones() as usize;
    let mut before = 0;
    while before < word {
        index += u32_at(data, present + before).count_ones() as usize;
        before += 4;
    }

    let px = size.line_h();
    let len = (px * px).div_ceil(8);
    let packed = size.glyphs_at() + index * len;
    let mut glyph = [0; MAX_LINE_H];
    let mut y = 0;
    while y < px {
        // No row is spread over more than two bytes.
        let (byte, shift) = (y * px / 8, y * px % 8);
        let next = if byte + 1 < len { data[packed + byte + 1] } else { 0 };
        let bits = u16::from_be_bytes([data[packed + byte], next]) << shift;
        glyph[y] = bits & (0xFFFF << (16 - px));
        y += 1;
    }
    Some((glyph, u32_at(data, present + PAGE_BITS + word) & bit != 0))
}

/// A box as wide as the character.
fn missing_glyph(is_wide: bool, size: FontSize) -> Glyph {
    let width = if is_wide { size.line_h() } else { size.cell_w() } - 1;
    let edge = 0xFFFF << (16 - width);
    let mut glyph = [0; MAX_LINE_H];
    let rows = &mut glyph[1..size.line_h() - 1];
    rows.fill(0x8000 | 1 << (16 - width));
    rows[0] = edge;
    rows[size.line_h() - 3] = edge;
    glyph
}

/// The glyphs that the font does not have, or only too wide for a terminal.
fn drawn_glyph(ch: char, size: FontSize) -> Option<Glyph> {
    if let Some(glyph) = grid_graphic(ch, size) {
        return Some(glyph);
    }
    let mut glyph = match size {
        FontSize::Px8 => symbol_4x8(ch).map(from_4x8),
        FontSize::Px10 => symbol_5x10(ch),
    }
    .or_else(|| {
        let mut glyph = from_4x8(extra_symbol(ch)?);
        glyph.rotate_right((size.line_h() - 8) / 2);
        Some(glyph)
    })?;
    // These are drawn a pixel above the middle of the text.
    glyph[..size.line_h()].rotate_right(1);
    Some(glyph)
}

fn from_4x8(rows: [u8; 8]) -> Glyph {
    let mut glyph = [0; MAX_LINE_H];
    for (to, row) in glyph.iter_mut().zip(rows) {
        *to = u16::from(row) << 8;
    }
    glyph
}

/// Morphologically scales a 4x8 grid graphic to 5x10:
/// - Horizontal `(b3, b3&b2, b2, b1, b0)` centers the 1px vertical stem at col 2 of 5
///   while preserving 1px thickness, left/right edges, and continuous box junctions.
/// - Vertical `[r0, r0&r1, r1, r2, r3, r4, r4&r5, r5, r6, r7]` centers horizontal bars
///   at row 4, keeps `━` 2px thick (rows 4..=5), `▀`/`▄` exact 5/10 halves, and `⎿` at baseline row 7.
fn scale_4x8_to_5x10(rows: [u8; 8]) -> Glyph {
    #[inline]
    fn h5(b: u8) -> u16 {
        let b3 = u16::from((b >> 7) & 1);
        let b2 = u16::from((b >> 6) & 1);
        let b1 = u16::from((b >> 5) & 1);
        let b0 = u16::from((b >> 4) & 1);
        (b3 << 15) | ((b3 & b2) << 14) | (b2 << 13) | (b1 << 12) | (b0 << 11)
    }
    let r = [
        h5(rows[0]),
        h5(rows[1]),
        h5(rows[2]),
        h5(rows[3]),
        h5(rows[4]),
        h5(rows[5]),
        h5(rows[6]),
        h5(rows[7]),
    ];
    [
        r[0],
        r[0] & r[1],
        r[1],
        r[2],
        r[3],
        r[4],
        r[4] & r[5],
        r[5],
        r[6],
        r[7],
    ]
}

/// Graphics that fill the cell, so that borders, git commit graphs, Powerline pills, trees and
/// charts have no gaps:
/// - Block Elements (`U+2580..=U+259F`), but for `░▒▓`, and the diagonals `╱╲╳`
/// - Powerline & Powerline Extra Separators (`U+E0B0..=U+E0D7`)
/// - Git Branch Drawing (`U+F5D0..=U+F60D`, for lazygit / vim-flog)
/// - Extended Box/Line/Technical Drawing (`U+2308..=U+2310`, `U+2319`, `U+231C..=U+2321`,
///   `U+239B..=U+23CC` incl. `⎿`, `U+23D0`, `U+23E4`, `U+2758..=U+275A`, `U+FFE8`)
/// - Symbols for Legacy Computing (`U+1FB00..=U+1FB3B`, `U+1FB70..=U+1FB92`, `U+1FB94..=U+1FBAF`)
fn grid_graphic(ch: char, size: FontSize) -> Option<Glyph> {
    let cp = ch as u32;
    if size == FontSize::Px10 {
        match cp {
            0xE0B0..=0xE0C8 | 0xE0CA | 0xE0CC..=0xE0D2 | 0xE0D4 | 0xE0D6..=0xE0D7 => {
                return Some(render_powerline_5x10(cp));
            }
            0xF5D0..=0xF60D => return Some(render_git_branch_5x10(cp)),
            _ => {}
        }
    }
    let rows = match cp {
        0xE0B0..=0xE0C8 | 0xE0CA | 0xE0CC..=0xE0D2 | 0xE0D4 | 0xE0D6..=0xE0D7 => {
            render_powerline_4x8(cp)
        }
        0xF5D0..=0xF60D => render_git_branch_4x8(cp),
        0x2571 => [0x10, 0x10, 0x20, 0x20, 0x40, 0x40, 0x80, 0x80], // ╱
        0x2572 => [0x80, 0x80, 0x40, 0x40, 0x20, 0x20, 0x10, 0x10], // ╲
        0x2573 => [0x90, 0x90, 0x60, 0x60, 0x60, 0x60, 0x90, 0x90], // ╳
        0x2580..=0x2590 | 0x2594..=0x259F => render_block_element_4x8(cp),
        0x2308..=0x2310
        | 0x2319
        | 0x231C..=0x2321
        | 0x239B..=0x23CC
        | 0x23D0
        | 0x23E4
        | 0x2758..=0x275A
        | 0xFFE8 => render_ext_box_4x8(cp),
        0x1FB00..=0x1FB3B => render_sextant_4x8(cp),
        0x1FB70..=0x1FB92 | 0x1FB94..=0x1FBAF => render_legacy_computing_4x8(cp),
        _ => return None,
    };
    Some(match size {
        FontSize::Px8 => from_4x8(rows),
        FontSize::Px10 => scale_4x8_to_5x10(rows),
    })
}

/// Renders all Powerline & Powerline Extra separators (`U+E0B0..=U+E0D7`) pixel-exact
/// for `5x10` (cols 0..4 = bits 15..11 = `0xF800` full mask).
fn render_powerline_5x10(cp: u32) -> [u16; 10] {
    match cp {
        // Core Powerline triangles & chevrons
        0xE0B0 => [0x8000, 0xC000, 0xE000, 0xF000, 0xF800, 0xF800, 0xF000, 0xE000, 0xC000, 0x8000], // 
        0xE0B1 => [0x8000, 0x4000, 0x2000, 0x1000, 0x0800, 0x0800, 0x1000, 0x2000, 0x4000, 0x8000], // 
        0xE0B2 => [0x0800, 0x1800, 0x3800, 0x7800, 0xF800, 0xF800, 0x7800, 0x3800, 0x1800, 0x0800], // 
        0xE0B3 => [0x0800, 0x1000, 0x2000, 0x4000, 0x8000, 0x8000, 0x4000, 0x2000, 0x1000, 0x0800], // 

        // Rounded half-circle pills (Powerline Extra)
        0xE0B4 => [0xC000, 0xF000, 0xF000, 0xF800, 0xF800, 0xF800, 0xF800, 0xF000, 0xF000, 0xC000], // 
        0xE0B5 => [0xC000, 0x2000, 0x1000, 0x0800, 0x0800, 0x0800, 0x0800, 0x1000, 0x2000, 0xC000], // 
        0xE0B6 => [0x1800, 0x7800, 0x7800, 0xF800, 0xF800, 0xF800, 0xF800, 0x7800, 0x7800, 0x1800], // 
        0xE0B7 => [0x1800, 0x2000, 0x4000, 0x8000, 0x8000, 0x8000, 0x8000, 0x4000, 0x2000, 0x1800], // 

        // Slanted triangles & diagonal separators
        0xE0B8 => [0x8000, 0x8000, 0xC000, 0xC000, 0xE000, 0xE000, 0xF000, 0xF000, 0xF800, 0xF800], // 
        0xE0B9 | 0xE0BF => [0x8000, 0x8000, 0x4000, 0x4000, 0x2000, 0x2000, 0x1000, 0x1000, 0x0800, 0x0800], //  
        0xE0BA => [0x0800, 0x0800, 0x1800, 0x1800, 0x3800, 0x3800, 0x7800, 0x7800, 0xF800, 0xF800], // 
        0xE0BB | 0xE0BD => [0x0800, 0x0800, 0x1000, 0x1000, 0x2000, 0x2000, 0x4000, 0x4000, 0x8000, 0x8000], //  
        0xE0BC => [0xF800, 0xF800, 0xF000, 0xF000, 0xE000, 0xE000, 0xC000, 0xC000, 0x8000, 0x8000], // 
        0xE0BE => [0xF800, 0xF800, 0x7800, 0x7800, 0x3800, 0x3800, 0x1800, 0x1800, 0x0800, 0x0800], // 

        // Flames, pixelated squares, ice, honeycomb, lego, trapezoids, inverted circles
        0xE0C0 => [0xC000, 0xE000, 0xF000, 0xC000, 0xF800, 0xF000, 0xE000, 0xF800, 0xE000, 0xC000], // 
        0xE0C1 => [0x4000, 0x2000, 0x1000, 0x4000, 0x0800, 0x1000, 0x2000, 0x0800, 0x2000, 0x4000], // 
        0xE0C2 => [0x1800, 0x3800, 0x7800, 0x1800, 0xF800, 0x7800, 0x3800, 0xF800, 0x3800, 0x1800], // 
        0xE0C3 => [0x1000, 0x2000, 0x4000, 0x1000, 0x8000, 0x4000, 0x2000, 0x8000, 0x2000, 0x1000], // 
        0xE0C4 => [0xA000, 0x8000, 0xD000, 0x8000, 0xA800, 0x8000, 0xD000, 0x8000, 0xA000, 0x8000], // 
        0xE0C5 => [0x2800, 0x0800, 0x5800, 0x0800, 0xA800, 0x0800, 0x5800, 0x0800, 0x2800, 0x0800], // 
        0xE0C6 => [0xC000, 0xC000, 0xB000, 0xB000, 0xE800, 0xE800, 0xB000, 0xB000, 0xC000, 0xC000], // 
        0xE0C7 => [0x1800, 0x1800, 0x6800, 0x6800, 0xB800, 0xB800, 0x6800, 0x6800, 0x1800, 0x1800], // 
        0xE0C8 => [0x8000, 0xE000, 0xC000, 0xF800, 0xE000, 0xF000, 0xC000, 0xF800, 0xE000, 0x8000], // 
        0xE0CA => [0x0800, 0x3800, 0x1800, 0xF800, 0x3800, 0x7800, 0x1800, 0xF800, 0x3800, 0x0800], // 
        0xE0CC => [0xC000, 0xE000, 0xF000, 0xE000, 0xC000, 0xE000, 0xF000, 0xF800, 0xF000, 0xE000], // 
        0xE0CD => [0x4000, 0x2000, 0x1000, 0x2000, 0x4000, 0x2000, 0x1000, 0x0800, 0x1000, 0x2000], // 
        0xE0CE => [0xF800, 0x8800, 0x8800, 0xF800, 0xF800, 0xF800, 0x8800, 0x8800, 0xF800, 0xF800], // 
        0xE0CF => [0x4000, 0x4000, 0x2000, 0x2000, 0x4000, 0x4000, 0x2000, 0x2000, 0x4000, 0x4000], // 
        0xE0D0 => [0xC000, 0xC000, 0xF000, 0xF000, 0xC000, 0xC000, 0xF000, 0xF000, 0xC000, 0xC000], // 
        0xE0D1 => [0xE000, 0xE000, 0xF800, 0xF800, 0xE000, 0xE000, 0xF800, 0xF800, 0xE000, 0xE000], // 
        0xE0D2 => [0xC000, 0xE000, 0xF000, 0xF800, 0xF800, 0xF800, 0xF800, 0xF000, 0xE000, 0xC000], // 
        0xE0D4 => [0x1800, 0x3800, 0x7800, 0xF800, 0xF800, 0xF800, 0xF800, 0x7800, 0x3800, 0x1800], // 
        0xE0D6 => [0xE000, 0x8000, 0x8000, 0x0000, 0x0000, 0x0000, 0x0000, 0x8000, 0x8000, 0xE000], // 
        0xE0D7 => [0x3800, 0x0800, 0x0800, 0x0000, 0x0000, 0x0000, 0x0000, 0x0800, 0x0800, 0x3800], // 
        _ => [0; 10],
    }
}

/// Renders all Powerline & Powerline Extra separators (`U+E0B0..=U+E0D7`) pixel-exact
/// for `4x8` (cols 0..3 = bits 7..4 = `0xF0` full mask).
fn render_powerline_4x8(cp: u32) -> [u8; 8] {
    match cp {
        // Core Powerline triangles & chevrons
        0xE0B0 => [0x80, 0xC0, 0xE0, 0xF0, 0xF0, 0xE0, 0xC0, 0x80], // 
        0xE0B1 => [0x80, 0x40, 0x20, 0x10, 0x10, 0x20, 0x40, 0x80], // 
        0xE0B2 => [0x10, 0x30, 0x70, 0xF0, 0xF0, 0x70, 0x30, 0x10], // 
        0xE0B3 => [0x10, 0x20, 0x40, 0x80, 0x80, 0x40, 0x20, 0x10], // 

        // Rounded half-circle pills (Powerline Extra)
        0xE0B4 => [0xC0, 0xE0, 0xF0, 0xF0, 0xF0, 0xF0, 0xE0, 0xC0], // 
        0xE0B5 => [0xC0, 0x20, 0x10, 0x10, 0x10, 0x10, 0x20, 0xC0], // 
        0xE0B6 => [0x30, 0x70, 0xF0, 0xF0, 0xF0, 0xF0, 0x70, 0x30], // 
        0xE0B7 => [0x30, 0x40, 0x80, 0x80, 0x80, 0x80, 0x40, 0x30], // 

        // Slanted triangles & diagonal separators
        0xE0B8 => [0x80, 0x80, 0xC0, 0xC0, 0xE0, 0xE0, 0xF0, 0xF0], // 
        0xE0B9 | 0xE0BF => [0x80, 0x80, 0x40, 0x40, 0x20, 0x20, 0x10, 0x10], //  
        0xE0BA => [0x10, 0x10, 0x30, 0x30, 0x70, 0x70, 0xF0, 0xF0], // 
        0xE0BB | 0xE0BD => [0x10, 0x10, 0x20, 0x20, 0x40, 0x40, 0x80, 0x80], //  
        0xE0BC => [0xF0, 0xF0, 0xE0, 0xE0, 0xC0, 0xC0, 0x80, 0x80], // 
        0xE0BE => [0xF0, 0xF0, 0x70, 0x70, 0x30, 0x30, 0x10, 0x10], // 

        // Flames, pixelated squares, ice, honeycomb, lego, trapezoids, inverted circles
        0xE0C0 => [0xC0, 0xE0, 0xC0, 0xF0, 0xE0, 0xF0, 0xE0, 0xC0], // 
        0xE0C1 => [0x40, 0x20, 0x40, 0x10, 0x20, 0x10, 0x20, 0x40], // 
        0xE0C2 => [0x30, 0x70, 0x30, 0xF0, 0x70, 0xF0, 0x70, 0x30], // 
        0xE0C3 => [0x20, 0x40, 0x20, 0x80, 0x40, 0x80, 0x40, 0x20], // 
        0xE0C4 => [0xA0, 0x80, 0xD0, 0x80, 0xA0, 0x80, 0xD0, 0x80], // 
        0xE0C5 => [0x50, 0x10, 0xB0, 0x10, 0x50, 0x10, 0xB0, 0x10], // 
        0xE0C6 => [0xC0, 0xC0, 0xB0, 0xB0, 0xE0, 0xE0, 0xB0, 0xB0], // 
        0xE0C7 => [0x30, 0x30, 0xD0, 0xD0, 0x70, 0x70, 0xD0, 0xD0], // 
        0xE0C8 => [0x80, 0xE0, 0xC0, 0xF0, 0xE0, 0xC0, 0xF0, 0x80], // 
        0xE0CA => [0x10, 0x70, 0x30, 0xF0, 0x70, 0x30, 0xF0, 0x10], // 
        0xE0CC => [0xC0, 0xE0, 0xF0, 0xE0, 0xC0, 0xE0, 0xF0, 0xE0], // 
        0xE0CD => [0x40, 0x20, 0x10, 0x20, 0x40, 0x20, 0x10, 0x20], // 
        0xE0CE => [0xF0, 0x90, 0xF0, 0xF0, 0x90, 0xF0, 0xF0, 0xF0], // 
        0xE0CF => [0x40, 0x40, 0x20, 0x20, 0x40, 0x40, 0x20, 0x20], // 
        0xE0D0 => [0xC0, 0xC0, 0xF0, 0xF0, 0xC0, 0xC0, 0xF0, 0xF0], // 
        0xE0D1 => [0xE0, 0xE0, 0xF0, 0xF0, 0xE0, 0xE0, 0xF0, 0xF0], // 
        0xE0D2 => [0xC0, 0xE0, 0xF0, 0xF0, 0xF0, 0xF0, 0xE0, 0xC0], // 
        0xE0D4 => [0x30, 0x70, 0xF0, 0xF0, 0xF0, 0xF0, 0x70, 0x30], // 
        0xE0D6 => [0xC0, 0x80, 0x00, 0x00, 0x00, 0x00, 0x80, 0xC0], // 
        0xE0D7 => [0x30, 0x10, 0x00, 0x00, 0x00, 0x00, 0x10, 0x30], // 
        _ => [0; 8],
    }
}

/// Bitmasks shared by `4x8` and `5x10` Git Branch Drawing renderers (`U+F5D0..=U+F60D`).
/// Spec: Kitty / Ghostty / rbong/flog-symbols / lazygit `commitGraphStyle: detailed`.
const GB_HLINE: u8 = 0x01;
const GB_VLINE: u8 = 0x02;
const GB_ARC_BR: u8 = 0x04; // ╭ (bottom + right)
const GB_ARC_BL: u8 = 0x08; // ╮ (bottom + left)
const GB_ARC_TR: u8 = 0x10; // ╰ (top + right)
const GB_ARC_TL: u8 = 0x20; // ╯ (top + left)

/// Line & arc combinations for `U+F5D6..=U+F5ED` (24 glyphs).
const GB_LINE_ARCS: [u8; 24] = [
    GB_ARC_BR,                        // F5D6 ╭
    GB_ARC_BL,                        // F5D7 ╮
    GB_ARC_TR,                        // F5D8 ╰
    GB_ARC_TL,                        // F5D9 ╯
    GB_VLINE | GB_ARC_TR,             // F5DA
    GB_VLINE | GB_ARC_BR,             // F5DB
    GB_ARC_TR | GB_ARC_BR,            // F5DC
    GB_VLINE | GB_ARC_TL,             // F5DD
    GB_VLINE | GB_ARC_BL,             // F5DE
    GB_ARC_TL | GB_ARC_BL,            // F5DF
    GB_HLINE | GB_ARC_BL,             // F5E0
    GB_HLINE | GB_ARC_BR,             // F5E1
    GB_ARC_BR | GB_ARC_BL,            // F5E2
    GB_HLINE | GB_ARC_TL,             // F5E3
    GB_HLINE | GB_ARC_TR,             // F5E4
    GB_ARC_TR | GB_ARC_TL,            // F5E5
    GB_VLINE | GB_ARC_TL | GB_ARC_TR, // F5E6
    GB_VLINE | GB_ARC_BL | GB_ARC_BR, // F5E7
    GB_HLINE | GB_ARC_BL | GB_ARC_TL, // F5E8
    GB_HLINE | GB_ARC_TR | GB_ARC_BR, // F5E9
    GB_VLINE | GB_ARC_TL | GB_ARC_BR, // F5EA
    GB_VLINE | GB_ARC_TR | GB_ARC_BL, // F5EB
    GB_HLINE | GB_ARC_TL | GB_ARC_BR, // F5EC
    GB_HLINE | GB_ARC_TR | GB_ARC_BL, // F5ED
];

/// Connected arm bitmasks (`bit0=up, bit1=right, bit2=down, bit3=left`) for the 16 filled/hollow
/// commit circle pairs `U+F5EE..=U+F60D` (even = filled, odd = hollow).
const GB_NODE_ARMS: [u8; 16] = [
    0b0000, // F5EE/F5EF: isolated
    0b0010, // F5F0/F5F1: R
    0b1000, // F5F2/F5F3: L
    0b1010, // F5F4/F5F5: L R
    0b0100, // F5F6/F5F7: D
    0b0001, // F5F8/F5F9: U
    0b0101, // F5FA/F5FB: U D
    0b0110, // F5FC/F5FD: R D
    0b1100, // F5FE/F5FF: L D
    0b0011, // F600/F601: U R
    0b1001, // F602/F603: U L
    0b0111, // F604/F605: U R D
    0b1101, // F606/F607: U D L
    0b1110, // F608/F609: R D L
    0b1011, // F60A/F60B: U R L
    0b1111, // F60C/F60D: U R D L
];

/// Renders Git Branch Drawing symbols (`U+F5D0..=U+F60D`) pixel-exact for `5x10`
/// (center `cx = 2` = `0x2000`, `cy = 4`, full 5x5 commit circles).
fn render_git_branch_5x10(cp: u32) -> [u16; 10] {
    let mut r = [0u16; 10];
    match cp {
        0xF5D0 => r[4] = 0xF800,
        0xF5D1 => r.fill(0x2000),
        0xF5D2 => r[4] = 0xD000, // fade right: ##.#.
        0xF5D3 => r[4] = 0x5800, // fade left:  .#.##
        0xF5D4 => {
            for y in [0, 1, 2, 3, 4, 6, 8] {
                r[y] = 0x2000;
            }
        }
        0xF5D5 => {
            for y in [1, 3, 5, 6, 7, 8, 9] {
                r[y] = 0x2000;
            }
        }
        0xF5D6..=0xF5ED => {
            let m = GB_LINE_ARCS[(cp - 0xF5D6) as usize];
            if (m & GB_HLINE) != 0 {
                r[4] |= 0xF800;
            }
            if (m & GB_VLINE) != 0 {
                for row in &mut r {
                    *row |= 0x2000;
                }
            }
            if (m & GB_ARC_BR) != 0 {
                r[4] |= 0x1800;
                for row in &mut r[5..] {
                    *row |= 0x2000;
                }
            }
            if (m & GB_ARC_BL) != 0 {
                r[4] |= 0xC000;
                for row in &mut r[5..] {
                    *row |= 0x2000;
                }
            }
            if (m & GB_ARC_TR) != 0 {
                for row in &mut r[..4] {
                    *row |= 0x2000;
                }
                r[4] |= 0x1800;
            }
            if (m & GB_ARC_TL) != 0 {
                for row in &mut r[..4] {
                    *row |= 0x2000;
                }
                r[4] |= 0xC000;
            }
        }
        0xF5EE..=0xF60D => {
            let off = (cp - 0xF5EE) as usize;
            let filled = (off & 1) == 0;
            let arms = GB_NODE_ARMS[off >> 1];
            // Vertical stems aligned seamlessly with `│` at col 2 (`0x2000`)
            if (arms & 0b0001) != 0 {
                r[0] |= 0x2000;
                r[1] |= 0x2000;
            }
            if (arms & 0b0100) != 0 {
                r[7] |= 0x2000;
                r[8] |= 0x2000;
                r[9] |= 0x2000;
            }
            // Symmetric 5x5 circle centered at (cx=2, cy=4), touching left/right cell edges
            let mid = if filled { 0xF800 } else { 0x8800 };
            r[2] |= 0x7000;
            r[3] |= mid;
            r[4] |= mid;
            r[5] |= mid;
            r[6] |= 0x7000;
        }
        _ => {}
    }
    r
}

/// Renders Git Branch Drawing symbols (`U+F5D0..=U+F60D`) pixel-exact for `4x8`
/// (center `cx = 1` = `0x40`, `cy = 3`, 4x4 commit circles).
fn render_git_branch_4x8(cp: u32) -> [u8; 8] {
    let mut r = [0u8; 8];
    match cp {
        0xF5D0 => r[3] = 0xF0,
        0xF5D1 => r.fill(0x40),
        0xF5D2 => r[3] = 0xA0, // fade right: #.#.
        0xF5D3 => r[3] = 0x50, // fade left:  .#.#
        0xF5D4 => {
            for y in [0, 1, 2, 3, 5, 7] {
                r[y] = 0x40;
            }
        }
        0xF5D5 => {
            for y in [0, 2, 4, 5, 6, 7] {
                r[y] = 0x40;
            }
        }
        0xF5D6..=0xF5ED => {
            let m = GB_LINE_ARCS[(cp - 0xF5D6) as usize];
            if (m & GB_HLINE) != 0 {
                r[3] |= 0xF0;
            }
            if (m & GB_VLINE) != 0 {
                for row in &mut r {
                    *row |= 0x40;
                }
            }
            if (m & GB_ARC_BR) != 0 {
                r[3] |= 0x30;
                for row in &mut r[4..] {
                    *row |= 0x40;
                }
            }
            if (m & GB_ARC_BL) != 0 {
                r[3] |= 0x80;
                for row in &mut r[4..] {
                    *row |= 0x40;
                }
            }
            if (m & GB_ARC_TR) != 0 {
                for row in &mut r[..3] {
                    *row |= 0x40;
                }
                r[3] |= 0x30;
            }
            if (m & GB_ARC_TL) != 0 {
                for row in &mut r[..3] {
                    *row |= 0x40;
                }
                r[3] |= 0x80;
            }
        }
        0xF5EE..=0xF60D => {
            let off = (cp - 0xF5EE) as usize;
            let filled = (off & 1) == 0;
            let arms = GB_NODE_ARMS[off >> 1];
            // Vertical stems aligned seamlessly with `│` at col 1 (`0x40`)
            if (arms & 0b0001) != 0 {
                r[0] |= 0x40;
                r[1] |= 0x40;
            }
            if (arms & 0b0100) != 0 {
                r[6] |= 0x40;
                r[7] |= 0x40;
            }
            // Round 4x4 circle spanning cols 0..3, rows 2..5
            let mid = if filled { 0xF0 } else { 0x90 };
            r[2] |= 0x60;
            r[3] |= mid;
            r[4] |= mid;
            r[5] |= 0x60;
        }
        _ => {}
    }
    r
}

/// Renders the Unicode Block Elements (`U+2580..=U+259F`), but for the shades `░▒▓`, pixel-exact
/// for a 4x8 cell.
fn render_block_element_4x8(cp: u32) -> [u8; 8] {
    const FULL: u8 = 0xF0; // cols 0..3 (4 pixels)
    const LEFT_HALF: u8 = 0xC0; // cols 0..1 (2 pixels)
    const RIGHT_HALF: u8 = 0x30; // cols 2..3 (2 pixels)
    let mut r = [0u8; 8];
    match cp {
        0x2580 => {
            // ▀ Upper half block
            r[0] = FULL;
            r[1] = FULL;
            r[2] = FULL;
            r[3] = FULL;
        }
        0x2581..=0x2588 => {
            // ▁▂▃▄▅▆▇█ Lower 1/8 .. 8/8 block
            let h = (cp - 0x2580) as usize;
            r[8 - h..].fill(FULL);
        }
        0x2589..=0x258F => {
            // ▉▊▋▌▍▎▏ Left 7/8 .. 1/8 mapped cleanly onto 4px width
            let mask: u8 = match cp {
                0x2589 => 0xF0, // 4px
                0x258A | 0x258B => 0xE0, // 3px
                0x258C | 0x258D => 0xC0, // 2px (▌ ▍)
                0x258E | 0x258F => 0x80, // 1px (▎ ▏)
                _ => 0,
            };
            r.fill(mask);
        }
        0x2590 => r.fill(RIGHT_HALF), // ▐ Right half
        0x2594 => r[0] = FULL,        // ▔
        0x2595 => r.fill(0x10),       // ▕ right 1px (col 3)
        0x2596..=0x259F => {
            // Quadrant blocks: bit0=UL, bit1=UR, bit2=LL, bit3=LR (exact 2x4 quadrants in 4x8!)
            let q: u8 = match cp {
                0x2596 => 0b0100, // ▖
                0x2597 => 0b1000, // ▗
                0x2598 => 0b0001, // ▘
                0x2599 => 0b1101, // ▙
                0x259A => 0b1001, // ▚
                0x259B => 0b0111, // ▛
                0x259C => 0b1011, // ▜
                0x259D => 0b0010, // ▝
                0x259E => 0b0110, // ▞
                0x259F => 0b1110, // ▟
                _ => 0,
            };
            let top = (if (q & 0b0001) != 0 { LEFT_HALF } else { 0 })
                | (if (q & 0b0010) != 0 { RIGHT_HALF } else { 0 });
            let bot = (if (q & 0b0100) != 0 { LEFT_HALF } else { 0 })
                | (if (q & 0b1000) != 0 { RIGHT_HALF } else { 0 });
            r[0] = top;
            r[1] = top;
            r[2] = top;
            r[3] = top;
            r[4] = bot;
            r[5] = bot;
            r[6] = bot;
            r[7] = bot;
        }
        _ => {}
    }
    r
}

/// Renders extended box-drawing, line-drawing, dentistry (`⎾⎿...⏌`), horizontal scan lines
/// (`⎺⎻⎼⎽`), multi-line bracket pieces (`⎛⎜⎝...⎹`), ceiling/floor/crop/quine corners, and
/// vertical bars (`❘❙❚￨`) seamlessly aligned to `4x8` (vertical stem at `cx = 1`).
fn render_ext_box_4x8(cp: u32) -> [u8; 8] {
    match cp {
        // Ceilings, Floors, Crops (U+2308..=U+230F) & Not corners
        0x2308 => [0x70, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x00], // ⌈ LEFT CEILING
        0x2309 => [0xE0, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x00], // ⌉ RIGHT CEILING
        0x230A => [0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x70, 0x00], // ⌊ LEFT FLOOR
        0x230B => [0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0xE0, 0x00], // ⌋ RIGHT FLOOR
        0x230C => [0x00, 0x00, 0x00, 0x70, 0x40, 0x40, 0x40, 0x00], // ⌌ BOTTOM RIGHT CROP
        0x230D => [0x00, 0x00, 0x00, 0xE0, 0x20, 0x20, 0x20, 0x00], // ⌍ BOTTOM LEFT CROP
        0x230E => [0x00, 0x40, 0x40, 0x40, 0x70, 0x00, 0x00, 0x00], // ⌎ TOP RIGHT CROP
        0x230F => [0x00, 0x20, 0x20, 0x20, 0xE0, 0x00, 0x00, 0x00], // ⌏ TOP LEFT CROP
        0x2310 => [0x00, 0x00, 0x00, 0x70, 0x40, 0x40, 0x00, 0x00], // ⌐ REVERSED NOT SIGN
        0x2319 => [0x00, 0x00, 0x40, 0x40, 0x70, 0x00, 0x00, 0x00], // ⌙ TURNED NOT SIGN

        // Quine Corners & Integral Halves (U+231C..=U+2321)
        0x231C => [0x00, 0x70, 0x40, 0x40, 0x00, 0x00, 0x00, 0x00], // ⌜ TOP LEFT CORNER
        0x231D => [0x00, 0xE0, 0x20, 0x20, 0x00, 0x00, 0x00, 0x00], // ⌝ TOP RIGHT CORNER
        0x231E => [0x00, 0x00, 0x00, 0x00, 0x40, 0x40, 0x70, 0x00], // ⌞ BOTTOM LEFT CORNER
        0x231F => [0x00, 0x00, 0x00, 0x00, 0x20, 0x20, 0xE0, 0x00], // ⌟ BOTTOM RIGHT CORNER
        0x2320 => [0x30, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40], // ⌠ TOP HALF INTEGRAL
        0x2321 => [0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0xC0], // ⌡ BOTTOM HALF INTEGRAL

        // Multi-line Parenthesis / Square Bracket / Curly Brace Pieces (U+239B..=U+23B9)
        0x239B => [0x10, 0x20, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40], // ⎛
        0x239C => [0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40], // ⎜
        0x239D => [0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x20, 0x10], // ⎝
        0x239E => [0x80, 0x40, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20], // ⎞
        0x239F => [0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20], // ⎟
        0x23A0 => [0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x40, 0x80], // ⎠
        0x23A1 => [0x70, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40], // ⎡
        0x23A2 => [0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40], // ⎢
        0x23A3 => [0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x70], // ⎣
        0x23A4 => [0xE0, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20], // ⎤
        0x23A5 => [0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20], // ⎥
        0x23A6 => [0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0xE0], // ⎦
        0x23A7 => [0x10, 0x20, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40], // ⎧
        0x23A8 => [0x40, 0x40, 0x40, 0x80, 0x80, 0x40, 0x40, 0x40], // ⎨
        0x23A9 => [0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x20, 0x10], // ⎩
        0x23AA => [0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40], // ⎪
        0x23AB => [0x80, 0x40, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20], // ⎫
        0x23AC => [0x20, 0x20, 0x20, 0x10, 0x10, 0x20, 0x20, 0x20], // ⎬
        0x23AD => [0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x40, 0x80], // ⎭
        0x23AE => [0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40], // ⎮ INTEGRAL EXTENSION
        0x23AF => [0x00, 0x00, 0x00, 0xF0, 0x00, 0x00, 0x00, 0x00], // ⎯ HORIZONTAL LINE EXTENSION
        0x23B0 => [0x10, 0x20, 0x20, 0x40, 0x40, 0x40, 0x80, 0x80], // ⎰
        0x23B1 => [0x80, 0x40, 0x40, 0x20, 0x20, 0x20, 0x10, 0x10], // ⎱
        0x23B2 => [0xF0, 0x80, 0x40, 0x40, 0x20, 0x20, 0x10, 0x10], // ⎲
        0x23B3 => [0x10, 0x10, 0x20, 0x20, 0x40, 0x40, 0x80, 0xF0], // ⎳
        0x23B4 => [0xF0, 0x90, 0x90, 0x00, 0x00, 0x00, 0x00, 0x00], // ⎴ TOP SQUARE BRACKET
        0x23B5 => [0x00, 0x00, 0x00, 0x00, 0x00, 0x90, 0x90, 0xF0], // ⎵ BOTTOM SQUARE BRACKET
        0x23B6 => [0x90, 0x90, 0xF0, 0x00, 0x00, 0xF0, 0x90, 0x90], // ⎶
        0x23B7 => [0x10, 0x10, 0x20, 0x20, 0xA0, 0x60, 0x40, 0x40], // ⎷ RADICAL SYMBOL BOTTOM
        0x23B8 => [0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80], // ⎸ LEFT VERTICAL BOX LINE
        0x23B9 => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10], // ⎹ RIGHT VERTICAL BOX LINE

        // DEC VT100 Horizontal Scan Lines (U+23BA..=U+23BD; scan line 5 is ─ at row 3)
        0x23BA => [0xF0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // ⎺ SCAN LINE-1
        0x23BB => [0x00, 0x00, 0xF0, 0x00, 0x00, 0x00, 0x00, 0x00], // ⎻ SCAN LINE-3
        0x23BC => [0x00, 0x00, 0x00, 0x00, 0x00, 0xF0, 0x00, 0x00], // ⎼ SCAN LINE-7
        0x23BD => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xF0], // ⎽ SCAN LINE-9

        // Dentistry Box-Drawing Symbols (U+23BE..=U+23CC):
        // Vertical stem at col 1 (0x40) connects cleanly with │; top bar at row 1 (cap height),
        // bottom bar at row 5 for crisp CLI trees like `⎿`.
        0x23BE => [0x00, 0x70, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40], // ⎾ LIGHT VERTICAL AND TOP RIGHT
        0x23BF => [0x40, 0x40, 0x40, 0x40, 0x40, 0x70, 0x00, 0x00], // ⎿ LIGHT VERTICAL AND BOTTOM RIGHT
        0x23C0 => [0x40, 0x40, 0xE0, 0xA0, 0xE0, 0x40, 0x40, 0x40], // ⏀ LIGHT VERTICAL WITH CIRCLE
        0x23C1 => [0x00, 0xF0, 0x40, 0x40, 0xE0, 0xA0, 0xE0, 0x40], // ⏁ LIGHT DOWN & HORIZ WITH CIRCLE
        0x23C2 => [0x40, 0xE0, 0xA0, 0xE0, 0x40, 0xF0, 0x00, 0x00], // ⏂ LIGHT UP & HORIZ WITH CIRCLE
        0x23C3 => [0x40, 0x40, 0xC0, 0xE0, 0xC0, 0x40, 0x40, 0x40], // ⏃ LIGHT VERTICAL WITH TRIANGLE
        0x23C4 => [0x00, 0xF0, 0x40, 0x40, 0xE0, 0xC0, 0x40, 0x40], // ⏄ LIGHT DOWN & HORIZ WITH TRIANGLE
        0x23C5 => [0x40, 0x40, 0xC0, 0xE0, 0x40, 0xF0, 0x00, 0x00], // ⏅ LIGHT UP & HORIZ WITH TRIANGLE
        0x23C6 => [0x40, 0x40, 0x20, 0x40, 0x80, 0x40, 0x40, 0x40], // ⏆ LIGHT VERTICAL AND WAVE
        0x23C7 => [0x00, 0xF0, 0x40, 0x20, 0x40, 0x80, 0x40, 0x40], // ⏇ LIGHT DOWN & HORIZ WITH WAVE
        0x23C8 => [0x40, 0x20, 0x40, 0x80, 0x40, 0xF0, 0x00, 0x00], // ⏈ LIGHT UP & HORIZ WITH WAVE
        0x23C9 => [0x00, 0xF0, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40], // ⏉ LIGHT DOWN AND HORIZONTAL
        0x23CA => [0x40, 0x40, 0x40, 0x40, 0x40, 0xF0, 0x00, 0x00], // ⏊ LIGHT UP AND HORIZONTAL
        0x23CB => [0x00, 0xC0, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40], // ⏋ LIGHT VERTICAL AND TOP LEFT
        0x23CC => [0x40, 0x40, 0x40, 0x40, 0x40, 0xC0, 0x00, 0x00], // ⏌ LIGHT VERTICAL AND BOTTOM LEFT

        // Line extensions & Dingbat / Halfwidth Vertical Bars
        0x23D0 => [0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40], // ⏐ VERTICAL LINE EXTENSION
        0x23E4 => [0x00, 0x00, 0x00, 0xF0, 0x00, 0x00, 0x00, 0x00], // ⏤ STRAIGHTNESS
        0x2758 => [0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40], // ❘ LIGHT VERTICAL BAR
        0x2759 => [0x60, 0x60, 0x60, 0x60, 0x60, 0x60, 0x60, 0x60], // ❙ MEDIUM VERTICAL BAR
        0x275A => [0xE0, 0xE0, 0xE0, 0xE0, 0xE0, 0xE0, 0xE0, 0xE0], // ❚ HEAVY VERTICAL BAR
        0xFFE8 => [0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40, 0x40], // ￨ HALFWIDTH FORMS LIGHT VERTICAL

        _ => [0; 8],
    }
}

/// Renders all 60 Unicode 13.0 Block Sextants (`U+1FB00..=U+1FB3B`) as a 2x3 grid in `4x8`.
fn render_sextant_4x8(cp: u32) -> [u8; 8] {
    const LEFT: u8 = 0xC0;
    const RIGHT: u8 = 0x30;
    // Skip empty (0), left half (21 = 0b010101), right half (42 = 0b101010), full (63)
    let mut bits = (cp - 0x1FB00) + 1;
    if bits >= 21 {
        bits += 1;
    }
    if bits >= 42 {
        bits += 1;
    }
    let top = (if (bits & 0x01) != 0 { LEFT } else { 0 })
        | (if (bits & 0x02) != 0 { RIGHT } else { 0 });
    let mid = (if (bits & 0x04) != 0 { LEFT } else { 0 })
        | (if (bits & 0x08) != 0 { RIGHT } else { 0 });
    let bot = (if (bits & 0x10) != 0 { LEFT } else { 0 })
        | (if (bits & 0x20) != 0 { RIGHT } else { 0 });
    [top, top, top, mid, mid, bot, bot, bot]
}

/// Renders Symbols for Legacy Computing (`U+1FB70..=U+1FB92`, `U+1FB94..=U+1FBAF`):
/// thin edge box borders (`🭼🭽🭾🭿`), 1/8 vertical/horizontal bars, upper/right partial blocks,
/// half shades, checkerboards, triangular half blocks, and light diagonal box drawings (`🮠..🮯`).
fn render_legacy_computing_4x8(cp: u32) -> [u8; 8] {
    const FULL: u8 = 0xF0;
    let mut r = [0u8; 8];
    match cp {
        // Vertical one-eighth blocks 2..=7 mapped onto 4px cell width
        0x1FB70 => r.fill(0x80), // 🭰 col 0
        0x1FB71 | 0x1FB72 => r.fill(0x40), // 🭱 🭲 col 1
        0x1FB73 | 0x1FB74 => r.fill(0x20), // 🭳 🭴 col 2
        0x1FB75 => r.fill(0x10), // 🭵 col 3

        // Horizontal one-eighth blocks 2..=7 (exact rows 1..=6; row 0 is ▔, row 7 is ▁)
        0x1FB76..=0x1FB7B => r[(cp - 0x1FB75) as usize] = FULL,

        // Thin outer box corners (Left/Right + Upper/Lower 1px edges)
        0x1FB7C => { r.fill(0x80); r[7] = FULL; } // 🭼 LEFT AND LOWER
        0x1FB7D => { r.fill(0x80); r[0] = FULL; } // 🭽 LEFT AND UPPER
        0x1FB7E => { r.fill(0x10); r[0] = FULL; } // 🭾 RIGHT AND UPPER
        0x1FB7F => { r.fill(0x10); r[7] = FULL; } // 🭿 RIGHT AND LOWER
        0x1FB80 => { r[0] = FULL; r[7] = FULL; }  // 🮀 UPPER AND LOWER
        0x1FB81 => { r[0] = FULL; r[2] = FULL; r[4] = FULL; r[7] = FULL; } // 🮁 1358

        // Upper partial blocks (2/8, 3/8, 5/8, 6/8, 7/8)
        0x1FB82..=0x1FB86 => {
            let h = match cp {
                0x1FB82 => 2, // 🮂
                0x1FB83 => 3, // 🮃
                0x1FB84 => 5, // 🮄
                0x1FB85 => 6, // 🮅
                _ => 7,       // 🮆
            };
            r[..h].fill(FULL);
        }

        // Right partial blocks (2/8, 3/8, 5/8, 6/8, 7/8) mapped onto 4px width
        0x1FB87 => r.fill(0x10), // 🮇 right 1/4
        0x1FB88 => r.fill(0x30), // 🮈 right 3/8
        0x1FB89 => r.fill(0x70), // 🮉 right 5/8
        0x1FB8A => r.fill(0x70), // 🮊 right 3/4
        0x1FB8B => r.fill(0xF0), // 🮋 right 7/8

        // Half shades, checkerboards, and fills
        0x1FB8C => r = [0x80, 0x40, 0x80, 0x40, 0x80, 0x40, 0x80, 0x40], // 🮌 LEFT HALF MEDIUM SHADE
        0x1FB8D => r = [0x20, 0x10, 0x20, 0x10, 0x20, 0x10, 0x20, 0x10], // 🮍 RIGHT HALF MEDIUM SHADE
        0x1FB8E => r = [0xA0, 0x50, 0xA0, 0x50, 0x00, 0x00, 0x00, 0x00], // 🮎 UPPER HALF MEDIUM SHADE
        0x1FB8F => r = [0x00, 0x00, 0x00, 0x00, 0xA0, 0x50, 0xA0, 0x50], // 🮏 LOWER HALF MEDIUM SHADE
        0x1FB90 => r = [0x50, 0xA0, 0x50, 0xA0, 0x50, 0xA0, 0x50, 0xA0], // 🮐 INVERSE MEDIUM SHADE
        0x1FB91 => r = [0xF0, 0xF0, 0xF0, 0xF0, 0x50, 0xA0, 0x50, 0xA0], // 🮑 UPPER BLOCK + LOWER SHADE
        0x1FB92 => r = [0x50, 0xA0, 0x50, 0xA0, 0xF0, 0xF0, 0xF0, 0xF0], // 🮒 UPPER SHADE + LOWER BLOCK
        0x1FB94 => r = [0x40, 0x80, 0x40, 0x80, 0x40, 0x80, 0x40, 0x80]
            .map(|b| b | 0x30), // 🮔 LEFT SHADE + RIGHT BLOCK
        0x1FB95 => r = [0xC0, 0xC0, 0x30, 0x30, 0xC0, 0xC0, 0x30, 0x30], // 🮕 CHECKER BOARD
        0x1FB96 => r = [0x30, 0x30, 0xC0, 0xC0, 0x30, 0x30, 0xC0, 0xC0], // 🮖 INVERSE CHECKER BOARD
        0x1FB97 => r = [0x00, 0x00, 0xF0, 0xF0, 0x00, 0x00, 0xF0, 0xF0], // 🮗 HEAVY HORIZONTAL FILL
        0x1FB98 => r = [0x80, 0xC0, 0x60, 0x30, 0x90, 0xC0, 0x60, 0x30], // 🮘 UL-LR DIAGONAL FILL
        0x1FB99 => r = [0x10, 0x30, 0x60, 0xC0, 0x90, 0x30, 0x60, 0xC0], // 🮙 UR-LL DIAGONAL FILL
        0x1FB9A => r = [0xF0, 0x60, 0x00, 0x00, 0x00, 0x00, 0x60, 0xF0], // 🮚 UPPER+LOWER TRIANGULAR
        0x1FB9B => r = [0x90, 0x90, 0xF0, 0xF0, 0xF0, 0xF0, 0x90, 0x90], // 🮛 LEFT+RIGHT TRIANGULAR
        0x1FB9C => r = [0xA0, 0x50, 0x80, 0x40, 0x80, 0x00, 0x00, 0x00], // 🮜 UL TRIANGULAR SHADE
        0x1FB9D => r = [0x50, 0xA0, 0x10, 0x20, 0x10, 0x00, 0x00, 0x00], // 🮝 UR TRIANGULAR SHADE
        0x1FB9E => r = [0x00, 0x00, 0x00, 0x10, 0x20, 0x10, 0xA0, 0x50], // 🮞 LR TRIANGULAR SHADE
        0x1FB9F => r = [0x00, 0x00, 0x00, 0x80, 0x40, 0x80, 0x50, 0xA0], // 🮟 LL TRIANGULAR SHADE

        // Box Drawings Light Diagonal (U+1FBA0..=U+1FBAE)
        0x1FBA0..=0x1FBAE => {
            // bit0=UL, bit1=UR, bit2=LL, bit3=LR
            const MASKS: [u8; 15] = [
                0b0001, 0b0010, 0b0100, 0b1000,
                0b0101, 0b1010, 0b1100, 0b0011,
                0b1001, 0b0110, 0b1110, 0b1101,
                0b1011, 0b0111, 0b1111,
            ];
            let m = MASKS[(cp - 0x1FBA0) as usize];
            if (m & 0b0001) != 0 { r[0] |= 0x40; r[1] |= 0x40; r[2] |= 0x80; r[3] |= 0x80; }
            if (m & 0b0010) != 0 { r[0] |= 0x20; r[1] |= 0x20; r[2] |= 0x10; r[3] |= 0x10; }
            if (m & 0b0100) != 0 { r[4] |= 0x80; r[5] |= 0x80; r[6] |= 0x40; r[7] |= 0x40; }
            if (m & 0b1000) != 0 { r[4] |= 0x10; r[5] |= 0x10; r[6] |= 0x20; r[7] |= 0x20; }
        }
        0x1FBAF => r = [0x00, 0x00, 0x40, 0xF0, 0x40, 0x00, 0x00, 0x00], // 🮯 LIGHT HORIZ WITH VERT STROKE
        _ => {}
    }
    r
}

/// Geometric, bullet, status, spinner and arrow symbols of one cell, which align with box drawing
/// (`└`) in the interfaces of terminal programs.
fn symbol_5x10(ch: char) -> Option<Glyph> {
    let rows = match ch {
        '∙' => [0, 0, 0, 0, 0x4000, 0, 0, 0, 0, 0],
        '—' | '―' => [0, 0, 0, 0, 0xF800, 0, 0, 0, 0, 0],
        'π' => [0, 0, 0, 0xF800, 0x5000, 0x5000, 0x5000, 0x5000, 0, 0],

        // Circles, dots & progress rings (5x5 centered at rows 2..=6, matching git commit nodes)
        '●' | '⏺' => [0, 0, 0x7000, 0xF800, 0xF800, 0xF800, 0x7000, 0, 0, 0],
        '○' | '◯' => [0, 0, 0x7000, 0x8800, 0x8800, 0x8800, 0x7000, 0, 0, 0],
        '◉' | '◎' => [0, 0, 0x7000, 0x8800, 0xA800, 0x8800, 0x7000, 0, 0, 0],
        '◌' => [0, 0, 0x5000, 0x0000, 0x8800, 0x0000, 0x5000, 0, 0, 0],
        '◍' => [0, 0, 0x7000, 0xF800, 0x8800, 0xF800, 0x7000, 0, 0, 0],
        '◐' => [0, 0, 0x7000, 0xE800, 0xE800, 0xE800, 0x7000, 0, 0, 0],
        '◑' => [0, 0, 0x7000, 0xB800, 0xB800, 0xB800, 0x7000, 0, 0, 0],
        '◒' => [0, 0, 0x7000, 0x8800, 0xF800, 0xF800, 0x7000, 0, 0, 0],
        '◓' => [0, 0, 0x7000, 0xF800, 0xF800, 0x8800, 0x7000, 0, 0, 0],
        '◔' => [0, 0, 0x7000, 0xB800, 0xB800, 0x8800, 0x7000, 0, 0, 0],
        '◕' => [0, 0, 0x7000, 0xB800, 0xF800, 0xF800, 0x7000, 0, 0, 0],
        '•' => [0, 0, 0, 0x7000, 0x7000, 0x7000, 0, 0, 0, 0],
        '◦' => [0, 0, 0, 0x7000, 0x5000, 0x7000, 0, 0, 0, 0],

        // Squares, pause/stop & diamonds
        '■' | '⏹' | '◼' => [0, 0, 0xF800, 0xF800, 0xF800, 0xF800, 0xF800, 0, 0, 0],
        '□' | '◻' | '☐' => [0, 0, 0xF800, 0x8800, 0x8800, 0x8800, 0xF800, 0, 0, 0],
        '☑' => [0, 0, 0xF800, 0x9800, 0xD800, 0xA800, 0xF800, 0, 0, 0],
        '☒' => [0, 0, 0xF800, 0xD800, 0xA800, 0xD800, 0xF800, 0, 0, 0],
        '▪' => [0, 0, 0, 0x7000, 0x7000, 0x7000, 0, 0, 0, 0],
        '▫' => [0, 0, 0, 0x7000, 0x5000, 0x7000, 0, 0, 0, 0],
        '⏸' => [0, 0, 0xD800, 0xD800, 0xD800, 0xD800, 0xD800, 0, 0, 0],
        '◆' => [0, 0, 0x2000, 0x7000, 0xF800, 0x7000, 0x2000, 0, 0, 0],
        '◇' | '◊' => [0, 0, 0x2000, 0x5000, 0x8800, 0x5000, 0x2000, 0, 0, 0],
        '◈' => [0, 0, 0x2000, 0x5000, 0xA800, 0x5000, 0x2000, 0, 0, 0],

        // Triangles & pointers
        '▶' | '▸' | '⏵' | '►' => [0, 0, 0x4000, 0x6000, 0x7000, 0x6000, 0x4000, 0, 0, 0],
        '▷' | '▹' | '▻' => [0, 0, 0x8000, 0xC000, 0xA000, 0xC000, 0x8000, 0, 0, 0],
        '◀' | '◂' | '⏴' | '◄' => [0, 0, 0x1000, 0x3000, 0x7000, 0x3000, 0x1000, 0, 0, 0],
        '◁' | '◃' | '◅' => [0, 0, 0x1000, 0x3000, 0x5000, 0x3000, 0x1000, 0, 0, 0],
        '▼' | '▾' | '⏷' => [0, 0, 0, 0xF800, 0x7000, 0x2000, 0, 0, 0, 0],
        '▽' | '▿' => [0, 0, 0, 0xF800, 0x5000, 0x2000, 0, 0, 0, 0],
        '▲' | '▴' | '⏶' => [0, 0, 0, 0x2000, 0x7000, 0xF800, 0, 0, 0, 0],
        '△' | '▵' => [0, 0, 0, 0x2000, 0x5000, 0xF800, 0, 0, 0, 0],
        '◢' => [0, 0, 0x0800, 0x1800, 0x3800, 0x7800, 0xF800, 0, 0, 0],
        '◣' => [0, 0, 0x8000, 0xC000, 0xE000, 0xF000, 0xF800, 0, 0, 0],
        '◤' => [0, 0, 0xF800, 0xF000, 0xE000, 0xC000, 0x8000, 0, 0, 0],
        '◥' => [0, 0, 0xF800, 0x7800, 0x3800, 0x1800, 0x0800, 0, 0, 0],

        // Stars & thinking spinners
        '★' => [0, 0, 0x2000, 0xF800, 0x7000, 0x5000, 0x8800, 0, 0, 0],
        '☆' => [0, 0, 0x2000, 0xA800, 0x5000, 0x5000, 0x8800, 0, 0, 0],
        '✦' | '✧' | '✢' => [0, 0, 0x2000, 0x2000, 0xF800, 0x2000, 0x2000, 0, 0, 0],
        '✶' | '✳' | '✽' | '✻' | '✺' | '✱' | '✲' | '✴' | '✵' | '✸' | '✹' => {
            [0, 0, 0xA800, 0x7000, 0xF800, 0x7000, 0xA800, 0, 0, 0]
        }

        // Check / cross
        '✓' | '✔' => [0, 0, 0x0800, 0x1000, 0xA000, 0x4000, 0, 0, 0, 0],
        '✗' | '✘' | '✕' | '✖' => [0, 0, 0x8800, 0x5000, 0x2000, 0x5000, 0x8800, 0, 0, 0],

        // Arrows (cardinal, diagonal, double, dashed, curved)
        '→' | '➜' | '➔' | '➤' => [0, 0, 0x2000, 0x1000, 0xF800, 0x1000, 0x2000, 0, 0, 0],
        '←' => [0, 0, 0x2000, 0x4000, 0xF800, 0x4000, 0x2000, 0, 0, 0],
        '↑' => [0, 0, 0x2000, 0x7000, 0xA800, 0x2000, 0x2000, 0, 0, 0],
        '↓' => [0, 0, 0x2000, 0x2000, 0xA800, 0x7000, 0x2000, 0, 0, 0],
        '↖' => [0, 0, 0xF000, 0xC000, 0xA000, 0x9000, 0x0800, 0, 0, 0],
        '↗' => [0, 0, 0x7800, 0x1800, 0x2800, 0x4800, 0x8000, 0, 0, 0],
        '↘' => [0, 0, 0x8000, 0x4800, 0x2800, 0x1800, 0x7800, 0, 0, 0],
        '↙' => [0, 0, 0x0800, 0x9000, 0xA000, 0xC000, 0xF000, 0, 0, 0],
        '⇒' => [0, 0, 0x2000, 0xF000, 0x0800, 0xF000, 0x2000, 0, 0, 0],
        '⇐' => [0, 0, 0x2000, 0x7800, 0x8000, 0x7800, 0x2000, 0, 0, 0],
        '⇑' => [0, 0, 0x2000, 0x7000, 0xD800, 0x5000, 0x5000, 0, 0, 0],
        '⇓' => [0, 0, 0x5000, 0x5000, 0xD800, 0x7000, 0x2000, 0, 0, 0],
        '⇔' => [0, 0, 0x2000, 0x7000, 0x8800, 0x7000, 0x2000, 0, 0, 0],
        '⇕' => [0, 0x2000, 0x7000, 0x5000, 0x5000, 0x5000, 0x7000, 0x2000, 0, 0],
        '⇡' => [0, 0x2000, 0x7000, 0xA800, 0x2000, 0, 0x2000, 0, 0, 0],
        '⇣' => [0, 0x2000, 0, 0x2000, 0xA800, 0x7000, 0x2000, 0, 0, 0],
        '⇢' => [0, 0, 0x2000, 0x1000, 0xA800, 0x1000, 0x2000, 0, 0, 0],
        '⇠' => [0, 0, 0x2000, 0x4000, 0xA800, 0x4000, 0x2000, 0, 0, 0],
        '↔' => [0, 0, 0x4000, 0x8800, 0xF800, 0x8800, 0x4000, 0, 0, 0],
        '↕' => [0, 0x2000, 0x7000, 0x2000, 0x2000, 0x2000, 0x7000, 0x2000, 0, 0],
        '↳' | '↪' => [0, 0, 0x8000, 0x8000, 0x9000, 0xF800, 0x1000, 0, 0, 0],
        '↲' | '↩' | '↵' | '⏎' => [0, 0, 0x0800, 0x0800, 0x4800, 0xF800, 0x4000, 0, 0, 0],
        '↰' => [0, 0, 0x4000, 0xF800, 0x4800, 0x0800, 0x0800, 0, 0, 0],
        '↱' => [0, 0, 0x1000, 0xF800, 0x9000, 0x8000, 0x8000, 0, 0, 0],
        '↴' => [0, 0, 0xF000, 0x1000, 0x1000, 0x3800, 0x1000, 0, 0, 0],
        '↺' => [0, 0, 0x7000, 0xC800, 0xE800, 0x0800, 0x7000, 0, 0, 0],
        '↻' => [0, 0, 0x7000, 0x9800, 0xB800, 0x8000, 0x7000, 0, 0, 0],
        _ => return None,
    };
    Some(rows)
}

/// The same for `4x8`.
fn symbol_4x8(ch: char) -> Option<[u8; 8]> {
    let rows = match ch {
        '∙' => [0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00, 0x00],
        '…' => [0x00, 0x00, 0x00, 0x00, 0x00, 0xA0, 0x00, 0x00],
        '—' | '―' => [0x00, 0x00, 0x00, 0xF0, 0x00, 0x00, 0x00, 0x00],
        // The legs are at the left to be apart from the next letter, as in `2πr`.
        'π' => [0x00, 0x00, 0xF0, 0xA0, 0xA0, 0xA0, 0x00, 0x00],
        '‘' | '’' => [0x40, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        '“' | '”' => [0x50, 0xA0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],

        // Circles, dots & progress rings (4x4 at rows 2..=5, matching git commit nodes)
        '●' | '⏺' => [0x00, 0x00, 0x60, 0xF0, 0xF0, 0x60, 0x00, 0x00],
        '○' | '◯' => [0x00, 0x00, 0x60, 0x90, 0x90, 0x60, 0x00, 0x00],
        '◉' | '◎' => [0x00, 0x60, 0x90, 0xB0, 0x90, 0x60, 0x00, 0x00],
        '◌' => [0x00, 0x00, 0x40, 0x10, 0x80, 0x20, 0x00, 0x00],
        '◍' => [0x00, 0x00, 0x60, 0xF0, 0x90, 0x60, 0x00, 0x00],
        '◐' => [0x00, 0x00, 0x60, 0xD0, 0xD0, 0x60, 0x00, 0x00],
        '◑' => [0x00, 0x00, 0x60, 0xB0, 0xB0, 0x60, 0x00, 0x00],
        '◒' => [0x00, 0x00, 0x60, 0x90, 0xF0, 0x60, 0x00, 0x00],
        '◓' => [0x00, 0x00, 0x60, 0xF0, 0x90, 0x60, 0x00, 0x00],
        '◔' => [0x00, 0x00, 0x60, 0xB0, 0x90, 0x60, 0x00, 0x00],
        '◕' => [0x00, 0x00, 0x60, 0xB0, 0xF0, 0x60, 0x00, 0x00],
        '•' => [0x00, 0x00, 0x00, 0x60, 0x60, 0x00, 0x00, 0x00],
        '◦' => [0x00, 0x00, 0xE0, 0xA0, 0xE0, 0x00, 0x00, 0x00],

        // Squares, pause/stop & diamonds (strictly left-right symmetric in 4x8)
        '■' | '⏹' | '◼' => [0x00, 0x00, 0xF0, 0xF0, 0xF0, 0xF0, 0x00, 0x00],
        '□' | '◻' => [0x00, 0x00, 0xF0, 0x90, 0x90, 0xF0, 0x00, 0x00],
        '☐' => [0x00, 0xF0, 0x90, 0x90, 0x90, 0xF0, 0x00, 0x00],
        '☑' => [0x00, 0xF0, 0xB0, 0xB0, 0xD0, 0xF0, 0x00, 0x00],
        '☒' => [0x00, 0xF0, 0xD0, 0xB0, 0xD0, 0xF0, 0x00, 0x00],
        '▪' => [0x00, 0x00, 0xE0, 0xE0, 0xE0, 0x00, 0x00, 0x00],
        '▫' => [0x00, 0x00, 0xE0, 0xA0, 0xE0, 0x00, 0x00, 0x00],
        '⏸' => [0x00, 0x90, 0x90, 0x90, 0x90, 0x90, 0x00, 0x00],
        '◆' => [0x00, 0x40, 0xE0, 0xE0, 0x40, 0x00, 0x00, 0x00],
        '◇' | '◊' => [0x00, 0x40, 0xA0, 0xA0, 0x40, 0x00, 0x00, 0x00],
        '◈' => [0x00, 0x40, 0xA0, 0xE0, 0xA0, 0x40, 0x00, 0x00],

        // Triangles & pointers
        '▶' | '▸' | '⏵' | '►' => [0x00, 0x80, 0xC0, 0xE0, 0xC0, 0x80, 0x00, 0x00],
        '▷' | '▹' | '▻' => [0x00, 0x80, 0xC0, 0xA0, 0xC0, 0x80, 0x00, 0x00],
        '◀' | '◂' | '⏴' | '◄' => [0x00, 0x20, 0x60, 0xE0, 0x60, 0x20, 0x00, 0x00],
        '◁' | '◃' | '◅' => [0x00, 0x20, 0x60, 0xA0, 0x60, 0x20, 0x00, 0x00],
        '▼' | '▾' | '⏷' => [0x00, 0x00, 0x00, 0xE0, 0x40, 0x00, 0x00, 0x00],
        '▽' | '▿' => [0x00, 0x00, 0xE0, 0xA0, 0x40, 0x00, 0x00, 0x00],
        '▲' | '▴' | '⏶' => [0x00, 0x00, 0x40, 0xE0, 0x00, 0x00, 0x00, 0x00],
        '△' | '▵' => [0x00, 0x00, 0x40, 0xA0, 0xE0, 0x00, 0x00, 0x00],
        '◢' => [0x00, 0x00, 0x10, 0x30, 0x70, 0xF0, 0x00, 0x00],
        '◣' => [0x00, 0x00, 0x80, 0xC0, 0xE0, 0xF0, 0x00, 0x00],
        '◤' => [0x00, 0x00, 0xF0, 0xE0, 0xC0, 0x80, 0x00, 0x00],
        '◥' => [0x00, 0x00, 0xF0, 0x70, 0x30, 0x10, 0x00, 0x00],

        // Stars & thinking spinners (symmetric in 4x8)
        '★' => [0x00, 0x40, 0xE0, 0x40, 0xA0, 0x00, 0x00, 0x00],
        '☆' => [0x00, 0x40, 0xE0, 0xA0, 0xA0, 0x00, 0x00, 0x00],
        '✦' | '✧' | '✢' => [0x00, 0x40, 0x40, 0xE0, 0x40, 0x40, 0x00, 0x00],
        '✶' | '✳' | '✽' | '✻' | '✺' | '✱' | '✲' | '✴' | '✵' | '✸' | '✹' => {
            [0x00, 0xA0, 0x40, 0xE0, 0x40, 0xA0, 0x00, 0x00]
        }

        // Check / cross
        '✓' | '✔' => [0x00, 0x10, 0x20, 0xA0, 0x40, 0x00, 0x00, 0x00],
        '✗' | '✘' | '✕' | '✖' => [0x00, 0x90, 0x60, 0x60, 0x90, 0x00, 0x00, 0x00],

        // Arrows (cardinal, diagonal, double, dashed, curved)
        '→' | '➜' | '➔' | '➤' => [0x00, 0x40, 0x20, 0xF0, 0x20, 0x40, 0x00, 0x00],
        '←' => [0x00, 0x20, 0x40, 0xF0, 0x40, 0x20, 0x00, 0x00],
        '↑' => [0x00, 0x40, 0xE0, 0x40, 0x40, 0x40, 0x00, 0x00],
        '↓' => [0x00, 0x40, 0x40, 0x40, 0xE0, 0x40, 0x00, 0x00],
        '↖' => [0x00, 0xE0, 0xC0, 0xA0, 0x10, 0x00, 0x00, 0x00],
        '↗' => [0x00, 0x70, 0x30, 0x50, 0x80, 0x00, 0x00, 0x00],
        '↘' => [0x00, 0x80, 0x50, 0x30, 0x70, 0x00, 0x00, 0x00],
        '↙' => [0x00, 0x10, 0xA0, 0xC0, 0xE0, 0x00, 0x00, 0x00],
        '⇒' => [0x00, 0x20, 0xE0, 0x10, 0xE0, 0x20, 0x00, 0x00],
        '⇐' => [0x00, 0x40, 0x70, 0x80, 0x70, 0x40, 0x00, 0x00],
        '⇑' => [0x00, 0x40, 0xE0, 0xA0, 0xA0, 0xA0, 0x00, 0x00],
        '⇓' => [0x00, 0xA0, 0xA0, 0xA0, 0xE0, 0x40, 0x00, 0x00],
        '⇔' => [0x00, 0x00, 0x60, 0x90, 0x60, 0x00, 0x00, 0x00],
        '⇕' => [0x40, 0xE0, 0xA0, 0xA0, 0xA0, 0xE0, 0x40, 0x00],
        '⇡' => [0x40, 0xE0, 0x40, 0x00, 0x40, 0x00, 0x00, 0x00],
        '⇣' => [0x40, 0x00, 0x40, 0xE0, 0x40, 0x00, 0x00, 0x00],
        '⇢' => [0x00, 0x40, 0x20, 0xB0, 0x20, 0x40, 0x00, 0x00],
        '⇠' => [0x00, 0x20, 0x40, 0xD0, 0x40, 0x20, 0x00, 0x00],
        '↔' => [0x00, 0x00, 0x60, 0xF0, 0x60, 0x00, 0x00, 0x00],
        '↕' => [0x40, 0xE0, 0x40, 0x40, 0x40, 0xE0, 0x40, 0x00],
        '↳' | '↪' => [0x00, 0x80, 0x80, 0xA0, 0xF0, 0x20, 0x00, 0x00],
        '↲' | '↩' | '↵' | '⏎' => [0x00, 0x10, 0x10, 0x50, 0xF0, 0x40, 0x00, 0x00],
        '↰' => [0x00, 0x40, 0xF0, 0x50, 0x10, 0x10, 0x00, 0x00],
        '↱' => [0x00, 0x20, 0xF0, 0xA0, 0x80, 0x80, 0x00, 0x00],
        '↴' => [0x00, 0xE0, 0x20, 0x20, 0x70, 0x20, 0x00, 0x00],
        '↺' => [0x00, 0x60, 0xD0, 0x90, 0x10, 0x60, 0x00, 0x00],
        '↻' => [0x00, 0x60, 0xB0, 0x90, 0x80, 0x60, 0x00, 0x00],
        _ => return None,
    };
    Some(rows)
}

/// Symbols and Nerd Font icons for prompts and the interfaces of terminal programs. Some are 5 px
/// wide: with the 8 px font, the last column shows if a blank follows.
fn extra_symbol(ch: char) -> Option<[u8; 8]> {
    let rows = match ch {
        // Prompts & chevrons (incl. Nerd Font Codicon & FAE prompt chevrons)
        '❯' | '\u{EAB6}' => [0x00, 0x80, 0x40, 0x20, 0x40, 0x80, 0x00, 0x00],
        '›' => [0x00, 0x80, 0x40, 0x20, 0x40, 0x80, 0x00, 0x00],
        '❮' | '\u{EAB5}' => [0x00, 0x20, 0x40, 0x80, 0x40, 0x20, 0x00, 0x00],
        '‹' => [0x00, 0x20, 0x40, 0x80, 0x40, 0x20, 0x00, 0x00],
        '\u{E285}' => [0x00, 0xC0, 0x60, 0x30, 0x60, 0xC0, 0x00, 0x00], //  bold prompt
        '\u{EAB4}' => [0x00, 0x00, 0x88, 0x50, 0x20, 0x00, 0x00, 0x00], //  chevron_down
        '\u{EAB7}' => [0x00, 0x00, 0x20, 0x50, 0x88, 0x00, 0x00, 0x00], //  chevron_up

        // Codicon prompt arrows
        '\u{EA9C}' => [0x00, 0x40, 0x20, 0xF0, 0x20, 0x40, 0x00, 0x00], //  cod-arrow_right
        '\u{EA9B}' => [0x00, 0x20, 0x40, 0xF0, 0x40, 0x20, 0x00, 0x00], //  cod-arrow_left
        '\u{EAA1}' => [0x00, 0x20, 0x70, 0xA8, 0x20, 0x20, 0x00, 0x00], //  cod-arrow_up
        '\u{EA9A}' => [0x00, 0x20, 0x20, 0xA8, 0x70, 0x20, 0x00, 0x00], //  cod-arrow_down

        // Logic / tree tacks
        '⊢' => [0x00, 0x80, 0x80, 0xF0, 0x80, 0x80, 0x00, 0x00],
        '⊣' => [0x00, 0x10, 0x10, 0xF0, 0x10, 0x10, 0x00, 0x00],
        '⊤' => [0x00, 0xF8, 0x20, 0x20, 0x20, 0x20, 0x00, 0x00],

        // Punctuation & macOS/CLI keycaps
        '‖' => [0xA0, 0xA0, 0xA0, 0xA0, 0xA0, 0xA0, 0xA0, 0x00],
        '⌘' => [0x00, 0x50, 0xF8, 0x50, 0xF8, 0x50, 0x00, 0x00],
        '⌥' => [0x00, 0xC8, 0x20, 0x10, 0x18, 0x00, 0x00, 0x00],
        '⇧' => [0x00, 0x20, 0x50, 0x88, 0x50, 0x70, 0x00, 0x00],
        '⇥' => [0x00, 0x28, 0x18, 0xF8, 0x18, 0x28, 0x00, 0x00],
        '⌃' => [0x00, 0x20, 0x50, 0x88, 0x00, 0x00, 0x00, 0x00],
        '⌫' => [0x00, 0x78, 0xC8, 0xA8, 0xC8, 0x78, 0x00, 0x00],
        '⎋' => [0x00, 0x88, 0x50, 0x20, 0x50, 0x88, 0x00, 0x00],
        '⚡' => [0x00, 0x10, 0x30, 0xF8, 0x60, 0x40, 0x00, 0x00],
        '⚠' => [0x00, 0x20, 0x70, 0x50, 0xF8, 0xD8, 0x00, 0x00],
        'ℹ' => [0x00, 0x40, 0x00, 0xC0, 0x40, 0xE0, 0x00, 0x00],

        // Math / git status
        '≡' => [0x00, 0xF8, 0x00, 0xF8, 0x00, 0xF8, 0x00, 0x00],

        // Powerline & Nerd Font prompt icons (git, GitHub, folder, home, timer, calendar, shell, OS)
        '\u{E0A0}' | '\u{F126}' | '\u{F418}' | '\u{E725}' | '\u{F062C}' => {
            [0x00, 0x88, 0x88, 0xF0, 0x80, 0x80, 0x00, 0x00] //   git branch
        }
        '\u{F408}' | '\u{F09B}' | '\u{F113}' | '\u{E709}' => {
            [0x00, 0x88, 0xF8, 0xA8, 0xF8, 0x50, 0x00, 0x00] //  GitHub Octocat
        }
        '\u{F1D3}' | '\u{E702}' => {
            [0x00, 0x20, 0x70, 0xD8, 0x70, 0x20, 0x00, 0x00] //   git diamond
        }
        '\u{E0A1}' => [0x00, 0x80, 0x80, 0xE8, 0x28, 0x38, 0x00, 0x00], //  LN
        '\u{E0A2}' | '\u{F023}' | '\u{F456}' | '\u{F033E}' => {
            [0x00, 0x70, 0x88, 0xF8, 0xF8, 0xF8, 0x00, 0x00] //  padlock
        }
        '\u{E0A3}' => [0x00, 0x70, 0x80, 0x80, 0x80, 0x70, 0x00, 0x00], //  CN
        '\u{E5FA}'..='\u{E5FF}' | '\u{F07B}' | '\u{F07C}' | '\u{F114}' | '\u{F115}' | '\u{EA83}' | '\u{F413}' | '\u{F024B}' | '\u{F0770}' => {
            [0x00, 0xE0, 0xF8, 0x88, 0x88, 0xF8, 0x00, 0x00] //   folder
        }
        '\u{F015}' | '\u{F46D}' | '\u{F02DC}' => {
            [0x00, 0x20, 0x70, 0xF8, 0xA8, 0xA8, 0x00, 0x00] // home
        }
        '\u{EBA2}' | '\u{23F1}' => {
            [0x20, 0x70, 0xA8, 0xB8, 0x88, 0x70, 0x00, 0x00] //  stopwatch / watch
        }
        '\u{F017}' | '\u{F43A}' | '\u{F251}'..='\u{F254}' | '\u{F051F}' | '\u{F0954}' | '\u{23F3}' => [0x00, 0x70, 0xA8, 0xB8, 0x88, 0x70, 0x00, 0x00], // clock
        '\u{F073}' | '\u{F133}' | '\u{F455}' | '\u{EAB0}' | '\u{F00ED}' => {
            [0x50, 0xF8, 0x88, 0xA8, 0x88, 0xF8, 0x00, 0x00] //  calendar
        }
        '\u{F120}' | '\u{E795}' | '\u{EA85}' | '\u{F489}' => {
            [0x00, 0x80, 0x40, 0x20, 0x40, 0x98, 0x00, 0x00] //  >_ terminal/shell
        }
        '\u{F179}' => [0x00, 0x30, 0x78, 0xF8, 0xF8, 0x68, 0x00, 0x00], // Apple
        '\u{F17C}' => [0x00, 0x70, 0xA8, 0x70, 0xF8, 0xD8, 0x00, 0x00], // Linux
        '\u{F313}' => [0x00, 0x50, 0xF8, 0x50, 0xF8, 0x50, 0x00, 0x00], //  NixOS
        '\u{F00C}' | '\u{F42E}' => [0x00, 0x08, 0x10, 0xA0, 0x40, 0x00, 0x00, 0x00], // check
        '\u{F00D}' | '\u{F467}' => [0x00, 0x88, 0x50, 0x20, 0x50, 0x88, 0x00, 0x00], // cross
        '\u{F0E7}' => [0x00, 0x10, 0x30, 0xF8, 0x60, 0x40, 0x00, 0x00], // lightning
        '\u{F013}' => [0x00, 0x50, 0xF8, 0xA8, 0xF8, 0x50, 0x00, 0x00], // gear
        _ => return None,
    };
    Some(rows)
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use pico_rex_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        font_data_is_complete,
        text_keeps_to_its_cells,
        only_draws_what_the_font_lacks,
        terminal_symbols_take_one_cell,
    ];

    fn chars(range: core::ops::RangeInclusive<u32>) -> impl Iterator<Item = char> {
        range.filter_map(char::from_u32)
    }

    fn font_data_is_complete() {
        for size in FontSize::ALL {
            let count = chars(0..=0x2_FFFF).filter(|&ch| font_glyph(ch, size).is_some()).count();
            let px = size.line_h();
            assert_eq!(size.glyphs_at() + count * (px * px).div_ceil(8), size.data().len());
            assert_eq!(font_glyph('\u{10FFFF}', size), None);
        }
        assert_eq!(
            glyph('a', false, FontSize::Px8).rows,
            [0, 0, 0, 0x6000, 0xA000, 0xA000, 0x6000, 0, 0, 0]
        );
        assert_eq!(
            glyph('a', false, FontSize::Px10).rows,
            [0, 0, 0, 0, 0x6000, 0x1000, 0x7000, 0x9000, 0x7000, 0]
        );
    }

    fn text_keeps_to_its_cells() {
        for size in FontSize::ALL {
            for ch in chars(0x21..=0x7E).chain("àéîõüçßñ£«»°±·×–⠋⣿".chars()) {
                assert_eq!(char_width(ch), 1, "{ch:?}");
                let (font, is_full_width) = font_glyph(ch, size).unwrap();
                assert!(!is_full_width, "{ch:?}");
                assert_eq!(glyph(ch, false, size), CharGlyph { rows: font, spread: None }, "{ch:?}");
                assert_ne!(font, [0; MAX_LINE_H], "{ch:?}");
            }
            for ch in "中文，。「」あ한！".chars() {
                assert_eq!(char_width(ch), 2, "{ch:?}");
                let (font, is_full_width) = font_glyph(ch, size).unwrap();
                assert!(is_full_width, "{ch:?}");
                assert_eq!(glyph(ch, true, size), CharGlyph { rows: font, spread: None }, "{ch:?}");
            }
            assert_eq!(glyph('\u{378}', false, size).rows, missing_glyph(false, size));
        }
        assert_eq!(FontSize::Px8.text_w("a中\u{200B}e\u{301}"), 16);
        assert_eq!(FontSize::Px10.text_w("↑↓:"), 25);
    }

    fn only_draws_what_the_font_lacks() {
        for ch in chars(0..=0x1_FFFF) {
            let fits = |size| font_glyph(ch, size).is_some() && !is_too_wide(ch, size);
            assert!(!fits(FontSize::Px8) || symbol_4x8(ch).is_none(), "{ch:?}");
            assert!(!fits(FontSize::Px10) || symbol_5x10(ch).is_none(), "{ch:?}");
            for size in FontSize::ALL {
                if let Some(drawn) = drawn_glyph(ch, size) {
                    assert_ne!(drawn, [0; MAX_LINE_H], "U+{:04X}", ch as u32);
                    assert_eq!(left_half(ch, drawn, size), None, "U+{:04X}", ch as u32);
                    assert!(!FontSize::ALL.into_iter().all(fits), "{ch:?} U+{:04X}", ch as u32);
                }
            }
        }
    }

    fn terminal_symbols_take_one_cell() {
        for size in FontSize::ALL {
            let cell = !(0xFFFF >> size.cell_w());
            for ch in "π❯✓✦⏵⎾⎿⏋⎺⎻⎸⌈⌋⎛⎜⎡⎧❘❙❚￨🬀🬻🭼🭿🮠🮮🮯⏺⏹✧✶✳✽✔✗✘\
                \u{E0B0}\u{E0B1}\u{E0B6}\u{E0C0}\u{E0D4}\u{E0D7}\u{F5D0}\u{F5EE}\u{F60D}\
                \u{E0A0}\u{E0A2}\u{E285}\u{E5FF}\u{E725}\u{EA9C}\u{F07B}\u{F120}\u{F179}\u{F313}"
                .chars()
            {
                assert_eq!(char_width(ch), 1, "{ch:?}");
                assert_ne!(glyph(ch, false, size).rows, missing_glyph(false, size), "{ch:?}");
            }
            // All that the font has too wide.
            let mut count = 0;
            for ch in chars(0..=0x2_FFFF).filter(|&ch| is_too_wide(ch, size)) {
                let g = glyph(ch, false, size);
                let (font, _) = font_glyph(ch, size).unwrap();
                assert!(g.rows.iter().any(|row| row & cell != 0) || font == [0; MAX_LINE_H], "{ch:?}");
                assert_eq!(g.spread, Some(font), "{ch:?}");
                assert_eq!(ui_glyph(ch, size), CharGlyph { rows: font, spread: None }, "{ch:?}");
                assert_eq!(size.char_w(ch), size.line_h(), "{ch:?}");
                count += 1;
            }
            assert!(count > 400, "{count}");
            for ch in "①©½℃".chars().filter(|&ch| font_glyph(ch, size).is_some()) {
                assert_eq!(glyph(ch, false, size).rows, missing_glyph(false, size), "{ch:?}");
            }
            // Box drawing meets itself, whether it is drawn in full or not.
            for ch in "│║┃┤╣┐╗╮╯".chars() {
                let g = glyph(ch, false, size);
                assert_eq!(g.rows, g.spread.unwrap().map(|row| row & cell), "{ch:?}");
            }
            // Lines and blocks go on in the next cell.
            let lines = size.line_h();
            let rows = |ch| glyph(ch, false, size).rows;
            assert!(rows('█')[..lines].iter().all(|&row| row == cell));
            let [left, right] = ['▌', '▐'].map(rows);
            assert!(left[..lines].iter().all(|row| row & 0x8000 != 0));
            assert!(right[..lines].iter().all(|row| row & 0x8000 == 0 && *row != 0));
            let [line, bar, cross] = ['─', '│', '┼'].map(rows);
            assert_eq!(line.iter().filter(|&&row| row == cell).count(), 1);
            assert!(bar[..lines].iter().all(|&row| row != 0 && row == bar[0]));
            for y in 0..lines {
                assert_eq!(cross[y], line[y] | bar[y]);
            }
        }
    }
}
