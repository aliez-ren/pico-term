//! Japanese: Latin letters to Hiragana, and Hiragana to words.
//!
//! The words of a sentence are those that cost the least together, with what it costs to put each one
//! after the one before it. Words are in classes for that, such as nouns and endings of verbs.

use core::ops::Range;

use heapless::Vec;
use pico_term_vt::num::to_u8;

use crate::fixed::{Line, cut};
use crate::work::{self, WORK};

use super::UserDb;
use super::table::{JA, Key, Word, asset, decode, encode, encoded};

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
/// Characters of the longest reading, as no more can be typed.
pub const MAX_KANA: usize = 36;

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
pub fn type_letter(typed: &mut Line, letter: char) {
    let is_after_n = matches!(letter, 'a' | 'i' | 'u' | 'e' | 'o' | 'y');
    let before = typed[letters_at(typed)..].chars().last();
    let (kept, first) = if typed.ends_with("nn") {
        (typed.len() - 2, if is_after_n { "んn" } else { "ん" })
    } else if before == Some('n') && !is_after_n && letter != 'n' {
        (typed.len() - 1, "ん")
    } else if letter != 'n'
        && before.is_some_and(|before| before == letter || (before, letter) == ('t', 'c'))
    {
        (typed.len() - 1, "っ")
    } else {
        (typed.len(), "")
    };
    typed.truncate(kept);
    // There is room for far more than can be typed.
    let _ = typed.push_str(first);
    if letter == '\'' {
        return;
    }
    let _ = typed.push(letter);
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
            let _ = typed.push_str(row[vowel]);
            return;
        }
    }
}

/// What was typed as Hiragana, and where each character ends there.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reading {
    pub kana: Vec<char, MAX_KANA>,
    pub ends: Vec<usize, MAX_KANA>,
}

impl Reading {
    /// Without the letters at the end that are not a syllable yet, but an `n` can be one already.
    #[must_use]
    pub fn new(typed: &str) -> Self {
        let done = letters_at(typed);
        let mut reading = Self::default();
        let kana = typed[..done]
            .char_indices()
            .map(|(at, ch)| (if ch == 'ヴ' { 'ゔ' } else { ch }, at + ch.len_utf8()));
        let last = matches!(&typed[done..], "n" | "nn").then_some(('ん', typed.len()));
        for (ch, end) in kana.chain(last).take(MAX_KANA) {
            let _ = reading.kana.push(ch);
            let _ = reading.ends.push(end);
        }
        reading
    }
}

/// What was typed, to take it as it is.
#[must_use]
pub fn finished(typed: &str) -> Line {
    match typed.strip_suffix("nn").or_else(|| typed.strip_suffix('n')) {
        Some(rest) => cut(format_args!("{rest}ん")),
        None => cut(typed),
    }
}

#[must_use]
pub fn katakana(kana: &[char]) -> Line {
    let katakana = |&ch: &char| match ch {
        'ぁ'..='ゖ' => char::from_u32(ch as u32 + 0x60).unwrap_or(ch),
        _ => ch,
    };
    kana.iter().map(katakana).collect()
}

/// The text that a table has, which may be none for Katakana.
fn text_of(text: &[u8], kana: &[char]) -> Line {
    if text.is_empty() { katakana(kana) } else { decode(text).collect() }
}

/// The words that are read like that, with their classes for what comes next. The most frequent ones
/// come first.
pub fn words(kana: &[char]) -> impl Iterator<Item = (Line, u8)> {
    let key = encoded(kana.iter().copied());
    let all = move || key.clone().into_iter().flat_map(|key| JA.find(&key));
    let again = all.clone();
    let is_new =
        move |(at, word): &(usize, Word)| again().take(*at).all(|other| other.text != word.text);
    all().enumerate().filter(is_new).map(|(_, word)| (text_of(word.text, kana), word.right))
}

/// The most words that [`completions`] finds.
const MAX_COMPLETIONS: usize = 4;

