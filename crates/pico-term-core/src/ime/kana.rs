//! Japanese: Latin letters to Hiragana, and Hiragana to words.
//!
//! The words of a sentence are those that cost the least together, with what it costs to put each one
//! after the one before it. Words are in classes for that, such as nouns and endings of verbs.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use pico_term_vt::num::{to_u8, to_u16};

use super::UserDb;
use super::table::{JA, Word, asset, decode, encode, encoded};

const CLASSES: usize = 160;
/// See `scripts/build-ime-dicts.py`.
static JOINS: &[u8; CLASSES * CLASSES + 2] = asset!("ime_ja_joins.bin");
/// The class of the start and the end, and of punctuation.
pub const EDGE: u8 = 0;

const COST_STEP: i32 = 40;
const JOIN_STEP: i32 = 64;
const JOIN_ZERO: i32 = 96;
/// Of a character that is no word.
const UNKNOWN_COST: i32 = 12000;
/// Of a word that was chosen before and is not in the dictionary, and what makes the others cheaper.
const CHOSEN_COST: i32 = 3000;
const CHOSEN_BONUS: i32 = 1500;
/// Characters of the longest reading in the dictionary.
const MAX_WORD: usize = 16;

/// The Hiragana for the letters before a vowel, with each of `aiueo`.
type Row = (&'static str, [&'static str; 5]);

const ROWS: &[Row] = &[
    ("", ["あ", "い", "う", "え", "お"]),
    ("k", ["か", "き", "く", "け", "こ"]),
    ("s", ["さ", "し", "す", "せ", "そ"]),
    ("t", ["た", "ち", "つ", "て", "と"]),
    ("n", ["な", "に", "ぬ", "ね", "の"]),
    ("h", ["は", "ひ", "ふ", "へ", "ほ"]),
    ("m", ["ま", "み", "む", "め", "も"]),
    ("y", ["や", "い", "ゆ", "いぇ", "よ"]),
    ("r", ["ら", "り", "る", "れ", "ろ"]),
    ("w", ["わ", "うぃ", "う", "うぇ", "を"]),
    ("g", ["が", "ぎ", "ぐ", "げ", "ご"]),
    ("z", ["ざ", "じ", "ず", "ぜ", "ぞ"]),
    ("d", ["だ", "ぢ", "づ", "で", "ど"]),
    ("b", ["ば", "び", "ぶ", "べ", "ぼ"]),
    ("p", ["ぱ", "ぴ", "ぷ", "ぺ", "ぽ"]),
    ("f", ["ふぁ", "ふぃ", "ふ", "ふぇ", "ふぉ"]),
    ("j", ["じゃ", "じ", "じゅ", "じぇ", "じょ"]),
    ("c", ["か", "し", "く", "せ", "こ"]),
    ("q", ["くぁ", "くぃ", "く", "くぇ", "くぉ"]),
    // The small font has it only in Katakana.
    ("v", ["ヴぁ", "ヴぃ", "ヴ", "ヴぇ", "ヴぉ"]),
    ("x", ["ぁ", "ぃ", "ぅ", "ぇ", "ぉ"]),
    ("l", ["ぁ", "ぃ", "ぅ", "ぇ", "ぉ"]),
    ("ky", ["きゃ", "きぃ", "きゅ", "きぇ", "きょ"]),
    ("sy", ["しゃ", "しぃ", "しゅ", "しぇ", "しょ"]),
    ("sh", ["しゃ", "し", "しゅ", "しぇ", "しょ"]),
    ("ty", ["ちゃ", "ちぃ", "ちゅ", "ちぇ", "ちょ"]),
    ("cy", ["ちゃ", "ちぃ", "ちゅ", "ちぇ", "ちょ"]),
    ("ch", ["ちゃ", "ち", "ちゅ", "ちぇ", "ちょ"]),
    ("ts", ["つぁ", "つぃ", "つ", "つぇ", "つぉ"]),
    ("th", ["てゃ", "てぃ", "てゅ", "てぇ", "てょ"]),
    ("tw", ["とぁ", "とぃ", "とぅ", "とぇ", "とぉ"]),
    ("ny", ["にゃ", "にぃ", "にゅ", "にぇ", "にょ"]),
    ("hy", ["ひゃ", "ひぃ", "ひゅ", "ひぇ", "ひょ"]),
    ("fy", ["ふゃ", "ふぃ", "ふゅ", "ふぇ", "ふょ"]),
    ("my", ["みゃ", "みぃ", "みゅ", "みぇ", "みょ"]),
    ("ry", ["りゃ", "りぃ", "りゅ", "りぇ", "りょ"]),
    ("wh", ["うぁ", "うぃ", "う", "うぇ", "うぉ"]),
    ("gy", ["ぎゃ", "ぎぃ", "ぎゅ", "ぎぇ", "ぎょ"]),
    ("gw", ["ぐぁ", "ぐぃ", "ぐぅ", "ぐぇ", "ぐぉ"]),
    ("zy", ["じゃ", "じぃ", "じゅ", "じぇ", "じょ"]),
    ("jy", ["じゃ", "じぃ", "じゅ", "じぇ", "じょ"]),
    ("dy", ["ぢゃ", "ぢぃ", "ぢゅ", "ぢぇ", "ぢょ"]),
    ("dh", ["でゃ", "でぃ", "でゅ", "でぇ", "でょ"]),
    ("dw", ["どぁ", "どぃ", "どぅ", "どぇ", "どぉ"]),
    ("by", ["びゃ", "びぃ", "びゅ", "びぇ", "びょ"]),
    ("py", ["ぴゃ", "ぴぃ", "ぴゅ", "ぴぇ", "ぴょ"]),
    ("kw", ["くぁ", "くぃ", "くぅ", "くぇ", "くぉ"]),
    ("xy", ["ゃ", "ぃ", "ゅ", "ぇ", "ょ"]),
    ("ly", ["ゃ", "ぃ", "ゅ", "ぇ", "ょ"]),
    ("xt", ["", "", "っ", "", ""]),
    ("lt", ["", "", "っ", "", ""]),
    ("xts", ["", "", "っ", "", ""]),
    ("lts", ["", "", "っ", "", ""]),
    ("xw", ["ゎ", "", "", "", ""]),
    ("lw", ["ゎ", "", "", "", ""]),
];

