//! Shuangpin (双拼): two keys for each syllable, the initial and the final. It becomes Pinyin, which the
//! dictionary has.

use heapless::{String, Vec};

use crate::fixed::cut;

use super::pinyin::{MAX_LETTERS, is_valid_syllable};

/// Which key is which final.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    /// 小鹤.
    Flypy,
    /// 自然码.
    Ziranma,
    /// 微软.
    Microsoft,
}

impl Scheme {
    /// The finals of a key. The first one that makes a syllable is meant. `v` is `ü`.
    #[expect(clippy::match_same_arms, reason = "it is a table, first of the keys that they share")]
    const fn finals(self, key: char) -> &'static [&'static str] {
        match (key, self) {
            ('a', _) => &["a"],
            ('e', _) => &["e"],
            ('i', _) => &["i"],
            ('o', _) => &["uo", "o"],
            ('u', _) => &["u"],
            ('f', _) => &["en"],
            ('g', _) => &["eng"],
            ('h', _) => &["ang"],
            ('j', _) => &["an"],
            ('m', _) => &["ian"],
            ('q', _) => &["iu"],
            ('r', Self::Microsoft) => &["uan", "er"],
            ('r', _) => &["uan"],
            ('s', _) => &["ong", "iong"],
            ('t', _) => &["ve", "ue"],
            ('v', Self::Microsoft) => &["ui", "ve", "ue"],
            ('v', _) => &["ui", "v"],

            ('b', Self::Flypy) => &["in"],
            ('c', Self::Flypy) => &["ao"],
            ('d', Self::Flypy) => &["ai"],
            ('k', Self::Flypy) => &["ing", "uai"],
            ('l', Self::Flypy) => &["iang", "uang"],
            ('n', Self::Flypy) => &["iao"],
            ('p', Self::Flypy) => &["ie"],
            ('w', Self::Flypy) => &["ei"],
            ('x', Self::Flypy) => &["ia", "ua"],
            ('y', Self::Flypy) => &["un"],
            ('z', Self::Flypy) => &["ou"],

            ('b', _) => &["ou"],
            ('c', _) => &["iao"],
            ('d', _) => &["iang", "uang"],
            ('k', _) => &["ao"],
            ('l', _) => &["ai"],
            ('n', _) => &["in"],
            ('p', _) => &["un"],
            ('w', _) => &["ia", "ua"],
            ('x', _) => &["ie"],
            ('y', Self::Microsoft) => &["uai", "v"],
            ('y', _) => &["ing", "uai"],
            ('z', _) => &["ei"],
            (';', Self::Microsoft) => &["ing"],
            _ => &[],
        }
    }

    /// Whether the key goes on with what was typed.
    #[must_use]
    pub fn has_key(self, typed: &str, key: char) -> bool {
        // It is a final only. Before one, it is a semicolon.
        key.is_ascii_lowercase() || key == ';' && self == Self::Microsoft && typed.len() % 2 == 1
    }

    /// The Pinyin of a syllable that begins with these keys: only the initial with one. `None` if there is
    /// none.
    fn pinyin(self, first: char, second: Option<char>) -> Option<String<8>> {
        let initial = match first {
            'v' => "zh",
            'i' => "ch",
            'u' => "sh",
            _ => "",
        };
        let Some(second) = second else {
            return Some(if initial.is_empty() { cut(first) } else { cut(initial) });
        };
        let valid = |pinyin: String<8>| Some(pinyin).filter(|pinyin| is_valid_syllable(pinyin));
        let finals = self.finals(second);
        if !initial.is_empty() {
            return finals.iter().find_map(|last| valid(cut(format_args!("{initial}{last}"))));
        }
        if matches!(first, 'a' | 'e' | 'o') {
            // As it is written, with both keys for one letter, or with the key of the final.
            let written =
                if first == second { cut(first) } else { cut(format_args!("{first}{second}")) };
            // There, `o` is before all syllables without an initial.
            let is_any = self == Self::Microsoft && first == 'o';
            let mut by_key = finals.iter().filter(|last| is_any || last.starts_with(first));
            return valid(written).or_else(|| by_key.find_map(|last| valid(cut(last))));
        }
        finals.iter().find_map(|last| {
            // There is no `u` after them, and `ü` is written as one.
            let last = match *last {
                "v" if matches!(first, 'j' | 'q' | 'x' | 'y') => "u",
                last => last,
            };
            valid(cut(format_args!("{first}{last}")))
        })
    }

    /// Splits what was typed: where each syllable ends, and its Pinyin. That of two keys that are none is
    /// something that the dictionary does not have.
    #[must_use]
    pub fn syllables(self, typed: &str) -> Vec<(usize, String<8>), MAX_LETTERS> {
        let pairs = typed.as_bytes().chunks(2).enumerate();
        pairs
            .map(|(nth, keys)| {
                let second = keys.get(1).map(|key| char::from(*key));
                let pinyin = self.pinyin(char::from(keys[0]), second);
                (nth * 2 + keys.len(), pinyin.unwrap_or_else(|| cut("?")))
            })
            .collect()
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::vec::Vec;

    use super::*;
    use crate::ime::pinyin::VALID_SYLLABLES;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![keys_are_syllables, every_syllable_has_its_keys];

    const ALL: [Scheme; 3] = [Scheme::Flypy, Scheme::Ziranma, Scheme::Microsoft];

    fn keys_are_syllables() {
        let pinyin = |scheme: Scheme, keys: &str| {
            let syllables = scheme.syllables(keys);
            syllables.iter().map(|(_, pinyin)| pinyin.as_str()).collect::<Vec<_>>().join(" ")
        };
        // 双拼, 中国, 安全, 而, 女, 学, 英雄
        assert_eq!(pinyin(Scheme::Flypy, "ulpb"), "shuang pin");
        assert_eq!(
            pinyin(Scheme::Flypy, "vsgoanqrernvxtykxs"),
            "zhong guo an quan er nv xue ying xiong"
        );
        assert_eq!(
            pinyin(Scheme::Ziranma, "vsgoanqrernvxtyyxs"),
            "zhong guo an quan er nv xue ying xiong"
        );
        assert_eq!(
            pinyin(Scheme::Microsoft, "vsgoojqrornyxty;xs"),
            "zhong guo an quan er nv xue ying xiong"
        );
        // The last one is only begun, or is none.
        assert_eq!(Scheme::Flypy.syllables("nihcv").pop(), Some((5, cut("zh"))));
        assert_eq!(pinyin(Scheme::Flypy, "nihcbq"), "ni hao ?");
        assert!(Scheme::Microsoft.has_key("y", ';') && !Scheme::Microsoft.has_key("yy", ';'));
        assert!(!Scheme::Flypy.has_key("y", ';'));
    }

    fn every_syllable_has_its_keys() {
        for scheme in ALL {
            let keys = || ('a'..='z').chain([';']);
            let typed: Vec<_> = keys()
                .flat_map(|first| keys().filter_map(move |last| scheme.pinyin(first, Some(last))))
                .collect();
            let has = |syllable: &&&str| typed.iter().any(|typed| typed.as_str() == **syllable);
            let missing: Vec<_> = VALID_SYLLABLES.iter().filter(|it| !has(it)).copied().collect();
            // Other spellings, and sounds that are no syllables.
            assert_eq!(missing, ["hm", "hng", "lo", "lue", "m", "n", "ng", "nue"], "{scheme:?}");
        }
    }
}
