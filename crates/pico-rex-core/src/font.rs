//! Zero-copy `#![no_std]` loader for the pre-rasterized Warren2060 ChillBitmap 7px
//! bitmap atlas (`13,507` BMP glyphs, strict 8-pixel line height, ~145 KiB in Flash).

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

/// Compact 5px `%` glyph for narrow 5x8 terminal cells so it does not clip.
const NARROW_PERCENT_ROWS: [u8; 8] = [0x00, 0xC8, 0xD0, 0x20, 0x58, 0x98, 0x00, 0x00];

#[inline]
fn glyph_count() -> usize {
    u32::from_le_bytes([ATLAS[8], ATLAS[9], ATLAS[10], ATLAS[11]]) as usize
}

/// Looks up a glyph in the ChillBitmap 7px atlas via O(log N) binary search.
pub fn lookup_glyph(ch: char) -> Glyph {
    if ch == ' ' {
        return Glyph {
            advance: 3,
            rows: [0; 8],
        };
    }
    let cp = ch as u32;
    if cp < 0x20 || cp > 0xFFFF {
        return FALLBACK_GLYPH;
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
            return Glyph { advance: adv, rows };
        }
    }
    FALLBACK_GLYPH
}

/// Looks up a glyph specifically for fixed-width 5x8 narrow terminal cells.
#[inline]
pub fn lookup_terminal_glyph(ch: char, is_wide: bool) -> [u8; 8] {
    if !is_wide && ch == '%' {
        return NARROW_PERCENT_ROWS;
    }
    lookup_glyph(ch).rows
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
            | 0x2329..=0x232A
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
            | 0x20000..=0x3FFFD
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_and_cjk_glyphs_present() {
        let a = lookup_glyph('A');
        assert!(a.rows.iter().any(|&r| r != 0));
        let zh = lookup_glyph('中');
        assert_eq!(zh.advance, 8);
        assert!(zh.rows.iter().any(|&r| r != 0));
        assert!(is_wide_char('中'));
        assert!(!is_wide_char('A'));
    }
}