/// Where the letters start that are no Hiragana yet.
fn letters_at(typed: &str) -> usize {
    typed.trim_end_matches(|ch: char| ch.is_ascii_lowercase()).len()
}

/// Types a letter, or a `'`, which only ends an ん. `nn` stays, as it may be one or the start of んな.
pub fn type_letter(typed: &mut String, letter: char) {
    let is_after_n = matches!(letter, 'a' | 'i' | 'u' | 'e' | 'o' | 'y');
    let before = typed[letters_at(typed)..].chars().last();
    if typed.ends_with("nn") {
        typed.truncate(typed.len() - 2);
        typed.push_str(if is_after_n { "んn" } else { "ん" });
    } else if before == Some('n') && !is_after_n && letter != 'n' {
        typed.pop();
        typed.push('ん');
    } else if letter != 'n'
        && before.is_some_and(|before| before == letter || (before, letter) == ('t', 'c'))
    {
        typed.pop();
        typed.push('っ');
    }
    if letter == '\'' {
        return;
    }
    typed.push(letter);
    let Some(vowel) = "aiueo".find(letter) else {
        return;
    };
    // The longest that there is. Letters before it that make nothing stay as they are.
    for at in letters_at(typed)..typed.len() {
        let before = &typed[at..typed.len() - 1];
        if let Some((_, row)) =
            ROWS.iter().find(|(letters, row)| *letters == before && !row[vowel].is_empty())
        {
            typed.truncate(at);
            typed.push_str(row[vowel]);
            return;
        }
    }
}

