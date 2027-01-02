//! Runs on the board. See `scripts/test.sh`.

use alloc::vec::Vec;
use core::ops::Range;

use pico_term_vt::num::to_u16;
use pico_term_vt::{Rgb, Terminal, Test, char_width, test_list};

use crate::agent::Agent;
use crate::font::{FontSize, glyph};
use crate::i18n::Text;
use crate::prediction::Prediction;
use crate::tailscale::Qr;
use crate::theme::{BUILT_IN, Colors, contrast};
use crate::ui::{Bar, BarItem, Battery, Field, Hint, Logo, Row, Tone, View, view_rows};
use crate::words;

use super::history::escape_sequence;
use super::{DisplaySink, Frame, SCREEN_H, SCREEN_W, StripRenderer, TextHistory, take_line};

pub const TESTS: &[Test] = &test_list![
    only_what_changed_is_drawn,
    marks_are_on_their_character,
    no_black_gap_after_narrow_text_in_colored_bar,
    ime_status_bar_reuses_bottom_strip_only,
    input_method_bar_is_on_the_grid,
    scrollback_renders_ansi_truecolor_and_256_colors,
    scrollback_shows_cursor_moves_as_blank_cells,
    escape_sequences_end_where_they_should,
    text_and_backgrounds_keep_to_the_grid,
    only_symbols_without_a_narrow_glyph_take_a_blank,
    blocks_keep_to_their_cells,
    widths_are_those_of_the_terminal,
    every_theme_can_be_read,
    the_theme_changes_all_but_the_terminal,
    palettes_are_before_the_badge,
    message_breaks_at_newlines_and_the_edge,
    views_keep_to_the_grid,
    headers_have_the_title_and_the_keys,
    footers_make_room_for_information,
    qr_code_is_on_the_grid,
    bars_show_who_waits,
    fields_scroll_to_the_cursor,
];

fn message_breaks_at_newlines_and_the_edge() {
    for font in FontSize::ALL {
        let mut text = "short\n\n0123456789\n01234567890测";
        let mut lines = Vec::new();
        while !text.is_empty() {
            lines.push(take_line(&mut text, 10, font));
        }
        assert_eq!(lines, ["short", "", "0123456789", "0123456789", "0测"]);
        assert_eq!(take_line(&mut text, 10, font), "");
    }
}

/// The pixels of the first line.
struct CaptureSink {
    row0: alloc::vec::Vec<u16>,
}

impl CaptureSink {
    const fn new() -> Self {
        Self { row0: alloc::vec::Vec::new() }
    }
}

impl DisplaySink for CaptureSink {
    fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
        assert_eq!(rgb565.len(), SCREEN_W * usize::from(height));
        if y == 0 {
            self.row0 = rgb565.to_vec();
        }
    }
}

fn renderer(font: FontSize) -> StripRenderer {
    let mut renderer = StripRenderer::new();
    renderer.set_font(font);
    renderer
}

/// Draws the first line of a terminal without its cursor. Returns that and the background.
fn draw_line(font: FontSize, output: &str) -> (alloc::vec::Vec<u16>, u16) {
    let mut term = Terminal::new(font.cols(), font.rows()).unwrap();
    term.vt_write(b"\x1b[?25l");
    term.vt_write(output.as_bytes());
    let mut sink = CaptureSink::new();
    let mut frame = alloc::boxed::Box::new(Frame::new());
    let prediction = Prediction::default();
    renderer(font).draw_terminal(&mut sink, &mut frame, &term, &prediction, true).unwrap();
    (sink.row0, term.default_colors().1.to_rgb565())
}

/// Keeps the pixels of the first lines, and counts those that it got.
struct Panel {
    pixels: Vec<u16>,
    drawn: usize,
}

impl Panel {
    const LINES: usize = 4;

    fn new(font: FontSize) -> Self {
        Self { pixels: alloc::vec![0; SCREEN_W * font.line_h() * Self::LINES], drawn: 0 }
    }
}

impl DisplaySink for Panel {
    const TAKES_PARTS: bool = true;

    fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
        self.push_part(0..to_u16(SCREEN_W), y, height, rgb565);
    }

    fn push_part(&mut self, x: Range<u16>, y: u16, height: u16, rgb565: &[u16]) {
        let x = usize::from(x.start)..usize::from(x.end);
        let lines = self.pixels.chunks_mut(SCREEN_W).skip(y.into()).take(height.into());
        for (to, from) in lines.zip(rgb565.chunks(SCREEN_W)) {
            to[x.clone()].copy_from_slice(&from[x.clone()]);
            self.drawn += x.len();
        }
    }
}

