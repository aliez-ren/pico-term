//! Japanese: Latin letters to Hiragana, and Hiragana to words.
//!
//! The words of a sentence are those that cost the least together, with what it costs to put each one
//! after the one before it. Words are in classes for that, such as nouns and endings of verbs. What was
//! found out about the start of a sentence stays, so another character takes only the words that end there.

use core::ops::Range;

use heapless::{String, Vec};
use pico_term_vt::num::to_u8;

use crate::fixed::{Line, cut};

use super::UserDb;
use super::dict::{Dict, DictSource, LONGER, READINGS, Script};
use super::userdb::MAX_FOUND;

/// See `scripts/build-ime-dicts.py`.
const CLASSES: usize = 160;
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
/// The most words of a reading that a sentence may have.
const MAX_WORDS: usize = 127;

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

/// The Hiragana of a key on a Japanese keyboard, where those that this one lacks are on others.
const fn kana_of(key: char) -> Option<char> {
    Some(match key.to_ascii_lowercase() {
        '#' => 'ぁ',
        '$' => 'ぅ',
        '%' => 'ぇ',
        '^' => 'ぉ',
        '&' => 'ゃ',
        '*' => 'ゅ',
        '(' => 'ょ',
        ')' => 'を',
        _ if key == 'E' => 'ぃ',
        _ if key == 'Z' => 'っ',
        '1' => 'ぬ',
        '2' => 'ふ',
        '3' => 'あ',
        '4' => 'う',
        '5' => 'え',
        '6' => 'お',
        '7' => 'や',
        '8' => 'ゆ',
        '9' => 'よ',
        '0' => 'わ',
        '-' => 'ほ',
        '=' => 'へ',
        '_' | '|' => 'ー',
        'q' => 'た',
        'w' => 'て',
        'e' => 'い',
        'r' => 'す',
        't' => 'か',
        'y' => 'ん',
        'u' => 'な',
        'i' => 'に',
        'o' => 'ら',
        'p' => 'せ',
        'a' => 'ち',
        's' => 'と',
        'd' => 'し',
        'f' => 'は',
        'g' => 'き',
        'h' => 'く',
        'j' => 'ま',
        'k' => 'の',
        'l' => 'り',
        ';' => 'れ',
        '\'' => 'け',
        '\\' => 'む',
        'z' => 'つ',
        'x' => 'さ',
        'c' => 'そ',
        'v' => 'ひ',
        'b' => 'こ',
        'n' => 'み',
        'm' => 'も',
        ',' => 'ね',
        '.' => 'る',
        '/' => 'め',
        '`' => 'ろ',
        _ => return None,
    })
}

/// The character with `゛` or `゜`, which are keys of their own.
fn marked(ch: char, is_half: bool) -> Option<char> {
    let is_h = matches!(ch, 'は' | 'ひ' | 'ふ' | 'へ' | 'ほ');
    match ch {
        _ if is_half => is_h.then(|| char::from_u32(ch as u32 + 2))?,
        // There as with letters.
        'う' => Some('ヴ'),
        'か' | 'き' | 'く' | 'け' | 'こ' | 'さ' | 'し' | 'す' | 'せ' | 'そ' | 'た' | 'ち'
        | 'つ' | 'て' | 'と' => char::from_u32(ch as u32 + 1),
        _ if is_h => char::from_u32(ch as u32 + 1),
        _ => None,
    }
}

/// Whether the key is `゛` or `゜`.
pub const fn is_mark(key: char) -> bool {
    matches!(key, '[' | ']')
}

/// Whether [`type_kana`] takes the key.
pub const fn is_key(key: char) -> bool {
    is_mark(key) || kana_of(key).is_some()
}

/// Types a key as Hiragana.
pub fn type_kana(typed: &mut Line, key: char) {
    let last = typed.chars().last();
    if let Some(ch) = last.filter(|_| is_mark(key)).and_then(|last| marked(last, key == ']')) {
        typed.pop();
        let _ = typed.push(ch);
    }
    if let Some(kana) = kana_of(key) {
        // There is room for far more than can be typed.
        let _ = typed.push(kana);
    }
}

