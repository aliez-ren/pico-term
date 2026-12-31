//! The history of Rex, which is text with ANSI escape sequences in the PSRAM.

use core::ops::Range;

use pico_term_vt::num::{to_u8, to_u16};
use pico_term_vt::{CursorShape, Rgb, char_width, grapheme_width, join};

use super::frame::{DefaultBg, Look};
use super::terminal::{MAX_ROW_CELLS, RowCell, ink};
use super::{DisplaySink, StripRenderer, is_light_rgb};

/// Adds blank cells from `col` up to `to_col` or the end of the longest row.
fn push_blanks(
    cells: &mut [RowCell; MAX_ROW_CELLS],
    n_cells: &mut usize,
    col: &mut usize,
    to_col: usize,
    (fg, bg): (u16, u16),
) {
    while *col < to_col.min(MAX_ROW_CELLS) && *n_cells < MAX_ROW_CELLS {
        cells[*n_cells] = RowCell { col: to_u16(*col), fg, bg, ..RowCell::BLANK };
        *n_cells += 1;
        *col += 1;
    }
}

/// Active ANSI SGR style tracked while rendering `format: "vt"` scrollback lines.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "independent text attributes")]
struct AnsiStyle {
    fg: Option<Rgb>,
    bg: Option<Rgb>,
    bold: bool,
    faint: bool,
    underline: bool,
    inverse: bool,
}

fn ansi_256_color(idx: u8, light_theme: bool) -> Rgb {
    const ANSI16_DARK: [(u8, u8, u8); 16] = [
        (24, 28, 36),    // 0 black
        (224, 96, 96),   // 1 red
        (110, 215, 130), // 2 green
        (235, 195, 95),  // 3 yellow
        (105, 165, 245), // 4 blue
        (205, 135, 235), // 5 magenta
        (95, 210, 220),  // 6 cyan
        (215, 222, 234), // 7 white
        (115, 128, 148), // 8 bright black (gray)
        (255, 128, 128), // 9 bright red
        (145, 242, 165), // 10 bright green
        (255, 225, 130), // 11 bright yellow
        (140, 195, 255), // 12 bright blue
        (232, 165, 255), // 13 bright magenta
        (135, 238, 248), // 14 bright cyan
        (250, 252, 255), // 15 bright white
    ];
    const ANSI16_LIGHT: [(u8, u8, u8); 16] = [
        (36, 41, 47),    // 0 black
        (207, 34, 46),   // 1 red
        (17, 99, 41),    // 2 green
        (154, 103, 0),   // 3 yellow
        (9, 105, 218),   // 4 blue
        (130, 80, 223),  // 5 magenta
        (27, 124, 131),  // 6 cyan
        (110, 119, 129), // 7 white (mid gray on light bg)
        (87, 96, 106),   // 8 bright black
        (164, 14, 38),   // 9 bright red
        (26, 127, 55),   // 10 bright green
        (125, 78, 0),    // 11 bright yellow
        (33, 139, 255),  // 12 bright blue
        (164, 117, 249), // 13 bright magenta
        (49, 146, 170),  // 14 bright cyan
        (140, 149, 159), // 15 bright white
    ];
    if idx < 16 {
        let table = if light_theme { &ANSI16_LIGHT } else { &ANSI16_DARK };
        let (r, g, b) = table[idx as usize];
        return Rgb { r, g, b };
    }
    if idx < 232 {
        const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
        let n = idx - 16;
        let r = LEVELS[(n / 36) as usize];
        let g = LEVELS[((n / 6) % 6) as usize];
        let b = LEVELS[(n % 6) as usize];
        return Rgb { r, g, b };
    }
    let v = 8u8.saturating_add((idx - 232).saturating_mul(10));
    Rgb { r: v, g: v, b: v }
}

