//! Zero-copy `#![no_std]` font engine built on Warren2060 ChillBitmap 7px
//! (`13,507` BMP glyphs, strict 8-pixel line height, ~145 KiB in Flash),
//! enhanced with:
//! - Monospace centering & serifed narrow glyphs (`i`, `l`, `I`, `1`, `j`, `t`, `f`)
//!   for clean visual rhythm in 5x8 terminal cells
//! - Complete procedural 5x8 coverage of Unicode Box Drawing (`U+2500..=U+257F`),
//!   Block Elements (`U+2580..=U+259F`), and Braille Patterns (`U+2800..=U+28FF`)
//! - Handcrafted 5x8 glyphs for modern CLI / TUI / AI-agent / Powerline symbols
//!   (`❯`, `➜`, `✓`, `✗`, `●`, `◐`, `✦`, `✳`, `✽`, `⏺`, `⌘`, `⌥`, `⇧`, ``, etc.)

const ATLAS: &[u8] = include_bytes!("../assets/chillbitmap_7px.bin");

#[derive(Debug, Clone, Copy)]
pub struct Glyph {
    /// Natural proportional advance width in pixels (1..=8).
    pub advance: u8,
    /// 8 monochrome scanlines (MSB = leftmost pixel, rows 0..7).
    pub rows: [u8; 8],
}

const FALLBACK_GLYPH: Glyph = Glyph {
    advance: 5,
    rows: [0x00, 0xF0, 0x90, 0x90, 0x90, 0xF0, 0x00, 0x00],
};

#[inline]
fn glyph_count() -> usize {
    u32::from_le_bytes([ATLAS[8], ATLAS[9], ATLAS[10], ATLAS[11]]) as usize
}

/// Binary-searches the ChillBitmap 7px Flash atlas. Returns `None` if absent.
fn lookup_atlas(ch: char) -> Option<Glyph> {
    if ch == ' ' {
        return Some(Glyph {
            advance: 3,
            rows: [0; 8],
        });
    }
    let cp = ch as u32;
    if cp < 0x20 || cp > 0xFFFF {
        return None;
    }
    let target = cp as u16;
    let n = glyph_count();
    let cp_off = 12usize;
    let adv_off = cp_off + n * 2;
    let bmp_off = adv_off + n;

    let mut lo = 0usize;
    let mut hi = n;
    while lo < hi {
        let mid = lo + ((hi - lo) >> 1);
        let p = cp_off + mid * 2;
        let mid_cp = u16::from_le_bytes([ATLAS[p], ATLAS[p + 1]]);
        if mid_cp < target {
            lo = mid + 1;
        } else if mid_cp > target {
            hi = mid;
        } else {
            let adv = ATLAS[adv_off + mid];
            let b = bmp_off + mid * 8;
            let rows = [
                ATLAS[b],
                ATLAS[b + 1],
                ATLAS[b + 2],
                ATLAS[b + 3],
                ATLAS[b + 4],
                ATLAS[b + 5],
                ATLAS[b + 6],
                ATLAS[b + 7],
            ];
            return Some(Glyph { advance: adv, rows });
        }
    }
    None
}

/// Looks up a glyph for proportional UI text (status bar / picker).
pub fn lookup_glyph(ch: char) -> Glyph {
    if let Some(g) = lookup_atlas(ch) {
        return g;
    }
    if let Some(rows) = lookup_extra_symbol(ch) {
        return Glyph { advance: 5, rows };
    }
    if let Some(rows) = procedural_5x8(ch) {
        return Glyph { advance: 5, rows };
    }
    FALLBACK_GLYPH
}

