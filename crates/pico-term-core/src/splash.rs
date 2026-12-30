//! The name on the start screen, in large letters made of characters. The letters stay where they
//! are, while colors drift through them, waves of light replace their characters, some of those
//! sparkle, and a gleam runs over it all. A pixel takes a few additions and four tables.

use core::hint::black_box;

use pico_term_vt::Rgb;
use pico_term_vt::num::{to_u8, to_u32};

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

/// Steps of the colors, which go around in a circle, and of the light on them.
const HUES: usize = 64;
const LIGHTS: usize = 32;
/// Whoever divides one of these by the other gets a whole number, and no more than 256 fits a byte.
const HUE_STEP: usize = 256 / HUES;
const LIGHT_STEP: usize = 256 / LIGHTS;

/// The more light, the more of its cell a character covers.
const CHARS: [char; 8] = ['.', ':', '-', '=', '+', '*', '#', '@'];
type Characters = [Glyph; CHARS.len()];

/// The widest line of the name, in pixels.
pub const MAX_WIDTH: usize = COLS * FontSize::Px10.cell_w();

/// All that it takes to draw the name, and the bar below it.
#[derive(Clone)]
pub struct Name<'a> {
    paint: &'a Paint,
    page: u16,
    waves: [u8; 256],
    characters: Characters,
    /// A bit for each cell that is part of a letter, with the leftmost one in the lowest.
    cells: [u64; ROWS],
    cell_w: usize,
    /// Of the lines of the full part. It looks round.
    bar_lights: [u8; BAR_H],
}

impl Name<'_> {
    /// `page` is the color around it.
    #[must_use]
    pub fn new(theme: ThemeMode, font: FontSize, page: u16) -> Name<'static> {
        let paint = match theme {
            ThemeMode::Dark => &DARK,
            ThemeMode::Light => &LIGHT,
        };
        Name {
            paint,
            page,
            waves: WAVES,
            characters: CHARS.map(|ch| glyph(ch, false, font).rows),
            cells: CELLS,
            cell_w: font.cell_w(),
            bar_lights: [19, 24, 27, 27, 23, 17],
        }
    }

    /// The same, with a copy of all that is in the flash.
    #[must_use]
    pub fn in_ram<'b>(&self, copy: &'b mut Paint) -> Name<'b> {
        *copy = *self.paint;
        let Self { page, waves, characters, cells, cell_w, bar_lights, .. } = *self;
        Name { paint: copy, page, waves, characters, cells, cell_w, bar_lights }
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
        let wave = |at: u32| u32::from(self.waves[(at & 0xFF) as usize]);
        // Pixels are as far apart as in the larger font.
        let top = to_u32(row * MAX_LINE_H + y);
        let time = |speed: u32| ms.wrapping_mul(speed) >> 8;

        // What depends on the line alone. The places in the waves are in halves of a pixel.
        let half = |at: u32| u32::from(self.waves[(at >> 1 & 0xFF) as usize]);
        let drift = wave((top * 3 / 2).wrapping_sub(time(19))) + 3 * time(9);
        let (over, across) = (2 * time(13), 2 * (top + time(29)));
        let sweep = (time(56) % GLINT_EVERY).wrapping_sub(top / 2);
        let swell = |x: u32, top: u32| {
            let long = half((3 * x + 2 * top).wrapping_sub(2 * time(34)));
            let short = wave((3 * x).wrapping_sub(2 * top).wrapping_add(time(23)));
            (5 * long + 3 * short) / 8
        };
        let row_top = to_u32(row * MAX_LINE_H);

        let mut left = 0;
        let mut rest = line;
        for col in 0..to_u32(COLS) {
            // Not `chunks_mut`, which panics for 0.
            let Some((cell, others)) = rest.split_at_mut_checked(self.cell_w) else { return };
            rest = others;
            if cells >> col & 1 == 0 {
                cell.fill(self.page);
                left += CELL;
                continue;
            }
            // One light for all of the cell chooses its character.
            let spark = spark(col, to_u32(row), ms);
            let shape = ((swell(left, row_top) + spark / 4).min(255) / 32) as usize;
            let mut bits = self.characters[shape & 7][y.min(MAX_LINE_H - 1)];
            // It moves so little within a cell that one is enough.
            let light = swell(left + CELL / 2, top) + spark;
            for (x, pixel) in (left..).zip(cell.iter_mut()) {
                let hue = (half(2 * x + over) + drift + half(x + across)) / 3;
                let hue = (hue as usize / HUE_STEP) % HUES;
                *pixel = if bits & 0x8000 == 0 {
                    self.paint.behind[hue]
                } else {
                    // A narrow gleam runs over the name now and then.
                    let away = x.wrapping_sub(sweep).cast_signed().unsigned_abs();
                    let gleam = 255_u32.saturating_sub(away.saturating_mul(9));
                    let light = (light + gleam).min(255) as usize / LIGHT_STEP;
                    self.paint.front[light % LIGHTS][hue]
                };
                bits <<= 1;
            }
            left += CELL;
        }
    }

    /// Draws line `y` of the bar, of which `done` pixels are full.
    #[expect(clippy::inline_always, reason = "`update` needs it in RAM")]
    #[inline(always)]
    pub fn draw_bar_line(&self, done: usize, y: usize, ms: u32, line: &mut [u16]) {
        let time = |speed: u32| ms.wrapping_mul(speed) >> 8;
        let light = usize::from(self.bar_lights[y % BAR_H]);
        for (x, pixel) in line.iter_mut().enumerate() {
            // Or the compiler writes out the loop, which takes RAM in `update`.
            let at = black_box(to_u32(x));
            let hue = (at / 2).wrapping_sub(time(24)) as usize / HUE_STEP % HUES;
            *pixel = if x < done {
                let away = at.abs_diff(time(56) % GLINT_EVERY) as usize;
                let gleam = 8_usize.saturating_sub(away / 4);
                self.paint.front[(light + gleam).min(LIGHTS - 1)][hue]
            } else {
                self.paint.behind[hue]
            };
        }
    }
}

