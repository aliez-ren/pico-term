//! Zhuyin (注音), on the usual keyboard (大千), as Pinyin, which the dictionaries have.

use heapless::{String, Vec};

use crate::fixed::cut;

use super::pinyin::{MAX_LETTERS, is_valid_syllable};

/// The first tone. It has no key but `Space`, and is not written otherwise.
pub const FIRST_TONE: char = 'ˉ';

/// The symbol on a key, tones included.
#[must_use]
pub const fn symbol(key: char) -> Option<char> {
    Some(match key {
        '1' => 'ㄅ',
        'q' => 'ㄆ',
        'a' => 'ㄇ',
        'z' => 'ㄈ',
        '2' => 'ㄉ',
        'w' => 'ㄊ',
        's' => 'ㄋ',
        'x' => 'ㄌ',
        'e' => 'ㄍ',
        'd' => 'ㄎ',
        'c' => 'ㄏ',
        'r' => 'ㄐ',
        'f' => 'ㄑ',
        'v' => 'ㄒ',
        '5' => 'ㄓ',
        't' => 'ㄔ',
        'g' => 'ㄕ',
        'b' => 'ㄖ',
        'y' => 'ㄗ',
        'h' => 'ㄘ',
        'n' => 'ㄙ',
        'u' => 'ㄧ',
        'j' => 'ㄨ',
        'm' => 'ㄩ',
        '8' => 'ㄚ',
        'i' => 'ㄛ',
        'k' => 'ㄜ',
        ',' => 'ㄝ',
        '9' => 'ㄞ',
        'o' => 'ㄟ',
        'l' => 'ㄠ',
        '.' => 'ㄡ',
        '0' => 'ㄢ',
        'p' => 'ㄣ',
        ';' => 'ㄤ',
        '/' => 'ㄥ',
        '-' => 'ㄦ',
        '6' => 'ˊ',
        '3' => 'ˇ',
        '4' => 'ˋ',
        '7' => '˙',
        _ => return None,
    })
}

/// The parts of a syllable, in their order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Initial,
    Medial,
    Final,
    Tone,
}

const fn part(symbol: char) -> Part {
    match symbol {
        'ㄅ'..='ㄙ' => Part::Initial,
        'ㄧ'..='ㄩ' => Part::Medial,
        'ㄚ'..='ㄦ' => Part::Final,
        _ => Part::Tone,
    }
}

#[must_use]
pub fn is_tone(symbol: char) -> bool {
    part(symbol) == Part::Tone
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Syllable {
    /// Where it ends in what was typed.
    pub end: usize,
    initial: Option<char>,
    medial: Option<char>,
    last: Option<char>,
    pub has_tone: bool,
}

impl Syllable {
    /// Whether only the initial was typed, as for the initials of a word.
    #[must_use]
    pub const fn is_initial(&self) -> bool {
        self.initial.is_some() && self.medial.is_none() && self.last.is_none() && !self.has_tone
    }

    /// Whether it could go without a tone.
    #[must_use]
    pub fn is_whole(&self) -> bool {
        let pinyin = self.pinyin();
        pinyin != self.initial() && is_valid_syllable(&pinyin)
    }

    /// The Pinyin of the initial, or nothing.
    #[must_use]
    pub const fn initial(&self) -> &'static str {
        match self.initial {
            Some('ㄅ') => "b",
            Some('ㄆ') => "p",
            Some('ㄇ') => "m",
            Some('ㄈ') => "f",
            Some('ㄉ') => "d",
            Some('ㄊ') => "t",
            Some('ㄋ') => "n",
            Some('ㄌ') => "l",
            Some('ㄍ') => "g",
            Some('ㄎ') => "k",
            Some('ㄏ') => "h",
            Some('ㄐ') => "j",
            Some('ㄑ') => "q",
            Some('ㄒ') => "x",
            Some('ㄓ') => "zh",
            Some('ㄔ') => "ch",
            Some('ㄕ') => "sh",
            Some('ㄖ') => "r",
            Some('ㄗ') => "z",
            Some('ㄘ') => "c",
            Some('ㄙ') => "s",
            _ => "",
        }
    }

    /// Without tones, as in the dictionaries. What is no syllable becomes something that they do not
    /// have.
    #[must_use]
    pub fn pinyin(&self) -> String<8> {
        // After an initial, and without one.
        let (after, alone) = match (self.medial, self.last) {
            (None, None) if matches!(self.initial, Some('ㄓ'..='ㄙ')) => ("i", ""),
            (None, None) => ("", ""),
            (None, Some('ㄚ')) => ("a", "a"),
            (None, Some('ㄛ')) => ("o", "o"),
            (None, Some('ㄜ')) => ("e", "e"),
            (None, Some('ㄝ' | 'ㄟ')) => ("ei", "ei"),
            (None, Some('ㄞ')) => ("ai", "ai"),
            (None, Some('ㄠ')) => ("ao", "ao"),
            (None, Some('ㄡ')) => ("ou", "ou"),
            (None, Some('ㄢ')) => ("an", "an"),
            (None, Some('ㄣ')) => ("en", "en"),
            (None, Some('ㄤ')) => ("ang", "ang"),
            (None, Some('ㄥ')) => ("eng", "eng"),
            (None, Some('ㄦ')) => ("er", "er"),
            (Some('ㄧ'), None) => ("i", "yi"),
            (Some('ㄧ'), Some('ㄚ')) => ("ia", "ya"),
            (Some('ㄧ'), Some('ㄛ')) => ("io", "yo"),
            (Some('ㄧ'), Some('ㄝ')) => ("ie", "ye"),
            (Some('ㄧ'), Some('ㄞ')) => ("iai", "yai"),
            (Some('ㄧ'), Some('ㄠ')) => ("iao", "yao"),
            (Some('ㄧ'), Some('ㄡ')) => ("iu", "you"),
            (Some('ㄧ'), Some('ㄢ')) => ("ian", "yan"),
            (Some('ㄧ'), Some('ㄣ')) => ("in", "yin"),
            (Some('ㄧ'), Some('ㄤ')) => ("iang", "yang"),
            (Some('ㄧ'), Some('ㄥ')) => ("ing", "ying"),
            (Some('ㄨ'), None) => ("u", "wu"),
            (Some('ㄨ'), Some('ㄚ')) => ("ua", "wa"),
            (Some('ㄨ'), Some('ㄛ')) => ("uo", "wo"),
            (Some('ㄨ'), Some('ㄞ')) => ("uai", "wai"),
            (Some('ㄨ'), Some('ㄟ')) => ("ui", "wei"),
            (Some('ㄨ'), Some('ㄢ')) => ("uan", "wan"),
            (Some('ㄨ'), Some('ㄣ')) => ("un", "wen"),
            (Some('ㄨ'), Some('ㄤ')) => ("uang", "wang"),
            (Some('ㄨ'), Some('ㄥ')) => ("ong", "weng"),
            (Some('ㄩ'), Some('ㄥ')) => ("iong", "yong"),
            // It is only written as a `v` where a `u` is something else.
            (Some('ㄩ'), last) if matches!(self.initial, Some('ㄐ'..='ㄒ')) => match last {
                None => ("u", ""),
                Some('ㄝ') => ("ue", ""),
                Some('ㄢ') => ("uan", ""),
                Some('ㄣ') => ("un", ""),
                _ => ("?", ""),
            },
            (Some('ㄩ'), None) => ("v", "yu"),
            (Some('ㄩ'), Some('ㄝ')) => ("ve", "yue"),
            (Some('ㄩ'), Some('ㄢ')) => ("?", "yuan"),
            (Some('ㄩ'), Some('ㄣ')) => ("?", "yun"),
            _ => ("?", "?"),
        };
        if self.initial.is_none() {
            cut(alone)
        } else {
            cut(format_args!("{}{after}", self.initial()))
        }
    }
}