/// And it looks as if all of it was.
fn only_what_changed_is_drawn() {
    let nothing = Prediction::default();
    // Some of them reach into the next cell, if there is room.
    let texts = [
        "a", "bc", " ", "  ", "中", "文字", "①", "①①", "① ", "½", "─", "█ ", "\u{F07B}", "🙂",
        "e\u{301}", "x\u{323}",
    ];
    for font in FontSize::ALL {
        let mut term = Terminal::new(font.cols(), font.rows()).unwrap();
        let mut frame = alloc::boxed::Box::new(Frame::new());
        let mut panel = Panel::new(font);
        let mut renderer = renderer(font);
        renderer.draw_terminal(&mut panel, &mut frame, &term, &nothing, true).unwrap();
        let mut random = 1_u32;
        let mut below = |end: usize| {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (random >> 16) as usize % end
        };
        for step in 0..150 {
            for _ in 0..=below(3) {
                // Close to each other, and at both ends of the line.
                let col = [1 + below(12), usize::from(font.cols()) - below(4)][below(4) / 3];
                let output = match below(12) {
                    0 => alloc::format!("\x1b[{} q", 1 + below(6)),
                    1 => ["\x1b[?25l", "\x1b[?25h"][below(2)].into(),
                    2 => ["\x1b[K", "\x1b[2X", "\x1b[P", "\x1b[@"][below(4)].into(),
                    3 => alloc::format!("\x1b[{};{col}H", 1 + below(Panel::LINES)),
                    _ => alloc::format!(
                        "\x1b[{};{col}H\x1b[{}m{}\x1b[m",
                        1 + below(Panel::LINES),
                        ["", "41", "4", "7", "31"][below(5)],
                        texts[below(texts.len())]
                    ),
                };
                term.vt_write(output.as_bytes());
            }
            if step == 100 {
                term.vt_write(b"\x1b]11;#123456\x07");
            }
            renderer.draw_terminal(&mut panel, &mut frame, &term, &nothing, false).unwrap();
            let mut whole = Panel::new(font);
            let mut new = alloc::boxed::Box::new(Frame::new());
            renderer.draw_terminal(&mut whole, &mut new, &term, &nothing, true).unwrap();
            assert!(panel.pixels == whole.pixels, "step {step}");
        }

        let mut draw = |output: &[u8]| {
            term.vt_write(output);
            panel.drawn = 0;
            renderer.draw_terminal(&mut panel, &mut frame, &term, &nothing, false).unwrap();
            panel.drawn / (font.cell_w() * font.line_h())
        };
        draw(b"\x1b[2J\x1b[?25l\x1b[H0123456789 0123456789 0123456789 0123456789");
        assert_eq!(draw(b"\x1b[H0123456789\x1b[38;5;1m \x1b[m"), 0);
        // The parts are of two or three cells.
        let cells = draw(b"\x1b[1;2Hx\x1b[1;30Hx");
        assert!((2..=6).contains(&cells), "{cells}");
        let cells = draw(b"\x1b[1;5H\x1b[?25h");
        assert!((1..=3).contains(&cells), "{cells}");
        let cells = draw(b"\x1b[1;20H");
        assert!((2..=6).contains(&cells), "{cells}");
    }
}

fn marks_are_on_their_character() {
    // As file names from macOS are, and as others write the same.
    let apart =
        "e\u{301}A\u{30A}c\u{327}か\u{3099}ハ\u{309A}\u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}.";
    let joined = "éÅçがパ한그.";
    // Both are not in the font, one of them after the other.
    let several = ["e\u{323}\u{302}", "ê\u{323}", "e\u{302}\u{323}"];
    let history = |font, line: &str| {
        let mut history = TextHistory::new((Rgb::WHITE, Rgb::BLACK), true);
        let mut sink = CaptureSink::new();
        renderer(font).draw_text_history(&mut sink, &mut history, line, 0, &(0..1));
        sink.row0
    };
    let title = |font, line: &str| {
        let bar = Bar { chip: "", chip_tone: Tone::Session, text: line, right: &[] };
        let mut last = LastLine(Vec::new());
        renderer(font).draw_bar(&mut last, &bar);
        last.0
    };
    for font in FontSize::ALL {
        for draw in [
            &|line: &str| draw_line(font, line).0,
            &|line: &str| history(font, line),
            &|line: &str| title(font, line),
        ] as [&dyn Fn(&str) -> Vec<u16>; 3]
        {
            assert_eq!(draw(apart), draw(joined));
            assert!(several.iter().all(|text| draw(text) == draw(several[0])));
            let looks = ["e", "ê", "e\u{323}", several[0], "s\u{336}", "s", "E\u{303}", "E"];
            let looks: Vec<_> = looks.iter().map(|text| draw(text)).collect();
            for (at, look) in looks.iter().enumerate() {
                assert!(!looks[..at].contains(look), "{at}");
            }
        }
    }
}