fn apply_sgr_params(style: &mut AnsiStyle, params_str: &str, light_theme: bool) {
    if params_str.is_empty() {
        *style = AnsiStyle::default();
        return;
    }
    // Parse semicolon/colon-separated numeric tokens into a small fixed stack buffer.
    let color = |n: u16| ansi_256_color(to_u8(n.into()), light_theme);
    let mut nums = [0u16; 16];
    let mut count = 0usize;
    for tok in params_str.split([';', ':']) {
        if count >= nums.len() {
            break;
        }
        let val = tok.parse::<u16>().unwrap_or(0);
        nums[count] = val;
        count += 1;
    }
    let mut i = 0usize;
    while i < count {
        match nums[i] {
            0 => *style = AnsiStyle::default(),
            1 => style.bold = true,
            2 => style.faint = true,
            4 => style.underline = true,
            7 => style.inverse = true,
            22 => {
                style.bold = false;
                style.faint = false;
            }
            24 => style.underline = false,
            27 => style.inverse = false,
            30..=37 => style.fg = Some(color(nums[i] - 30)),
            39 => style.fg = None,
            40..=47 => style.bg = Some(color(nums[i] - 40)),
            49 => style.bg = None,
            90..=97 => style.fg = Some(color(nums[i] - 90 + 8)),
            100..=107 => style.bg = Some(color(nums[i] - 100 + 8)),
            38 | 48 => {
                let is_fg = nums[i] == 38;
                if i + 2 < count && nums[i + 1] == 5 {
                    let c = color(nums[i + 2]);
                    if is_fg {
                        style.fg = Some(c);
                    } else {
                        style.bg = Some(c);
                    }
                    i += 2;
                } else if i + 4 < count && nums[i + 1] == 2 {
                    // Handle both `38;2;r;g;b` and ITU `38:2::r:g:b` (extra colorspace id)
                    let (r_idx, step) = if i + 5 < count && params_str.contains(':') {
                        (i + 3, 5)
                    } else {
                        (i + 2, 4)
                    };
                    let c = Rgb {
                        r: nums[r_idx].min(255) as u8,
                        g: nums[r_idx + 1].min(255) as u8,
                        b: nums[r_idx + 2].min(255) as u8,
                    };
                    if is_fg {
                        style.fg = Some(c);
                    } else {
                        style.bg = Some(c);
                    }
                    i += step;
                }
            }
            _ => {}
        }
        i += 1;
    }
}

/// The length of the escape sequence at the start of `text`, or `None` if there is none. Those that
/// start with `ESC [` also have parameters and a last byte, which is 0 for others.
pub(super) fn escape_sequence(text: &str) -> Option<(usize, &str, u8)> {
    let mut chars = text.strip_prefix('\x1B')?.chars();
    let kind = chars.next()?;
    let rest = chars.as_str();
    let start = text.len() - rest.len();
    Some(match kind {
        '[' => match rest.bytes().position(|b| (0x40..=0x7E).contains(&b)) {
            Some(n) => (start + n + 1, &rest[..n], rest.as_bytes()[n]),
            None => (text.len(), "", 0),
        },
        ']' => {
            let bell = rest.find('\x07').map(|n| n + 1);
            let end = rest[..bell.unwrap_or(rest.len())].find("\x1B\\").map(|n| n + 2);
            (end.or(bell).map_or(text.len(), |n| start + n), "", 0)
        }
        _ => (start, "", 0),
    })
}

/// Scans a single VT line solely to advance `style` across ANSI SGR sequences.
fn advance_ansi_style(line: &str, style: &mut AnsiStyle, light_theme: bool) {
    let mut rest = line;
    while let Some(at) = rest.find('\x1B') {
        let Some((len, params, last)) = escape_sequence(&rest[at..]) else {
            break;
        };
        if last == b'm' {
            apply_sgr_params(style, params, light_theme);
        }
        rest = &rest[at + len..];
    }
}

/// History that is drawn line by line, as the style of one line goes on in the next one.
pub struct TextHistory {
    style: AnsiStyle,
    default_colors: (Rgb, Rgb),
    joins_characters: bool,
}

