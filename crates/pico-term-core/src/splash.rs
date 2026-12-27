//! The name on the start screen, in large letters made of characters. The letters stay where they
//! are, like the ground under water: drops fall on it at random, and their ripples replace the
//! characters and colors. This never repeats.

use pico_term_vt::Rgb;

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

/// How often each line of the name is drawn in a second.
pub const FPS: u64 = 60;
/// The time of a picture that does not move.
pub const STILL: u64 = 0;

/// From the troughs of the ripples to their crests. The colors change in smaller steps than the
/// characters, which makes the water smooth.
pub const LEVELS: usize = 32;
pub const CHARS: [char; 8] = ['.', ':', '-', '=', '+', '*', '#', '@'];

/// Which of the [`CHARS`] is for one of the [`levels`].
#[must_use]
pub const fn character(level: usize) -> usize {
    level * CHARS.len() / LEVELS
}

/// Lengths are in this part of the width of a cell, which is half as wide as it is high.
const CELL: i32 = 64;
/// Half a ripple: a crest or a trough.
const HALF_WAVE: i32 = 8 * CELL;
/// A drop makes a crest, a trough and a lower crest.
const RIPPLES: i32 = 3 * HALF_WAVE;

/// A drop falls at some time in each of these.
const DROP_MS: u64 = 400;
/// Those of which there can still be ripples.
const DROPS: u64 = 7;
/// How long the ripples of a drop last. They fade in the second half.
const LAST_MS: i32 = (DROP_MS * (DROPS - 1)) as i32;

/// How high the water is in each cell of a line, from 0 to below [`LEVELS`]. This only depends on
/// the time, which may start anywhere: each start gives other drops.
#[must_use]
// The numbers are small, and the last one is not negative.
#[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
pub fn levels(row: usize, ms: u64) -> [u8; COLS] {
    // In 256ths of a level. Where nothing falls, the water still moves a bit.
    let calm = Noise::new(row, ms);
    let mut heights: [i32; COLS] = core::array::from_fn(|col| 7 * 256 + calm.at(col) as i32 * 8);

    // As if there had been drops before the start.
    let ms = ms + DROPS * DROP_MS;
    for drop in ms / DROP_MS - (DROPS - 1)..=ms / DROP_MS {
        let random = |what: u32, below: usize| (random(1 << 16 | what, drop as u32) % below) as i32;
        let age = (ms - drop * DROP_MS) as i32 - random(0, DROP_MS as usize);
        // How far the first crest has come.
        let front = age * 5 / 4;
        let down = (row as i32 - random(1, ROWS)).abs() * 2 * CELL;
        if !(0..LAST_MS).contains(&age) || down >= front {
            continue;
        }
        let strength = (14 + random(2, 9)) * (2 * 256 * (LAST_MS - age) / LAST_MS).min(256);
        let center = random(3, COLS);
        for (col, height) in heights.iter_mut().enumerate() {
            let behind = front - distance((col as i32 - center).abs() * CELL, down);
            if (0..RIPPLES).contains(&behind) {
                *height += ripple(behind) * strength / 256;
            }
        }
    }
    heights.map(|height| (height / 256).clamp(0, LEVELS as i32 - 1) as u8)
}

/// The length of a line that goes so far to the side and down. At most 3% off, without a root.
const fn distance(side: i32, down: i32) -> i32 {
    let (long, short) = if side > down { (side, down) } else { (down, side) };
    let slanted = long * 7 / 8 + short / 2;
    if slanted > long { slanted } else { long }
}

/// From -256 to 256, this far behind the front. It starts and ends at 0.
const fn ripple(behind: i32) -> i32 {
    let at = behind % HALF_WAVE;
    let height = at * (HALF_WAVE - at) / (HALF_WAVE * HALF_WAVE / 1024);
    let height = height * (RIPPLES - behind) / RIPPLES;
    if behind / HALF_WAVE % 2 == 0 { height } else { -height }
}

/// Smooth noise in a line at a time, from 0 to below 256: random values at some places and
/// times, and what is between them for the others.
struct Noise([usize; Self::POINTS]);

impl Noise {
    /// Distances between the random values.
    const COLS: usize = 16;
    const ROWS: usize = 8;
    const MS: u64 = 1024;
    /// With one after the last cell.
    const POINTS: usize = (COLS - 1) / Self::COLS + 2;

    fn new(row: usize, ms: u64) -> Self {
        let (y, down) = (row / Self::ROWS, smooth(row % Self::ROWS * 256 / Self::ROWS));
        let (time, later) =
            ((ms / Self::MS) as u32, smooth((ms % Self::MS * 256 / Self::MS) as usize));
        Self(core::array::from_fn(|x| {
            let value = |y, time| random((y as u32) << 8 | x as u32, time) % 256;
            let line = |y| between(value(y, time), value(y, time.wrapping_add(1)), later);
            between(line(y), line(y + 1), down)
        }))
    }

    const fn at(&self, col: usize) -> usize {
        let x = col / Self::COLS;
        between(self.0[x], self.0[x + 1], smooth(col % Self::COLS * 256 / Self::COLS))
    }
}

/// `part` of 256 of the way.
const fn between(from: usize, to: usize, part: usize) -> usize {
    (from * (256 - part) + to * part) / 256
}

/// Starts and ends slowly. From 0 to 256, as `part` is.
const fn smooth(part: usize) -> usize {
    part * part * (3 * 256 - 2 * part) / (256 * 256)
}

/// Always the same for the same place and time.
const fn random(place: u32, time: u32) -> usize {
    let mut bits = place.wrapping_mul(0x9E37_79B1) ^ time.wrapping_mul(0x85EB_CA77);
    // The end of MurmurHash3.
    bits = (bits ^ bits >> 16).wrapping_mul(0x85EB_CA6B);
    bits = (bits ^ bits >> 13).wrapping_mul(0xC2B2_AE35);
    (bits ^ bits >> 16) as usize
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
        ((from as usize * (WHOLE - part) + to as usize * part) / WHOLE) as u8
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

    pub const TESTS: &[Test] = &test_list![the_water_is_smooth_and_does_not_repeat];

    fn the_water_is_smooth_and_does_not_repeat() {
        const FRAME_MS: u64 = 1000 / FPS + 1;
        // Also where the milliseconds no longer fit in 32 bits.
        for start in [STILL, u64::from(u32::MAX) - 5000] {
            let mut seen = [false; LEVELS];
            for row in [0, ROWS / 2, ROWS - 1] {
                let first = levels(row, start);
                let mut last = first;
                for frame in 1..600 {
                    let now = levels(row, start + frame * FRAME_MS);
                    assert_ne!(now, first);
                    for (now, last) in now.into_iter().zip(last) {
                        seen[usize::from(now)] = true;
                        // The crests of two drops can come at once, each with up to 4.
                        assert!(now.abs_diff(last) <= 8);
                    }
                    last = now;
                }
            }
            assert!(seen.iter().filter(|&&seen| seen).count() >= LEVELS - 2);
        }
    }
}