fn no_black_gap_after_narrow_text_in_colored_bar() {
    for font in FontSize::ALL {
        let (row, _) = draw_line(font, "\x1b[48;2;34;51;68m hi        \x1b[0m");
        let bar_bg = Rgb { r: 34, g: 51, b: 68 }.to_rgb565();
        // No ink of these letters is in the last line of pixels.
        let bottom = &row[(font.line_h() - 1) * SCREEN_W..];
        assert_eq!(bottom[..11 * font.cell_w()], alloc::vec![bar_bg; 11 * font.cell_w()]);
        assert_ne!(bottom[11 * font.cell_w()], bar_bg);
    }
}

fn ime_status_bar_reuses_bottom_strip_only() {
    use crate::ime::{Ime, ImeAction, SliceDictSource, dict::tests::FILES, userdb::tests::userdb};
    use crate::key::Key;

    struct BarSink {
        strips: alloc::vec::Vec<(u16, u16, usize)>,
    }
    impl DisplaySink for BarSink {
        fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
            self.strips.push((y, height, rgb565.len()));
        }
    }

    let mut ime = Ime::new(SliceDictSource::new(FILES), userdb(32));
    assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::Consumed);
    for c in "zhongwen".chars() {
        assert_eq!(ime.handle_key(Key::Char(c)), ImeAction::Consumed);
    }
    let view = ime.bar_view().expect("IME bar view");
    assert_ne!(view.candidates.len(), 0);

    for font in FontSize::ALL {
        let mut sink = BarSink { strips: alloc::vec::Vec::new() };
        renderer(font).draw_ime_status_bar(&mut sink, &view);
        let line_h = font.line_h();
        assert_eq!(
            sink.strips,
            alloc::vec![(to_u16(SCREEN_H - line_h), to_u16(line_h), SCREEN_W * line_h)]
        );
    }
}

fn input_method_bar_is_on_the_grid() {
    use crate::ime::{Ime, SliceDictSource, dict::tests::FILES, userdb::tests::userdb};
    use crate::key::Key;

    for font in FontSize::ALL {
        let palette = renderer(font).palette();
        let mut ime = Ime::new(SliceDictSource::new(FILES), userdb(32));
        ime.set_font(font);
        for key in [Key::Ctrl(' '), Key::Char('s'), Key::Char('h'), Key::Char('i')] {
            ime.handle_key(key);
        }
        // The first page has no arrow to the left.
        for arrows in [" >", "<>", "<>"] {
            let view = ime.bar_view().unwrap();
            let mut line = LastLine(Vec::new());
            renderer(font).draw_ime_status_bar(&mut line, &view);

            let numbered = view.candidates.iter().enumerate();
            let candidates: Vec<_> =
                numbered.map(|(at, it)| alloc::format!("{}{it}", at + 1)).collect();
            let text = alloc::format!(" {} | {}", view.preedit_display, candidates.join(" "));
            let cols = usize::from(font.cols());
            let blanks = cols - font.text_cells(&text) - 3;
            let text = alloc::format!("{text}{:blanks$}{arrows} ", "");
            let mut same = renderer(font);
            same.fill_strip(palette.bar_bg);
            same.draw_text(&text, 0, cols, palette.text_fg, palette.bar_bg);
            let is_drawn = |pixel: &u16| ![palette.bar_bg, palette.sel_bg].contains(pixel);
            assert!(
                line.0.iter().map(is_drawn).eq(same.buf[..line.0.len()].iter().map(is_drawn)),
                "{text}"
            );
            drop(view);
            ime.handle_key(Key::Char('='));
        }
    }
}

fn scrollback_renders_ansi_truecolor_and_256_colors() {
    let mut renderer = StripRenderer::new();
    let mut sink = CaptureSink::new();
    let default_colors = (Rgb { r: 220, g: 220, b: 220 }, Rgb::BLACK);
    // Full block `█` with TrueColor RGB (238, 119, 51) on row 0
    let line = "\x1b[38;2;238;119;51m█\x1b[0m";
    let mut history = TextHistory::new(default_colors, true);
    renderer.draw_text_history(&mut sink, &mut history, line, 0, &(0..1));
    let expected = Rgb { r: 238, g: 119, b: 51 }.to_rgb565();
    assert_eq!(sink.row0[0], expected);
}

fn escape_sequences_end_where_they_should() {
    for (text, expected) in [
        ("\x1B[1;31mred", Some((7, "1;31", b'm'))),
        ("\x1B[mred", Some((3, "", b'm'))),
        ("\x1B[1;31", Some((6, "", 0))),
        ("\x1B]0;title\x07red\x1B\\", Some((10, "", 0))),
        ("\x1B]0;標題\x1B\\red\x07", Some((12, "", 0))),
        ("\x1B]0;title", Some((9, "", 0))),
        ("\x1B7red", Some((2, "", 0))),
        // The rest has to begin with a whole character.
        ("\x1B紅red", Some((4, "", 0))),
        ("\x1B", None),
        ("red\x1B[m", None),
    ] {
        assert_eq!(escape_sequence(text), expected, "{text:?}");
    }
}