/// What was typed as Hiragana, and where each character ends there.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reading {
    pub kana: Vec<char>,
    pub ends: Vec<usize>,
}

impl Reading {
    /// Without the letters at the end that are not a syllable yet, but an `n` can be one already.
    #[must_use]
    pub fn new(typed: &str) -> Self {
        let done = letters_at(typed);
        let mut reading = Self::default();
        for (at, ch) in typed[..done].char_indices() {
            reading.kana.push(if ch == 'ヴ' { 'ゔ' } else { ch });
            reading.ends.push(at + ch.len_utf8());
        }
        if matches!(&typed[done..], "n" | "nn") {
            reading.kana.push('ん');
            reading.ends.push(typed.len());
        }
        reading
    }
}

/// What was typed, to take it as it is.
#[must_use]
pub fn finished(typed: &str) -> String {
    match typed.strip_suffix("nn").or_else(|| typed.strip_suffix('n')) {
        Some(rest) => String::from(rest) + "ん",
        None => String::from(typed),
    }
}

#[must_use]
pub fn katakana(kana: &[char]) -> String {
    let katakana = |&ch: &char| match ch {
        'ぁ'..='ゖ' => char::from_u32(ch as u32 + 0x60).unwrap_or(ch),
        _ => ch,
    };
    kana.iter().map(katakana).collect()
}

fn text_of(word: &Word, kana: &[char]) -> String {
    if word.text.is_empty() { katakana(kana) } else { decode(word.text).collect() }
}

/// The words that are read like that, with their classes for what comes next. The most frequent ones
/// come first.
#[must_use]
pub fn words(kana: &[char]) -> Vec<(String, u8)> {
    let mut out: Vec<(String, u8)> = Vec::new();
    let key = encoded(&kana.iter().collect::<String>());
    for word in key.iter().flat_map(|key| JA.find(key)) {
        let text = text_of(&word, kana);
        if !out.iter().any(|(other, _)| *other == text) {
            out.push((text, word.right));
        }
    }
    out
}

/// The most frequent words whose reading goes on after `kana`.
#[must_use]
pub fn completions(kana: &[char], count: usize) -> Vec<(String, u8)> {
    let mut best: Vec<(u8, String, u8)> = Vec::new();
    let Some(prefix) = encoded(&kana.iter().collect::<String>()) else {
        return Vec::new();
    };
    for (key, words) in JA.starting_with(&prefix).filter(|(key, _)| key.len() > prefix.len()) {
        for word in words {
            if best.len() == count && best.last().is_some_and(|worst| worst.0 <= word.cost) {
                break;
            }
            let text = text_of(&word, &decode(&key).collect::<Vec<_>>());
            if best.iter().any(|(_, other, _)| *other == text) {
                continue;
            }
            let at = best.partition_point(|other| other.0 <= word.cost);
            best.insert(at, (word.cost, text, word.right));
            best.truncate(count);
        }
    }
    best.into_iter().map(|(_, text, class)| (text, class)).collect()
}

#[derive(Debug, PartialEq, Eq)]
pub struct Sentence {
    pub text: String,
    /// Of the last word.
    pub class: u8,
    /// Characters of the first word's reading.
    pub first: usize,
}

/// Where a word comes from.
#[derive(Clone, Copy)]
enum Source<'a> {
    Dictionary(Word),
    Chosen(&'a str),
    /// The character itself.
    Unknown,
}

#[derive(Clone, Copy)]
struct Node<'a> {
    source: Source<'a>,
    kana: (u8, u8),
    /// The class for the word after it.
    right: u8,
    /// Of all words up to here.
    cost: i32,
    before: Option<u16>,
}

fn join(before: u8, after: u8) -> i32 {
    (i32::from(JOINS[usize::from(before) * CLASSES + usize::from(after)]) - JOIN_ZERO) * JOIN_STEP
}

