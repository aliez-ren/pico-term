//! The name on the start screen, in large letters made of characters. The letters stay where they
//! are, while a wave runs through them that replaces their characters and colors.

use pico_term_vt::Rgb;
use pico_term_vt::num::to_u8;

use crate::config::ThemeMode;

const LETTER_COLS: usize = 12;
const LETTER_ROWS: usize = 8;
const LETTER_GAP: usize = 2;
const LINE_GAP: usize = 1;

/// Size of the name in cells of the font.
pub const COLS: usize = 4 * (LETTER_COLS + LETTER_GAP) - LETTER_GAP;
pub const ROWS: usize = 2 * (LETTER_ROWS + LINE_GAP) - LINE_GAP;

type Letter = [u16; LETTER_ROWS];

/// The two lines of the name. The leftmost cell of a letter is in its highest bit.
static NAME: [[Letter; 4]; 2] = [
    [
        // P
        [
            0b1111_1111_1100,
            0b1111_1111_1111,
            0b1111_0000_1111,
            0b1111_0000_1111,
            0b1111_1111_1111,
            0b1111_1111_1100,
            0b1111_0000_0000,
            0b1111_0000_0000,
        ],
        // I
        [
            0b1111_1111_1111,
            0b1111_1111_1111,
            0b0000_1111_0000,
            0b0000_1111_0000,
            0b0000_1111_0000,
            0b0000_1111_0000,
            0b1111_1111_1111,
            0b1111_1111_1111,
        ],
        // C
        [
            0b0011_1111_1111,
            0b1111_1111_1111,
            0b1111_0000_0000,
            0b1111_0000_0000,
            0b1111_0000_0000,
            0b1111_0000_0000,
            0b1111_1111_1111,
            0b0011_1111_1111,
        ],
        // O
        [
            0b0011_1111_1100,
            0b1111_1111_1111,
            0b1111_0000_1111,
            0b1111_0000_1111,
            0b1111_0000_1111,
            0b1111_0000_1111,
            0b1111_1111_1111,
            0b0011_1111_1100,
        ],
    ],
    [
        // T
        [
            0b1111_1111_1111,
            0b1111_1111_1111,
            0b0000_1111_0000,
            0b0000_1111_0000,
            0b0000_1111_0000,
            0b0000_1111_0000,
            0b0000_1111_0000,
            0b0000_1111_0000,
        ],
        // E
        [
            0b1111_1111_1111,
            0b1111_1111_1111,
            0b1111_0000_0000,
            0b1111_1111_1100,
            0b1111_1111_1100,
            0b1111_0000_0000,
            0b1111_1111_1111,
            0b1111_1111_1111,
        ],
        // R
        [
            0b1111_1111_1100,
            0b1111_1111_1111,
            0b1111_0000_1111,
            0b1111_0000_1111,
            0b1111_1111_1111,
            0b1111_1111_1100,
            0b1111_0011_1100,
            0b1111_0000_1111,
        ],
        // M
        [
            0b1111_0000_1111,
            0b1111_1001_1111,
            0b1111_1111_1111,
            0b1111_1111_1111,
            0b1111_0110_1111,
            0b1111_0000_1111,
            0b1111_0000_1111,
            0b1111_0000_1111,
        ],
    ],
];

/// Whether the cell is part of a letter.
#[must_use]
pub fn is_letter(col: usize, row: usize) -> bool {
    let (line, y) = (row / (LETTER_ROWS + LINE_GAP), row % (LETTER_ROWS + LINE_GAP));
    let (letter, x) = (col / (LETTER_COLS + LETTER_GAP), col % (LETTER_COLS + LETTER_GAP));
    x < LETTER_COLS
        && NAME
            .get(line)
            .and_then(|letters| letters.get(letter)?.get(y))
            .is_some_and(|bits| bits & (1 << (LETTER_COLS - 1 - x)) != 0)
}

/// How long a picture stays before the wave moves on.
pub const FRAME_MS: u64 = 40;
/// The time of a picture that does not move.
pub const STILL: u64 = 0;