fn scrollback_shows_cursor_moves_as_blank_cells() {
    fn draw(line: &str) -> alloc::vec::Vec<u16> {
        let mut sink = CaptureSink::new();
        let mut history = TextHistory::new((Rgb::WHITE, Rgb::BLACK), true);
        StripRenderer::new().draw_text_history(&mut sink, &mut history, line, 0, &(0..1));
        sink.row0
    }
    for (moves, spaces) in [
        ("\x1b[6Cfn\x1b[1Crun(\x1b[C&self)", "      fn run( &self)"),
        // Skipped cells do not take the current background.
        ("\x1b[44ma\x1b[3Cb", "\x1b[44ma\x1b[0m   \x1b[44mb"),
        // A move past the end of the row.
        ("ab\x1b[999Cc", "ab"),
    ] {
        assert!(draw(moves) == draw(spaces), "{moves:?} looks different from {spaces:?}");
    }
    assert_ne!(draw("\x1b[6Cfn"), draw("fn"));
}

fn text_and_backgrounds_keep_to_the_grid() {
    let blue = Rgb { r: 34, g: 85, b: 170 }.to_rgb565();
    for font in FontSize::ALL {
        let cell_w = font.cell_w();
        // The last columns are on the screen, whatever is before them.
        let line = alloc::format!("中WWii{}h", " ".repeat(usize::from(font.cols()) - 7));
        let (row, bg) = draw_line(font, &line);
        for (cell, ch) in
            [(0, '中'), (2, 'W'), (3, 'W'), (4, 'i'), (5, 'i'), (usize::from(font.cols()) - 1, 'h')]
        {
            let cells = char_width(ch);
            let glyph = glyph(ch, cells == 2, font).rows;
            for y in 0..font.line_h() {
                for x in 0..cells * cell_w {
                    let lit = row[y * SCREEN_W + cell * cell_w + x] != bg;
                    assert_eq!(lit, glyph[y] << x & 0x8000 != 0, "{ch:?} at {x}, {y}");
                }
            }
        }
        // A powerline pill has no gaps around its text.
        let (row, bg) = draw_line(
            font,
            "\x1b[38;2;34;85;170m\u{E0B6}\x1b[48;2;34;85;170;38;2;255;255;255mhi\x1b[0;38;2;34;85;170m\u{E0B0}\x1b[0m",
        );
        let bottom = &row[(font.line_h() - 1) * SCREEN_W..];
        assert_eq!(bottom[cell_w..3 * cell_w], alloc::vec![blue; 2 * cell_w]);
        let middle = &row[font.line_h() / 2 * SCREEN_W..];
        assert!(!middle[cell_w..4 * cell_w - 1].contains(&bg));
    }
}

fn cell_pixels(row: &[u16], font: FontSize, x: usize) -> alloc::vec::Vec<u16> {
    let cell_w = font.cell_w();
    row.chunks(SCREEN_W).flat_map(|line| &line[x * cell_w..][..cell_w]).copied().collect()
}

fn only_symbols_without_a_narrow_glyph_take_a_blank() {
    for font in FontSize::ALL {
        let second_cell = |output: &str| cell_pixels(&draw_line(font, output).0, font, 1);
        for symbol in "½①".chars() {
            let output = |next| alloc::format!("{symbol}{next}");
            // The font's glyph takes the blank. Without one, it keeps to its cell.
            assert_ne!(second_cell(&output(" ")), second_cell("  "), "{symbol:?}");
            for next in ["a", "\x1b[44m "] {
                let blank = alloc::format!(" {next}");
                assert_eq!(second_cell(&output(next)), second_cell(&blank), "{symbol:?}");
            }
        }
        // Those that we draw for one cell keep to it.
        for symbol in "─╮●○→—\u{F07B}".chars() {
            for next in [" ", "a"] {
                let output = |symbol| alloc::format!("{symbol}{next}");
                assert_eq!(second_cell(&output(symbol)), second_cell(&output(' ')), "{symbol:?}");
            }
        }
    }
}

fn blocks_keep_to_their_cells() {
    for font in FontSize::ALL {
        let second_cell = |output: &str| cell_pixels(&draw_line(font, output).0, font, 1);
        for block in '\u{2580}'..='\u{259F}' {
            for next in ["", " ", "a"] {
                let output = alloc::format!("{block}{next}");
                let blank = alloc::format!(" {next}");
                assert_eq!(second_cell(&output), second_cell(&blank), "{block:?}");
            }
        }
    }
}

