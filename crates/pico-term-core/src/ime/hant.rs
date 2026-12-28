//! Simplified Chinese as Traditional Chinese, as it is written in Taiwan.

use crate::fixed::{Line, cut};

use super::table::{HANT, decoded, encoded};

/// Characters of the longest word in the table.
const MAX_WORD: usize = 6;

/// Calls `found` with the ways to write a word. One character may be several: 发 is 發 or 髮.
pub fn forms(word: &str, found: &mut dyn FnMut(&str)) {
    let mut chars = word.chars();
    if let (Some(_), None) = (chars.next(), chars.next())
        && let Some(key) = encoded(word.chars())
    {
        let mut is_there = false;
        for form in HANT.find(&key) {
            is_there = true;
            found(&decoded(form.text));
        }
        if is_there {
            return;
        }
    }
    found(&convert(word));
}

/// The longest words that the table has tell which of its forms a character takes. What is too long for
/// a line is cut.
#[must_use]
pub fn convert(text: &str) -> Line {
    let mut out = Line::new();
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let ends = rest.char_indices().map(|(at, ch)| at + ch.len_utf8()).take(MAX_WORD);
        let ends: heapless::Vec<usize, MAX_WORD> = ends.collect();
        let found = ends.iter().rev().find_map(|&end| {
            let key = encoded(rest[..end].chars())?;
            Some((end, HANT.find(&key).next()?))
        });
        let (len, word) = match found {
            Some((len, word)) => (len, decoded(word.text)),
            None => (first.len_utf8(), cut(first)),
        };
        if out.push_str(&word).is_err() {
            break;
        }
        rest = &rest[len..];
    }
    out
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::string::String;
    use alloc::vec::Vec;

    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![words_tell_characters_apart];

    fn words_tell_characters_apart() {
        for (simplified, traditional) in [
            ("头发", "頭髮"),
            ("发现", "發現"),
            ("干净的里面", "乾淨的裡面"),
            ("干部", "幹部"),
            ("五公里", "五公里"),
            ("皇后", "皇后"),
            ("然后", "然後"),
            ("为什么", "為什麼"),
            ("OK，好", "OK，好"),
            ("", ""),
        ] {
            assert_eq!(convert(simplified), traditional);
        }
        let forms = |word| {
            let mut all: Vec<String> = Vec::new();
            super::forms(word, &mut |form| all.push(String::from(form)));
            all
        };
        assert_eq!(forms("发"), ["發", "髮"]);
        assert_eq!(forms("好"), ["好"]);
        assert_eq!(forms("头发"), ["頭髮"]);
    }
}