/// The most frequent words whose reading goes on after `kana`.
#[must_use]
pub fn completions(kana: &[char]) -> Vec<(Line, u8), MAX_COMPLETIONS> {
    let mut best: Vec<(Word, Key), MAX_COMPLETIONS> = Vec::new();
    let Some(prefix) = encoded(kana.iter().copied()) else {
        return Vec::new();
    };
    for (key, words) in JA.starting_with(&prefix).filter(|(key, _)| key.len() > prefix.len()) {
        for word in words {
            if best.is_full() && best.last().is_some_and(|(worst, _)| worst.cost <= word.cost) {
                break;
            }
            // Without a text, it is its own reading.
            let is_it = |(other, read): &(Word, Key)| {
                other.text == word.text && (!word.text.is_empty() || *read == key)
            };
            if best.iter().any(is_it) {
                continue;
            }
            let at = best.partition_point(|(other, _)| other.cost <= word.cost);
            if best.is_full() {
                best.pop();
            }
            let _ = best.insert(at, (word, key.clone()));
        }
    }
    let text = |(word, key): &(Word, Key)| {
        let kana: Vec<char, MAX_KANA> = decode(key).take(MAX_KANA).collect();
        (text_of(word.text, &kana), word.right)
    };
    best.iter().map(text).collect()
}

#[derive(Debug, PartialEq, Eq)]
pub struct Sentence {
    pub text: Line,
    /// Of the last word.
    pub class: u8,
    /// Characters of the first word's reading.
    pub first: usize,
}

/// Where a word comes from.
#[derive(Clone, Copy)]
enum Source<'a> {
    /// See [`Word::text`].
    Dictionary(&'a [u8]),
    Chosen(&'a str),
    /// The character itself.
    Unknown,
}

/// A word that a sentence could have.
#[derive(Clone, Copy)]
struct Node<'a> {
    source: Source<'a>,
    /// Where it starts in the reading.
    start: u8,
    /// The class for the word after it.
    right: u8,
    /// Which of the nodes that end where this one starts comes before it.
    before: u8,
    /// Of all words up to here.
    cost: i32,
}

/// The nodes that end at each character: the best one of each class, and only the best of those.
struct Lattice<'a>([Vec<Node<'a>, WAYS, u8>; MAX_KANA]);

