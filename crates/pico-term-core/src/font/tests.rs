//! Runs on the board. See `scripts/test.sh`.

use pico_term_vt::{Test, char_width, test_list};

use super::drawn::{drawn_glyph, symbol_4x8, symbol_5x10};
use super::{
    CharGlyph, FontSize, Glyph, MAX_LINE_H, box_drawing, font_glyph, glyph, is_block_element,
    is_too_wide, missing_glyph, ui_glyph,
};

pub const TESTS: &[Test] = &test_list![
    font_data_is_complete,
    text_keeps_to_its_cells,
    only_draws_what_the_font_lacks,
    terminal_symbols_take_one_cell,
    status_icons_differ_and_leave_a_gap,
];

/// The only ones that we draw two cells wide.
const STATUS_ICONS: &str =
    "\u{F091F}\u{F0922}\u{F0925}\u{F0928}\u{F244}\u{F243}\u{F242}\u{F241}\u{F240}";

fn chars(range: core::ops::RangeInclusive<u32>) -> impl Iterator<Item = char> {
    range.filter_map(char::from_u32)
}

fn font_data_is_complete() {
    for size in FontSize::ALL {
        let count = chars(0..=0x2_FFFF).filter(|&ch| font_glyph(ch, size).is_some()).count();
        let px = size.line_h();
        assert_eq!(size.glyphs_at() + count * (px * px).div_ceil(8), size.data().len());
        assert_eq!(font_glyph('\u{10FFFF}', size), None);
    }
    assert_eq!(
        glyph('a', false, FontSize::Px8).rows,
        [0, 0, 0, 0x6000, 0xA000, 0xA000, 0x6000, 0, 0, 0]
    );
    assert_eq!(
        glyph('a', false, FontSize::Px10).rows,
        [0, 0, 0, 0, 0x6000, 0x1000, 0x7000, 0x9000, 0x7000, 0]
    );
}

fn text_keeps_to_its_cells() {
    for size in FontSize::ALL {
        for ch in chars(0x21..=0x7E).chain("àéîõüçßñ£«»°±·×–⠋⣿".chars()) {
            assert_eq!(char_width(ch), 1, "{ch:?}");
            let (font, is_full_width) = font_glyph(ch, size).unwrap();
            assert!(!is_full_width, "{ch:?}");
            assert_eq!(glyph(ch, false, size), CharGlyph { rows: font, spread: None }, "{ch:?}");
            assert_ne!(font, [0; MAX_LINE_H], "{ch:?}");
        }
        for ch in "中文，。「」あ한！".chars() {
            assert_eq!(char_width(ch), 2, "{ch:?}");
            let (font, is_full_width) = font_glyph(ch, size).unwrap();
            assert!(is_full_width, "{ch:?}");
            assert_eq!(glyph(ch, true, size), CharGlyph { rows: font, spread: None }, "{ch:?}");
        }
        assert_eq!(glyph('\u{378}', false, size).rows, missing_glyph(false, size));
    }
    assert_eq!(FontSize::Px8.text_cells("a中\u{200B}e\u{301}"), 4);
    assert_eq!(FontSize::Px10.text_cells("↑↓:"), 5);
}

fn only_draws_what_the_font_lacks() {
    for ch in chars(0..=0x1_FFFF) {
        let fits = |size| font_glyph(ch, size).is_some() && !is_too_wide(ch, size);
        assert!(!fits(FontSize::Px8) || symbol_4x8(ch).is_none(), "{ch:?}");
        assert!(!fits(FontSize::Px10) || symbol_5x10(ch).is_none(), "{ch:?}");
        for size in FontSize::ALL {
            if let Some(drawn) = drawn_glyph(ch, size) {
                assert_ne!(drawn, [0; MAX_LINE_H], "U+{:04X}", ch as u32);
                let keeps_to_cell = drawn.iter().all(|row| row << size.cell_w() == 0);
                assert!(
                    keeps_to_cell || fits(size) || STATUS_ICONS.contains(ch),
                    "U+{:04X}",
                    ch as u32
                );
                assert_eq!(box_drawing(ch, drawn, size), None, "U+{:04X}", ch as u32);
                assert!(!FontSize::ALL.into_iter().all(fits), "{ch:?} U+{:04X}", ch as u32);
            }
        }
    }
}

fn status_icons_differ_and_leave_a_gap() {
    for size in FontSize::ALL {
        let ink = |rows: Glyph| rows.iter().map(|row| row.count_ones()).sum::<u32>();
        let mut last = 0;
        for ch in STATUS_ICONS.chars() {
            assert_eq!(char_width(ch), 1, "{ch:?}");
            let rows = ui_glyph(ch, size).spread.unwrap();
            // The last column is free, for the text that follows.
            assert!(rows.iter().all(|row| row << (size.line_h() - 1) == 0), "{ch:?}");
            // Each one is fuller than the one before.
            assert!(ch == '\u{F244}' || ink(rows) > last, "{ch:?}");
            last = ink(rows);
        }
    }
}