fn widths_are_those_of_the_terminal() {
    let scrollback = |font, line: &str| {
        let mut history = TextHistory::new((Rgb::WHITE, Rgb::BLACK), true);
        let mut sink = CaptureSink::new();
        renderer(font).draw_text_history(&mut sink, &mut history, line, 0, &(0..1));
        sink.row0
    };
    for font in FontSize::ALL {
        for draw in [&|line: &str| draw_line(font, line).0, &|line: &str| scrollback(font, line)]
            as [&dyn Fn(&str) -> alloc::vec::Vec<u16>; 2]
        {
            let cell = |line: &str, x| cell_pixels(&draw(line), font, x);
            // Narrow and wide emoji do not hide or move what is after them.
            assert_eq!(cell("⏱x", 1), cell(" x", 1));
            assert_eq!(cell("⚪x", 2), cell("  x", 2));
            assert_ne!(cell("⚪x", 1), cell("  x", 1));
            // At the end of the text, too.
            assert_eq!(cell("①", 1), cell("① ", 1));
            assert_ne!(cell("①", 1), cell("  ", 1));
            assert_eq!(cell("\x1b[?2027h❤\u{FE0F}x", 2), cell("  x", 2));
        }
    }
}

/// What the screen shows for these bits.
fn rgb(color: u16) -> Rgb {
    let part = |bits: u16, of: u16| u8::try_from((color >> bits & of) * 255 / of).unwrap();
    Rgb { r: part(11, 31), g: part(5, 63), b: part(0, 31) }
}

/// What is on the screen besides the terminal.
fn every_theme_can_be_read() {
    let mut renderer = StripRenderer::new();
    for (name, theme) in BUILT_IN {
        renderer.set_theme(theme);
        let p = renderer.palette();
        for (fg, bgs, least) in [
            (p.text_fg, &[p.bg, p.bar_bg, p.hdr_bg][..], 40),
            (p.hdr_fg, &[p.bg, p.bar_bg, p.hdr_bg], 40),
            (p.accent_fg, &[p.bar_bg, p.hdr_bg], 35),
            (p.group_fg, &[p.bg, p.bar_bg], 35),
            (p.sess_fg, &[p.bg, p.bar_bg], 35),
            (p.good_fg, &[p.bg, p.bar_bg], 35),
            (p.warn_fg, &[p.bg, p.bar_bg], 35),
            (p.bad_fg, &[p.bg, p.bar_bg], 35),
            (p.dim_fg, &[p.bg, p.bar_bg], 28),
            (p.tree_fg, &[p.bg, p.bar_bg], 15),
            (p.sel_fg, &[p.sel_bg], 40),
            (p.sel_dim_fg, &[p.sel_bg], 30),
            (p.sel_good_fg, &[p.sel_bg], 30),
            (p.sel_bg, &[p.bg], 12),
            (p.notice_fg, &[p.notice_bg], 40),
        ] {
            for &bg in bgs {
                let found = contrast(rgb(fg), rgb(bg));
                assert!(found >= least, "{name}: {fg:04x} on {bg:04x} has {found}, not {least}");
            }
        }
    }
}

fn the_theme_changes_all_but_the_terminal() {
    let header = |renderer: &mut StripRenderer| {
        let mut sink = CaptureSink::new();
        renderer.draw_status_screen(&mut sink, "HDR", "");
        // Right of the text.
        sink.row0[SCREEN_W - 1]
    };
    let mut renderer = StripRenderer::new();
    let dark = header(&mut renderer);
    renderer.set_theme(&BUILT_IN[1].1);
    let light = header(&mut renderer);
    assert!(dark < 0x3000 && light > 0xC000, "{dark:04x} {light:04x}");

    // The history of Rex has the colors of the theme, too.
    for (_, theme) in &BUILT_IN[..2] {
        renderer.set_theme(theme);
        let mut sink = CaptureSink::new();
        let mut history = TextHistory::new((theme.foreground, theme.background), true);
        history.skip("\x1b[41m", theme);
        renderer.draw_text_history(&mut sink, &mut history, " ", 0, &(0..1));
        // It has fewer bits.
        let (shown, red) = (rgb(sink.row0[0]), theme.palette[1]);
        for (shown, want) in [(shown.r, red.r), (shown.g, red.g), (shown.b, red.b)] {
            assert!(shown.abs_diff(want) <= 16, "{shown} {want}");
        }
    }
}