/// More classes than that, of which each costs less than the next, make no difference.
const WAYS: usize = 12;
const _: () = assert!(size_of::<Lattice<'_>>() <= work::SIZE);

impl<'a> Lattice<'a> {
    /// The nodes that end before the character.
    fn before(&self, start: usize) -> &[Node<'a>] {
        start.checked_sub(1).map_or(&[], |last| &self.0[last])
    }

    /// Adds a word, after what makes the best sentence with it. `after` is the class before the first one.
    fn add(
        &mut self,
        range: Range<usize>,
        source: Source<'a>,
        (right, left): (u8, u8),
        cost: i32,
        after: u8,
    ) {
        let ways = self.before(range.start).iter().zip(0..);
        let ways = ways.map(|(node, at)| (node.cost + join(node.right, left), at));
        let first = (range.start == 0).then(|| (join(after, left), 0));
        let Some((so_far, before)) = ways.chain(first).min_by_key(|(cost, _)| *cost) else {
            return;
        };
        let node = Node { source, start: to_u8(range.start), right, before, cost: so_far + cost };
        // Nothing goes on from any of them yet.
        let same = &mut self.0[range.end - 1];
        let place = match same.iter().position(|other| other.right == right) {
            None if !same.is_full() => {
                let _ = same.push(node);
                return;
            }
            None => {
                same.iter().zip(0..).max_by_key(|(other, _)| other.cost).map_or(0, |(_, at)| at)
            }
            Some(at) => at,
        };
        if node.cost < same[place].cost {
            same[place] = node;
        }
    }
}

fn join(before: u8, after: u8) -> i32 {
    (i32::from(JOINS[usize::from(before) * CLASSES + usize::from(after)]) - JOIN_ZERO) * JOIN_STEP
}

/// The best sentence for a reading, after a word of the class `after`.
#[must_use]
pub fn convert(kana: &[char], after: u8, chosen: &UserDb) -> Sentence {
    let kana = &kana[..kana.len().min(MAX_KANA)];
    let as_it_is = || Sentence { text: kana.iter().collect(), class: after, first: kana.len() };
    let Some(space) = WORK.all() else {
        return as_it_is();
    };
    let Some(mut lattice) = space.place(|| Lattice([const { Vec::new() }; MAX_KANA])) else {
        return as_it_is();
    };
    // For the word after it, and for the one before.
    let noun = (JOINS[CLASSES * CLASSES], JOINS[CLASSES * CLASSES + 1]);
    let text: Line = kana.iter().collect();
    let mut rest = text.as_str();
    for start in 0..kana.len() {
        let mut chosen_here: Vec<_, 16> = chosen
            .entries()
            .filter(|entry| rest.starts_with(entry.key))
            .map(|entry| (start + entry.key.chars().count(), entry, false))
            .take(16)
            .collect();
        let mut key = Key::new();
        for end in start + 1..=kana.len().min(start + MAX_WORD) {
            if !encode(kana[end - 1], &mut key) {
                break;
            }
            for word in JA.find(&key) {
                let mut cost = i32::from(word.cost) * COST_STEP;
                for (chosen_end, entry, is_known) in &mut chosen_here {
                    if *chosen_end == end && is_text(&word, &kana[start..end], entry.word) {
                        cost -= CHOSEN_BONUS + CHOSEN_BONUS / 4 * entry.count.min(4).cast_signed();
                        *is_known = true;
                    }
                }
                let source = Source::Dictionary(word.text);
                lattice.add(start..end, source, (word.right, word.left), cost, after);
            }
        }
        for (end, entry, is_known) in chosen_here {
            if !is_known {
                lattice.add(start..end, Source::Chosen(entry.word), noun, CHOSEN_COST, after);
            }
        }
        let is_kana = matches!(kana[start], 'ぁ'..='ゖ' | 'ー');
        let cost = if is_kana { UNKNOWN_COST } else { 0 };
        lattice.add(start..start + 1, Source::Unknown, (EDGE, EDGE), cost, after);
        rest = &rest[kana[start].len_utf8()..];
    }

    // From the last word to the first one.
    let ends = lattice.before(kana.len());
    let last = ends.iter().copied().min_by_key(|node| node.cost + join(node.right, EDGE));
    let mut path: Vec<(Node<'_>, usize), MAX_KANA> = Vec::new();
    let mut next = last.map(|node| (node, kana.len()));
    while let Some((node, end)) = next {
        let _ = path.push((node, end));
        let start = usize::from(node.start);
        next = lattice.before(start).get(usize::from(node.before)).map(|node| (*node, start));
    }
    let mut sentence = Sentence {
        text: Line::new(),
        class: path.first().map_or(after, |(node, _)| node.right),
        first: path.last().map_or(0, |(_, end)| *end),
    };
    for (node, end) in path.iter().rev() {
        let kana = &kana[node.start.into()..*end];
        let text = match node.source {
            Source::Dictionary(text) => text_of(text, kana),
            Source::Chosen(text) => cut(text),
            Source::Unknown => kana.iter().collect(),
        };
        let _ = sentence.text.push_str(&text);
    }
    sentence
}

fn is_text(word: &Word, kana: &[char], text: &str) -> bool {
    if word.text.is_empty() {
        katakana(kana).as_str() == text
    } else {
        decode(word.text).eq(text.chars())
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::string::String;
    use alloc::vec::Vec;

    use super::*;
    use crate::font::{FontSize, has_glyph};
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        letters_become_kana,
        sentences_become_words,
        chosen_words_are_preferred,
        words_go_on,
    ];

    fn typed(letters: &str) -> Line {
        let mut out = Line::new();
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
        assert_eq!(
            (&reading.kana[..], &reading.ends[..]),
            (&['し', 'ん', 'ん'][..], &[3, 6, 7][..])
        );
        assert_eq!(Reading::new("しky").kana, ['し']);
        for ch in ROWS.iter().flat_map(|(_, row)| row).flat_map(|kana| kana.chars()) {
            assert!(FontSize::ALL.iter().all(|&font| has_glyph(ch, font)), "{ch}");
        }
    }

    fn sentence(reading: &str, chosen: &UserDb) -> String {
        convert(&reading.chars().collect::<Vec<_>>(), EDGE, chosen).text.as_str().into()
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
        let found = completions(&kana);
        assert!(found.iter().any(|(text, _)| text.starts_with("ありがと")), "{found:?}");
        assert!(found.len() <= 4);
        assert_eq!(words(&['ね', 'こ']).next().unwrap().0, "猫");
        assert!(words(&['て', 'す', 'と']).any(|(text, _)| text == "テスト"));
    }
}