impl TextHistory {
    #[must_use]
    pub fn new(default_colors: (Rgb, Rgb), joins_characters: bool) -> Self {
        Self { style: AnsiStyle::default(), default_colors, joins_characters }
    }

    /// Takes the style from a line before those on the screen.
    pub fn skip(&mut self, line: &str) {
        let light_theme = is_light_rgb(self.default_colors.1);
        advance_ansi_style(line, &mut self.style, light_theme);
    }
}

impl StripRenderer {
    /// Renders the next line of the history (`format: "vt"`), preserving ANSI 16/256/TrueColor SGR
    /// styles, with a 2px right-edge scrollbar thumb.
    pub fn draw_text_history<D: DisplaySink>(
        &mut self,
        sink: &mut D,
        history: &mut TextHistory,
        line: &str,
        row: usize,
        thumb: &Range<usize>,
    ) {
        self.fill_strip(history.default_colors.1.to_rgb565());
        let TextHistory { style, default_colors, joins_characters } = history;
        self.draw_ansi_scrollback_line(line, style, *default_colors, *joins_characters);
        self.push_history_row(sink, row, thumb);
    }

    fn draw_ansi_scrollback_line(
        &mut self,
        line: &str,
        style: &mut AnsiStyle,
        default_colors: (Rgb, Rgb),
        joins_characters: bool,
    ) {
        let (text_color, default_bg) = default_colors;
        let background = DefaultBg::new(default_bg);
        let shown = |colors| Look::new(colors, &background).colors(&background);
        let mut row_cells = [RowCell::BLANK; MAX_ROW_CELLS];
        let mut n_cells = 0usize;
        let bytes = line.as_bytes();
        let mut i = 0usize;
        let mut col: usize = 0;

        while i < bytes.len() {
            if let Some((len, params, last)) = escape_sequence(&line[i..]) {
                match last {
                    b'm' => apply_sgr_params(style, params, is_light_rgb(default_bg)),
                    // The server moves the cursor over cells that were never written
                    // instead of sending spaces. They have no style.
                    b'C' => {
                        let n = params.parse::<usize>().unwrap_or(1).max(1);
                        let to = col.saturating_add(n);
                        push_blanks(
                            &mut row_cells,
                            &mut n_cells,
                            &mut col,
                            to,
                            shown((text_color, default_bg)),
                        );
                    }
                    _ => {}
                }
                i += len;
                continue;
            }

            let Some(ch) = line[i..].chars().next() else {
                break;
            };

            if ch == '\t' {
                i += 1;
                let next_col = (col + 8) & !7;
                let bg = style.bg.unwrap_or(default_bg);
                push_blanks(
                    &mut row_cells,
                    &mut n_cells,
                    &mut col,
                    next_col,
                    shown((text_color, bg)),
                );
                continue;
            }
            // Like the terminal did.
            let (len, width) = if joins_characters && !ch.is_control() {
                grapheme_width(&line[i..])
            } else {
                (ch.len_utf8(), char_width(ch))
            };
            let marks = line[i..i + len].chars().skip(1);
            let ch = marks.fold(ch, |ch, mark| join(ch, mark.into()));
            i += len;
            if width == 0 {
                continue;
            }
            if col >= usize::from(self.font.cols()) || n_cells >= MAX_ROW_CELLS {
                // Keep scanning so trailing SGR resets still update `style`.
                continue;
            }

            let mut fg_rgb = style.fg.unwrap_or(text_color);
            let mut bg_rgb = style.bg.unwrap_or(default_bg);
            if style.inverse {
                core::mem::swap(&mut fg_rgb, &mut bg_rgb);
            }
            let wide = width == 2;
            let (fg, bg) = shown(ink(fg_rgb, bg_rgb, style.bold, style.faint, false));
            let underline = style.underline;
            row_cells[n_cells] =
                RowCell { col: to_u16(col), ch, fg, bg, underline, wide, is_cursor: false };
            n_cells += 1;
            col += if wide { 2 } else { 1 };
        }

        self.render_row(&row_cells[..n_cells], background.rgb565, CursorShape::Block, 0);
    }
}