fn terminal_symbols_take_one_cell() {
    for size in FontSize::ALL {
        let cell = !(0xFFFF >> size.cell_w());
        for ch in "❬❭❯✓✦⏵⎾⎿⏋⎺⎻⎸⌈⌋⎛⎜⎡⎧❘❙❚￨🬀🬻🭼🭿🮠🮮🮯⏺⏹✧✶✳✽✔✗✘\
            \u{E0B0}\u{E0B1}\u{E0B6}\u{E0C0}\u{E0D4}\u{E0D7}\u{F5D0}\u{F5EE}\u{F60D}\
            \u{E0A0}\u{E0A2}\u{E285}\u{E5FF}\u{E725}\u{EA9C}\u{F07B}\u{F120}\u{F179}\u{F313}\
            \u{E234}\u{E235}\u{E617}\u{E624}\u{E626}\u{E6A7}\u{E70F}\u{E711}\u{E712}\
            \u{E718}\u{E738}\u{E753}\u{E77F}\u{E791}\u{E798}\u{E7A8}\u{E7AD}\u{F044}\
            \u{F046}\u{F071}\u{F104}\u{F105}\u{F1E6}\u{F240}\u{F292}\u{F295}\u{F308}"
            .chars()
        {
            assert_eq!(char_width(ch), 1, "{ch:?}");
            assert_ne!(glyph(ch, false, size).rows, missing_glyph(false, size), "{ch:?}");
        }
        // Greek without accents.
        let greek = chars(0x391..=0x3A9).filter(|&ch| ch != '\u{3A2}').chain(chars(0x3B1..=0x3C9));
        for ch in greek.chain("ϕϵ∆\u{2126}".chars()) {
            assert_eq!(char_width(ch), 1, "{ch:?}");
            assert_ne!(glyph(ch, false, size).rows, missing_glyph(false, size), "{ch:?}");
        }
        // All that the font has too wide.
        let mut count = 0;
        for ch in chars(0..=0x2_FFFF).filter(|&ch| is_too_wide(ch, size)) {
            let g = glyph(ch, false, size);
            let (font, _) = font_glyph(ch, size).unwrap();
            assert!(g.rows.iter().any(|row| row & cell != 0) || font == [0; MAX_LINE_H], "{ch:?}");
            let is_drawn = box_drawing(ch, font, size).is_some() || drawn_glyph(ch, size).is_some();
            let spreads = !is_drawn && !is_block_element(ch);
            assert_eq!(g.spread, spreads.then_some(font), "{ch:?}");
            assert_eq!(ui_glyph(ch, size), CharGlyph { rows: font, spread: None }, "{ch:?}");
            assert_eq!(size.char_cells(ch), 2, "{ch:?}");
            count += 1;
        }
        assert!(count > 400, "{count}");
        for ch in "①©½℃".chars().filter(|&ch| font_glyph(ch, size).is_some()) {
            assert_eq!(glyph(ch, false, size).rows, missing_glyph(false, size), "{ch:?}");
        }
        // Lines and blocks go on in the next cell.
        let lines = size.line_h();
        let rows = |ch| glyph(ch, false, size).rows;
        assert!(rows('█')[..lines].iter().all(|&row| row == cell));
        let [left, right] = ['▌', '▐'].map(rows);
        assert!(left[..lines].iter().all(|row| row & 0x8000 != 0));
        assert!(right[..lines].iter().all(|row| row & 0x8000 == 0 && *row != 0));
        // Corners are the same on both sides of the vertical line, as far as the cell goes.
        let (middle, line_row) = size.middle();
        for (left, right) in "╭╰┌└├╔╚".chars().zip("╮╯┐┘┤╗╝".chars()) {
            for (l, r) in rows(left).into_iter().zip(rows(right)) {
                for x in 0..size.cell_w() - middle {
                    let has = |row: u16, x: usize| row & 0x8000 >> x != 0;
                    assert_eq!(has(l, middle + x), has(r, middle - x), "{left:?} {right:?}");
                }
            }
        }
        let [line, bar, cross] = ['─', '│', '┼'].map(rows);
        assert_eq!(line.iter().filter(|&&row| row == cell).count(), 1);
        assert!(bar[..lines].iter().all(|&row| row != 0 && row == bar[0]));
        for y in 0..lines {
            assert_eq!(cross[y], line[y] | bar[y]);
        }
        // Lines are in the first column and row of the right and lower halves, which are what the
        // other halves leave.
        let (column, row) = (0x8000 >> middle, line_row);
        assert_eq!((bar[0], line[row]), (column, cell));
        let [upper, lower] = ['▀', '▄'].map(rows);
        for y in 0..lines {
            assert_eq!((left[y] ^ right[y], left[y] & right[y]), (cell, 0));
            assert_eq!((upper[y], lower[y]), if y < row { (cell, 0) } else { (0, cell) });
        }
        assert_eq!(right[0].leading_zeros(), bar[0].leading_zeros());
        // So are those of all else that connects.
        for ch in "⎯⏤\u{F5D0}".chars() {
            assert_eq!(rows(ch), line, "{ch:?}");
        }
        for ch in "⏐❘\u{F5D1}".chars() {
            assert_eq!(rows(ch), bar, "{ch:?}");
        }
        for ch in chars(0x23BE..=0x23CC).chain(chars(0xF5D4..=0xF60D)) {
            let g = rows(ch);
            assert!(g[0] & !column == 0 && g[lines - 1] & !column == 0, "U+{:04X}", ch as u32);
        }
        for ch in chars(0xF5D0..=0xF5ED) {
            let sides = 0x8000 | 0x8000 >> (size.cell_w() - 1);
            let g = rows(ch);
            assert!((0..lines).all(|y| y == row || g[y] & sides == 0), "U+{:04X}", ch as u32);
        }
    }
}