fn palettes_are_before_the_badge() {
    let (_, Colors { palette, .. }) = BUILT_IN[0];
    for font in FontSize::ALL {
        let row = Row { palette: true, ..Row::new("A").badge("B", Tone::Dim) };
        let screen = draw(font, &[row], || view(Some(0)), &mut 0);
        let start = usize::from(font.cols()) - 3 - palette.len();
        for (at, color) in palette.iter().enumerate() {
            let cell = screen.cell(font, 1, start + at);
            assert!(cell.iter().all(|&pixel| pixel == color.to_rgb565()), "{at}");
        }
    }
}

/// Keeps the first lines of the screen: all of it would not fit in memory.
struct Screen(Vec<u16>);

impl Screen {
    /// The background and what else is in a cell of the line.
    fn cell(&self, font: FontSize, line: usize, cell: usize) -> Vec<u16> {
        let (cell_w, line_h) = (font.cell_w(), font.line_h());
        let row = |y: usize| {
            let start = (line * line_h + y) * SCREEN_W + cell * cell_w;
            &self.0[start..start + cell_w]
        };
        (0..line_h).flat_map(row).copied().collect()
    }

    fn is_blank(&self, font: FontSize, line: usize, cell: usize) -> bool {
        let pixels = self.cell(font, line, cell);
        pixels.iter().all(|&pixel| pixel == pixels[0])
    }
}

impl DisplaySink for Screen {
    fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
        assert_eq!(rgb565.len(), usize::from(height) * SCREEN_W);
        let start = usize::from(y) * SCREEN_W;
        if let Some(kept) = self.0.get_mut(start..start + rgb565.len()) {
            kept.copy_from_slice(rgb565);
        }
    }
}

fn draw<'a>(
    font: FontSize,
    rows: &[Row<'a>],
    view: impl Fn() -> View<'a>,
    top: &mut usize,
) -> Screen {
    let mut screen = Screen(alloc::vec![0; SCREEN_W * 5 * font.line_h()]);
    renderer(font).draw_view(
        &mut screen,
        &|give| {
            rows.iter().cloned().for_each(give);
            view()
        },
        top,
    );
    screen
}

fn view(selected: Option<usize>) -> View<'static> {
    View {
        title: "T".into(),
        status: "".into(),
        status_tone: Tone::Dim,
        battery: None,
        selected,
        info: "".into(),
        info_tone: Tone::Dim,
        hints: &[],
    }
}

fn qr_code_is_on_the_grid() {
    const LIGHT: u16 = 0xFFFF;
    for font in FontSize::ALL {
        let (cell_w, line_h) = (font.cell_w(), font.line_h());
        let draw = |link: &str| {
            let qr = Qr::new(link).unwrap();
            let mut screen = Screen(alloc::vec![0; SCREEN_W * SCREEN_H]);
            renderer(font).draw_qr(&mut screen, ("T", ""), (&qr, link), &[]);
            (qr, screen)
        };
        let first_light = |screen: &Screen| {
            let at =
                screen.0[SCREEN_W * line_h..].iter().position(|&pixel| pixel == LIGHT).unwrap();
            (at % SCREEN_W, at / SCREEN_W + line_h)
        };

        let (qr, screen) = draw("https://login.tailscale.com/a/0123456789ab");
        let (left, top) = first_light(&screen);
        assert_eq!((left % cell_w, top % line_h), (0, 0));
        // Each half of a cell is one module, also in the light area around the code.
        let modules = qr.size + 8;
        for row in 0..modules.next_multiple_of(2) {
            for col in 0..modules {
                let dark = qr.dark(col.wrapping_sub(4), row.wrapping_sub(4));
                let expected = if dark { 0x0000 } else { LIGHT };
                for y in 0..cell_w {
                    let start = (top + row * cell_w + y) * SCREEN_W + left + col * cell_w;
                    assert!(screen.0[start..start + cell_w].iter().all(|&pixel| pixel == expected));
                }
            }
        }

        // The link is in the middle below it.
        let cols = usize::from(font.cols());
        let is_drawn = |cell: &usize| !screen.is_blank(font, font.screen_rows() - 3, *cell);
        let before = (0..cols).find(is_drawn).unwrap();
        let after = cols - 1 - (0..cols).rfind(is_drawn).unwrap();
        assert!(before > 1 && before.abs_diff(after) <= 1, "{before}, {after}");

        // There is no memory for both.
        drop(screen);
        // The largest code fits, too, and starts at a cell.
        let (_, screen) = draw(&"x".repeat(271));
        let (left, top) = first_light(&screen);
        assert_eq!((left % cell_w, top % line_h), (0, 0));
    }
}

