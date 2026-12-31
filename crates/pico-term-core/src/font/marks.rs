//! Characters with marks that the font does not have, such as accents.

use pico_term_vt::{Marks, apart};

use super::{FontSize, Glyph, glyph};

/// Three pixels in each of two rows.
const ABOVE: [[u16; 2]; Marks::MOST_ABOVE as usize + 1] = [
    [0b000, 0b000],
    [0b100, 0b010], // grave
    [0b001, 0b010], // acute
    [0b010, 0b101], // circumflex
    [0b011, 0b110], // tilde
    [0b000, 0b111], // macron
    [0b101, 0b111], // breve
    [0b000, 0b010], // dot
    [0b000, 0b101], // two dots
    [0b111, 0b101], // ring, inverted breve
    [0b101, 0b010], // caron
    [0b101, 0b101], // double acute, double grave
    [0b110, 0b010], // hook
    [0b010, 0b100], // comma
    [0b010, 0b010], // line
];

const BELOW: [u16; 6] = [
    0b000, 0b010, // dot
    0b110, // cedilla, comma
    0b011, // ogonek
    0b111, // macron
    0b101, // two dots
];

/// The character with its marks, if it is one that has any.
pub(super) fn marked_glyph(ch: char, size: FontSize) -> Option<Glyph> {
    let (base, marks) = apart(ch)?;
    let mut rows = glyph(base, false, size).rows;
    if marks.above != 0 && matches!(base, 'i' | 'j') {
        // The dot makes room.
        let start = rows.iter().take_while(|row| **row == 0).count();
        rows[start..].iter_mut().take_while(|row| **row != 0).for_each(|row| *row = 0);
    }
    put_on(marks, &mut rows, size);
    Some(rows)
}

/// Draws the marks on a glyph of one cell.
fn put_on(marks: Marks, glyph: &mut Glyph, size: FontSize) {
    let (width, height) = (size.cell_w(), size.line_h());
    // The last column is between two characters.
    let ink = glyph.iter().fold(0, |ink, row| ink | row);
    let (left, right) = if ink == 0 {
        (0, width - 1)
    } else {
        (ink.leading_zeros() as usize, 16 - ink.trailing_zeros() as usize)
    };
    // In the middle, or right of it.
    let shift = 13 - (left + (right - left).saturating_sub(2) / 2).min(width - 3);
    let above = ABOVE.get(usize::from(marks.above)).copied().unwrap_or_default();
    if above[1] != 0 {
        let rows = if above[0] == 0 { &above[1..] } else { &above[..] };
        let is_empty = |row: &u16| *row == 0;
        let mut top = glyph[..height].iter().take_while(|row| is_empty(row)).count();
        // Capital letters get shorter by a row that is like the next one.
        while top < rows.len()
            && let Some(twin) = (top..height - 1).find(|&y| glyph[y] == glyph[y + 1])
        {
            glyph[top..=twin].rotate_right(1);
            glyph[top] = 0;
            top += 1;
        }
        // With a gap, if there is room.
        let start = top.min(height).saturating_sub(rows.len() + 1).min(height - rows.len());
        for (to, row) in glyph[start..].iter_mut().zip(rows) {
            *to |= row << shift;
        }
    }
    match marks.below {
        // From one cell to the next.
        Marks::STRIKE => glyph[height / 2 + 1] |= 0xFFFF << (16 - width),
        Marks::SLASH => {
            for (y, row) in glyph[height / 2 - 1..height].iter_mut().enumerate() {
                *row |= 1_u16 << shift << (y * 2 / 3).min(2);
            }
        }
        below => {
            let row = BELOW.get(usize::from(below)).copied().unwrap_or_default() << shift;
            let last = &mut glyph[height - 1];
            // Beside the end of a letter that goes down there.
            let is_seen = |row: &u16| row & !*last != 0 && row << width == 0;
            *last |= (0..width).map(|x| row >> x).find(is_seen).unwrap_or(row);
        }
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use pico_term_vt::{Test, join, test_list};

    use super::*;
    use crate::font::{FontSize, has_glyph};

    pub const TESTS: &[Test] = &test_list![marks_change_the_glyph, other_languages_are_there];

    fn marks_change_the_glyph() {
        for size in FontSize::ALL {
            for ch in "aeiouxyzgjAEIMOTYбж ".chars() {
                let plain = glyph(ch, false, size).rows;
                for above in 0..=Marks::MOST_ABOVE {
                    for below in u8::from(above == 0)..8 {
                        let mut marked = plain;
                        let marks = Marks { above, below };
                        put_on(marks, &mut marked, size);
                        assert_ne!(marked, plain, "{ch} with {marks:?}");
                        let outside = |row: &u16| row << size.cell_w() != 0;
                        assert!(!marked.iter().any(outside), "{ch} with {marks:?}");
                        assert_eq!(marked[size.line_h()..], plain[size.line_h()..]);
                    }
                }
            }
        }
    }

    fn other_languages_are_there() {
        for size in FontSize::ALL {
            let missing = glyph('\u{378}', false, size);
            for ch in ('\u{1EA0}'..='\u{1EF9}').chain([join('x', 0x301), join('q', 0x323), 'ά']) {
                assert!(!has_glyph(ch, size));
                assert_ne!(glyph(ch, false, size), missing, "{ch}");
            }
        }
    }
}