/// The best sentence for a reading of up to 255 characters, after a word of the class `after`.
#[must_use]
pub fn convert(kana: &[char], after: u8, chosen: &UserDb) -> Sentence {
    // For the word after it, and for the one before.
    let noun = (JOINS[CLASSES * CLASSES], JOINS[CLASSES * CLASSES + 1]);
    let mut nodes: Vec<Node<'_>> = Vec::with_capacity(8 * kana.len());
    // The nodes that end before each character: the best one of each class.
    let mut ends: Vec<Vec<u16>> = vec![Vec::new(); kana.len() + 1];
    let text: String = kana.iter().collect();
    let mut rest = text.as_str();
    for start in 0..kana.len() {
        let mut add = |range: Range<usize>, source, (right, left): (u8, u8), cost: i32| {
            let before = ends[range.start].iter().copied().map(|i| {
                let node: &Node<'_> = &nodes[usize::from(i)];
                (node.cost + join(node.right, left), Some(i))
            });
            let first = (range.start == 0).then(|| (join(after, left), None));
            let Some((so_far, before)) = before.chain(first).min_by_key(|(cost, _)| *cost) else {
                return;
            };
            let node = Node {
                source,
                kana: (to_u8(range.start), to_u8(range.end)),
                right,
                cost: so_far + cost,
                before,
            };
            let same = ends[range.end].iter_mut().find(|i| nodes[usize::from(**i)].right == right);
            match same {
                Some(i) if nodes[usize::from(*i)].cost <= node.cost => {}
                Some(i) => {
                    // Nothing goes on from there yet.
                    nodes[usize::from(*i)] = node;
                }
                None => {
                    ends[range.end].push(to_u16(nodes.len()));
                    nodes.push(node);
                }
            }
        };

        let mut chosen_here: Vec<_> = chosen
            .entries
            .iter()
            .filter(|entry| rest.starts_with(entry.key.as_str()))
            .map(|entry| (start + entry.key.chars().count(), entry, false))
            .collect();
        let mut key = Vec::with_capacity(2 * MAX_WORD);
        for end in start + 1..=kana.len().min(start + MAX_WORD) {
            if !encode(kana[end - 1], &mut key) {
                break;
            }
            for word in JA.find(&key) {
                let mut cost = i32::from(word.cost) * COST_STEP;
                for (chosen_end, entry, is_known) in &mut chosen_here {
                    if *chosen_end == end && is_text(&word, &kana[start..end], &entry.word) {
                        cost -= CHOSEN_BONUS + CHOSEN_BONUS / 4 * entry.count.min(4).cast_signed();
                        *is_known = true;
                    }
                }
                add(start..end, Source::Dictionary(word), (word.right, word.left), cost);
            }
        }
        for (end, entry, is_known) in chosen_here {
            if !is_known {
                add(start..end, Source::Chosen(&entry.word), noun, CHOSEN_COST);
            }
        }
        let is_kana = matches!(kana[start], 'ぁ'..='ゖ' | 'ー');
        let cost = if is_kana { UNKNOWN_COST } else { 0 };
        add(start..start + 1, Source::Unknown, (EDGE, EDGE), cost);
        rest = &rest[kana[start].len_utf8()..];
    }

    let last = ends[kana.len()].iter().copied().min_by_key(|&i| {
        let node = &nodes[usize::from(i)];
        node.cost + join(node.right, EDGE)
    });
    let path: Vec<_> = core::iter::successors(last, |&i| nodes[usize::from(i)].before)
        .map(|i| nodes[usize::from(i)])
        .collect();
    let mut sentence = Sentence {
        text: String::new(),
        class: path.first().map_or(after, |node| node.right),
        first: path.last().map_or(0, |node| node.kana.1.into()),
    };
    for node in path.iter().rev() {
        let kana = &kana[node.kana.0.into()..node.kana.1.into()];
        match node.source {
            Source::Dictionary(word) => sentence.text += &text_of(&word, kana),
            Source::Chosen(text) => sentence.text += text,
            Source::Unknown => sentence.text.extend(kana),
        }
    }
    sentence
}

