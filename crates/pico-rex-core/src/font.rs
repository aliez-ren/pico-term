//! Zero-copy `#![no_std]` compile-time selectable bitmap font engine:
//! - Default (`font-chill7`): Warren2060 **ChillBitmap 7px** (`13,507` BMP glyphs, `4x8` grid,
//!   strict **8 px** line height -> `80x39` terminal on 320x320, ~145 KiB Flash).
//! - Optional (`font-boutique9`): scott0107000 **BoutiqueBitmap 9x9** (`13,037` BMP glyphs, `5x10`
//!   grid, strict **10 px** line height -> `64x31` terminal on 320x320, ~293 KiB Flash).
//!
//! Both fonts share the same two-pass proportional line-fitting renderer (with per-font metrics)
//! so `CELL_W * TERM_COLS == 320` fills the display edge-to-edge while right-aligned TUI labels
//! and wide ASCII runs never clip past `320 px`.

// Glyphs that look the same stay on lines of their own, in the order of their code points.
#![allow(clippy::match_same_arms)]

#[cfg(feature = "font-boutique9")]
pub const FONT_NAME: &str = "BoutiqueBitmap 9x9";
#[cfg(not(feature = "font-boutique9"))]
pub const FONT_NAME: &str = "ChillBitmap 7px";

#[cfg(feature = "font-boutique9")]
pub const FONT_LINE_H: usize = 10;
#[cfg(not(feature = "font-boutique9"))]
pub const FONT_LINE_H: usize = 8;

#[cfg(feature = "font-boutique9")]
pub const FONT_CELL_W: usize = 5;
#[cfg(not(feature = "font-boutique9"))]
pub const FONT_CELL_W: usize = 4;

#[cfg(feature = "font-boutique9")]
pub const FONT_TERM_COLS: u16 = 64;
#[cfg(not(feature = "font-boutique9"))]
pub const FONT_TERM_COLS: u16 = 80;

#[cfg(feature = "font-boutique9")]
pub const FONT_SPACE_ADV: u8 = 4;
#[cfg(not(feature = "font-boutique9"))]
pub const FONT_SPACE_ADV: u8 = 3;

/// Minimum single-space advance allowed when compressing an overflowing text segment.
pub const FONT_MIN_SPACE_ADV: u8 = 2;

/// Minimum glyph advance eligible for 1px blank-margin kerning when a segment still overflows.
#[cfg(feature = "font-boutique9")]
pub const FONT_KERN_MIN_ADV: u8 = 5;
#[cfg(not(feature = "font-boutique9"))]
pub const FONT_KERN_MIN_ADV: u8 = 4;

#[cfg(feature = "font-boutique9")]
pub const FONT_WIDE_W: u8 = 10;
#[cfg(not(feature = "font-boutique9"))]
pub const FONT_WIDE_W: u8 = 8;

#[cfg(feature = "font-boutique9")]
const ATLAS: &[u8] = include_bytes!("../assets/boutique_9x9.bin");
#[cfg(not(feature = "font-boutique9"))]
const ATLAS: &[u8] = include_bytes!("../assets/chillbitmap_7px.bin");

#[derive(Debug, Clone, Copy)]
pub struct Glyph {
    /// Pixel advance width (`1..=FONT_WIDE_W`).
    pub advance: u8,
    /// `FONT_LINE_H` monochrome scanlines (MSB bit 15 = leftmost col 0).
    pub rows: [u16; FONT_LINE_H],
}

#[cfg(not(feature = "font-boutique9"))]
const FALLBACK_GLYPH: Glyph = Glyph {
    advance: 4,
    rows: [
        0x0000, 0xE000, 0xA000, 0xA000, 0xA000, 0xE000, 0x0000, 0x0000,
    ],
};

#[cfg(feature = "font-boutique9")]
const FALLBACK_GLYPH: Glyph = Glyph {
    advance: 5,
    rows: [
        0x0000, 0xF000, 0x9000, 0x9000, 0x9000, 0x9000, 0x9000, 0xF000, 0x0000, 0x0000,
    ],
};

const GLYPH_COUNT: usize =
    u32::from_le_bytes([ATLAS[8], ATLAS[9], ATLAS[10], ATLAS[11]]) as usize;
const ATLAS_CODEPOINTS: usize = 12;
const ATLAS_ADVANCES: usize = ATLAS_CODEPOINTS + GLYPH_COUNT * 2;
const ATLAS_BITMAPS: usize = ATLAS_ADVANCES + GLYPH_COUNT;

const fn atlas_codepoint(index: usize) -> u16 {
    let p = ATLAS_CODEPOINTS + index * 2;
    u16::from_le_bytes([ATLAS[p], ATLAS[p + 1]])
}

const fn atlas_glyph(index: usize) -> Glyph {
    let mut rows = [0u16; FONT_LINE_H];
    let mut r = 0;
    while r < FONT_LINE_H {
        #[cfg(not(feature = "font-boutique9"))]
        {
            rows[r] = (ATLAS[ATLAS_BITMAPS + index * FONT_LINE_H + r] as u16) << 8;
        }
        #[cfg(feature = "font-boutique9")]
        {
            let p = ATLAS_BITMAPS + (index * FONT_LINE_H + r) * 2;
            rows[r] = u16::from_le_bytes([ATLAS[p], ATLAS[p + 1]]);
        }
        r += 1;
    }
    Glyph {
        advance: ATLAS[ATLAS_ADVANCES + index],
        rows,
    }
}

const SPACE_GLYPH: Glyph = Glyph {
    advance: FONT_SPACE_ADV,
    rows: [0; FONT_LINE_H],
};

/// Index of the first atlas glyph in each 256-codepoint block (the atlas is sorted).
static ATLAS_BLOCKS: [u16; 257] = {
    let mut starts = [0u16; 257];
    let mut i = 0;
    let mut block = 0;
    while block <= 256 {
        while i < GLYPH_COUNT && (atlas_codepoint(i) >> 8) < block as u16 {
            i += 1;
        }
        starts[block] = i as u16;
        block += 1;
    }
    starts
};

const ASCII_FIRST: usize = 0x20;

/// Printable ASCII, which makes up most terminal output, ready to use without a search.
static ASCII_GLYPHS: [Glyph; 0x7F - ASCII_FIRST] = {
    let mut glyphs = [FALLBACK_GLYPH; 0x7F - ASCII_FIRST];
    let mut i = 0;
    while i < GLYPH_COUNT && atlas_codepoint(i) < 0x7F {
        let cp = atlas_codepoint(i) as usize;
        if cp > ASCII_FIRST {
            glyphs[cp - ASCII_FIRST] = atlas_glyph(i);
        }
        i += 1;
    }
    glyphs[0] = SPACE_GLYPH;
    glyphs
};