fn views_keep_to_the_grid() {
    for font in FontSize::ALL {
        let last = usize::from(font.cols()) - 2;
        let long = "x".repeat(200);
        let logo = Some(Logo::Shell);
        let rows = alloc::vec![
            Row { tree: Some((&[true, false], true)), ..Row::new("x").icon('●', Tone::Good) },
            Row { note: "n".into(), ..Row::new(long.as_str()).badge("F2", Tone::Good) },
            Row { logo, ..Row::new("x").tone(Tone::Good).detail("y").badge("z", Tone::Dim) },
            Row { logo, ..Row::new("").detail("y") },
        ];
        let screen = draw(font, &rows, || view(None), &mut 0);
        // A line down, a gap, a corner, a dot, then the label.
        let blank: Vec<_> = (0..13).map(|cell| screen.is_blank(font, 1, cell)).collect();
        assert!(blank[0] && !blank[1] && blank[3] && blank[4] && !blank[5]);
        assert!(!blank[7] && blank[9] && !blank[10] && blank[11] && blank[12]);
        // Long labels leave a gap before what is on the right.
        assert!(!screen.is_blank(font, 2, last) && screen.is_blank(font, 2, last - 2));
        assert!(!screen.is_blank(font, 2, last - 3) && screen.is_blank(font, 2, last - 4));
        assert!(screen.is_blank(font, 2, last + 1));
        // A logo of two cells, then the label and what follows it, or that alone.
        assert!(
            !screen.is_blank(font, 3, 1)
                && !screen.is_blank(font, 3, 2)
                && screen.is_blank(font, 3, 3)
        );
        assert!(screen.is_blank(font, 3, 5) && !screen.is_blank(font, 3, 6));
        assert_eq!(screen.cell(font, 4, 4), screen.cell(font, 3, 6));
        // Only the label has the color of the row.
        let palette = renderer(font).palette();
        let has = |cell: usize, color: u16| screen.cell(font, 3, cell).contains(&color);
        assert!(has(1, palette.dim_fg) && has(4, palette.good_fg) && has(6, palette.dim_fg));

        // The line goes on to what is below a row, unless that is hidden.
        let row = |above, goes_on| Row { tree: Some((above, true)), goes_on, ..Row::new("x") };
        let rows = alloc::vec![row(&[], Some(true)), row(&[false], None), row(&[], Some(false))];
        let screen = draw(font, &rows, || view(None), &mut 0);
        let stem = |line: usize, y: usize| screen.cell(font, line, 3)[(y + 1) * font.cell_w() - 1];
        let bottom = font.line_h() - 1;
        assert_eq!(
            [stem(1, bottom), stem(2, 0), stem(3, bottom)],
            [palette.tree_fg, palette.tree_fg, palette.bg]
        );
        assert!(
            [1, 3]
                .iter()
                .all(|&line| screen.is_blank(font, line, 5) && !screen.is_blank(font, line, 6))
        );
        // The second line of a row is selected with it.
        let second = || Row { continues: true, ..Row::new("") };
        let rows = alloc::vec![Row::new(""), second(), Row::new(""), second()];
        let screen = draw(font, &rows, || view(Some(2)), &mut 0);
        let cells = [1, 2, 3, 4].map(|row| screen.cell(font, row, 9));
        assert!(cells[0] == cells[1] && cells[1] != cells[2] && cells[2] == cells[3]);

        let mut top = 0;
        let rows = (0..100).map(|i| Row::new(words!("{i}"))).collect::<Vec<_>>();
        draw(font, &rows, || view(Some(80)), &mut top);
        assert_eq!(top, 82 - view_rows(font));
    }
}

