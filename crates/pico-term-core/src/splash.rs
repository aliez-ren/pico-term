//! The name on the start screen, in large letters made of characters. The letters stay where they
//! are, while a wave runs through them that replaces their characters and colors.

use core::hint::black_box;

use pico_term_vt::Rgb;
use pico_term_vt::num::to_u8;

use crate::config::ThemeMode;
use crate::font::{FontSize, Glyph, MAX_LINE_H, glyph};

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

const fn is_letter(col: usize, row: usize) -> bool {
    let (line, y) = (row / (LETTER_ROWS + LINE_GAP), row % (LETTER_ROWS + LINE_GAP));
    let (letter, x) = (col / (LETTER_COLS + LETTER_GAP), col % (LETTER_COLS + LETTER_GAP));
    x < LETTER_COLS && y < LETTER_ROWS && NAME[line][letter][y] & (1 << (LETTER_COLS - 1 - x)) != 0
}

/// From one picture to the next.
pub const FRAME_US: u32 = 25_000;
/// The time of a picture that does not move.
pub const STILL: u32 = 0;

/// From the trough of the wave to its crest. The colors change in smaller steps than the
/// characters, which makes the wave smooth.
const LEVELS: usize = 32;
const CHARS: [char; 8] = ['.', ':', '-', '=', '+', '*', '#', '@'];

/// The wave moves by a part of a cell at a time, or it would stand still in some pictures.
const PARTS: usize = 8;
/// Length of a wave.
const PERIOD: usize = 64 * PARTS;
/// The animation starts over after [`PERIOD`] of these.
const STEP_MS: u32 = 5;

/// How high the wave is in this cell, from 0 to below [`LEVELS`].
#[inline(always)]
const fn level(col: usize, row: usize, ms: u32) -> usize {
    /// Goes up from 0 to the half of a period, and down again.
    #[expect(clippy::inline_always, reason = "`update` needs it in RAM")]
    #[inline(always)]
    const fn slope(at: usize) -> usize {
        let at = at % PERIOD;
        if at < PERIOD / 2 { at } else { PERIOD - 1 - at }
    }
    let step = (ms / STEP_MS) as usize % PERIOD;
    // Subtracting the place moves a wave to the right. All of it is less than 8 periods.
    let swell = slope(8 * PERIOD + 2 * step - PARTS * (2 * col + 3 * row));
    // A smaller one the other way keeps the crests from being straight lines.
    let ripple = slope(step + PARTS * (3 * col + 5 * row));
    (3 * swell + ripple) * LEVELS / (2 * PERIOD)
}

/// The widest line of the name, in pixels.
pub const MAX_WIDTH: usize = COLS * FontSize::Px10.cell_w();

/// All that it takes to draw the name, and the bar below it. None of it refers to the flash.
pub struct Name {
    colors: [u16; LEVELS],
    /// Behind the characters. It keeps the letters readable where the characters are small.
    behind: u16,
    page: u16,
    characters: [Glyph; CHARS.len()],
    /// A bit for each cell that is part of a letter, with the leftmost one in the lowest.
    cells: [u64; ROWS],
    cell_w: usize,
}

impl Name {
    /// `page` is the color around it.
    #[must_use]
    pub fn new(theme: ThemeMode, font: FontSize, page: u16) -> Self {
        let (colors, behind) = match theme {
            ThemeMode::Dark => (DARK, c(32, 42, 88)),
            ThemeMode::Light => (LIGHT, c(212, 224, 246)),
        };
        Self {
            colors,
            behind: behind.to_rgb565(),
            page,
            characters: CHARS.map(|ch| glyph(ch, false, font).rows),
            cells: CELLS,
            cell_w: font.cell_w(),
        }
    }

    /// In pixels.
    #[must_use]
    pub const fn width(&self) -> usize {
        COLS * self.cell_w
    }

    /// Draws a line of pixels: line `y` of the cells in `row`, as it is at `ms`. Inline, and without
    /// anything that could panic, as `update` needs it in RAM.
    #[expect(clippy::inline_always, reason = "`update` needs it in RAM")]
    #[inline(always)]
    pub fn draw_line(&self, row: usize, y: usize, ms: u32, line: &mut [u16]) {
        let Some(&cells) = self.cells.get(row) else { return };
        let mut rest = line;
        for col in 0..COLS {
            // Not `chunks_mut`, which panics for 0.
            let Some((cell, others)) = rest.split_at_mut_checked(self.cell_w) else { return };
            rest = others;
            if cells >> col & 1 == 0 {
                cell.fill(self.page);
                continue;
            }
            let level = level(col, row, ms) % LEVELS;
            let color = self.colors[level];
            let mut bits = self.characters[level * CHARS.len() / LEVELS][y.min(MAX_LINE_H - 1)];
            for pixel in cell {
                *pixel = if bits & 0x8000 == 0 { self.behind } else { color };
                bits <<= 1;
            }
        }
    }
}