/// Where the bar is on the screen, in pixels: below the message of the start screen.
pub const BAR_X: usize = 40;
pub const BAR_Y: usize = 260;
pub const BAR_W: usize = 240;
pub const BAR_H: usize = 6;

/// Width of a cell in the larger font.
const CELL: u32 = to_u32(FontSize::Px10.cell_w());
/// So far the gleam goes until it starts again, most of it beside the name.
const GLINT_EVERY: u32 = 700;

/// How bright this cell sparkles on top of all else. A few do at a time, each for half a second.
#[expect(clippy::inline_always, reason = "`update` needs it in RAM")]
#[inline(always)]
const fn spark(col: u32, row: u32, ms: u32) -> u32 {
    // They do not all begin at once.
    let place = (col * 59 + row * 83).wrapping_mul(0x9E37_79B1);
    let ms = ms.wrapping_add(place >> 23);
    let chance = (place ^ (ms >> 9)).wrapping_mul(0x85EB_CA6B) >> 16;
    if chance & 31 != 0 {
        return 0;
    }
    let at = ms & 511;
    if at < 256 { at } else { 511 - at }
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

/// A sine from 0 to 255, by Bhaskara's formula.
static WAVES: [u8; 256] = {
    let mut waves = [0; 256];
    let mut at = 0;
    while at < 256 {
        let half = at % 128;
        let product = half * (128 - half);
        let height = 16 * product * 255 / (5 * 128 * 128 - 4 * product);
        // Up to 255 / 2 from the middle.
        waves[at] = to_u8(if at < 128 { usize::midpoint(255, height) } else { (255 - height) / 2 });
        at += 1;
    }
    waves
};

/// The colors of a theme.
#[derive(Clone, Copy)]
pub struct Paint {
    /// By the light and the hue.
    front: [[u16; HUES]; LIGHTS],
    /// Behind the characters. It keeps the letters readable where those are small.
    behind: [u16; HUES],
}

impl Paint {
    /// For [`Name::in_ram`].
    pub const EMPTY: Self = Self { front: [[0; HUES]; LIGHTS], behind: [0; HUES] };
}

static DARK: Paint = paint(
    [
        c(70, 120, 255),
        c(40, 200, 255),
        c(60, 235, 190),
        c(120, 150, 255),
        c(190, 110, 255),
        c(255, 100, 190),
        c(255, 150, 110),
        c(150, 100, 255),
    ],
    (c(16, 20, 44), 90),
    c(255, 255, 255),
    22,
);
static LIGHT: Paint = paint(
    [
        c(30, 90, 220),
        c(0, 130, 200),
        c(0, 140, 120),
        c(60, 90, 220),
        c(120, 60, 210),
        c(200, 40, 130),
        c(210, 90, 30),
        c(100, 60, 210),
    ],
    (c(236, 240, 252), 110),
    c(16, 20, 60),
    20,
);

const fn c(r: u8, g: u8, b: u8) -> Rgb {
    Rgb { r, g, b }
}

/// `part` of 255 of the way from one color to the other.
const fn mix(from: Rgb, to: Rgb, part: usize) -> Rgb {
    const fn one(from: u8, to: u8, part: usize) -> u8 {
        to_u8((from as usize * (255 - part) + to as usize * part) / 255)
    }
    Rgb { r: one(from.r, to.r, part), g: one(from.g, to.g, part), b: one(from.b, to.b, part) }
}

/// The hues go from each of the `stops` to the next, and from the last to the first. Without light
/// they are close to `dim`, and full light makes them `bright`. Behind, there is a little of them.
const fn paint(stops: [Rgb; 8], (dim, start): (Rgb, usize), bright: Rgb, behind: usize) -> Paint {
    const EACH: usize = HUES / 8;
    let mut paint = Paint::EMPTY;
    let mut hue = 0;
    while hue < HUES {
        let stop = hue / EACH;
        let pure = mix(stops[stop], stops[(stop + 1) % 8], hue % EACH * 255 / EACH);
        paint.behind[hue] = mix(dim, pure, 2 * behind).to_rgb565();
        let mut light = 0;
        while light < LIGHTS {
            // Only what is brightest leaves the pure color.
            let pure_at = LIGHTS * 7 / 8;
            paint.front[light][hue] = if light < pure_at {
                mix(dim, pure, start + (255 - start) * light / pure_at)
            } else {
                mix(pure, bright, 255 * (light - pure_at) / (LIGHTS - 1 - pure_at))
            }
            .to_rgb565();
            light += 1;
        }
        hue += 1;
    }
    paint
}

#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![the_letters_stay_and_the_light_moves, the_bar_fills_up];

    /// No part of the name has it.
    const PAGE: u16 = 0x07E0;

    fn the_letters_stay_and_the_light_moves() {
        for (theme, font) in [ThemeMode::Dark, ThemeMode::Light].into_iter().zip(FontSize::ALL) {
            let name = Name::new(theme, font, PAGE);
            let mut copy = Paint::EMPTY;
            let in_ram = name.in_ram(&mut copy);
            let mut before = [0; MAX_WIDTH];
            for (ms, row, y) in (0..3 * ROWS * font.line_h())
                .map(|at| (to_u32(at) * 977, at / font.line_h() % ROWS, at % font.line_h()))
            {
                let mut line = [PAGE; MAX_WIDTH];
                name.draw_line(row, y, ms, &mut line);
                for (x, pixel) in line.iter().enumerate() {
                    let col = x / font.cell_w();
                    assert_eq!(*pixel != PAGE, col < COLS && is_letter(col, row));
                }
                // Between the two words there is nothing.
                assert!(line != before || CELLS[row] == 0, "{row} {y}");
                before = line;
                let mut line = [PAGE; MAX_WIDTH];
                in_ram.draw_line(row, y, ms, &mut line);
                assert!(line == before, "{row} {y}");
            }
        }
    }

    fn the_bar_fills_up() {
        let name = Name::new(ThemeMode::Dark, FontSize::Px10, PAGE);
        let full = |done| {
            let mut line = [0; BAR_W];
            name.draw_bar_line(done, 2, 0, &mut line);
            let mut empty = [0; BAR_W];
            name.draw_bar_line(0, 2, 0, &mut empty);
            line.iter().zip(empty).filter(|(pixel, empty)| *pixel != empty).count()
        };
        assert_eq!([0, 1, 100, BAR_W].map(full), [0, 1, 100, BAR_W]);
    }
}