/// Splits what was typed. Without a tone, a syllable ends where the next symbol cannot follow.
#[must_use]
pub fn syllables(typed: &str) -> Vec<Syllable, MAX_LETTERS> {
    let mut out: Vec<Syllable, MAX_LETTERS> = Vec::new();
    let mut before = Part::Tone;
    for (at, symbol) in typed.char_indices() {
        let part = part(symbol);
        if (out.is_empty() || part <= before) && out.push(Syllable::default()).is_err() {
            break;
        }
        before = part;
        if let Some(syllable) = out.last_mut() {
            match part {
                Part::Initial => syllable.initial = Some(symbol),
                Part::Medial => syllable.medial = Some(symbol),
                Part::Final => syllable.last = Some(symbol),
                Part::Tone => syllable.has_tone = true,
            }
            syllable.end = at + symbol.len_utf8();
        }
    }
    out
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::string::String;
    use alloc::vec::Vec;

    use super::*;
    use crate::font::{FontSize, glyph};
    use crate::ime::pinyin::VALID_SYLLABLES;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] =
        &test_list![keys_make_syllables, every_syllable_can_be_typed, symbols_can_be_drawn];

    fn pinyin(keys: &str) -> Vec<String> {
        let typed: String = keys.chars().map(|key| symbol(key).unwrap_or(FIRST_TONE)).collect();
        syllables(&typed).iter().map(|syllable| String::from(syllable.pinyin().as_str())).collect()
    }

    fn keys_make_syllables() {
        assert_eq!(pinyin("su3cl3"), ["ni", "hao"]);
        // The tones may be left out.
        assert_eq!(pinyin("sucl"), ["ni", "hao"]);
        assert_eq!(pinyin("5j/ jp6"), ["zhong", "wen"]);
        assert_eq!(pinyin("g4"), ["shi"]);
        assert_eq!(pinyin("m4vm,6"), ["yu", "xue"]);
        assert_eq!(pinyin("xm3-6"), ["lv", "er"]);
        assert_eq!(pinyin("sc"), ["n", "h"]);
        let typed = syllables("ㄋㄧˇㄏ");
        assert_eq!(
            typed.iter().map(|syllable| (syllable.end, syllable.has_tone)).collect::<Vec<_>>(),
            [(8, true), (11, false)]
        );
        assert!(typed[1].is_initial() && !typed[0].is_initial());
    }

    fn every_syllable_can_be_typed() {
        let mut typed = Vec::new();
        let or_none = |range: core::ops::RangeInclusive<char>| range.map(Some).chain([None]);
        for initial in or_none('ㄅ'..='ㄙ') {
            for medial in or_none('ㄧ'..='ㄩ') {
                for last in or_none('ㄚ'..='ㄦ') {
                    typed.push(Syllable { initial, medial, last, ..Syllable::default() }.pinyin());
                }
            }
        }
        let missing: Vec<_> = VALID_SYLLABLES
            .iter()
            .filter(|syllable| !typed.iter().any(|typed| typed == *syllable))
            .collect();
        // Other spellings, and sounds that are no syllables.
        assert_eq!(missing, [&"hm", &"hng", &"lue", &"ng", &"nue"]);
    }

    fn symbols_can_be_drawn() {
        for symbol in (' '..='~').filter_map(symbol).chain([FIRST_TONE]) {
            for font in FontSize::ALL {
                let missing = glyph('\u{E001}', !is_tone(symbol), font);
                assert_ne!(glyph(symbol, !is_tone(symbol), font).rows, missing.rows, "{symbol}");
            }
        }
    }
}
