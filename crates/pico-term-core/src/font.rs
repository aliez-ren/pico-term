//! The two sizes of the monospaced Fusion Pixel Font.
//!
//! Every character takes one or two cells of a strict grid, as many as the terminal says:
//! - 8 px: `4x8` cells, `8x8` for CJK, an `80x39` terminal
//! - 10 px: `5x10` cells, `10x10` for CJK, a `64x31` terminal
//!
//! `scripts/build-fonts.py` makes the font data and describes its format. The font has box
//! drawing, blocks, arrows and other symbols only two cells wide, but programs give them one in a
//! terminal. There a symbol is one that is drawn here, as is what the font does not have. Without
//! one it is the font's glyph if a blank follows (see [`CharGlyph::spread`]), and a box otherwise.
//! Box drawing is the middle of the font's glyph. Outside of a terminal, [`ui_glyph`] is as wide as
//! the font has it.
//!
//! All that connects to other cells has the same middle, [`FontSize::middle`]: lines are in the
//! first column of `▐` and the first row of `▄`. So a scroll bar covers the border that it is on,
//! and box drawing, blocks, git graphs and trees fit together.

mod drawn;
pub mod marks;
#[cfg(feature = "selftest")]
pub mod tests;

use pico_term_vt::char_width;
use pico_term_vt::num::{to_u8, to_u16};

use crate::renderer::SCREEN_W;

use drawn::drawn_glyph;
use marks::marked_glyph;

/// Height of a line in the larger size.
pub const MAX_LINE_H: usize = 10;

/// Which size of the font is in use, and with it the grid of the terminal. `F` on the homepage
/// switches it, and `CONFIG.JSN` keeps it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FontSize {
    Px8,
    #[default]
    Px10,
}

impl FontSize {
    /// What the configuration calls it.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Px8 => "8px",
            Self::Px10 => "10px",
        }
    }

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

    /// Column and row of the lines through a cell, where its right and lower halves start.
    const fn middle(self) -> (usize, usize) {
        (self.cell_w() / 2, self.line_h() / 2)
    }

    /// Cells that the character takes outside of a terminal: as many as the font says.
    #[must_use]
    pub fn char_cells(self, ch: char) -> usize {
        if is_too_wide(ch, self) { 2 } else { char_width(ch) }
    }

    /// Cells that the text takes outside of a terminal.
    #[must_use]
    pub fn text_cells(self, text: &str) -> usize {
        text.chars().map(|ch| self.char_cells(ch)).sum()
    }

    /// Lines on the screen, with the status bar.
    #[must_use]
    pub const fn screen_rows(self) -> usize {
        SCREEN_W / self.line_h()
    }

    /// Columns of the terminal.
    #[must_use]
    pub const fn cols(self) -> u16 {
        to_u16(SCREEN_W / self.cell_w())
    }

    /// Rows of the terminal: all but the status bar.
    #[must_use]
    pub const fn rows(self) -> u16 {
        to_u16(self.screen_rows()) - 1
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
            Self::Px8 => &FONT_8,
            Self::Px10 => &FONT_10,
        }
    }
}

// See `ASSETS` in the firmware's memory.x.
#[expect(unsafe_code, reason = "the linker has to put it there")]
#[unsafe(link_section = ".assets")]
static FONT_8: [u8; include_bytes!("../assets/fusion_8px.bin").len()] =
    *include_bytes!("../assets/fusion_8px.bin");
#[expect(unsafe_code, reason = "the linker has to put it there")]
#[unsafe(link_section = ".assets")]
static FONT_10: [u8; include_bytes!("../assets/fusion_10px.bin").len()] =
    *include_bytes!("../assets/fusion_10px.bin");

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
    /// glyph if that is wider than the terminal gives it and we have none for one cell, or one of
    /// our icons of two cells.
    pub spread: Option<Glyph>,
}

/// What [`glyph`] has for printable ASCII, without copying it.
#[must_use]
pub fn ascii_glyph(ch: char, size: FontSize) -> Option<&'static Glyph> {
    ASCII_GLYPHS[size as usize].get((ch as usize).wrapping_sub(ASCII_FIRST))
}

/// The character for a terminal, which gives it two cells if it `is_wide`, and one otherwise.
#[must_use]
pub fn glyph(ch: char, is_wide: bool, size: FontSize) -> CharGlyph {
    if let Some(&rows) = ascii_glyph(ch, size) {
        return CharGlyph { rows, spread: None };
    }
    let font = font_glyph(ch, size);
    if let Some((rows, is_full_width)) = font
        && (is_wide || !is_full_width)
    {
        return CharGlyph { rows, spread: None };
    }
    if font.is_none()
        && !is_wide
        && let Some(rows) = marked_glyph(ch, size)
    {
        return CharGlyph { rows, spread: None };
    }
    // Borders are common, and `drawn_glyph` looks through all of its symbols first.
    let drawn =
        font.and_then(|(full, _)| box_drawing(ch, full, size)).or_else(|| drawn_glyph(ch, size));
    let rows = drawn.unwrap_or_else(|| missing_glyph(is_wide, size));
    let spread = match font {
        // The blanks between blocks are part of what they draw, such as a logo or a progress bar.
        _ if is_block_element(ch) => None,
        // A symbol looks the same whatever follows, as in other terminals.
        Some((full, _)) => drawn.is_none().then_some(full),
        None => (!is_wide && rows.iter().any(|row| row << size.cell_w() != 0)).then_some(rows),
    };
    CharGlyph { rows, spread }
}

/// The character for text outside of a terminal, `FontSize::char_cells` wide.
#[must_use]
pub fn ui_glyph(ch: char, size: FontSize) -> CharGlyph {
    match font_glyph(ch, size) {
        Some((rows, _)) => CharGlyph { rows, spread: None },
        None => glyph(ch, char_width(ch) == 2, size),
    }
}

#[cfg(feature = "selftest")]
pub(crate) fn has_glyph(ch: char, size: FontSize) -> bool {
    font_glyph(ch, size).is_some()
}

/// Whether the font has the character in two cells only, while it takes one in a terminal.
fn is_too_wide(ch: char, size: FontSize) -> bool {
    char_width(ch) == 1 && font_glyph(ch, size).is_some_and(|(_, is_full_width)| is_full_width)
}

const fn is_block_element(ch: char) -> bool {
    matches!(ch, '\u{2580}'..='\u{259F}')
}

/// Box drawing and shades for one cell: the columns of the font's glyph that have its vertical line
/// in the middle. Corners curve alike on both sides.
fn box_drawing(ch: char, full: Glyph, size: FontSize) -> Option<Glyph> {
    let is_box = matches!(ch, '\u{2500}'..='\u{2570}' | '\u{2574}'..='\u{257F}' | '░' | '▒' | '▓');
    // The font has the line in the last column of the left half.
    let left = size.cell_w() - 1 - size.middle().0;
    is_box.then(|| full.map(|row| row << left & !(0xFFFF >> size.cell_w())))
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
        match font_glyph(to_u8(ASCII_FIRST + i) as char, size) {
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