/// What the keys write that have no Kana. There is no `?` on a Japanese keyboard that types Kana.
pub const fn mark_of(key: char) -> Option<&'static str> {
    Some(match key {
        '<' => "、",
        '>' => "。",
        '?' => "・",
        '{' => "「",
        '}' => "」",
        '~' => "〜",
        '!' => "！",
        '@' => "？",
        ':' => "：",
        _ => return None,
    })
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

/// The key of a reading, unless no word can have that.
fn key_of(kana: &[char]) -> Option<String<MAX_WORD>> {
    if kana.is_empty() || kana.len() > MAX_WORD {
        return None;
    }
    let encoded = |&ch: &char| match ch {
        'ぁ'..='ゖ' => Some(char::from(to_u8(ch as usize - 0x3040))),
        'ー' => Some('`'),
        _ => None,
    };
    kana.iter().map(encoded).collect()
}

struct Word<'a> {
    cost: i32,
    /// The class that counts for the word after it, and the one for the word before.
    right: u8,
    left: u8,
    text: &'a str,
}

/// Calls `found` with up to `most` words that are read like that, the most frequent ones first. Returns
/// whether there may be longer ones.
fn look_up<S: DictSource>(
    dict: &mut Dict<S>,
    kana: &[char],
    most: usize,
    found: &mut dyn FnMut(Word<'_>),
) -> bool {
    let Some(key) = key_of(kana) else {
        return false;
    };
    dict.lookup(READINGS, &key, Script::Simplified, most, &mut |word, classes| {
        let mut text = word.chars();
        let cost = text.next().map_or(0, |cost| cost as i32 * COST_STEP);
        let [right, left] = classes.to_le_bytes();
        found(Word { cost, right, left, text: text.as_str() });
    })
}

/// Calls `found` with the words that are read like that, and their classes for what comes next. The most
/// frequent ones come first, and some come again.
pub fn words<S: DictSource>(dict: &mut Dict<S>, kana: &[char], found: &mut dyn FnMut(&str, u8)) {
    look_up(dict, kana, usize::MAX, &mut |word| found(word.text, word.right));
}

/// The same for the most frequent words whose reading goes on after `kana`, which are only a few.
pub fn completions<S: DictSource>(
    dict: &mut Dict<S>,
    kana: &[char],
    found: &mut dyn FnMut(&str, u8),
) {
    if let Some(key) = key_of(kana) {
        dict.lookup(LONGER, &key, Script::Simplified, usize::MAX, &mut |word, class| {
            found(word, class.to_le_bytes()[0]);
        });
    }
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
enum Source {
    /// Which one of its reading in the dictionary.
    Dictionary(u8),
    /// Which one of its reading in the `UserDb`.
    Chosen(u8),
    /// The character itself.
    Unknown,
}

/// A word that a sentence could have.
#[derive(Clone, Copy)]
struct Node {
    source: Source,
    /// Where it starts in the reading.
    start: u8,
    /// The class for the word after it.
    right: u8,
    /// Which of the nodes that end where this one starts comes before it.
    before: u8,
    /// Of all words up to here.
    cost: i32,
}

/// More classes than that, of which each costs less than the next, make no difference.
const WAYS: usize = 12;

/// The words of the sentence that was converted last, for the next one that starts like it.
pub struct Lattice {
    kana: Vec<char, MAX_KANA>,
    /// The class before the first word.
    after: u8,
    /// See [`UserDb::version`].
    chosen: u32,
    /// The words that end at each character: the best one of each class, and only the best of those.
    nodes: [Vec<Node, WAYS, u8>; MAX_KANA],
    /// For the words that start at each character, the end from which on there are no longer ones.
    ends: [u8; MAX_KANA],
}

const NOT_KNOWN: u8 = u8::MAX;

/// For each class of the next word, what the best sentence before it costs together with the join, and
/// which node that ends with.
struct Best {
    costs: [i32; CLASSES],
    nodes: [u8; CLASSES],
}

/// A word that starts at some place, for its class before it.
struct Way {
    source: Source,
    right: u8,
    left: u8,
    cost: i32,
}

/// What was chosen before, and could be the last word of the sentence so far.
struct Chosen {
    start: usize,
    /// Where it is in the `UserDb`.
    slot: usize,
    count: u32,
    /// Which one with that reading.
    nth: u8,
    is_known: bool,
}

fn join_cost(byte: u8) -> i32 {
    (i32::from(byte) - JOIN_ZERO) * JOIN_STEP
}

/// What it costs to put a word of each class after one of the class `before`.
fn joins<S: DictSource>(dict: &mut Dict<S>, before: u8) -> [u8; CLASSES] {
    let mut row = [to_u8(JOIN_ZERO.unsigned_abs() as usize); CLASSES];
    dict.read_after_trees(usize::from(before) * CLASSES, &mut row);
    row
}

/// The classes of a noun, for the word after it and for the one before.
fn noun<S: DictSource>(dict: &mut Dict<S>) -> (u8, u8) {
    let mut classes = [EDGE; 2];
    dict.read_after_trees(CLASSES * CLASSES, &mut classes);
    (classes[0], classes[1])
}

impl Lattice {
    pub const fn new() -> Self {
        Self {
            kana: Vec::new(),
            after: EDGE,
            chosen: 0,
            nodes: [const { Vec::new() }; MAX_KANA],
            ends: [NOT_KNOWN; MAX_KANA],
        }
    }

    /// Forgets the last sentence, as the dictionary may be another one.
    pub fn clear(&mut self) {
        self.shorten(0);
    }

    fn shorten(&mut self, len: usize) {
        self.kana.truncate(len);
        self.nodes[len..].iter_mut().for_each(Vec::clear);
        for end in self.ends.iter_mut().filter(|end| usize::from(**end) > len) {
            *end = NOT_KNOWN;
        }
    }

    /// Whether the first `len` characters of the sentence may be a word.
    pub fn may_start_with(&self, len: usize) -> bool {
        len <= self.ends[0].into()
    }

    /// The best sentence for a reading, after a word of the class `after`.
    pub fn convert<S: DictSource>(
        &mut self,
        dict: &mut Dict<S>,
        kana: &[char],
        after: u8,
        chosen: &UserDb,
    ) -> Sentence {
        let is_same = (self.after, self.chosen) == (after, chosen.version());
        let same = self.kana.iter().zip(kana).take_while(|(old, new)| is_same && old == new);
        let same = same.count();
        self.shorten(same);
        (self.after, self.chosen) = (after, chosen.version());
        for &ch in kana[same..].iter().take(MAX_KANA - same) {
            let _ = self.kana.push(ch);
            self.add_words(dict, chosen);
        }
        self.best_sentence(dict, chosen)
    }

    /// Adds the words that end after the last character.
    fn add_words<S: DictSource>(&mut self, dict: &mut Dict<S>, chosen: &UserDb) {
        let end = self.kana.len();
        let text: Line = self.kana.iter().collect();
        let mut chosen_here: Vec<Chosen, MAX_FOUND> = Vec::new();
        chosen.that_end(&text, &mut |slot, entry| {
            let start = end - entry.key().chars().count();
            let nth = to_u8(chosen_here.iter().filter(|other| other.start == start).count());
            let count = entry.count();
            let _ = chosen_here.push(Chosen { start, slot, count, nth, is_known: false });
        });
        for start in 0..end {
            let mut ways: Vec<Way, { MAX_WORDS + 17 }> = Vec::new();
            if end <= self.ends[start].into() {
                let kana = &self.kana[start..end];
                let may_go_on = look_up(dict, kana, MAX_WORDS, &mut |word| {
                    let Word { mut cost, right, left, text } = word;
                    let is_it =
                        |it: &&mut Chosen| it.start == start && chosen.has_word(it.slot, text);
                    if let Some(it) = chosen_here.iter_mut().find(is_it) {
                        let count = it.count.min(4).cast_signed();
                        cost -= CHOSEN_BONUS + CHOSEN_BONUS / 4 * count;
                        it.is_known = true;
                    }
                    let source = Source::Dictionary(to_u8(ways.len()));
                    let _ = ways.push(Way { source, right, left, cost });
                });
                if !may_go_on {
                    self.ends[start] = to_u8(end);
                }
            }
            for it in chosen_here.iter().filter(|it| it.start == start && !it.is_known) {
                let (right, left) = noun(dict);
                let source = Source::Chosen(it.nth);
                let _ = ways.push(Way { source, right, left, cost: CHOSEN_COST });
            }
            if start + 1 == end {
                let is_kana = matches!(self.kana[start], 'ぁ'..='ゖ' | 'ー');
                let cost = if is_kana { UNKNOWN_COST } else { 0 };
                let _ = ways.push(Way { source: Source::Unknown, right: EDGE, left: EDGE, cost });
            }
            if !ways.is_empty() {
                let best = self.best_before(dict, start);
                ways.iter().for_each(|way| self.add(start..end, way, &best));
            }
        }
    }

    /// The nodes that end before the character.
    fn before(&self, start: usize) -> &[Node] {
        start.checked_sub(1).map_or(&[], |last| &self.nodes[last])
    }

    fn best_before<S: DictSource>(&self, dict: &mut Dict<S>, start: usize) -> Best {
        let mut best = Best { costs: [i32::MAX; CLASSES], nodes: [0; CLASSES] };
        let first = (start == 0).then_some((self.after, 0));
        let nodes = self.before(start).iter().map(|node| (node.right, node.cost));
        for ((right, so_far), nth) in nodes.chain(first).zip(0..) {
            let row = joins(dict, right);
            for ((cost, node), byte) in best.costs.iter_mut().zip(&mut best.nodes).zip(row) {
                let new = so_far + join_cost(byte);
                if new < *cost {
                    (*cost, *node) = (new, nth);
                }
            }
        }
        best
    }

    /// Adds a word, after what makes the best sentence with it.
    fn add(&mut self, range: Range<usize>, way: &Way, best: &Best) {
        let &Way { source, right, left, cost } = way;
        let left = usize::from(left).min(CLASSES - 1);
        let (start, before) = (to_u8(range.start), best.nodes[left]);
        let node = Node { source, start, right, before, cost: best.costs[left] + cost };
        // Nothing goes on from any of them yet.
        let same = &mut self.nodes[range.end - 1];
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

    /// Goes from the last word to the first one.
    fn best_sentence<S: DictSource>(&self, dict: &mut Dict<S>, chosen: &UserDb) -> Sentence {
        let mut last = None;
        for node in self.before(self.kana.len()) {
            let cost = node.cost + join_cost(joins(dict, node.right)[usize::from(EDGE)]);
            if last.is_none_or(|(least, _)| cost < least) {
                last = Some((cost, *node));
            }
        }
        let mut path: Vec<(Node, usize), MAX_KANA> = Vec::new();
        let mut next = last.map(|(_, node)| (node, self.kana.len()));
        while let Some((node, end)) = next {
            let _ = path.push((node, end));
            let start = usize::from(node.start);
            next = self.before(start).get(usize::from(node.before)).map(|node| (*node, start));
        }
        let mut text = Line::new();
        for (node, end) in path.iter().rev() {
            let kana = &self.kana[node.start.into()..*end];
            // There is room for far more than a sentence.
            match node.source {
                Source::Dictionary(nth) => {
                    let mut later = nth;
                    look_up(dict, kana, usize::from(nth) + 1, &mut |word| {
                        if later == 0 {
                            let _ = text.push_str(word.text);
                        }
                        later = later.wrapping_sub(1);
                    });
                }
                Source::Chosen(nth) => {
                    let key: Line = kana.iter().collect();
                    if let Some((_, entry)) = chosen.with_key(&key).nth(nth.into()) {
                        let _ = text.push_str(entry.word());
                    }
                }
                Source::Unknown => {
                    let _ = kana.iter().try_for_each(|ch| text.push(*ch));
                }
            }
        }
        Sentence {
            text,
            class: path.first().map_or(self.after, |(node, _)| node.right),
            first: path.last().map_or(0, |(_, end)| *end),
        }
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::string::String;
    use alloc::vec::Vec;

    use super::*;
    use crate::font::{FontSize, has_glyph};
    use crate::ime::dict::tests::{CountingSource, FILES};
    use crate::ime::dict::{DictFile, DictState, SliceDictSource};
    use crate::ime::userdb::tests::userdb;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        letters_become_kana,
        sentences_become_words,
        chosen_words_are_preferred,
        words_go_on,
        every_kana_has_a_key,
        typing_on_is_as_converting_all_of_it,
    ];

    fn dictionary() -> Dict<CountingSource> {
        let mut dict = Dict::new(CountingSource(SliceDictSource::new(FILES), 0));
        assert_eq!(dict.open(DictFile::Japanese), DictState::Ready);
        dict
    }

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
        let kana: Vec<_> = reading.chars().collect();
        Lattice::new().convert(&mut dictionary(), &kana, EDGE, chosen).text.as_str().into()
    }

    fn sentences_become_words() {
        let nothing = userdb(16);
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
        let mut chosen = userdb(16);
        assert_eq!(sentence("はしでたべる", &chosen), "橋で食べる");
        chosen.record("はし", "箸");
        chosen.record("はし", "箸");
        assert_eq!(sentence("はしでたべる", &chosen), "箸で食べる");
        chosen.record("ぴこたーむ", "pico-term");
        assert_eq!(sentence("ぴこたーむをつかう", &chosen), "pico-termを使う");
    }

    fn words_go_on() {
        let mut dict = dictionary();
        let mut all = |is_longer: bool, kana: &str| {
            let kana: Vec<_> = kana.chars().collect();
            let mut out: Vec<String> = Vec::new();
            let found = &mut |word: &str, _| out.push(word.into());
            if is_longer {
                completions(&mut dict, &kana, found);
            } else {
                words(&mut dict, &kana, found);
            }
            out
        };
        let found = all(true, "ありが");
        assert!(found.iter().any(|text| text.starts_with("ありがと")), "{found:?}");
        assert!(found.len() <= 4);
        assert_eq!(all(false, "ねこ")[0], "猫");
        assert!(all(false, "てすと").iter().any(|text| text == "テスト"));
        assert!(all(false, "、").is_empty() && all(false, "").is_empty());
    }

    fn every_kana_has_a_key() {
        let typed = |keys: &str| {
            let mut out = Line::new();
            keys.chars().for_each(|key| type_kana(&mut out, key));
            out
        };
        assert_eq!(typed("iy;hd'q"), "にんれくしけた");
        assert_eq!(typed("iyfTu4"), "にんはかなう");
        assert_eq!(typed("t[f[f]4[q]"), "がばぱヴた");
        let keys: Vec<_> = (' '..='~').filter_map(kana_of).collect();
        // All of them but those that only come with a mark, and three that no word of today has.
        for kana in ('ぁ'..='ん').filter(|kana| !"ゎゐゑ".contains(*kana)) {
            let plain = keys.contains(&kana);
            let with_mark = || {
                keys.iter()
                    .any(|&ch| [false, true].map(|half| marked(ch, half)).contains(&Some(kana)))
            };
            assert!(plain || with_mark(), "{kana}");
        }
        assert_eq!(typed("[[t[["), "が");
        // Each key writes something.
        for key in '!'..='~' {
            assert!(is_key(key) != mark_of(key).is_some() || "\"+".contains(key), "{key}");
        }
    }

    fn typing_on_is_as_converting_all_of_it() {
        let mut chosen = userdb(16);
        chosen.record("なおして", "治して");
        let text = "てすとがしっぱいしているのでなおしてください、はい。";
        let kana: Vec<_> = text.chars().collect();
        let (mut dict, mut lattice) = (dictionary(), Lattice::new());
        let mut reads = Vec::new();
        for len in (1..=kana.len()).chain((5..kana.len()).rev()).chain(6..=kana.len()) {
            let before = dict.source().1;
            let typed = lattice.convert(&mut dict, &kana[..len], EDGE, &chosen);
            reads.push(dict.source().1 - before);
            let all = Lattice::new().convert(&mut dict, &kana[..len], EDGE, &chosen);
            assert_eq!(typed, all, "{len}");
        }
        let typed = &reads[..kana.len()];
        let mean = typed.iter().sum::<usize>() / typed.len();
        assert!(mean < 45 && typed.iter().all(|reads| *reads < 100), "{mean}: {typed:?}");
        // Another start, and something new that was chosen.
        let after = lattice.convert(&mut dict, &kana, 7, &chosen);
        assert_eq!(after, Lattice::new().convert(&mut dict, &kana, 7, &chosen));
        chosen.record("ください", "下さい");
        let text = lattice.convert(&mut dict, &kana, EDGE, &chosen).text;
        assert_eq!(text, "テストが失敗しているので治して下さい、はい。");
    }
}