#[inline]
fn ascii_glyph(ch: char) -> Option<&'static Glyph> {
    ASCII_GLYPHS.get((ch as usize).wrapping_sub(ASCII_FIRST))
}

fn lookup_atlas(ch: char) -> Option<Glyph> {
    if ch == ' ' {
        return Some(SPACE_GLYPH);
    }
    let cp = ch as u32;
    if !(0x20..=0xFFFF).contains(&cp) {
        return None;
    }
    let target = cp as u16;
    let block = (cp >> 8) as usize;
    let mut lo = ATLAS_BLOCKS[block] as usize;
    let mut hi = ATLAS_BLOCKS[block + 1] as usize;
    while lo < hi {
        let mid = lo + ((hi - lo) >> 1);
        let mid_cp = atlas_codepoint(mid);
        match mid_cp.cmp(&target) {
            core::cmp::Ordering::Less => lo = mid + 1,
            core::cmp::Ordering::Greater => hi = mid,
            core::cmp::Ordering::Equal => return Some(atlas_glyph(mid)),
        }
    }
    None
}

#[cfg(not(feature = "font-boutique9"))]
#[inline]
fn lift_4x8_to_grid(rows: [u8; 8]) -> [u16; FONT_LINE_H] {
    [
        u16::from(rows[0]) << 8,
        u16::from(rows[1]) << 8,
        u16::from(rows[2]) << 8,
        u16::from(rows[3]) << 8,
        u16::from(rows[4]) << 8,
        u16::from(rows[5]) << 8,
        u16::from(rows[6]) << 8,
        u16::from(rows[7]) << 8,
    ]
}

