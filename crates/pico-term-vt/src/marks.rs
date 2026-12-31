//! Characters that only change the one before, such as accents. A terminal has them in the same cell.
//!
//! Here each cell has one character in the end, as there is little memory for more. Mostly there is one for
//! both: file names from macOS come apart like that, also those with voiced Kana and Hangul. For others, there
//! are characters of our own, which only the font has to know.

/// Characters that are two others, as numbers of 16 bits each: the mark, the one that it is on, and both.
/// They are sorted. `scripts/build-fonts.py` makes it.
static PAIRS: &[u8] = include_bytes!("../assets/marks.bin");

/// What is on a character of our own: up to one mark above it, and one below or through it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Marks {
    /// Up to [`Self::MOST_ABOVE`], or 0 for nothing.
    pub above: u8,
    /// Up to 7, or 0 for nothing.
    pub below: u8,
}

/// Our own characters are the last ones for private use: for each of the marks, those that they can be on.
const FIRST: u32 = 0x10_0000;
/// All others mostly have no glyph anyway.
const MARKED: u32 = 0x200;

impl Marks {
    pub const MOST_ABOVE: u8 = 14;

    /// Where the font draws it. Some look alike with so few pixels.
    const fn of(mark: u32) -> Self {
        let above = match mark {
            0x300 => 1,
            0x301 => 2,
            0x302 => 3,
            0x303 | 0x342 => 4,
            0x304 | 0x305 => 5,
            0x306 => 6,
            0x307 | 0x358 => 7,
            0x308 => 8,
            0x30A | 0x311 => 9,
            0x30C => 10,
            0x30B | 0x30F => 11,
            0x309 => 12,
            0x312..=0x315 => 13,
            0x30D => 14,
            _ => 0,
        };
        let below = match mark {
            0x323 => 1,
            0x326 | 0x327 => 2,
            0x328 => 3,
            0x320 | 0x32D | 0x330..=0x332 => 4,
            0x324 => 5,
            0x337 | 0x338 => Self::SLASH,
            0x335 | 0x336 => Self::STRIKE,
            _ => 0,
        };
        Self { above, below }
    }

    /// Through the character: from the upper right to the lower left, and from one cell to the next.
    pub const SLASH: u8 = 6;
    pub const STRIKE: u8 = 7;
}

fn pairs() -> impl DoubleEndedIterator<Item = [u16; 3]> + ExactSizeIterator {
    PAIRS.as_chunks::<6>().0.iter().map(numbers)
}

fn numbers(pair: &[u8; 6]) -> [u16; 3] {
    let number = |at: usize| u16::from_le_bytes([pair[at], pair[at + 1]]);
    [number(0), number(2), number(4)]
}

/// The character that is `ch` with `mark`. If there is none, or no room for the mark, that is `ch`.
#[must_use]
pub fn join(ch: char, mark: u32) -> char {
    // Hangul: 19 first consonants, 21 vowels, and then maybe one of 27 last consonants.
    const CONSONANTS: u32 = 0x1100;
    const VOWELS: u32 = 0x1161;
    const LAST: u32 = 0x11A7;
    const SYLLABLES: u32 = 0xAC00;

    let code = u32::from(ch);
    let both = match (code, mark) {
        (CONSONANTS..0x1113, VOWELS..0x1176) => {
            SYLLABLES + ((code - CONSONANTS) * 21 + mark - VOWELS) * 28
        }
        (SYLLABLES..0xD7A4, 0x11A8..0x11C3) if (code - SYLLABLES).is_multiple_of(28) => {
            code + mark - LAST
        }
        _ => pair(code, mark)
            .or_else(|| pair_before(code, mark))
            .or_else(|| own(ch, mark))
            .unwrap_or(code),
    };
    char::from_u32(both).unwrap_or(ch)
}

fn pair(ch: u32, mark: u32) -> Option<u32> {
    let key = [u16::try_from(mark).ok()?, u16::try_from(ch).ok()?];
    let (pairs, _) = PAIRS.as_chunks::<6>();
    let at = pairs.binary_search_by_key(&key, |pair| {
        let [mark, ch, _] = numbers(pair);
        [mark, ch]
    });
    Some(numbers(&pairs[at.ok()?])[2].into())
}