/// Where the bar is on the screen, in pixels: below the message of the start screen.
pub const BAR_X: usize = 40;
pub const BAR_Y: usize = 260;
pub const BAR_W: usize = 240;
pub const BAR_H: usize = 6;
const BAR_TRACK: u16 = 0x4208;
const BAR_DONE: u16 = 0x4DAF;

/// Draws a line of the bar, of which `done` pixels are full.
#[expect(clippy::inline_always, reason = "`update` needs it in RAM")]
#[inline(always)]
pub fn draw_bar_line(done: usize, line: &mut [u16]) {
    for (x, pixel) in line.iter_mut().enumerate() {
        // Or the compiler writes out the loop, which takes RAM in `update`.
        *pixel = if black_box(x) < done { BAR_DONE } else { BAR_TRACK };
    }
}

static CELLS: [u64; ROWS] = {
    let mut cells = [0; ROWS];
    let mut row = 0;
    while row < ROWS {
        let mut col = 0;
        while col < COLS {
            if is_letter(col, row) {
                cells[row] |= 1 << col;
            }
            col += 1;
        }
        row += 1;
    }
    cells
};

/// The colors of the [`LEVELS`], in RGB565.
static DARK: [u16; LEVELS] =
    gradient([c(74, 72, 168), c(66, 118, 230), c(64, 180, 250), c(226, 252, 248)]);
static LIGHT: [u16; LEVELS] =
    gradient([c(150, 170, 226), c(92, 132, 220), c(40, 94, 200), c(20, 42, 124)]);

const fn c(r: u8, g: u8, b: u8) -> Rgb {
    Rgb { r, g, b }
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
    use pico_term_vt::num::to_u32;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        the_wave_starts_over_and_reaches_every_level,
        only_the_letters_are_drawn,
        the_bar_fills_up,
    ];

    fn the_wave_starts_over_and_reaches_every_level() {
        const FRAME_MS: u32 = FRAME_US / 1000;
        const ALL_MS: u32 = to_u32(PERIOD) * STEP_MS;
        let mut seen = [false; LEVELS];
        for ms in (0..ALL_MS).step_by(FRAME_MS as usize) {
            let mut changed = false;
            for (row, col) in (0..ROWS).flat_map(|row| (0..COLS).map(move |col| (row, col))) {
                let now = level(col, row, ms);
                seen[now] = true;
                assert_eq!(now, level(col, row, ms + ALL_MS));
                // It does not jump, also not when it starts over.
                let next = level(col, row, ms + FRAME_MS);
                assert!(now.abs_diff(next) <= 2);
                changed |= now != next;
            }
            assert!(changed);
        }
        assert_eq!(seen, [true; LEVELS]);
    }

    fn only_the_letters_are_drawn() {
        /// No part of the name has it.
        const PAGE: u16 = 0x07E0;
        for (theme, font) in [ThemeMode::Dark, ThemeMode::Light].into_iter().zip(FontSize::ALL) {
            let name = Name::new(theme, font, PAGE);
            for (row, y) in (0..ROWS).flat_map(|row| (0..font.line_h()).map(move |y| (row, y))) {
                let mut line = [PAGE; MAX_WIDTH];
                name.draw_line(row, y, to_u32(row * 977), &mut line);
                for (x, pixel) in line.iter().enumerate() {
                    let col = x / font.cell_w();
                    assert_eq!(*pixel != PAGE, col < COLS && is_letter(col, row));
                }
            }
        }
    }

    fn the_bar_fills_up() {
        for done in [0, 1, 100, BAR_W] {
            let mut line = [0; BAR_W];
            draw_bar_line(done, &mut line);
            let (full, empty) = line.split_at(done);
            assert!(full.iter().all(|&pixel| pixel == BAR_DONE));
            assert!(empty.iter().all(|&pixel| pixel == BAR_TRACK));
        }
    }
}