/// Morphologically scales a 4x8 grid graphic to 5x10:
/// - Horizontal `(b3, b3&b2, b2, b1, b0)` centers the 1px vertical stem at col 2 of 5
///   while preserving 1px thickness, left/right edges, and continuous box junctions.
/// - Vertical `[r0, r0&r1, r1, r2, r3, r4, r4&r5, r5, r6, r7]` centers horizontal bars
///   at row 4, keeps `━` 2px thick (rows 4..=5), `▀`/`▄` exact 5/10 halves, and `⎿` at baseline row 7.
#[cfg(feature = "font-boutique9")]
#[inline]
fn lift_4x8_to_grid(rows: [u8; 8]) -> [u16; FONT_LINE_H] {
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

#[cfg(not(feature = "font-boutique9"))]
#[inline]
fn lift_symbol_8px(advance: u8, rows: [u8; 8]) -> Glyph {
    Glyph {
        advance,
        rows: [
            u16::from(rows[0]) << 8,
            u16::from(rows[1]) << 8,
            u16::from(rows[2]) << 8,
            u16::from(rows[3]) << 8,
            u16::from(rows[4]) << 8,
            u16::from(rows[5]) << 8,
            u16::from(rows[6]) << 8,
            u16::from(rows[7]) << 8,
        ],
    }
}

#[cfg(feature = "font-boutique9")]
#[inline]
fn lift_symbol_8px(advance: u8, rows: [u8; 8]) -> Glyph {
    Glyph {
        advance: advance.min(FONT_WIDE_W),
        rows: [
            0,
            u16::from(rows[0]) << 8,
            u16::from(rows[1]) << 8,
            u16::from(rows[2]) << 8,
            u16::from(rows[3]) << 8,
            u16::from(rows[4]) << 8,
            u16::from(rows[5]) << 8,
            u16::from(rows[6]) << 8,
            u16::from(rows[7]) << 8,
            0,
        ],
    }
}

/// Returns true for Powerline & Powerline Extra separator glyphs (`U+E0B0..=U+E0D7`).
#[inline]
#[must_use]
pub fn is_powerline_sep(ch: char) -> bool {
    matches!(
        ch as u32,
        0xE0B0..=0xE0C8 | 0xE0CA | 0xE0CC..=0xE0D2 | 0xE0D4 | 0xE0D6..=0xE0D7
    )
}

/// Returns true for grid-aligned graphic glyphs (Box Drawing, Block Elements, Braille,
/// Powerline & Powerline Extra separators `U+E0B0..=U+E0D7`, Git Branch Drawing symbols
/// `U+F5D0..=U+F60D` used by lazygit / vim-flog / Ghostty / Kitty, Miscellaneous Technical
/// box/line/dentistry/bracket/scan-line pieces such as `⎿`, Dingbat vertical bars, and
/// Legacy Computing block/box graphics) that must snap to the `FONT_CELL_W x FONT_LINE_H`
/// terminal grid so borders, git commit graphs, Powerline pills, trees, and charts align seamlessly.
#[inline]
#[must_use]
pub fn is_grid_graphic(ch: char) -> bool {
    let cp = ch as u32;
    if cp < 0x2308 {
        return false;
    }
    if is_powerline_sep(ch) {
        return true;
    }
    matches!(
        cp,
        0x2308..=0x2310
            | 0x2319
            | 0x231C..=0x2321
            | 0x239B..=0x23CC
            | 0x23D0
            | 0x23E4
            | 0x2500..=0x259F
            | 0x2758..=0x275A
            | 0x2800..=0x28FF
            | 0xF5D0..=0xF60D
            | 0xFFE8
            | 0x1FB00..=0x1FB3B
            | 0x1FB70..=0x1FB92
            | 0x1FB94..=0x1FBAF
    )
}

/// Procedural grid-aligned bitmaps for:
/// - Box Drawing (`U+2500..=U+257F`, 128 chars)
/// - Block Elements (`U+2580..=U+259F`, 32 chars)
/// - Braille Patterns (`U+2800..=U+28FF`, 256 chars)
/// - Powerline & Powerline Extra Separators (`U+E0B0..=U+E0D7`, exact native 4x8 & 5x10!)
/// - Git Branch Drawing (`U+F5D0..=U+F60D`, 62 chars for lazygit / vim-flog, exact native 4x8 & 5x10!)
/// - Extended Box/Line/Technical Drawing (`U+2308..=U+2310`, `U+2319`, `U+231C..=U+2321`,
///   `U+239B..=U+23CC` incl. `⎿`, `U+23D0`, `U+23E4`, `U+2758..=U+275A`, `U+FFE8`)
/// - Symbols for Legacy Computing (`U+1FB00..=U+1FB3B`, `U+1FB70..=U+1FB92`, `U+1FB94..=U+1FBAF`)
fn procedural_grid(ch: char) -> Option<Glyph> {
    let cp = ch as u32;
    #[cfg(feature = "font-boutique9")]
    if matches!(cp, 0x2800..=0x28FF) {
        return Some(Glyph {
            advance: FONT_CELL_W as u8,
            rows: render_braille_5x10((cp - 0x2800) as u8),
        });
    }
    #[cfg(feature = "font-boutique9")]
    if matches!(
        cp,
        0xE0B0..=0xE0C8 | 0xE0CA | 0xE0CC..=0xE0D2 | 0xE0D4 | 0xE0D6..=0xE0D7
    ) {
        return Some(Glyph {
            advance: FONT_CELL_W as u8,
            rows: render_powerline_5x10(cp),
        });
    }
    #[cfg(feature = "font-boutique9")]
    if matches!(cp, 0xF5D0..=0xF60D) {
        return Some(Glyph {
            advance: FONT_CELL_W as u8,
            rows: render_git_branch_5x10(cp),
        });
    }
    #[cfg(feature = "font-boutique9")]
    if matches!(cp, 0x256D..=0x2573) {
        // Exact 5x10 rounded corners & diagonals (center cx=2, cy=4)
        let rows: [u16; 10] = match cp {
            0x256D => [0, 0, 0, 0, 0x1800, 0x2000, 0x2000, 0x2000, 0x2000, 0x2000], // ╭
            0x256E => [0, 0, 0, 0, 0xC000, 0x2000, 0x2000, 0x2000, 0x2000, 0x2000], // ╮
            0x256F => [0x2000, 0x2000, 0x2000, 0x2000, 0xC000, 0, 0, 0, 0, 0],     // ╯
            0x2570 => [0x2000, 0x2000, 0x2000, 0x2000, 0x1800, 0, 0, 0, 0, 0],     // ╰
            0x2571 => [0x0800, 0x0800, 0x1000, 0x1000, 0x2000, 0x2000, 0x4000, 0x4000, 0x8000, 0x8000], // ╱
            0x2572 => [0x8000, 0x8000, 0x4000, 0x4000, 0x2000, 0x2000, 0x1000, 0x1000, 0x0800, 0x0800], // ╲
            0x2573 => [0x8800, 0x8800, 0x5000, 0x5000, 0x2000, 0x2000, 0x5000, 0x5000, 0x8800, 0x8800], // ╳
            _ => [0; 10],
        };
        return Some(Glyph {
            advance: FONT_CELL_W as u8,
            rows,
        });
    }
    let rows_4x8 = match cp {
        0x2580..=0x259F => render_block_element_4x8(cp),
        0x2800..=0x28FF => render_braille_4x8((cp - 0x2800) as u8),
        0x2500..=0x257F => render_box_drawing_4x8(cp),
        0xE0B0..=0xE0C8 | 0xE0CA | 0xE0CC..=0xE0D2 | 0xE0D4 | 0xE0D6..=0xE0D7 => {
            render_powerline_4x8(cp)
        }
        0xF5D0..=0xF60D => render_git_branch_4x8(cp),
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
    Some(Glyph {
        advance: FONT_CELL_W as u8,
        rows: lift_4x8_to_grid(rows_4x8),
    })
}

/// Renders all Powerline & Powerline Extra separators (`U+E0B0..=U+E0D7`) pixel-exact
/// for `5x10` (`font-boutique9`, cols 0..4 = bits 15..11 = `0xF800` full mask).
#[cfg(feature = "font-boutique9")]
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
/// for `4x8` (`font-chill7`, cols 0..3 = bits 7..4 = `0xF0` full mask).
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
/// (`font-boutique9`, center `cx = 2` = `0x2000`, `cy = 4`, full 5x5 commit circles).
#[cfg(feature = "font-boutique9")]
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
/// (`font-chill7`, center `cx = 1` = `0x40`, `cy = 3`, 4x4 commit circles).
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

/// Renders all 32 Unicode Block Elements (`U+2580..=U+259F`) pixel-exact for a 4x8 cell.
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
        0x2591 => r = [0x80, 0x00, 0x20, 0x00, 0x80, 0x00, 0x20, 0x00], // ░
        0x2592 => r = [0xA0, 0x50, 0xA0, 0x50, 0xA0, 0x50, 0xA0, 0x50], // ▒
        0x2593 => r = [0xF0, 0xD0, 0xF0, 0x70, 0xF0, 0xD0, 0xF0, 0x70], // ▓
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

/// Renders all 256 Unicode Braille Patterns (`U+2800..=U+28FF`) as an equidistant
/// 2x4 dot matrix in `5x10` (cols 1 & 3, rows 1, 3, 5, 7 -> uniform 2px x 2px pitch,
/// aligned to BoutiqueBitmap 9x9 cap-to-baseline rows `1..=7`).
#[cfg(feature = "font-boutique9")]
fn render_braille_5x10(bits: u8) -> [u16; 10] {
    // Left dot = col 1 (0x4000), right dot = col 3 (0x1000)
    let mut r = [0u16; 10];
    if (bits & 0x01) != 0 { r[1] |= 0x4000; }
    if (bits & 0x02) != 0 { r[3] |= 0x4000; }
    if (bits & 0x04) != 0 { r[5] |= 0x4000; }
    if (bits & 0x08) != 0 { r[1] |= 0x1000; }
    if (bits & 0x10) != 0 { r[3] |= 0x1000; }
    if (bits & 0x20) != 0 { r[5] |= 0x1000; }
    if (bits & 0x40) != 0 { r[7] |= 0x4000; }
    if (bits & 0x80) != 0 { r[7] |= 0x1000; }
    r
}

/// Renders all 256 Unicode Braille Patterns (`U+2800..=U+28FF`) as a 2x4 dot matrix in 4x8.
fn render_braille_4x8(bits: u8) -> [u8; 8] {
    // Left dot = col 0 (0x80), right dot = col 2 (0x20)
    let mut r = [0u8; 8];
    if (bits & 0x01) != 0 { r[0] |= 0x80; }
    if (bits & 0x02) != 0 { r[2] |= 0x80; }
    if (bits & 0x04) != 0 { r[4] |= 0x80; }
    if (bits & 0x08) != 0 { r[0] |= 0x20; }
    if (bits & 0x10) != 0 { r[2] |= 0x20; }
    if (bits & 0x20) != 0 { r[4] |= 0x20; }
    if (bits & 0x40) != 0 { r[6] |= 0x80; }
    if (bits & 0x80) != 0 { r[6] |= 0x20; }
    r
}

/// Renders Unicode Box Drawing (`U+2500..=U+257F`) seamlessly aligned to `4x8`
/// with center at `(cx = 1, cy = 3)`.
fn render_box_drawing_4x8(cp: u32) -> [u8; 8] {
    let mut r = [0u8; 8];

    match cp {
        0x256D => return [0x00, 0x00, 0x00, 0x30, 0x40, 0x40, 0x40, 0x40], // ╭
        0x256E => return [0x00, 0x00, 0x00, 0x80, 0x40, 0x40, 0x40, 0x40], // ╮
        0x256F => return [0x40, 0x40, 0x40, 0x80, 0x00, 0x00, 0x00, 0x00], // ╯
        0x2570 => return [0x40, 0x40, 0x40, 0x30, 0x00, 0x00, 0x00, 0x00], // ╰
        0x2571 => return [0x10, 0x10, 0x20, 0x20, 0x40, 0x40, 0x80, 0x80], // ╱
        0x2572 => return [0x80, 0x80, 0x40, 0x40, 0x20, 0x20, 0x10, 0x10], // ╲
        0x2573 => return [0x90, 0x90, 0x60, 0x60, 0x60, 0x60, 0x90, 0x90], // ╳
        0x2504 | 0x2508 | 0x254C => { r[3] = 0xD0; return r; }
        0x2505 | 0x2509 | 0x254D => { r[3] = 0xD0; r[4] = 0xD0; return r; }
        0x2506 | 0x250A | 0x254E => return [0x40, 0x40, 0x00, 0x40, 0x40, 0x00, 0x40, 0x40],
        0x2507 | 0x250B | 0x254F => return [0x60, 0x60, 0x00, 0x60, 0x60, 0x00, 0x60, 0x60],
        _ => {}
    }

    let (u, ri, d, l): (u8, u8, u8, u8) = match cp {
        0x2500 => (0, 1, 0, 1), // ─
        0x2501 => (0, 2, 0, 2), // ━
        0x2502 => (1, 0, 1, 0), // │
        0x2503 => (2, 0, 2, 0), // ┃
        0x250C => (0, 1, 1, 0), // ┌
        0x250D => (0, 2, 1, 0), // ┍
        0x250E => (0, 1, 2, 0), // ┎
        0x250F => (0, 2, 2, 0), // ┏
        0x2510 => (0, 0, 1, 1), // ┐
        0x2511 => (0, 0, 1, 2), // ┑
        0x2512 => (0, 0, 2, 1), // ┒
        0x2513 => (0, 0, 2, 2), // ┓
        0x2514 => (1, 1, 0, 0), // └
        0x2515 => (1, 2, 0, 0), // ┕
        0x2516 => (2, 1, 0, 0), // ┖
        0x2517 => (2, 2, 0, 0), // ┗
        0x2518 => (1, 0, 0, 1), // ┘
        0x2519 => (1, 0, 0, 2), // ┙
        0x251A => (2, 0, 0, 1), // ┚
        0x251B => (2, 0, 0, 2), // ┛
        0x251C => (1, 1, 1, 0), // ├
        0x251D => (1, 2, 1, 0), // ┝
        0x251E => (2, 1, 1, 0), // ┞
        0x251F => (1, 1, 2, 0), // ┟
        0x2520 => (2, 1, 2, 0), // ┠
        0x2521 => (2, 2, 1, 0), // ┡
        0x2522 => (1, 2, 2, 0), // ┢
        0x2523 => (2, 2, 2, 0), // ┣
        0x2524 => (1, 0, 1, 1), // ┤
        0x2525 => (1, 0, 1, 2), // ┥
        0x2526 => (2, 0, 1, 1), // ┦
        0x2527 => (1, 0, 2, 1), // ┧
        0x2528 => (2, 0, 2, 1), // ┨
        0x2529 => (2, 0, 1, 2), // ┩
        0x252A => (1, 0, 2, 2), // ┪
        0x252B => (2, 0, 2, 2), // ┫
        0x252C => (0, 1, 1, 1), // ┬
        0x252D => (0, 1, 1, 2), // ┭
        0x252E => (0, 2, 1, 1), // ┮
        0x252F => (0, 2, 1, 2), // ┯
        0x2530 => (0, 1, 2, 1), // ┰
        0x2531 => (0, 1, 2, 2), // ┱
        0x2532 => (0, 2, 2, 1), // ┲
        0x2533 => (0, 2, 2, 2), // ┳
        0x2534 => (1, 1, 0, 1), // ┴
        0x2535 => (1, 1, 0, 2), // ┵
        0x2536 => (1, 2, 0, 1), // ┶
        0x2537 => (1, 2, 0, 2), // ┷
        0x2538 => (2, 1, 0, 1), // ┸
        0x2539 => (2, 1, 0, 2), // ┹
        0x253A => (2, 2, 0, 1), // ┺
        0x253B => (2, 2, 0, 2), // ┻
        0x253C => (1, 1, 1, 1), // ┼
        0x253D => (1, 1, 1, 2), // ┽
        0x253E => (1, 2, 1, 1), // ┾
        0x253F => (1, 2, 1, 2), // ┿
        0x2540 => (2, 1, 1, 1), // ╀
        0x2541 => (1, 1, 2, 1), // ╁
        0x2542 => (2, 1, 2, 1), // ╂
        0x2543 => (2, 1, 1, 2), // ╃
        0x2544 => (2, 2, 1, 1), // ╄
        0x2545 => (1, 1, 2, 2), // ╅
        0x2546 => (1, 2, 2, 1), // ╆
        0x2547 => (2, 2, 1, 2), // ╇
        0x2548 => (1, 2, 2, 2), // ╈
        0x2549 => (2, 1, 2, 2), // ╉
        0x254A => (2, 2, 2, 1), // ╊
        0x254B => (2, 2, 2, 2), // ╋
        0x2550 => (0, 3, 0, 3), // ═
        0x2551 => (3, 0, 3, 0), // ║
        0x2552 => (0, 3, 1, 0), // ╒
        0x2553 => (0, 1, 3, 0), // ╓
        0x2554 => (0, 3, 3, 0), // ╔
        0x2555 => (0, 0, 1, 3), // ╕
        0x2556 => (0, 0, 3, 1), // ╖
        0x2557 => (0, 0, 3, 3), // ╗
        0x2558 => (1, 3, 0, 0), // ╘
        0x2559 => (3, 1, 0, 0), // ╙
        0x255A => (3, 3, 0, 0), // ╚
        0x255B => (1, 0, 0, 3), // ╛
        0x255C => (3, 0, 0, 1), // ╜
        0x255D => (3, 0, 0, 3), // ╝
        0x255E => (1, 3, 1, 0), // ╞
        0x255F => (3, 1, 3, 0), // ╟
        0x2560 => (3, 3, 3, 0), // ╠
        0x2561 => (1, 0, 1, 3), // ╡
        0x2562 => (3, 0, 3, 1), // ╢
        0x2563 => (3, 0, 3, 3), // ╣
        0x2564 => (0, 3, 1, 3), // ╤
        0x2565 => (0, 1, 3, 1), // ╥
        0x2566 => (0, 3, 3, 3), // ╦
        0x2567 => (1, 3, 0, 3), // ╧
        0x2568 => (3, 1, 0, 1), // ╨
        0x2569 => (3, 3, 0, 3), // ╩
        0x256A => (1, 3, 1, 3), // ╪
        0x256B => (3, 1, 3, 1), // ╫
        0x256C => (3, 3, 3, 3), // ╬
        0x2574 => (0, 0, 0, 1), // ╴
        0x2575 => (1, 0, 0, 0), // ╵
        0x2576 => (0, 1, 0, 0), // ╶
        0x2577 => (0, 0, 1, 0), // ╷
        0x2578 => (0, 0, 0, 2), // ╸
        0x2579 => (2, 0, 0, 0), // ╹
        0x257A => (0, 2, 0, 0), // ╺
        0x257B => (0, 0, 2, 0), // ╻
        0x257C => (0, 2, 0, 1), // ╼
        0x257D => (1, 0, 2, 0), // ╽
        0x257E => (0, 1, 0, 2), // ╾
        0x257F => (2, 0, 1, 0), // ╿
        _ => (0, 1, 0, 1),
    };

    // Up arm (rows 0..=3): light=col1 (0x40), heavy=cols1..2 (0x60), double=cols0,2 (0xA0)
    match u {
        1 => {
            for row in &mut r[..=3] {
                *row |= 0x40;
            }
        }
        2 => {
            for row in &mut r[..=3] {
                *row |= 0x60;
            }
        }
        3 => {
            for row in &mut r[..=3] {
                *row |= 0xA0;
            }
        }
        _ => {}
    }
    // Down arm (rows 3..8)
    match d {
        1 => {
            for row in &mut r[3..] {
                *row |= 0x40;
            }
        }
        2 => {
            for row in &mut r[3..] {
                *row |= 0x60;
            }
        }
        3 => {
            for row in &mut r[3..] {
                *row |= 0xA0;
            }
        }
        _ => {}
    }
    // Left arm (cols 0..=1 = 0xC0)
    match l {
        1 => r[3] |= 0xC0,
        2 => { r[3] |= 0xC0; r[4] |= 0xC0; }
        3 => { r[2] |= 0xC0; r[4] |= 0xC0; }
        _ => {}
    }
    // Right arm (cols 1..=3 = 0x70)
    match ri {
        1 => r[3] |= 0x70,
        2 => { r[3] |= 0x70; r[4] |= 0x70; }
        3 => { r[2] |= 0x70; r[4] |= 0x70; }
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
        // bottom bar at row 5 (exact ChillBitmap 7px text baseline) for crisp CLI trees like `⎿`.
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

/// Native half-width (`FONT_CELL_W x FONT_LINE_H`, i.e. `5x10` for `font-boutique9` and
/// `4x8` for `font-chill7`) geometric, bullet, status, spinner, and arrow symbols.
///
/// Checked *before* the CJK bitmap atlas because East Asian bitmap fonts store these
/// Unicode Ambiguous-width symbols (`○`, `●`, `◆`, `■`, `★`, `✓`, `→`, etc.) at full CJK
/// width (`8px`/`10px`), which breaks 1-column terminal alignment with Braille (`⣷`) and
/// Box Drawing (`└`) in modern CLIs.
#[cfg(feature = "font-boutique9")]
fn lookup_halfwidth_symbol(ch: char) -> Option<Glyph> {
    if matches!(ch, '·' | '∙') {
        return Some(Glyph {
            advance: 3,
            rows: [0, 0, 0, 0, 0x4000, 0, 0, 0, 0, 0],
        });
    }
    let rows: [u16; 10] = match ch {
        // Circles, dots & progress rings (5x5 centered at rows 2..=6, matching git commit nodes)
        '●' | '⏺' | '⚫' => [0, 0, 0x7000, 0xF800, 0xF800, 0xF800, 0x7000, 0, 0, 0],
        '○' | '◯' | '⚪' => [0, 0, 0x7000, 0x8800, 0x8800, 0x8800, 0x7000, 0, 0, 0],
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
        '□' | '◻' => [0, 0, 0xF800, 0x8800, 0x8800, 0x8800, 0xF800, 0, 0, 0],
        '▪' | '◾' => [0, 0, 0, 0x7000, 0x7000, 0x7000, 0, 0, 0, 0],
        '▫' | '◽' => [0, 0, 0, 0x7000, 0x5000, 0x7000, 0, 0, 0, 0],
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
        '✗' | '✘' | '✕' | '✖' | '×' => [0, 0, 0x8800, 0x5000, 0x2000, 0x5000, 0x8800, 0, 0, 0],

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
    Some(Glyph {
        advance: FONT_CELL_W as u8,
        rows,
    })
}

/// Native half-width (`4x8`, `advance = 4`) geometric, bullet, status, spinner, and arrow
/// symbols for `font-chill7`, overriding full-width CJK atlas entries so 1-column TUI markers
/// (`○`, `●`, `◆`, `■`, `★`, `✓`, `→`, etc.) align cleanly with Braille (`⣷`) and Box Drawing (`└`).
#[cfg(not(feature = "font-boutique9"))]
fn lookup_halfwidth_symbol(ch: char) -> Option<Glyph> {
    if matches!(ch, '·' | '∙') {
        return Some(lift_symbol_8px(3, [0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00, 0x00]));
    }
    let rows: [u8; 8] = match ch {
        // Circles, dots & progress rings (4x4 at rows 2..=5, matching git commit nodes)
        '●' | '⏺' | '⚫' => [0x00, 0x00, 0x60, 0xF0, 0xF0, 0x60, 0x00, 0x00],
        '○' | '◯' | '⚪' => [0x00, 0x00, 0x60, 0x90, 0x90, 0x60, 0x00, 0x00],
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
        '▪' | '◾' => [0x00, 0x00, 0xE0, 0xE0, 0xE0, 0x00, 0x00, 0x00],
        '▫' | '◽' => [0x00, 0x00, 0xE0, 0xA0, 0xE0, 0x00, 0x00, 0x00],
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
        '✗' | '✘' | '✕' | '✖' | '×' => [0x00, 0x90, 0x60, 0x60, 0x90, 0x00, 0x00, 0x00],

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
    Some(lift_symbol_8px(FONT_CELL_W as u8, rows))
}

/// Handcrafted symbols for modern CLI, TUI, AI-agent, and Powerline icons absent from the atlas.
fn lookup_extra_symbol(ch: char) -> Option<Glyph> {
    let (advance, rows) = match ch {
        // Prompts & chevrons (incl. Nerd Font Codicon & FAE prompt chevrons)
        '❯' | '›' | '\u{EAB6}' => (4, [0x00, 0x80, 0x40, 0x20, 0x40, 0x80, 0x00, 0x00]),
        '❮' | '‹' | '\u{EAB5}' => (4, [0x00, 0x20, 0x40, 0x80, 0x40, 0x20, 0x00, 0x00]),
        '\u{E285}' => (5, [0x00, 0xC0, 0x60, 0x30, 0x60, 0xC0, 0x00, 0x00]), //  bold prompt
        '\u{EAB4}' => (6, [0x00, 0x00, 0x88, 0x50, 0x20, 0x00, 0x00, 0x00]), //  chevron_down
        '\u{EAB7}' => (6, [0x00, 0x00, 0x20, 0x50, 0x88, 0x00, 0x00, 0x00]), //  chevron_up
        '»' => (6, [0x00, 0x90, 0x48, 0x24, 0x48, 0x90, 0x00, 0x00]),
        '«' => (6, [0x00, 0x24, 0x48, 0x90, 0x48, 0x24, 0x00, 0x00]),

        // Codicon prompt arrows
        '\u{EA9C}' => (5, [0x00, 0x40, 0x20, 0xF0, 0x20, 0x40, 0x00, 0x00]), //  cod-arrow_right
        '\u{EA9B}' => (5, [0x00, 0x20, 0x40, 0xF0, 0x40, 0x20, 0x00, 0x00]), //  cod-arrow_left
        '\u{EAA1}' => (6, [0x00, 0x20, 0x70, 0xA8, 0x20, 0x20, 0x00, 0x00]), //  cod-arrow_up
        '\u{EA9A}' => (6, [0x00, 0x20, 0x20, 0xA8, 0x70, 0x20, 0x00, 0x00]), //  cod-arrow_down

        // Logic / tree tacks (⊥ is in atlas)
        '⊢' => (4, [0x00, 0x80, 0x80, 0xF0, 0x80, 0x80, 0x00, 0x00]),
        '⊣' => (4, [0x00, 0x10, 0x10, 0xF0, 0x10, 0x10, 0x00, 0x00]),
        '⊤' => (6, [0x00, 0xF8, 0x20, 0x20, 0x20, 0x20, 0x00, 0x00]),

        // Punctuation & macOS/CLI keycaps
        '…' => (6, [0x00, 0x00, 0x00, 0x00, 0x00, 0xA8, 0x00, 0x00]),
        '–' | '—' => (6, [0x00, 0x00, 0x00, 0xF8, 0x00, 0x00, 0x00, 0x00]),
        '‘' | '’' => (3, [0x00, 0x40, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00]),
        '“' | '”' => (5, [0x00, 0x50, 0xA0, 0x00, 0x00, 0x00, 0x00, 0x00]),
        '⌘' => (6, [0x00, 0x50, 0xF8, 0x50, 0xF8, 0x50, 0x00, 0x00]),
        '⌥' => (6, [0x00, 0xC8, 0x20, 0x10, 0x18, 0x00, 0x00, 0x00]),
        '⇧' => (6, [0x00, 0x20, 0x50, 0x88, 0x50, 0x70, 0x00, 0x00]),
        '⌃' => (6, [0x00, 0x20, 0x50, 0x88, 0x00, 0x00, 0x00, 0x00]),
        '⌫' => (6, [0x00, 0x78, 0xC8, 0xA8, 0xC8, 0x78, 0x00, 0x00]),
        '⇥' => (6, [0x00, 0x28, 0x18, 0xF8, 0x18, 0x28, 0x00, 0x00]),
        '⎋' => (6, [0x00, 0x88, 0x50, 0x20, 0x50, 0x88, 0x00, 0x00]),
        '⚡' => (6, [0x00, 0x10, 0x30, 0xF8, 0x60, 0x40, 0x00, 0x00]),
        '⚠' => (6, [0x00, 0x20, 0x70, 0x50, 0xF8, 0xD8, 0x00, 0x00]),
        'ℹ' => (4, [0x00, 0x40, 0x00, 0xC0, 0x40, 0xE0, 0x00, 0x00]),

        // Zero-width formatters / variation selectors (never render a fallback box)
        '\u{200B}'..='\u{200F}' | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}' => (0, [0; 8]),

        // Math / git status
        '≡' => (6, [0x00, 0xF8, 0x00, 0xF8, 0x00, 0xF8, 0x00, 0x00]),

        // Powerline & Nerd Font prompt icons (git, GitHub, folder, home, timer, calendar, shell, OS)
        '\u{E0A0}' | '\u{F126}' | '\u{F418}' | '\u{E725}' | '\u{F062C}' => {
            (6, [0x00, 0x88, 0x88, 0xF0, 0x80, 0x80, 0x00, 0x00]) //   git branch
        }
        '\u{F408}' | '\u{F09B}' | '\u{F113}' | '\u{E709}' => {
            (6, [0x00, 0x88, 0xF8, 0xA8, 0xF8, 0x50, 0x00, 0x00]) //  GitHub Octocat
        }
        '\u{F1D3}' | '\u{E702}' => {
            (6, [0x00, 0x20, 0x70, 0xD8, 0x70, 0x20, 0x00, 0x00]) //   git diamond
        }
        '\u{E0A1}' => (6, [0x00, 0x80, 0x80, 0xE8, 0x28, 0x38, 0x00, 0x00]), //  LN
        '\u{E0A2}' | '\u{F023}' | '\u{F456}' | '\u{F033E}' => {
            (6, [0x00, 0x70, 0x88, 0xF8, 0xF8, 0xF8, 0x00, 0x00]) //  padlock
        }
        '\u{E0A3}' => (6, [0x00, 0x70, 0x80, 0x80, 0x80, 0x70, 0x00, 0x00]), //  CN
        '\u{E5FA}'..='\u{E5FF}'
        | '\u{F07B}'
        | '\u{F07C}'
        | '\u{F114}'
        | '\u{F115}'
        | '\u{EA83}'
        | '\u{F413}'
        | '\u{F024B}'
        | '\u{F0770}' => {
            (6, [0x00, 0xE0, 0xF8, 0x88, 0x88, 0xF8, 0x00, 0x00]) //   folder
        }
        '\u{F015}' | '\u{F46D}' | '\u{F02DC}' => {
            (6, [0x00, 0x20, 0x70, 0xF8, 0xA8, 0xA8, 0x00, 0x00]) // home
        }
        '\u{EBA2}' | '\u{23F1}' => {
            (6, [0x20, 0x70, 0xA8, 0xB8, 0x88, 0x70, 0x00, 0x00]) //  stopwatch / watch
        }
        '\u{F017}' | '\u{F43A}' | '\u{F251}'..='\u{F254}' | '\u{F051F}' | '\u{F0954}'
        | '\u{23F3}' => (6, [0x00, 0x70, 0xA8, 0xB8, 0x88, 0x70, 0x00, 0x00]), // clock
        '\u{F073}' | '\u{F133}' | '\u{F455}' | '\u{EAB0}' | '\u{F00ED}' => {
            (6, [0x50, 0xF8, 0x88, 0xA8, 0x88, 0xF8, 0x00, 0x00]) //  calendar
        }
        '\u{F120}' | '\u{E795}' | '\u{EA85}' | '\u{F489}' => {
            (6, [0x00, 0x80, 0x40, 0x20, 0x40, 0x98, 0x00, 0x00]) //  >_ terminal/shell
        }
        '\u{F179}' => (6, [0x00, 0x30, 0x78, 0xF8, 0xF8, 0x68, 0x00, 0x00]), // Apple
        '\u{F17C}' => (6, [0x00, 0x70, 0xA8, 0x70, 0xF8, 0xD8, 0x00, 0x00]), // Linux
        '\u{F313}' => (6, [0x00, 0x50, 0xF8, 0x50, 0xF8, 0x50, 0x00, 0x00]), //  NixOS
        '\u{F00C}' | '\u{F42E}' => (6, [0x00, 0x08, 0x10, 0xA0, 0x40, 0x00, 0x00, 0x00]), // check
        '\u{F00D}' | '\u{F467}' => (6, [0x00, 0x88, 0x50, 0x20, 0x50, 0x88, 0x00, 0x00]), // cross
        '\u{F0E7}' => (6, [0x00, 0x10, 0x30, 0xF8, 0x60, 0x40, 0x00, 0x00]), // lightning
        '\u{F013}' => (6, [0x00, 0x50, 0xF8, 0xA8, 0xF8, 0x50, 0x00, 0x00]), // gear
        _ => return None,
    };
    Some(lift_symbol_8px(advance, rows))
}

/// Looks up a glyph with its natural dynamic advance width for the compiled font.
/// Used identically for both UI text and dynamic-width terminal text runs.
#[must_use]
pub fn lookup_glyph(ch: char) -> Glyph {
    if let Some(g) = ascii_glyph(ch) {
        return *g;
    }
    if let Some(g) = procedural_grid(ch) {
        return g;
    }
    if let Some(g) = lookup_halfwidth_symbol(ch) {
        return g;
    }
    if let Some(g) = lookup_atlas(ch) {
        return g;
    }
    if let Some(g) = lookup_extra_symbol(ch) {
        return g;
    }
    FALLBACK_GLYPH
}

/// Looks up a glyph for terminal rendering:
/// - Box Drawing / Block Elements / Braille: exact `FONT_CELL_W x FONT_LINE_H`
/// - Half-width geometric / status / arrow symbols: exact `FONT_CELL_W x FONT_LINE_H`
/// - Wide (CJK/fullwidth): exact `FONT_WIDE_W x FONT_LINE_H` (8x8 or 10x10)
/// - Latin/ASCII/Symbols: native dynamic proportional advance width
#[inline]
#[must_use]
pub fn lookup_terminal_glyph(ch: char, is_wide: bool) -> Glyph {
    // ASCII is never wide.
    if let Some(g) = ascii_glyph(ch) {
        return *g;
    }
    if let Some(g) = procedural_grid(ch) {
        return g;
    }
    if let Some(g) = lookup_halfwidth_symbol(ch) {
        return g;
    }
    if is_wide {
        let mut g = lookup_atlas(ch)
            .or_else(|| lookup_extra_symbol(ch))
            .unwrap_or(FALLBACK_GLYPH);
        g.advance = FONT_WIDE_W;
        return g;
    }
    if let Some(g) = lookup_atlas(ch) {
        return g;
    }
    if let Some(g) = lookup_extra_symbol(ch) {
        return g;
    }
    FALLBACK_GLYPH
}

/// Advance of [`lookup_terminal_glyph`].
#[inline]
#[must_use]
pub fn terminal_advance(ch: char, is_wide: bool) -> u8 {
    match ascii_glyph(ch) {
        Some(g) => g.advance,
        None => lookup_terminal_glyph(ch, is_wide).advance,
    }
}

/// Returns the proportional pixel width of a string rendered with ChillBitmap 7px.
#[must_use]
pub fn measure_str_px(s: &str) -> usize {
    let mut w = 0usize;
    for ch in s.chars() {
        w += lookup_glyph(ch).advance as usize;
    }
    w
}

/// Returns true for East Asian Wide / Fullwidth / Emoji characters occupying 2 terminal columns (8px).
#[inline]
#[must_use]
pub fn is_wide_char(ch: char) -> bool {
    let cp = ch as u32;
    if cp < 0x1100 {
        return false;
    }
    matches!(
        cp,
        0x1100..=0x115F
            | 0x231A..=0x231B
            | 0x2329..=0x232A
            | 0x23E9..=0x23F3
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2E80..=0x303E
            | 0x3040..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0xA4CF
            | 0xA960..=0xA97C
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F000..=0x1FFFF
            | 0x20000..=0x3FFFD
    )
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use pico_rex_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        lookup_finds_exactly_the_atlas_characters,
        ascii_table_matches_the_general_lookup,
        proportional_ascii_wide_cjk_and_tui_symbols,
    ];

    fn lookup_finds_exactly_the_atlas_characters() {
        let parts = |g: Glyph| (g.advance, g.rows);
        // A space has its own advance.
        let mut next = usize::from(atlas_codepoint(0) == 0x20);
        for cp in 0x21..=0xFFFFu32 {
            let Some(ch) = char::from_u32(cp) else { continue };
            let listed = next < GLYPH_COUNT && u32::from(atlas_codepoint(next)) == cp;
            let expected = listed.then(|| parts(atlas_glyph(next)));
            assert_eq!(lookup_atlas(ch).map(parts), expected, "U+{cp:04X}");
            next += usize::from(listed);
        }
        assert_eq!(next, GLYPH_COUNT, "atlas must be sorted for the search");
    }

    fn ascii_table_matches_the_general_lookup() {
        for ch in (0..=0xFFu8).map(char::from) {
            let general = procedural_grid(ch)
                .or_else(|| lookup_halfwidth_symbol(ch))
                .or_else(|| lookup_atlas(ch))
                .or_else(|| lookup_extra_symbol(ch))
                .unwrap_or(FALLBACK_GLYPH);
            let g = lookup_terminal_glyph(ch, false);
            assert_eq!((g.advance, g.rows), (general.advance, general.rows), "{ch:?}");
            assert_eq!(terminal_advance(ch, false), general.advance, "{ch:?}");
        }
    }

    fn proportional_ascii_wide_cjk_and_tui_symbols() {
        #[cfg(not(feature = "font-boutique9"))]
        {
            assert_eq!(lookup_terminal_glyph('i', false).advance, 2);
            assert_eq!(lookup_terminal_glyph('l', false).advance, 2);
            assert_eq!(lookup_terminal_glyph('a', false).advance, 4);
            assert_eq!(lookup_terminal_glyph('A', false).advance, 5);
            assert_eq!(lookup_terminal_glyph('W', false).advance, 6);
            assert_eq!(lookup_terminal_glyph('中', true).advance, 8);
            assert_eq!(lookup_terminal_glyph('▛', false).advance, 4);
        }
        #[cfg(feature = "font-boutique9")]
        {
            assert_eq!(lookup_terminal_glyph('i', false).advance, 4);
            assert_eq!(lookup_terminal_glyph('l', false).advance, 4);
            assert_eq!(lookup_terminal_glyph('A', false).advance, 6);
            assert_eq!(lookup_terminal_glyph('W', false).advance, 8);
            assert_eq!(lookup_terminal_glyph('中', true).advance, 10);
            assert_eq!(lookup_terminal_glyph('▛', false).advance, 5);
        }

        for ch in [
            '❯', '▛', '▜', '▘', '▝', '▎', '╭', '╯', '⠋', '✓', '✦', '◐', '⏵', '⇡',
            // Dentistry & extended box/line-drawing (incl. Claude Code `⎿`)
            '⎾', '⎿', '⏀', '⏁', '⏂', '⏃', '⏄', '⏅', '⏆', '⏇', '⏈', '⏉', '⏊', '⏋', '⏌',
            // Scan lines, bracket pieces, corners, vertical bars
            '⎺', '⎻', '⎼', '⎽', '⎸', '⎹', '⌈', '⌉', '⌊', '⌋', '⌜', '⌝', '⌞', '⌟',
            '⎛', '⎜', '⎝', '⎡', '⎢', '⎣', '⎧', '⎨', '⎩', '❘', '❙', '❚', '￨',
            // Legacy computing sextants, thin outer corners, diagonal box lines
            '🬀', '🬻', '🭼', '🭽', '🭾', '🭿', '🮠', '🮮', '🮯',
            // Powerline & Powerline Extra separators + prompt icons
            '≡', '\u{E0A0}', '\u{E0A1}', '\u{E0A2}', '\u{E0A3}',
            '\u{E0B0}', '\u{E0B1}', '\u{E0B2}', '\u{E0B3}',
            '\u{E0B4}', '\u{E0B5}', '\u{E0B6}', '\u{E0B7}',
            '\u{E0B8}', '\u{E0B9}', '\u{E0BA}', '\u{E0BB}',
            '\u{E0BC}', '\u{E0BD}', '\u{E0BE}', '\u{E0BF}',
            '\u{E0C0}', '\u{E0C4}', '\u{E0C8}', '\u{E0CC}', '\u{E0D2}', '\u{E0D4}',
            '\u{E0D6}', '\u{E0D7}',
            '\u{F07B}', '\u{F07C}', '\u{E5FF}', '\u{F408}', '\u{E725}', '\u{EA9C}',
            '\u{EBA2}', '\u{F073}', '\u{E285}', '\u{EAB6}',
            '\u{F126}', '\u{F017}', '\u{F120}', '\u{F179}', '\u{F313}',
            // Git Branch Drawing (lazygit / vim-flog `U+F5D0..=U+F60D`) + classic `◯`
            '◯', '\u{F5D0}', '\u{F5D1}', '\u{F5D2}', '\u{F5D6}', '\u{F5DA}',
            '\u{F5EE}', '\u{F5EF}', '\u{F5FA}', '\u{F5FB}', '\u{F60C}', '\u{F60D}',
        ] {
            let g = lookup_terminal_glyph(ch, false);
            assert_ne!(g.rows, FALLBACK_GLYPH.rows, "missing glyph for {ch:?}");
            assert_ne!(g.rows, [0; FONT_LINE_H], "blank glyph for {ch:?}");
        }

        // Half-width CLI geometric/status/arrow symbols must override full-width CJK atlas
        // entries and stay strictly `FONT_CELL_W` wide (matching Braille `⣷` and Box `└`).
        for ch in [
            '○', '●', '◯', '⏺', '⚪', '⚫', '◉', '◎', '◌', '◍', '◐', '◑', '◒', '◓', '◔', '◕',
            '•', '◦', '■', '□', '⏹', '⏸', '▪', '▫', '◆', '◇', '◈', '▶', '▸', '⏵', '◀', '◂',
            '▼', '▾', '▲', '▴', '★', '☆', '✦', '✧', '✶', '✳', '✽', '✓', '✔', '✗', '✘', '×',
            '→', '←', '↑', '↓', '↔', '↕', '⇡', '⇣', '↖', '↗', '↘', '↙', '⇒', '⇐', '⇑', '⇓', '⇔',
            '⇕', '►', '◄', '◢', '◣', '◤', '◥',
        ] {
            assert!(!is_wide_char(ch), "{ch:?} must be half-width");
            let g = lookup_terminal_glyph(ch, false);
            assert_eq!(
                g.advance, FONT_CELL_W as u8,
                "expected half-width {FONT_CELL_W}px advance for {ch:?}"
            );
            assert_ne!(g.rows, [0; FONT_LINE_H], "blank glyph for {ch:?}");
        }

        // Verify full 8-dot Braille (`⣿`) has strictly equidistant 2px vertical & horizontal pitch
        let full_braille = lookup_terminal_glyph('⣿', false);
        let lit_rows: alloc::vec::Vec<usize> = full_braille
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, &b)| if b != 0 { Some(i) } else { None })
            .collect();
        assert_eq!(lit_rows.len(), 4);
        assert_eq!(lit_rows[1] - lit_rows[0], lit_rows[2] - lit_rows[1]);
        assert_eq!(lit_rows[2] - lit_rows[1], lit_rows[3] - lit_rows[2]);

        // Grid graphics must stay strictly in sync with procedural_grid and advance=FONT_CELL_W
        for cp in (0x2300u32..=0x28FF)
            .chain(0xE0B0..=0xE0DF)
            .chain(0xF5C0..=0xF61F)
            .chain(0xFFE0..=0xFFEF)
            .chain(0x1FB00..=0x1FBBF)
        {
            if let Some(ch) = char::from_u32(cp) {
                let proc = procedural_grid(ch);
                assert_eq!(
                    is_grid_graphic(ch),
                    proc.is_some(),
                    "is_grid_graphic/procedural_grid mismatch at U+{cp:04X}"
                );
                if let Some(g) = proc {
                    assert_eq!(
                        g.advance, FONT_CELL_W as u8,
                        "expected {FONT_CELL_W}px grid advance at U+{cp:04X}"
                    );
                    if cp != 0x2800 {
                        assert_ne!(g.rows, [0; FONT_LINE_H], "blank grid glyph at U+{cp:04X}");
                    }
                }
            }
        }
    }
}
