//! Zero-copy `#![no_std]` font engine built on Warren2060 ChillBitmap 7px
//! (`13,507` BMP glyphs, strict 8-pixel line height, ~145 KiB in Flash).
//!
//! Uses ChillBitmap 7px's **native proportional advance widths** for Latin/ASCII
//! (`2..=6 px`) and exact **`8x8` width for CJK**, paired with pixel-exact **`4x8`**
//! procedural Box Drawing (`U+2500..=U+257F`), Block Elements (`U+2580..=U+259F`),
//! Braille Patterns (`U+2800..=U+28FF`), and handcrafted CLI/TUI/Agent symbols.

const ATLAS: &[u8] = include_bytes!("../assets/chillbitmap_7px.bin");

#[derive(Debug, Clone, Copy)]
pub struct Glyph {
    /// Pixel advance width (`2..=8`).
    pub advance: u8,
    /// 8 monochrome scanlines (MSB = leftmost pixel, rows 0..7).
    pub rows: [u8; 8],
}

const FALLBACK_GLYPH: Glyph = Glyph {
    advance: 4,
    rows: [0x00, 0xE0, 0xA0, 0xA0, 0xA0, 0xE0, 0x00, 0x00],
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

/// Returns true for grid-aligned graphic glyphs (Box Drawing, Block Elements, Braille)
/// that must snap to the 4x8 terminal grid so borders, mascots, and charts align seamlessly.
#[inline]
pub fn is_grid_graphic(ch: char) -> bool {
    let cp = ch as u32;
    matches!(cp, 0x2500..=0x259F | 0x2800..=0x28FF)
}

/// Procedural 4x8 bitmaps for:
/// - Box Drawing (`U+2500..=U+257F`, 128 chars)
/// - Block Elements (`U+2580..=U+259F`, 32 chars)
/// - Braille Patterns (`U+2800..=U+28FF`, 256 chars)
fn procedural_4x8(ch: char) -> Option<Glyph> {
    let cp = ch as u32;
    let rows = match cp {
        0x2580..=0x259F => render_block_element_4x8(cp),
        0x2800..=0x28FF => render_braille_4x8((cp - 0x2800) as u8),
        0x2500..=0x257F => render_box_drawing_4x8(cp),
        _ => return None,
    };
    Some(Glyph { advance: 4, rows })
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
            for row in (8 - h)..8 {
                r[row] = FULL;
            }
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
        1 => for row in 0..=3 { r[row] |= 0x40; },
        2 => for row in 0..=3 { r[row] |= 0x60; },
        3 => for row in 0..=3 { r[row] |= 0xA0; },
        _ => {}
    }
    // Down arm (rows 3..8)
    match d {
        1 => for row in 3..8 { r[row] |= 0x40; },
        2 => for row in 3..8 { r[row] |= 0x60; },
        3 => for row in 3..8 { r[row] |= 0xA0; },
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

/// Handcrafted symbols for modern CLI, TUI, AI-agent, and Powerline icons.
fn lookup_extra_symbol(ch: char) -> Option<Glyph> {
    let (advance, rows) = match ch {
        // Prompts & chevrons
        '❯' | '›' => (4, [0x00, 0x80, 0x40, 0x20, 0x40, 0x80, 0x00, 0x00]),
        '❮' | '‹' => (4, [0x00, 0x20, 0x40, 0x80, 0x40, 0x20, 0x00, 0x00]),
        '»' => (6, [0x00, 0x90, 0x48, 0x24, 0x48, 0x90, 0x00, 0x00]),
        '«' => (6, [0x00, 0x24, 0x48, 0x90, 0x48, 0x24, 0x00, 0x00]),

        // Arrows (solid & dashed)
        '→' | '➜' | '➔' | '➤' => (6, [0x00, 0x20, 0x10, 0xF8, 0x10, 0x20, 0x00, 0x00]),
        '←' => (6, [0x00, 0x20, 0x40, 0xF8, 0x40, 0x20, 0x00, 0x00]),
        '↑' => (6, [0x00, 0x20, 0x70, 0xA8, 0x20, 0x20, 0x00, 0x00]),
        '↓' => (6, [0x00, 0x20, 0x20, 0xA8, 0x70, 0x20, 0x00, 0x00]),
        '⇡' => (6, [0x20, 0x70, 0xA8, 0x20, 0x00, 0x20, 0x00, 0x00]),
        '⇣' => (6, [0x20, 0x00, 0x20, 0xA8, 0x70, 0x20, 0x00, 0x00]),
        '⇢' => (6, [0x00, 0x20, 0x10, 0xA8, 0x10, 0x20, 0x00, 0x00]),
        '⇠' => (6, [0x00, 0x20, 0x40, 0xA8, 0x40, 0x20, 0x00, 0x00]),
        '↔' => (6, [0x00, 0x40, 0x88, 0xF8, 0x88, 0x40, 0x00, 0x00]),
        '↕' => (4, [0x40, 0xE0, 0x40, 0x40, 0x40, 0xE0, 0x40, 0x00]),
        '↳' => (6, [0x00, 0x80, 0x80, 0x90, 0xF8, 0x10, 0x00, 0x00]),
        '↵' | '⏎' => (6, [0x00, 0x08, 0x08, 0x48, 0xF8, 0x40, 0x00, 0x00]),

        // Triangles
        '▶' | '▸' | '⏵' => (4, [0x00, 0x80, 0xC0, 0xE0, 0xC0, 0x80, 0x00, 0x00]),
        '▷' | '▹' => (4, [0x00, 0x80, 0xC0, 0xA0, 0xC0, 0x80, 0x00, 0x00]),
        '◀' | '◂' | '⏴' => (4, [0x00, 0x20, 0x60, 0xE0, 0x60, 0x20, 0x00, 0x00]),
        '◁' | '◃' => (4, [0x00, 0x20, 0x60, 0xA0, 0x60, 0x20, 0x00, 0x00]),
        '▼' | '▾' | '⏷' => (6, [0x00, 0x00, 0xF8, 0x70, 0x20, 0x00, 0x00, 0x00]),
        '▲' | '▴' | '⏶' => (6, [0x00, 0x00, 0x20, 0x70, 0xF8, 0x00, 0x00, 0x00]),

        // Check / cross
        '✓' | '✔' => (6, [0x00, 0x08, 0x10, 0xA0, 0x40, 0x00, 0x00, 0x00]),
        '✗' | '✘' | '✕' | '✖' | '×' => (6, [0x00, 0x88, 0x50, 0x20, 0x50, 0x88, 0x00, 0x00]),

        // Bullets, circles, progress
        '·' | '∙' => (3, [0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00, 0x00]),
        '•' => (4, [0x00, 0x00, 0x60, 0x60, 0x00, 0x00, 0x00, 0x00]),
        '◦' => (4, [0x00, 0x00, 0xE0, 0xA0, 0xE0, 0x00, 0x00, 0x00]),
        '●' | '⏺' => (6, [0x00, 0x70, 0xF8, 0xF8, 0xF8, 0x70, 0x00, 0x00]),
        '○' => (6, [0x00, 0x70, 0x88, 0x88, 0x88, 0x70, 0x00, 0x00]),
        '◉' | '◎' => (6, [0x00, 0x70, 0x88, 0xA8, 0x88, 0x70, 0x00, 0x00]),
        '◐' => (6, [0x00, 0x70, 0xE8, 0xE8, 0xE8, 0x70, 0x00, 0x00]),
        '◑' => (6, [0x00, 0x70, 0xB8, 0xB8, 0xB8, 0x70, 0x00, 0x00]),
        '◒' => (6, [0x00, 0x70, 0x88, 0xF8, 0xF8, 0x70, 0x00, 0x00]),
        '◓' => (6, [0x00, 0x70, 0xF8, 0xF8, 0x88, 0x70, 0x00, 0x00]),
        '⏸' => (6, [0x00, 0xD8, 0xD8, 0xD8, 0xD8, 0xD8, 0x00, 0x00]),
        '⏹' | '■' => (6, [0x00, 0xF8, 0xF8, 0xF8, 0xF8, 0xF8, 0x00, 0x00]),
        '□' => (6, [0x00, 0xF8, 0x88, 0x88, 0x88, 0xF8, 0x00, 0x00]),
        '▪' => (4, [0x00, 0x00, 0xE0, 0xE0, 0xE0, 0x00, 0x00, 0x00]),
        '▫' => (4, [0x00, 0x00, 0xE0, 0xA0, 0xE0, 0x00, 0x00, 0x00]),
        '◆' => (6, [0x00, 0x20, 0x70, 0xF8, 0x70, 0x20, 0x00, 0x00]),
        '◇' => (6, [0x00, 0x20, 0x50, 0x88, 0x50, 0x20, 0x00, 0x00]),

        // Stars & thinking spinners
        '★' => (6, [0x00, 0x20, 0xF8, 0x70, 0x50, 0x88, 0x00, 0x00]),
        '☆' => (6, [0x00, 0x20, 0xA8, 0x50, 0x50, 0x88, 0x00, 0x00]),
        '✦' | '✧' | '✢' => (6, [0x00, 0x20, 0x20, 0xF8, 0x20, 0x20, 0x00, 0x00]),
        '✶' | '✳' | '✽' | '✻' | '✺' => (6, [0x00, 0xA8, 0x70, 0xF8, 0x70, 0xA8, 0x00, 0x00]),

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

        // Powerline essentials (exact 4x8)
        '\u{E0A0}' => (5, [0x00, 0x88, 0x88, 0xF0, 0x80, 0x80, 0x00, 0x00]),
        '\u{E0B0}' => (4, [0x80, 0xC0, 0xE0, 0xF0, 0xF0, 0xE0, 0xC0, 0x80]),
        '\u{E0B1}' => (4, [0x80, 0x40, 0x20, 0x10, 0x10, 0x20, 0x40, 0x80]),
        '\u{E0B2}' => (4, [0x10, 0x30, 0x70, 0xF0, 0xF0, 0x70, 0x30, 0x10]),
        '\u{E0B3}' => (4, [0x10, 0x20, 0x40, 0x80, 0x80, 0x40, 0x20, 0x10]),
        _ => return None,
    };
    Some(Glyph { advance, rows })
}

/// Looks up a glyph with its natural ChillBitmap 7px dynamic advance width.
/// Used identically for both UI text and dynamic-width terminal text runs.
pub fn lookup_glyph(ch: char) -> Glyph {
    if let Some(g) = procedural_4x8(ch) {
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
/// - Box Drawing / Block Elements / Braille: exact 4x8 (`advance = 4`)
/// - Wide (CJK/fullwidth): exact 8x8 (`advance = 8`)
/// - Latin/ASCII/Symbols: native ChillBitmap 7px dynamic advance width (`2..=8`)
#[inline]
pub fn lookup_terminal_glyph(ch: char, is_wide: bool) -> Glyph {
    if ch == ' ' {
        return Glyph {
            advance: 3,
            rows: [0; 8],
        };
    }
    if let Some(g) = procedural_4x8(ch) {
        return g;
    }
    if is_wide {
        let mut g = lookup_atlas(ch)
            .or_else(|| lookup_extra_symbol(ch))
            .unwrap_or(FALLBACK_GLYPH);
        g.advance = 8;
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

/// Returns the proportional pixel width of a string rendered with ChillBitmap 7px.
pub fn measure_str_px(s: &str) -> usize {
    let mut w = 0usize;
    for ch in s.chars() {
        w += lookup_glyph(ch).advance as usize;
    }
    w
}

/// Returns true for East Asian Wide / Fullwidth / Emoji characters occupying 2 terminal columns (8px).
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
    fn proportional_ascii_8px_cjk_and_tui_symbols() {
        assert_eq!(lookup_terminal_glyph('i', false).advance, 2);
        assert_eq!(lookup_terminal_glyph('l', false).advance, 2);
        assert_eq!(lookup_terminal_glyph('a', false).advance, 4);
        assert_eq!(lookup_terminal_glyph('A', false).advance, 5);
        assert_eq!(lookup_terminal_glyph('W', false).advance, 6);
        assert_eq!(lookup_terminal_glyph('中', true).advance, 8);
        assert_eq!(lookup_terminal_glyph('▛', false).advance, 4);

        for ch in ['❯', '▛', '▜', '▘', '▝', '▎', '╭', '╯', '⠋', '✓', '✦', '◐', '⏵', '⇡'] {
            let g = lookup_terminal_glyph(ch, false);
            assert_ne!(g.rows, FALLBACK_GLYPH.rows, "missing glyph for {ch:?}");
        }
    }
}