/// The same with the mark before the one that `ch` has: only one order of them is in the list.
fn pair_before(ch: u32, mark: u32) -> Option<u32> {
    let [last, base, _] = parts(ch)?;
    pair(pair(base.into(), mark)?, last.into())
}

/// The mark, what it is on, and both, which is `ch`.
fn parts(ch: u32) -> Option<[u16; 3]> {
    let code = u16::try_from(ch).ok().filter(|code| *code >= 0xC0)?;
    pairs().find(|pair| pair[2] == code)
}

/// One of our own.
fn own(ch: char, mark: u32) -> Option<u32> {
    let new = Marks::of(mark);
    let (ch, Marks { mut above, mut below }) = own_parts(ch).unwrap_or((ch, Marks::default()));
    if above == 0 {
        above = new.above;
    }
    if below == 0 {
        below = new.below;
    }
    let is_any = above != 0 || below != 0;
    let marks = u32::from(below) << 4 | u32::from(above);
    (is_any && u32::from(ch) < MARKED).then(|| FIRST + marks * MARKED + u32::from(ch))
}

#[expect(clippy::cast_possible_truncation, reason = "each takes the bits of one field")]
fn own_parts(ch: char) -> Option<(char, Marks)> {
    let own = u32::from(ch).checked_sub(FIRST)?;
    let marks = own / MARKED;
    let marks = Marks { above: (marks & 0xF) as u8, below: (marks >> 4) as u8 };
    Some((char::from_u32(own % MARKED)?, marks))
}

/// What to draw for a character that is not in the font: another one, which may not be there either, and what
/// is on it.
#[must_use]
pub fn apart(ch: char) -> Option<(char, Marks)> {
    // No others have any marks that we can draw.
    if u32::from(ch) >= 0x2000 {
        return own_parts(ch);
    }
    let [mark, base, _] = parts(ch.into())?;
    Some((char::from_u32(base.into())?, Marks::of(mark.into())))
}

/// For `dropGrapheme` in patches/libghostty-vt/0007-one-character-for-a-cell.patch.
#[expect(unsafe_code, reason = "the library calls it by this name")]
#[unsafe(no_mangle)]
extern "C" fn pico_term_join(ch: u32, mark: u32) -> u32 {
    char::from_u32(ch).map_or(ch, |ch| join(ch, mark).into())
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::Test;

    pub const TESTS: &[Test] = &crate::test_list![characters_are_joined, own_characters_have_both];

    fn all(ch: char, marks: &[u32]) -> char {
        marks.iter().fold(ch, |ch, &mark| join(ch, mark))
    }

    fn characters_are_joined() {
        assert!(pairs().is_sorted());
        for (ch, marks, both) in [
            ('e', &[0x301][..], 'é'),
            ('は', &[0x309A], 'ぱ'),
            ('\u{1112}', &[0x1161, 0x11AB], '한'),
            ('\u{1100}', &[0x1173], '그'),
            ('e', &[0x323, 0x302], 'ệ'),
            ('ê', &[0x323], 'ệ'),
            // What nobody can see here.
            ('❤', &[0xFE0F], '❤'),
            ('中', &[0x301], '中'),
            ('e', &[0x200D], 'e'),
        ] {
            assert_eq!(all(ch, marks), both);
        }
        // There is room for one above.
        assert_eq!(all('x', &[0x301, 0x302, 0x303]), all('x', &[0x301]));
        assert_eq!(all('x', &[0x301, 0x323]), all('x', &[0x323, 0x301]));
        assert_eq!(apart('ệ'), Some(('ẹ', Marks { above: 3, below: 0 })));
        assert_eq!(apart('ẹ'), Some(('e', Marks { above: 0, below: 1 })));
        assert_eq!((apart('e'), apart('中'), apart('\u{F0001}')), (None, None, None));
    }

    fn own_characters_have_both() {
        for ch in ['x', ' ', 'ſ'] {
            for mark in 0x300..0x370 {
                let marks = Marks::of(mark);
                let both = join(ch, mark);
                if marks == Marks::default() {
                    assert_eq!(both, ch);
                } else if u32::from(both) >= FIRST {
                    assert_eq!(apart(both), Some((ch, marks)));
                    assert_eq!(crate::char_width(both), 1);
                }
            }
        }
    }
}