/// From the trough of the wave to its crest. The colors change in smaller steps than the
/// characters, which makes the wave smooth.
pub const LEVELS: usize = 32;
const CHARS: [char; 8] = ['.', ':', '-', '=', '+', '*', '#', '@'];

/// The character for a [`level`].
#[must_use]
pub const fn character(level: usize) -> char {
    CHARS[level * CHARS.len() / LEVELS]
}

/// Length of a wave, and frames until the animation starts over.
const PERIOD: usize = 64;

/// How high the wave is in this cell, from 0 to below [`LEVELS`].
#[must_use]
pub const fn level(col: usize, row: usize, ms: u64) -> usize {
    /// Goes up from 0 to 31 and down again.
    const fn slope(at: usize) -> usize {
        let at = at % PERIOD;
        if at < PERIOD / 2 { at } else { PERIOD - 1 - at }
    }
    let frame = (ms / FRAME_MS % PERIOD as u64) as usize;
    // Subtracting the place moves a wave to the right. All of it is less than 8 periods.
    let swell = slope(8 * PERIOD + 2 * frame - 2 * col - 3 * row);
    // A smaller one the other way keeps the crests from being straight lines.
    let ripple = slope(frame + 3 * col + 5 * row);
    (3 * swell + ripple) * LEVELS / (2 * PERIOD)
}

/// The colors of the [`LEVELS`], in RGB565.
#[must_use]
pub const fn colors(theme: ThemeMode) -> &'static [u16; LEVELS] {
    const fn c(r: u8, g: u8, b: u8) -> Rgb {
        Rgb { r, g, b }
    }
    static DARK: [u16; LEVELS] =
        gradient([c(74, 72, 168), c(66, 118, 230), c(64, 180, 250), c(226, 252, 248)]);
    static LIGHT: [u16; LEVELS] =
        gradient([c(150, 170, 226), c(92, 132, 220), c(40, 94, 200), c(20, 42, 124)]);
    match theme {
        ThemeMode::Dark => &DARK,
        ThemeMode::Light => &LIGHT,
    }
}

/// Behind the characters. It keeps the letters readable where the characters are small.
#[must_use]
pub const fn background(theme: ThemeMode) -> u16 {
    match theme {
        ThemeMode::Dark => Rgb { r: 32, g: 42, b: 88 },
        ThemeMode::Light => Rgb { r: 212, g: 224, b: 246 },
    }
    .to_rgb565()
}

/// Goes from one color to the next in even steps.
const fn gradient(stops: [Rgb; 4]) -> [u16; LEVELS] {
    const fn mix(from: u8, to: u8, part: usize) -> u8 {
        const WHOLE: usize = LEVELS - 1;
        to_u8((from as usize * (WHOLE - part) + to as usize * part) / WHOLE)
    }
    let mut colors = [0; LEVELS];
    let mut level = 0;
    while level < LEVELS {
        let at = level * (stops.len() - 1);
        let (stop, part) = (at / (LEVELS - 1), at % (LEVELS - 1));
        let from = stops[stop];
        let to = if part == 0 { from } else { stops[stop + 1] };
        colors[level] = Rgb {
            r: mix(from.r, to.r, part),
            g: mix(from.g, to.g, part),
            b: mix(from.b, to.b, part),
        }
        .to_rgb565();
        level += 1;
    }
    colors
}

#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![the_wave_starts_over_and_reaches_every_level];

    fn the_wave_starts_over_and_reaches_every_level() {
        let mut seen = [false; LEVELS];
        for frame in 0..PERIOD as u64 {
            let ms = frame * FRAME_MS;
            let mut changed = false;
            for (row, col) in (0..ROWS).flat_map(|row| (0..COLS).map(move |col| (row, col))) {
                let now = level(col, row, ms);
                seen[now] = true;
                assert_eq!(now, level(col, row, ms + FRAME_MS - 1));
                assert_eq!(now, level(col, row, ms + PERIOD as u64 * FRAME_MS));
                // It does not jump, also not when it starts over.
                let next = level(col, row, ms + FRAME_MS);
                assert!(now.abs_diff(next) <= 2);
                changed |= now != next;
            }
            assert!(changed);
        }
        assert_eq!(seen, [true; LEVELS]);
    }
}