/// Monospace-tuned 5x8 overrides for ultra-narrow ASCII letters (`1-2px` wide in
/// proportional ChillBitmap) so terminal text (`claude`, `Gemini`, `dismiss`, `100%`)
/// has uniform rhythm while matching ChillBitmap's exact baseline (rows 1..5, descender 6).
fn monospace_ascii_override(ch: char) -> Option<[u8; 8]> {
    // Bits: bit7=col0, bit6=col1, bit5=col2, bit4=col3, bit3=col4 (col4 = inter-cell gap)
    let rows = match ch {
        // 'I': 3px serifed across cols 0..2 -> centered at cols 1..3 (0x70 = .###., 0x20 = ..#..)
        'I' => [0x00, 0x70, 0x20, 0x20, 0x20, 0x70, 0x00, 0x00],
        // 'i': dot at col2 (row 1), top serif cols 1..2 (row 3), stem col2 (row 4), base cols 1..3 (row 5)
        'i' => [0x00, 0x20, 0x00, 0x60, 0x20, 0x70, 0x00, 0x00],
        // 'l': top serif cols 1..2 (row 1), stem col2 (rows 2..4), base cols 1..3 (row 5)
        'l' => [0x00, 0x60, 0x20, 0x20, 0x20, 0x70, 0x00, 0x00],
        // '1': top flag cols 1..2, stem col2, base cols 1..3
        '1' => [0x00, 0x20, 0x60, 0x20, 0x20, 0x70, 0x00, 0x00],
        // 'j': dot col2 (row 1), top cols 1..2 (row 3), stem col2 (rows 4..5), hook cols 0..1 (row 6)
        'j' => [0x00, 0x20, 0x00, 0x60, 0x20, 0x20, 0xC0, 0x00],
        // 't': stem col1 (row 1), crossbar cols 0..2 (row 2), stem col1 (rows 3..4), foot cols 1..2 (row 5)
        't' => [0x00, 0x40, 0xE0, 0x40, 0x40, 0x60, 0x00, 0x00],
        // 'f': hook cols 1..2 (row 1), stem col1 (row 2), bar cols 0..2 (row 3), stem col1 (rows 4..5)
        'f' => [0x00, 0x60, 0x40, 0xE0, 0x40, 0x40, 0x00, 0x00],
        // '%': crisp 5px wide so it never clips
        '%' => [0x00, 0xC8, 0xD0, 0x20, 0x58, 0x98, 0x00, 0x00],
        _ => return None,
    };
    Some(rows)
}

/// Centers a narrow bitmap horizontally inside the 4-pixel active ink zone (`cols 0..3`,
/// preserving `col 4` as a 1px right margin whenever `ink_w <= 4`).
fn center_in_5px_cell(rows: [u8; 8]) -> [u8; 8] {
    let mut min_x = 8usize;
    let mut max_x = 0usize;
    let mut any = false;
    for &r in &rows {
        if r == 0 {
            continue;
        }
        for c in 0..8 {
            if (r & (0x80 >> c)) != 0 {
                if !any || c < min_x {
                    min_x = c;
                }
                if !any || c > max_x {
                    max_x = c;
                }
                any = true;
            }
        }
    }
    if !any {
        return rows;
    }
    let ink_w = max_x - min_x + 1;
    // Leave 4px/5px glyphs anchored at x=0; center 1px..3px glyphs nicely inside cols 0..3.
    let target_x = match ink_w {
        1 => 1, // col 1 (1px left, 2px right + 1px gap -> dead center with 4px glyphs at 0..3)
        2 => 1, // cols 1..2
        3 => 0, // cols 0..2 (keep left-aligned with 4px letters; 1px shift only if already >=1)
        _ => return rows,
    };
    if target_x == min_x {
        return rows;
    }
    let mut out = [0u8; 8];
    for (dst, &src) in out.iter_mut().zip(rows.iter()) {
        *dst = if target_x > min_x {
            src >> (target_x - min_x)
        } else {
            src << (min_x - target_x)
        };
    }
    out
}

/// Procedural 5x8 bitmaps for:
/// - Box Drawing (`U+2500..=U+257F`, 128 chars)
/// - Block Elements (`U+2580..=U+259F`, 32 chars)
/// - Braille Patterns (`U+2800..=U+28FF`, 256 chars)
fn procedural_5x8(ch: char) -> Option<[u8; 8]> {
    let cp = ch as u32;
    match cp {
        0x2580..=0x259F => Some(render_block_element(cp)),
        0x2800..=0x28FF => Some(render_braille((cp - 0x2800) as u8)),
        0x2500..=0x257F => Some(render_box_drawing(cp)),
        _ => None,
    }
}

