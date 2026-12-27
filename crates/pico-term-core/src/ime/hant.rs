//! Simplified Chinese as Traditional Chinese, as it is written in Taiwan.

use alloc::string::String;
use alloc::vec::Vec;

use super::table::{HANT, decode, decoded, encoded};

/// Characters of the longest word in the table.
const MAX_WORD: usize = 6;

/// The ways to write a word. One character may be several: 发 is 發 or 髮.
#[must_use]
pub fn forms(word: &str) -> Vec<String> {
    let mut chars = word.chars();
    if let (Some(_), None) = (chars.next(), chars.next())
        && let Some(key) = encoded(word)
    {
        let forms: Vec<_> = HANT.find(&key).map(|form| decoded(form.text)).collect();
        if !forms.is_empty() {
            return forms;
        }
    }
    alloc::vec![convert(word)]
}

/// The longest words that the table has tell which of its forms a character takes.
#[must_use]
pub fn convert(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut rest = chars.as_slice();
    while !rest.is_empty() {
        let found = (1..=rest.len().min(MAX_WORD)).rev().find_map(|len| {
            let key = encoded(&rest[..len].iter().collect::<String>())?;
            Some((len, HANT.find(&key).next()?))
        });
        let len = if let Some((len, word)) = found {
            out.extend(decode(word.text));
            len
        } else {
            out.push(rest[0]);
            1
        };
        rest = &rest[len..];
    }
    out
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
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
        assert_eq!(forms("发"), ["發", "髮"]);
        assert_eq!(forms("好"), ["好"]);
        assert_eq!(forms("头发"), ["頭髮"]);
    }
}