fn is_text(word: &Word, kana: &[char], text: &str) -> bool {
    if word.text.is_empty() { katakana(kana) == text } else { decode(word.text).eq(text.chars()) }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::font::{FontSize, has_glyph};
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        letters_become_kana,
        sentences_become_words,
        chosen_words_are_preferred,
        words_go_on,
    ];

    fn typed(letters: &str) -> String {
        let mut out = String::new();
        letters.chars().for_each(|letter| type_letter(&mut out, letter));
        out
    }

    fn letters_become_kana() {
        for (letters, kana) in [
            ("nihongo", "にほんご"),
            ("konnichiha", "こんにちは"),
            ("kon'yaku", "こんやく"),
            ("konnyaku", "こんにゃく"),
            ("kitte", "きって"),
            ("matcha", "まっちゃ"),
            ("shinbun", "しんぶn"),
            ("onna", "おんな"),
            ("onnna", "おんな"),
            ("honnda", "ほんだ"),
            ("honn", "ほnn"),
            ("fairu", "ふぁいる"),
            ("va", "ヴぁ"),
            ("ltsu", "っ"),
            ("kya", "きゃ"),
            ("ky", "ky"),
            ("kzo", "kぞ"),
        ] {
            assert_eq!(typed(letters), kana, "{letters}");
        }
        assert_eq!([finished("しんぶn"), finished("ほnn")], ["しんぶん", "ほん"]);
        let reading = Reading::new("しんn");
        assert_eq!((reading.kana, reading.ends), (vec!['し', 'ん', 'ん'], vec![3, 6, 7]));
        assert_eq!(Reading::new("しky").kana, ['し']);
        for ch in ROWS.iter().flat_map(|(_, row)| row).flat_map(|kana| kana.chars()) {
            assert!(FontSize::ALL.iter().all(|&font| has_glyph(ch, font)), "{ch}");
        }
    }

    fn sentence(reading: &str, chosen: &UserDb) -> String {
        convert(&reading.chars().collect::<Vec<_>>(), EDGE, chosen).text
    }

    fn sentences_become_words() {
        let nothing = UserDb::new(16);
        for (reading, text) in [
            ("きょうはいいてんきですね", "今日はいい天気ですね"),
            ("にほんごをにゅうりょくできますか", "日本語を入力できますか"),
            ("このばぐをしゅうせいしてください", "このバグを修正してください"),
            (
                "てすとがしっぱいしているのでなおしてください",
                "テストが失敗しているので直してください",
            ),
            ("りんごをたべました", "りんごを食べました"),
            ("さーばーにせつぞくできません", "サーバーに接続できません"),
            ("ふぁいるをさくじょしました", "ファイルを削除しました"),
            ("はい、わかりました。", "はい、わかりました。"),
            ("", ""),
        ] {
            assert_eq!(sentence(reading, &nothing), text);
        }
    }

    fn chosen_words_are_preferred() {
        let mut chosen = UserDb::new(16);
        assert_eq!(sentence("はしでたべる", &chosen), "橋で食べる");
        chosen.record("はし", "箸");
        chosen.record("はし", "箸");
        assert_eq!(sentence("はしでたべる", &chosen), "箸で食べる");
        chosen.record("ぴこたーむ", "pico-term");
        assert_eq!(sentence("ぴこたーむをつかう", &chosen), "pico-termを使う");
    }

    fn words_go_on() {
        let kana: Vec<_> = "ありが".chars().collect();
        let found = completions(&kana, 4);
        assert!(found.iter().any(|(text, _)| text.starts_with("ありがと")), "{found:?}");
        assert!(found.len() <= 4);
        assert_eq!(words(&['ね', 'こ'])[0].0, "猫");
        assert!(words(&['て', 'す', 'と']).iter().any(|(text, _)| text == "テスト"));
    }
}