/// Renders all 32 Unicode Block Elements (`U+2580..=U+259F`) pixel-exact for a 5x8 cell.
fn render_block_element(cp: u32) -> [u8; 8] {
    const FULL: u8 = 0xF8; // cols 0..4 (5 pixels)
    const LEFT_HALF: u8 = 0xE0; // cols 0..2 (3 pixels)
    const RIGHT_HALF: u8 = 0x18; // cols 3..4 (2 pixels)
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
            let h = (cp - 0x2580) as usize; // 1..=8
            for row in (8 - h)..8 {
                r[row] = FULL;
            }
        }
        0x2589..=0x258F => {
            // ▉▊▋▌▍▎▏ Left 7/8 .. 1/8 block mapped cleanly to 5px width
            let mask: u8 = match cp {
                0x2589 => 0xF8, // 7/8 -> 5px
                0x258A => 0xF0, // 6/8 -> 4px
                0x258B => 0xF0, // 5/8 -> 4px
                0x258C => 0xE0, // 4/8 -> 3px (▌)
                0x258D => 0xC0, // 3/8 -> 2px (▍)
                0x258E => 0xC0, // 2/8 -> 2px (▎)
                0x258F => 0x80, // 1/8 -> 1px (▏)
                _ => 0,
            };
            r.fill(mask);
        }
        0x2590 => r.fill(RIGHT_HALF), // ▐ Right half
        0x2591 => {
            // ░ Light shade (25%)
            r = [0x88, 0x00, 0x20, 0x00, 0x88, 0x00, 0x20, 0x00];
        }
        0x2592 => {
            // ▒ Medium shade (50% checkerboard)
            r = [0xA8, 0x50, 0xA8, 0x50, 0xA8, 0x50, 0xA8, 0x50];
        }
        0x2593 => {
            // ▓ Dark shade (75%)
            r = [0xF8, 0xD8, 0xF8, 0x70, 0xF8, 0xD8, 0xF8, 0x70];
        }
        0x2594 => r[0] = FULL,        // ▔ Upper 1/8
        0x2595 => r.fill(0x08),       // ▕ Right 1/8 (col 4)
        0x2596..=0x259F => {
            // Quadrant blocks: bit0=UL, bit1=UR, bit2=LL, bit3=LR
            let q: u8 = match cp {
                0x2596 => 0b0100, // ▖ LL
                0x2597 => 0b1000, // ▗ LR
                0x2598 => 0b0001, // ▘ UL
                0x2599 => 0b1101, // ▙ UL+LL+LR
                0x259A => 0b1001, // ▚ UL+LR
                0x259B => 0b0111, // ▛ UL+UR+LL
                0x259C => 0b1011, // ▜ UL+UR+LR
                0x259D => 0b0010, // ▝ UR
                0x259E => 0b0110, // ▞ UR+LL
                0x259F => 0b1110, // ▟ UR+LL+LR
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

/// Renders all 256 Unicode Braille Patterns (`U+2800..=U+28FF`) as a 2x4 dot matrix in 5x8.
fn render_braille(bits: u8) -> [u8; 8] {
    // Dot positions: left col = col 1 (0x40), right col = col 3 (0x10)
    // Rows: (0,1), (2,3), (4,5), (6,7)
    let mut r = [0u8; 8];
    if (bits & 0x01) != 0 { r[0] |= 0x40; } // dot 1
    if (bits & 0x02) != 0 { r[2] |= 0x40; } // dot 2
    if (bits & 0x04) != 0 { r[4] |= 0x40; } // dot 3
    if (bits & 0x08) != 0 { r[0] |= 0x10; } // dot 4
    if (bits & 0x10) != 0 { r[2] |= 0x10; } // dot 5
    if (bits & 0x20) != 0 { r[4] |= 0x10; } // dot 6
    if (bits & 0x40) != 0 { r[6] |= 0x40; } // dot 7
    if (bits & 0x80) != 0 { r[6] |= 0x10; } // dot 8
    r
}

/// Renders Unicode Box Drawing (`U+2500..=U+257F`) seamlessly aligned to `5x8`
/// with center at `(cx = 2, cy = 3)`.
fn render_box_drawing(cp: u32) -> [u8; 8] {
    // Arm styles: 0 = none, 1 = light, 2 = heavy, 3 = double
    let mut r = [0u8; 8];

    // Special rounded corners, diagonals, and dashed lines first
    match cp {
        0x256D => return [0x00, 0x00, 0x00, 0x18, 0x20, 0x20, 0x20, 0x20], // ╭
        0x256E => return [0x00, 0x00, 0x00, 0xC0, 0x20, 0x20, 0x20, 0x20], // ╮
        0x256F => return [0x20, 0x20, 0x20, 0xC0, 0x00, 0x00, 0x00, 0x00], // ╯
        0x2570 => return [0x20, 0x20, 0x20, 0x18, 0x00, 0x00, 0x00, 0x00], // ╰
        0x2571 => return [0x08, 0x08, 0x10, 0x20, 0x20, 0x40, 0x80, 0x80], // ╱
        0x2572 => return [0x80, 0x80, 0x40, 0x20, 0x20, 0x10, 0x08, 0x08], // ╲
        0x2573 => return [0x88, 0x88, 0x50, 0x20, 0x20, 0x50, 0x88, 0x88], // ╳
        0x2504 | 0x2508 | 0x254C => {
            // ┄ ┈ ╌ light dashed horizontal
            r[3] = 0xD8;
            return r;
        }
        0x2505 | 0x2509 | 0x254D => {
            // ┅ ┉ ╍ heavy dashed horizontal
            r[3] = 0xD8;
            r[4] = 0xD8;
            return r;
        }
        0x2506 | 0x250A | 0x254E => {
            // ┆ ┊ ╎ light dashed vertical
            return [0x20, 0x20, 0x00, 0x20, 0x20, 0x00, 0x20, 0x20];
        }
        0x2507 | 0x250B | 0x254F => {
            // ┇ ┋ ╏ heavy dashed vertical
            return [0x60, 0x60, 0x00, 0x60, 0x60, 0x00, 0x60, 0x60];
        }
        _ => {}
    }

    // (up, right, down, left) arm styles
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

    // Up arm (rows 0..=3)
    match u {
        1 => for row in 0..=3 { r[row] |= 0x20; },
        2 => for row in 0..=3 { r[row] |= 0x60; },
        3 => for row in 0..=3 { r[row] |= 0x50; },
        _ => {}
    }
    // Down arm (rows 3..8)
    match d {
        1 => for row in 3..8 { r[row] |= 0x20; },
        2 => for row in 3..8 { r[row] |= 0x60; },
        3 => for row in 3..8 { r[row] |= 0x50; },
        _ => {}
    }
    // Left arm (cols 0..=2)
    match l {
        1 => r[3] |= 0xE0,
        2 => { r[3] |= 0xE0; r[4] |= 0xE0; }
        3 => { r[2] |= 0xE0; r[4] |= 0xE0; }
        _ => {}
    }
    // Right arm (cols 2..=4)
    match ri {
        1 => r[3] |= 0x38,
        2 => { r[3] |= 0x38; r[4] |= 0x38; }
        3 => { r[2] |= 0x38; r[4] |= 0x38; }
        _ => {}
    }
    r
}

/// Handcrafted 5x8 glyphs for modern CLI, TUI, AI-agent, and Powerline symbols
/// not included in ChillBitmap 7px.
fn lookup_extra_symbol(ch: char) -> Option<[u8; 8]> {
    let rows = match ch {
        // Prompts & chevrons
        '❯' | '›' => [0x00, 0x40, 0x20, 0x10, 0x20, 0x40, 0x00, 0x00],
        '❮' | '‹' => [0x00, 0x10, 0x20, 0x40, 0x20, 0x10, 0x00, 0x00],
        '»' => [0x00, 0x90, 0x48, 0x24, 0x48, 0x90, 0x00, 0x00],
        '«' => [0x00, 0x24, 0x48, 0x90, 0x48, 0x24, 0x00, 0x00],

        // Arrows
        '→' | '➜' | '➔' | '➤' => [0x00, 0x20, 0x10, 0xF8, 0x10, 0x20, 0x00, 0x00],
        '←' => [0x00, 0x20, 0x40, 0xF8, 0x40, 0x20, 0x00, 0x00],
        '↑' => [0x00, 0x20, 0x70, 0xA8, 0x20, 0x20, 0x00, 0x00],
        '↓' => [0x00, 0x20, 0x20, 0xA8, 0x70, 0x20, 0x00, 0x00],
        '↔' => [0x00, 0x40, 0x88, 0xF8, 0x88, 0x40, 0x00, 0x00],
        '↕' => [0x20, 0x70, 0x20, 0x20, 0x20, 0x70, 0x20, 0x00],
        '↳' => [0x00, 0x80, 0x80, 0x90, 0xF8, 0x10, 0x00, 0x00],
        '↵' | '⏎' => [0x00, 0x08, 0x08, 0x48, 0xF8, 0x40, 0x00, 0x00],

        // Triangles / disclosure indicators
        '▶' | '▸' => [0x00, 0x80, 0xC0, 0xE0, 0xC0, 0x80, 0x00, 0x00],
        '▷' | '▹' => [0x00, 0x80, 0xC0, 0xA0, 0xC0, 0x80, 0x00, 0x00],
        '◀' | '◂' => [0x00, 0x10, 0x30, 0x70, 0x30, 0x10, 0x00, 0x00],
        '◁' | '◃' => [0x00, 0x10, 0x30, 0x50, 0x30, 0x10, 0x00, 0x00],
        '▼' | '▾' => [0x00, 0x00, 0xF8, 0x70, 0x20, 0x00, 0x00, 0x00],
        '▲' | '▴' => [0x00, 0x00, 0x20, 0x70, 0xF8, 0x00, 0x00, 0x00],

        // Check / cross / status
        '✓' | '✔' => [0x00, 0x08, 0x10, 0xA0, 0x40, 0x00, 0x00, 0x00],
        '✗' | '✘' | '✕' | '✖' | '×' => [0x00, 0x88, 0x50, 0x20, 0x50, 0x88, 0x00, 0x00],

        // Bullets, circles, effort/progress indicators
        '·' | '∙' => [0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00, 0x00],
        '•' => [0x00, 0x00, 0x60, 0x60, 0x00, 0x00, 0x00, 0x00],
        '◦' => [0x00, 0x00, 0x70, 0x50, 0x70, 0x00, 0x00, 0x00],
        '●' | '⏺' => [0x00, 0x70, 0xF8, 0xF8, 0xF8, 0x70, 0x00, 0x00],
        '○' => [0x00, 0x70, 0x88, 0x88, 0x88, 0x70, 0x00, 0x00],
        '◉' | '◎' => [0x00, 0x70, 0x88, 0xA8, 0x88, 0x70, 0x00, 0x00],
        '◐' => [0x00, 0x70, 0xE8, 0xE8, 0xE8, 0x70, 0x00, 0x00],
        '◑' => [0x00, 0x70, 0xB8, 0xB8, 0xB8, 0x70, 0x00, 0x00],
        '◒' => [0x00, 0x70, 0x88, 0xF8, 0xF8, 0x70, 0x00, 0x00],
        '◓' => [0x00, 0x70, 0xF8, 0xF8, 0x88, 0x70, 0x00, 0x00],
        '⏸' => [0x00, 0xD8, 0xD8, 0xD8, 0xD8, 0xD8, 0x00, 0x00],
        '⏹' | '■' => [0x00, 0xF8, 0xF8, 0xF8, 0xF8, 0xF8, 0x00, 0x00],
        '□' => [0x00, 0xF8, 0x88, 0x88, 0x88, 0xF8, 0x00, 0x00],
        '▪' => [0x00, 0x00, 0x70, 0x70, 0x70, 0x00, 0x00, 0x00],
        '▫' => [0x00, 0x00, 0x70, 0x50, 0x70, 0x00, 0x00, 0x00],
        '◆' => [0x00, 0x20, 0x70, 0xF8, 0x70, 0x20, 0x00, 0x00],
        '◇' => [0x00, 0x20, 0x50, 0x88, 0x50, 0x20, 0x00, 0x00],

        // Stars & Claude/Agent thinking spinners (✦ ✧ ✶ ✳ ✽ ✻ ✢ ✺ *)
        '★' => [0x00, 0x20, 0xF8, 0x70, 0x50, 0x88, 0x00, 0x00],
        '☆' => [0x00, 0x20, 0xA8, 0x50, 0x50, 0x88, 0x00, 0x00],
        '✦' | '✧' | '✢' => [0x00, 0x20, 0x20, 0xF8, 0x20, 0x20, 0x00, 0x00],
        '✶' | '✳' | '✽' | '✻' | '✺' => [0x00, 0xA8, 0x70, 0xF8, 0x70, 0xA8, 0x00, 0x00],

        // Typographic punctuation & macOS/CLI keycaps
        '…' => [0x00, 0x00, 0x00, 0x00, 0x00, 0xA8, 0x00, 0x00],
        '–' | '—' => [0x00, 0x00, 0x00, 0xF8, 0x00, 0x00, 0x00, 0x00],
        '‘' | '’' => [0x00, 0x20, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00],
        '“' | '”' => [0x00, 0x50, 0xA0, 0x00, 0x00, 0x00, 0x00, 0x00],
        '⌘' => [0x00, 0x50, 0xF8, 0x50, 0xF8, 0x50, 0x00, 0x00],
        '⌥' => [0x00, 0xC8, 0x20, 0x10, 0x18, 0x00, 0x00, 0x00],
        '⇧' => [0x00, 0x20, 0x50, 0x88, 0x50, 0x70, 0x00, 0x00],
        '⌃' => [0x00, 0x20, 0x50, 0x88, 0x00, 0x00, 0x00, 0x00],
        '⌫' => [0x00, 0x78, 0xC8, 0xA8, 0xC8, 0x78, 0x00, 0x00],
        '⇥' => [0x00, 0x28, 0x18, 0xF8, 0x18, 0x28, 0x00, 0x00],
        '⎋' => [0x00, 0x88, 0x50, 0x20, 0x50, 0x88, 0x00, 0x00],
        '⚡' => [0x00, 0x10, 0x30, 0xF8, 0x60, 0x40, 0x00, 0x00],
        '⚠' => [0x00, 0x20, 0x70, 0x50, 0xF8, 0xD8, 0x00, 0x00],
        'ℹ' => [0x00, 0x20, 0x00, 0x60, 0x20, 0x70, 0x00, 0x00],

        // Powerline / Nerd Font essentials
        '\u{E0A0}' => [0x00, 0x88, 0x88, 0xF0, 0x80, 0x80, 0x00, 0x00], //  git branch
        '\u{E0B0}' => [0x80, 0xC0, 0xE0, 0xF8, 0xF8, 0xE0, 0xC0, 0x80], // 
        '\u{E0B1}' => [0x80, 0x40, 0x20, 0x10, 0x10, 0x20, 0x40, 0x80], // 
        '\u{E0B2}' => [0x08, 0x18, 0x38, 0xF8, 0xF8, 0x38, 0x18, 0x08], // 
        '\u{E0B3}' => [0x08, 0x10, 0x20, 0x40, 0x40, 0x20, 0x10, 0x08], // 
        _ => return None,
    };
    Some(rows)
}

/// Looks up a glyph specifically for fixed-width terminal cells:
/// - `is_wide = true`: 8x8 ChillBitmap CJK/fullwidth glyph
/// - `is_wide = false`: 5x8 monospace cell with procedural Box/Block/Braille,
///   serifed narrow ASCII overrides, extra TUI symbols, and auto-centering
///   for narrow proportional ChillBitmap glyphs.
#[inline]
pub fn lookup_terminal_glyph(ch: char, is_wide: bool) -> [u8; 8] {
    if ch == ' ' {
        return [0; 8];
    }
    if is_wide {
        if let Some(g) = lookup_atlas(ch) {
            return g.rows;
        }
        if let Some(rows) = lookup_extra_symbol(ch) {
            return rows;
        }
        return FALLBACK_GLYPH.rows;
    }
    // 1. Procedural Box Drawing, Block Elements, and Braille (pixel-exact 5x8 seamless)
    if let Some(rows) = procedural_5x8(ch) {
        return rows;
    }
    // 2. Monospace-tuned overrides for ultra-narrow ASCII letters (i, l, I, 1, j, t, f, %)
    if let Some(rows) = monospace_ascii_override(ch) {
        return rows;
    }
    // 3. Handcrafted TUI / CLI / Agent / Powerline symbols (prefer our crisp 5x8 over missing or oversized glyphs)
    if let Some(rows) = lookup_extra_symbol(ch) {
        return rows;
    }
    // 4. ChillBitmap 7px atlas with automatic centering for narrow proportional glyphs
    if let Some(g) = lookup_atlas(ch) {
        return center_in_5px_cell(g.rows);
    }
    FALLBACK_GLYPH.rows
}

/// Returns the proportional pixel width of a string rendered with ChillBitmap 7px.
pub fn measure_str_px(s: &str) -> usize {
    let mut w = 0usize;
    for ch in s.chars() {
        w += lookup_glyph(ch).advance as usize;
    }
    w
}

/// Returns true for East Asian Wide / Fullwidth characters occupying 2 terminal columns.
#[inline]
pub fn is_wide_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x1100..=0x115F
            | 0x231A..=0x231B
            | 0x2329..=0x232A
            | 0x23E9..=0x23F3
            | 0x23F8..=0x23FA
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_cjk_and_tui_symbols_present() {
        let a = lookup_glyph('A');
        assert!(a.rows.iter().any(|&r| r != 0));
        let zh = lookup_glyph('中');
        assert_eq!(zh.advance, 8);
        assert!(zh.rows.iter().any(|&r| r != 0));
        assert!(is_wide_char('中'));
        assert!(!is_wide_char('A'));

        // Verify previously missing Claude Code / Antigravity CLI symbols render non-fallback
        for ch in ['❯', '▛', '▜', '▘', '▝', '▎', '╭', '╯', '⠋', '✓', '✦', '◐'] {
            let rows = lookup_terminal_glyph(ch, false);
            assert_ne!(rows, FALLBACK_GLYPH.rows, "missing glyph for {ch:?}");
        }
    }
}