fn headers_have_the_title_and_the_keys() {
    for font in FontSize::ALL {
        let palette = renderer(font).palette();
        let cols = usize::from(font.cols());
        let end = cols - 1;
        let long = "K".repeat(cols);
        // Those that do not fit are left out.
        let hints: &[Hint<'_>] =
            &[("A", Text::name("b")), (&long, Text::name("c")), ("D", Text::name("e"))];
        let screen = draw(font, &[], || View { hints, ..view(None) }, &mut 0);
        let cells = |color: u16| {
            (0..end).filter(|&cell| screen.cell(font, 0, cell).contains(&color)).collect::<Vec<_>>()
        };
        assert_eq!(cells(palette.hdr_fg), [1]);
        assert_eq!(cells(palette.accent_fg), [4, 9]);
        assert_eq!(cells(palette.text_fg), [6, 11]);
    }
}

fn footers_make_room_for_information() {
    for font in FontSize::ALL {
        let palette = renderer(font).palette();
        let cols = usize::from(font.cols());
        let footer = |info: &str, charging: bool| {
            let make = || View {
                status: "net".into(),
                status_tone: Tone::Session,
                battery: Some(Battery { percent: 50, charging }),
                info: info.into(),
                info_tone: Tone::Warn,
                ..view(None)
            };
            let mut line = LastLine(Vec::new());
            renderer(font).draw_view(&mut line, &|_| make(), &mut 0);
            Screen(line.0)
        };
        // Which cells of the line have this color.
        let cells = |screen: &Screen, color: u16| {
            (0..cols)
                .filter(|&cell| screen.cell(font, 0, cell).contains(&color))
                .collect::<Vec<_>>()
        };
        let end = cols - 1;

        // Only the icon tells that the battery is charged.
        let icon = [end - 6, end - 5];
        let percent = [end - 3, end - 2, end - 1];
        let charging = footer("", true);
        assert_eq!(cells(&charging, palette.good_fg), icon);
        assert_eq!(cells(&charging, palette.dim_fg), percent);
        assert_eq!(cells(&charging, palette.sess_fg), [end - 11, end - 10, end - 9]);
        let idle = footer("", false);
        assert_eq!(cells(&idle, palette.good_fg), [] as [usize; 0]);
        assert_eq!(cells(&idle, palette.dim_fg), [&icon[..], &percent[..]].concat());

        // Information, network and battery, with two cells between them.
        let room = cols - 2;
        for (len, network, battery) in [
            (room - 2 - 3 - 2 - 6, true, true),
            (room - 2 - 3 - 2 - 6 + 1, false, true),
            (room - 2 - 6, false, true),
            (room, false, false),
        ] {
            let screen = footer(&"x".repeat(len), true);
            assert_eq!(cells(&screen, palette.warn_fg), (1..=len).collect::<Vec<_>>());
            assert_eq!(cells(&screen, palette.sess_fg).is_empty(), !network);
            assert_eq!(cells(&screen, palette.good_fg).is_empty(), !battery);
        }
    }
}

/// Keeps the line that was drawn last.
struct LastLine(Vec<u16>);

impl DisplaySink for LastLine {
    fn push_strip(&mut self, _y: u16, _height: u16, rgb565: &[u16]) {
        self.0 = rgb565.to_vec();
    }
}

fn bars_show_who_waits() {
    for font in FontSize::ALL {
        let last = usize::from(font.cols()) - 2;
        let palette = renderer(font).palette();
        let logo = Some(Logo::Agent(Agent::Claude));
        let is_drawn = |right: &[BarItem<'_>], cell: usize| {
            let bar = Bar { chip: "", chip_tone: Tone::Session, text: "x", right };
            let mut line = LastLine(Vec::new());
            renderer(font).draw_bar(&mut line, &bar);
            Screen(line.0).cell(font, 0, cell).contains(&palette.warn_fg)
        };
        // With a key after it, and without one.
        for (key, at) in [("F7", last - 4), ("", last - 1)] {
            let right = [(None, "", Tone::Dim), (logo, key, Tone::Warn)];
            let drawn = [at - 1, at, at + 1, at + 2].map(|cell| is_drawn(&right, cell));
            assert_eq!(drawn, [false, true, true, false]);
        }
        // Each one takes two cells, with one between them.
        let icon = |text| (None, text, Tone::Warn);
        let items = ["\u{F241} ", "\u{F0928} ", "⇪", "", "中"].map(icon);
        let right = [&items[..], &[(logo, "", Tone::Warn)]].concat();
        let cells =
            (last - 14..=last + 1).map(|cell| if is_drawn(&right, cell) { '#' } else { ' ' });
        assert_eq!(cells.collect::<alloc::string::String>(), " ## ## ## ## ## ");
    }
}

fn fields_scroll_to_the_cursor() {
    for font in FontSize::ALL {
        let text = "a".repeat(150) + "b";
        let shown = |text: &str, cursor: usize| {
            let field = Field {
                value: text.into(),
                placeholder: "hint",
                cursor: Some(cursor),
                fixed: false,
            };
            let row = Row { field: Some(field), ..Row::new("Host") };
            let screen = draw(font, &[row], || view(Some(0)), &mut 0);
            // The label takes four cells, and five are around it.
            let cells = 9..usize::from(font.cols()) - 1;
            cells.map(|cell| screen.cell(font, 1, cell)).collect::<Vec<_>>()
        };
        let background = renderer(font).palette().bg;
        let is_blank = |cell: &Vec<u16>| cell.iter().all(|&pixel| pixel == background);
        let at_end = shown(&text, 151);
        let end = at_end.iter().rposition(|cell| !is_blank(cell)).unwrap();
        // The cursor is a full cell after the last character.
        assert!(at_end[end].iter().all(|&pixel| pixel == at_end[end][0]));
        assert_ne!(at_end[end - 1], at_end[end - 2]);
        let at_start = shown(&text, 0);
        assert_ne!(at_start[0], at_start[1]);
        assert_eq!(at_start[1], at_start[2]);
        // The hint is there until something is typed.
        assert!(!is_blank(&shown("", 0)[3]));
        assert!(is_blank(&shown("x", 1)[3]));
    }
}
