//! The input methods: Chinese by Pinyin (Simplified or Traditional), Shuangpin or Zhuyin, or by the
//! shape of its characters, and Japanese by Latin letters or Kana.
//!
//! - Dictionaries on the SD card, see [`dict`]. Without its own, a method cannot be used
//! - Chinese by syllables, their beginning, or initials (简拼), and sentences of several words. All
//!   methods for it share one dictionary, see [`shuangpin`] and [`zhuyin`]
//! - Chinese by the shape of its characters (`codes`): Wubi (五笔) and Cangjie (倉頡)
//! - Japanese sentences ([`kana`])
//! - Words that were chosen before come first (`PRUD` file)
//! - Punctuation (`，。？！：；（）“”‘’《》、……——`)
//! - Pages of candidates that fit into the status bar

mod codes;
pub mod dict;
pub(crate) mod kana;
mod pinyin;
pub mod shuangpin;
#[cfg(feature = "selftest")]
pub mod tests;
pub mod userdb;
pub mod zhuyin;

use core::ops::Range;

use pico_term_vt::num::{to_u8, to_u16};

use crate::config::InputMethods;
use crate::fixed::{Line, cut, whole};
use crate::font::FontSize;
use crate::i18n::{Language, Text};
use crate::key::Key;
use crate::room::{Held, Room};
use crate::words;

use dict::{Dict, FULL, Heaviest, INITIALS, Script};
use kana::Lattice;
use pinyin::MAX_LETTERS;
use shuangpin::Scheme;

pub use dict::{DictFile, DictSource, DictState, DictWriter, PsramCachedDict, SliceDictSource};
pub use pinyin::segment_pinyin;
pub use userdb::{UserDb, UserDbEntry, WordMemory};

/// A word to choose, whose text is in [`Candidates`].
#[derive(Debug, Clone, Copy)]
struct Candidate {
    start: u16,
    len: u8,
    /// Number of leading bytes of `preedit` consumed if this candidate is picked.
    consumed: u8,
    /// What the next word has to go with, in Japanese.
    class: u8,
}

/// More are too many to look through.
const MAX_CANDIDATES: usize = 128;

/// The words to choose from, the best ones first.
struct Candidates {
    all: heapless::Vec<Candidate, MAX_CANDIDATES>,
    texts: heapless::String<3072>,
    /// There are no more for now.
    most: usize,
}

/// There is one app, but the tests make the next one before the last one is gone.
const APPS: usize = if cfg!(feature = "selftest") { 2 } else { 1 };
static CANDIDATES: Room<{ size_of::<(Lattice, Candidates)>().next_multiple_of(16) }, APPS> =
    Room::new();

impl Candidates {
    const fn new() -> Self {
        Self { all: heapless::Vec::new(), texts: heapless::String::new(), most: MAX_CANDIDATES }
    }

    fn clear(&mut self) {
        self.all.clear();
        self.texts.clear();
    }

    fn len(&self) -> usize {
        self.all.len()
    }

    fn text(&self, candidate: Candidate) -> &str {
        let start = usize::from(candidate.start);
        &self.texts[start..start + usize::from(candidate.len)]
    }

    #[cfg(feature = "selftest")]
    fn texts(&self) -> impl Iterator<Item = &str> {
        self.all.iter().map(|candidate| self.text(*candidate))
    }

    /// Adds only up to so many of the words that `add` does.
    fn push_some(&mut self, most: usize, add: impl FnOnce(&mut Self)) {
        let before =
            core::mem::replace(&mut self.most, (self.all.len() + most).min(MAX_CANDIDATES));
        add(self);
        self.most = before;
    }

    /// Adds a word, unless the same is there already, or there is no more room.
    fn push(&mut self, text: &str, consumed: usize, class: u8) {
        if self.all.len() >= self.most {
            return;
        }
        let consumed = to_u8(consumed);
        let is_it = |other: &Candidate| other.consumed == consumed && self.text(*other) == text;
        if text.len() > usize::from(u8::MAX) || self.all.iter().any(is_it) || self.all.is_full() {
            return;
        }
        let start = to_u16(self.texts.len());
        if self.texts.push_str(text).is_ok() {
            let _ = self.all.push(Candidate { start, len: to_u8(text.len()), consumed, class });
        }
    }
}

/// The most candidates on a page.
const PAGE: usize = 5;

/// View snapshot rendered inside the shared 320x8 bottom status bar when composing.
pub struct ImeBarView<'a> {
    pub preedit_display: Line,
    pub candidates: heapless::Vec<&'a str, PAGE>,
    /// `None` if `Enter` takes what was typed.
    pub highlighted: Option<usize>,
    /// Whether the digits choose a candidate.
    pub numbered: bool,
    pub has_prev_page: bool,
    pub has_next_page: bool,
}

/// Result of passing a `Key` into `Ime::handle_key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImeAction {
    PassThrough,
    Consumed,
    Commit(Line),
    /// None of the methods to turn on has its dictionary.
    NoDictionary,
}

/// What the letters stand for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InputMethod {
    /// Simplified Chinese.
    #[default]
    Pinyin,
    /// Traditional Chinese.
    PinyinHant,
    /// Simplified Chinese.
    Shuangpin(Scheme),
    /// Simplified Chinese.
    Wubi,
    /// Traditional Chinese.
    Zhuyin,
    /// Traditional Chinese.
    Cangjie,
    /// By Latin letters.
    Japanese,
    /// With a key for each Kana.
    JapaneseKana,
}

impl InputMethod {
    /// What the configuration calls it.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Pinyin => "pinyin",
            Self::PinyinHant => "pinyin-hant",
            Self::Shuangpin(Scheme::Flypy) => "shuangpin-flypy",
            Self::Shuangpin(Scheme::Ziranma) => "shuangpin-ziranma",
            Self::Shuangpin(Scheme::Microsoft) => "shuangpin-microsoft",
            Self::Wubi => "wubi",
            Self::Zhuyin => "zhuyin",
            Self::Cangjie => "cangjie",
            Self::Japanese => "japanese",
            Self::JapaneseKana => "japanese-kana",
        }
    }

    pub const ALL: [Self; 10] = [
        Self::Pinyin,
        Self::Shuangpin(Scheme::Flypy),
        Self::Shuangpin(Scheme::Ziranma),
        Self::Shuangpin(Scheme::Microsoft),
        Self::Wubi,
        Self::PinyinHant,
        Self::Zhuyin,
        Self::Cangjie,
        Self::Japanese,
        Self::JapaneseKana,
    ];

    /// The one for users of the app in this language, until they choose others.
    #[must_use]
    pub const fn of_language(language: Language) -> Self {
        match language {
            Language::En | Language::ZhHans => Self::Pinyin,
            Language::ZhHant => Self::PinyinHant,
            Language::Ja => Self::Japanese,
        }
    }

    /// What those who use it call it.
    #[must_use]
    pub const fn label(self) -> Text {
        Text::name(match self {
            Self::Pinyin => "拼音（简体）",
            Self::PinyinHant => "拼音（繁體）",
            Self::Shuangpin(Scheme::Flypy) => "双拼（小鹤）",
            Self::Shuangpin(Scheme::Ziranma) => "双拼（自然码）",
            Self::Shuangpin(Scheme::Microsoft) => "双拼（微软）",
            Self::Wubi => "五笔（86）",
            Self::Zhuyin => "注音",
            Self::Cangjie => "倉頡（五代）",
            Self::Japanese => "日本語（ローマ字）",
            Self::JapaneseKana => "日本語（かな）",
        })
    }

    /// For the status bar.
    #[must_use]
    pub const fn mark(self) -> &'static str {
        match self {
            Self::Pinyin => "简",
            Self::PinyinHant => "繁",
            Self::Shuangpin(_) => "双",
            Self::Wubi => "五",
            Self::Zhuyin => "注",
            Self::Cangjie => "倉",
            Self::Japanese => "あ",
            Self::JapaneseKana => "か",
        }
    }

    /// What it needs from the SD card.
    #[must_use]
    pub const fn dictionary(self) -> Option<DictFile> {
        match self {
            Self::Pinyin | Self::PinyinHant | Self::Shuangpin(_) | Self::Zhuyin => {
                Some(DictFile::Pinyin)
            }
            Self::Wubi => Some(DictFile::Wubi),
            Self::Cangjie => Some(DictFile::Cangjie),
            Self::Japanese | Self::JapaneseKana => Some(DictFile::Japanese),
        }
    }

    const fn is_japanese(self) -> bool {
        matches!(self, Self::Japanese | Self::JapaneseKana)
    }

    /// Whether each word has a code.
    const fn has_codes(self) -> bool {
        matches!(self, Self::Wubi | Self::Cangjie)
    }

    const fn is_traditional(self) -> bool {
        matches!(self, Self::PinyinHant | Self::Zhuyin | Self::Cangjie)
    }
}

/// Characters that can be typed before something is chosen.
const MAX_PREEDIT: usize = 32;

/// Stateful `#![no_std]` IME engine.
pub struct Ime<S: DictSource> {
    /// Of the method that is on.
    dict: Dict<S>,
    userdb: UserDb,
    /// Those that `Ctrl+Space` goes through.
    methods: InputMethods,
    enabled: bool,
    method: InputMethod,
    /// Text already chosen for earlier segments of a multi-segment sentence.
    committed_prefix: Line,
    /// The keys of that text.
    committed_key: Line,
    /// What the next word has to go with, in Japanese.
    committed_class: u8,
    /// What is being typed: Pinyin (`a-z` and `'`), the keys of Shuangpin, a code, Zhuyin, or
    /// Hiragana with letters at the end.
    preedit: Line,
    /// All ranked candidates for current `preedit`, and the Japanese sentence that is one of them.
    candidates: Held<'static, Lattice, Candidates>,
    /// Whether the user went on from typing to the candidates. In Zhuyin and Japanese, some keys do
    /// something else then.
    choosing: bool,
    /// Start index of each pixel-fitted page in `candidates`.
    page_starts: heapless::Vec<u8, MAX_CANDIDATES>,
    current_page: usize,
    /// Highlight index within the current page (`0..page_len`).
    page_cursor: usize,
    /// Whether the last `"` and the last `'` opened a quotation.
    open_quotes: [bool; 2],
    /// Of the status bar.
    font: FontSize,
}

/// Chinese syllables that were typed.
struct Syllables {
    /// Where each one ends in the `preedit`, and its Pinyin.
    all: heapless::Vec<(usize, heapless::String<8>), MAX_LETTERS>,
    /// If these may be the initials of a word.
    initials: Option<Line>,
    /// How the Pinyin of a longer word would start.
    prefix: Line,
}

impl Syllables {
    /// The Pinyin of the syllables in the range.
    fn key(&self, range: Range<usize>) -> Line {
        self.all[range].iter().map(|(_, pinyin)| pinyin.as_str()).collect()
    }
}

/// Where Chinese words come from.
struct Chinese<'a, S: DictSource> {
    dict: &'a mut Dict<S>,
    userdb: &'a UserDb,
    is_traditional: bool,
}

impl<S: DictSource> Chinese<'_, S> {
    fn script(&self) -> Script {
        if self.is_traditional { Script::Traditional } else { Script::Simplified }
    }

    fn lookup(&mut self, tree: usize, key: &str, max_out: usize, found: &mut dyn FnMut(&str)) {
        let script = self.script();
        self.dict.lookup(tree, key, script, max_out, &mut |word, _| found(word));
    }

    /// Up to three words for each of eight longer keys, the heaviest first.
    fn lookup_prefix(&mut self, prefix: &str) -> Heaviest {
        const KEYS: usize = 8;
        const PER_KEY: usize = 3;
        let mut heaviest = Heaviest::default();
        let script = self.script();
        let mut add = |word: &str, weight| heaviest.add(word, weight);
        self.dict.lookup_prefix(FULL, prefix, script, (KEYS, PER_KEY), &mut add);
        heaviest
    }

    /// Those that were chosen before.
    fn user_words(&self, key: &str, max_out: usize, found: &mut dyn FnMut(&str)) {
        let known = self.userdb.lookup(&user_key(self.is_traditional, key));
        known.take(max_out).for_each(|entry| found(entry.word()));
    }

    fn best_word_for_key(&mut self, key: &str) -> Option<Line> {
        let mut best = None;
        let mut take = |word: &str| best = best.take().or_else(|| whole(word));
        self.user_words(key, 1, &mut take);
        if best.is_none() {
            let mut take = |word: &str| best = best.take().or_else(|| whole(word));
            self.lookup(FULL, key, 1, &mut take);
        }
        best
    }
}

/// Chosen words are Traditional or Simplified, and only come back as such.
fn user_key(is_traditional: bool, key: &str) -> Line {
    words!("{}{key}", if is_traditional { "+" } else { "" })
}

impl<S: DictSource> Ime<S> {
    /// # Panics
    /// If there are more of them than apps.
    #[must_use]
    pub fn new(dictionaries: S, userdb: UserDb) -> Self {
        let candidates = CANDIDATES.any().map(|space| space.hold(Lattice::new, Candidates::new));
        Self {
            dict: Dict::new(dictionaries),
            userdb,
            methods: [InputMethod::default()].into_iter().collect(),
            enabled: false,
            method: InputMethod::default(),
            committed_prefix: Line::new(),
            committed_key: Line::new(),
            committed_class: kana::EDGE,
            preedit: Line::new(),
            candidates: candidates.expect("there is only one app"),
            choosing: false,
            page_starts: [0].into_iter().collect(),
            current_page: 0,
            page_cursor: 0,
            open_quotes: [false; 2],
            font: FontSize::default(),
        }
    }

    /// Call this only between words.
    pub fn set_font(&mut self, font: FontSize) {
        self.font = font;
    }

    /// Those that `Ctrl+Space` goes through. Without any, programs get that key. If the one that is on
    /// is not there any more, it is turned off, and what is being typed is dropped.
    pub fn set_methods(&mut self, methods: InputMethods) {
        if !methods.contains(&self.method) {
            self.clear();
            self.enabled = false;
        }
        self.methods = methods;
    }

    /// The one that is on.
    pub fn method(&self) -> Option<InputMethod> {
        self.enabled.then_some(self.method)
    }

    /// Turns on the first one whose dictionary is there, then each of the others, and then none.
    fn next_method(&mut self) {
        let is_later = |&method: &InputMethod| method != self.method;
        let skipped = if self.enabled {
            self.methods.iter().copied().take_while(is_later).count() + 1
        } else {
            0
        };
        let methods = self.methods.clone();
        let next = methods.into_iter().skip(skipped).find(|method| self.has_dictionary(*method));
        self.enabled = next.is_some();
        self.method = next.unwrap_or(self.method);
    }

    /// Goes on with the dictionary of the method, if that is there.
    fn has_dictionary(&mut self, method: InputMethod) -> bool {
        method.dictionary().is_none_or(|file| self.dict.open(file) == DictState::Ready)
    }

    /// Looks again which dictionaries are there, in the order of [`DictFile::ALL`]. Call this only between
    /// words.
    pub fn look_for_dictionaries(&mut self) -> [DictState; DictFile::ALL.len()] {
        self.dict.close();
        self.candidates.both().0.clear();
        let states = DictFile::ALL.map(|file| self.dict.open(file));
        self.enabled &= self.has_dictionary(self.method);
        states
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn is_composing(&self) -> bool {
        !self.preedit.is_empty() || !self.committed_prefix.is_empty()
    }

    pub fn userdb(&self) -> &UserDb {
        &self.userdb
    }

    pub fn userdb_mut(&mut self) -> &mut UserDb {
        &mut self.userdb
    }

    pub fn clear(&mut self) {
        self.committed_prefix.clear();
        self.committed_key.clear();
        self.committed_class = kana::EDGE;
        self.preedit.clear();
        self.candidates.both().1.clear();
        self.choosing = false;
        self.page_starts.clear();
        let _ = self.page_starts.push(0);
        self.current_page = 0;
        self.page_cursor = 0;
    }

    /// Splits the `preedit`, if it is Chinese.
    fn syllables(&self) -> Syllables {
        if self.method == InputMethod::Zhuyin {
            let typed = zhuyin::syllables(&self.preedit);
            let is_initials = typed.len() >= 2 && typed.iter().all(zhuyin::Syllable::is_initial);
            let initials =
                || typed.iter().filter_map(|syllable| syllable.initial().chars().next()).collect();
            let pinyin: heapless::Vec<_, MAX_LETTERS> =
                typed.iter().map(zhuyin::Syllable::pinyin).collect();
            let mut prefix: Line = pinyin.iter().map(heapless::String::as_str).collect();
            if let Some(last) = typed.last().filter(|last| last.is_initial()) {
                prefix.truncate(prefix.len() - last.pinyin().len() + last.initial().len());
            }
            return Syllables {
                all: typed.iter().map(|syllable| (syllable.end, syllable.pinyin())).collect(),
                initials: is_initials.then(initials),
                prefix,
            };
        }
        if let InputMethod::Shuangpin(scheme) = self.method {
            let all = scheme.syllables(&self.preedit);
            let prefix = all.iter().map(|(_, pinyin)| pinyin.as_str()).collect();
            return Syllables { all, initials: None, prefix };
        }
        let letters: Line = self.preedit.chars().filter(char::is_ascii_lowercase).collect();
        Syllables {
            all: segment_pinyin(&self.preedit)
                .into_iter()
                .map(|(start, end)| (end, cut(&self.preedit[start..end])))
                .collect(),
            initials: Some(letters.clone()).filter(|letters| letters.len() >= 2),
            prefix: letters,
        }
    }

    /// Formats `committed_prefix + segmented preedit` (e.g. `"zhong'wen"`),
    /// trimmed from the left so that the candidates keep most of the status bar.
    fn format_preedit_display(&self) -> Line {
        let max_cells = usize::from(self.font.cols()) * 3 / 10;
        let mut out = self.committed_prefix.clone();
        // There is room for more than can be typed.
        let mut add = |text: &str| {
            let _ = out.push_str(text);
        };
        match self.method {
            InputMethod::Pinyin | InputMethod::PinyinHant => {
                for (i, (s, e)) in segment_pinyin(&self.preedit).into_iter().enumerate() {
                    if i > 0 {
                        add("'");
                    }
                    add(&self.preedit[s..e]);
                }
            }
            // The Pinyin, or the keys that are none.
            InputMethod::Shuangpin(scheme) => {
                let mut start = 0;
                for (end, pinyin) in scheme.syllables(&self.preedit) {
                    add(if start > 0 { "'" } else { "" });
                    add(if pinyin == "?" { &self.preedit[start..end] } else { &pinyin });
                    start = end;
                }
            }
            InputMethod::Japanese if self.preedit.ends_with("nn") => {
                add(&kana::finished(&self.preedit));
            }
            InputMethod::Cangjie => self.preedit.chars().map(codes::cangjie_part).for_each(add),
            InputMethod::Wubi
            | InputMethod::Zhuyin
            | InputMethod::Japanese
            | InputMethod::JapaneseKana => add(&self.preedit),
        }
        if self.font.text_cells(&out) <= max_cells {
            return out;
        }
        let tails = out.char_indices().map(|(at, _)| &out[at..]);
        let fits = |tail: &&str| self.font.text_cells(tail) <= max_cells - 2;
        words!("..{}", tails.clone().find(fits).unwrap_or_default())
    }

    /// Computes the pages of up to 5 candidates that fit in the status bar.
    fn compute_pages(&mut self) {
        self.page_starts.clear();
        let _ = self.page_starts.push(0);
        let candidates = self.candidates.second();
        if candidates.len() == 0 {
            return;
        }

        // Around the candidates are a margin, the preedit, a bar between two blanks, two arrows and
        // a margin. `StripRenderer::draw_ime_status_bar` draws it like that.
        let around = self.font.text_cells(&self.format_preedit_display()) + 7;
        let room = usize::from(self.font.cols()).saturating_sub(around);

        let mut idx = 0usize;
        while idx < candidates.len() {
            let mut used = 0usize;
            let mut on_page = 0usize;
            while idx + on_page < candidates.len() && on_page < PAGE {
                let text = candidates.text(candidates.all[idx + on_page]);
                let label = words!("{}{text}", on_page + 1);
                let cells = self.font.text_cells(&label) + 1; // with the blank after it
                if on_page > 0 && used + cells > room {
                    break;
                }
                used += cells;
                on_page += 1;
            }
            let step = on_page.max(1);
            idx += step;
            if idx < candidates.len() {
                let _ = self.page_starts.push(to_u8(idx));
            }
        }
    }

    fn current_page_slice(&self) -> &[Candidate] {
        let all = &self.candidates.second().all;
        let start = |page: usize| self.page_starts.get(page).map(|&start| usize::from(start));
        let end = start(self.current_page + 1).unwrap_or(all.len());
        all.get(start(self.current_page).unwrap_or(0)..end).unwrap_or_default()
    }

    /// Returns the live status-bar view when composing (`None` when idle).
    pub fn bar_view(&self) -> Option<ImeBarView<'_>> {
        if !self.is_composing() {
            return None;
        }
        let slice = self.current_page_slice();
        let highlighted = self.page_cursor.min(slice.len().saturating_sub(1));
        Some(ImeBarView {
            preedit_display: self.format_preedit_display(),
            candidates: slice.iter().map(|it| self.candidates.second().text(*it)).collect(),
            highlighted: (!self.method.is_japanese() || self.choosing).then_some(highlighted),
            numbered: self.method != InputMethod::Zhuyin || self.choosing,
            has_prev_page: self.current_page > 0,
            has_next_page: self.current_page + 1 < self.page_starts.len(),
        })
    }

    /// Whether the user chose a word for that before.
    fn has_user_word(&self, key: &str) -> bool {
        self.userdb.lookup(&user_key(self.method.is_traditional(), key)).next().is_some()
    }

    /// Rebuilds the ranked candidate list for the current `preedit`.
    fn refresh_candidates(&mut self) {
        self.current_page = 0;
        self.page_cursor = 0;
        self.candidates.both().1.clear();
        match self.method {
            _ if self.preedit.is_empty() => {}
            InputMethod::Japanese | InputMethod::JapaneseKana => self.japanese_candidates(),
            InputMethod::Wubi | InputMethod::Cangjie => self.code_candidates(),
            _ => self.chinese_candidates(),
        }
        self.compute_pages();
    }

    fn chinese_candidates(&mut self) {
        let typed = self.syllables();
        let count = typed.all.len();
        let norm = typed.key(0..count);
        if norm.is_empty() {
            return;
        }
        let total_len = self.preedit.len();
        let mut words = Chinese {
            dict: &mut self.dict,
            userdb: &self.userdb,
            is_traditional: self.method.is_traditional(),
        };
        let (_, cands) = self.candidates.both();

        // 1. User-learned exact matches (highest priority!)
        words.user_words(&norm, usize::MAX, &mut |word| cands.push(word, total_len, kana::EDGE));

        // 2. Exact full-pinyin dictionary matches
        words.lookup(FULL, &norm, 48, &mut |word| cands.push(word, total_len, kana::EDGE));

        // 3. Greedy multi-syllable sentence composition (for multi-word input not in dict)
        if count >= 2 && cands.len() == 0 {
            let mut sentence = Line::new();
            let mut i = 0usize;
            while i < count {
                let found = (1..=(count - i).min(6)).rev().find_map(|span| {
                    words.best_word_for_key(&typed.key(i..i + span)).map(|word| (span, word))
                });
                let Some((span, word)) = found else {
                    sentence.clear();
                    break;
                };
                let _ = sentence.push_str(&word);
                i += span;
            }
            if !sentence.is_empty() {
                cands.push(&sentence, total_len, kana::EDGE);
            }
        }

        // 4. Initial abbreviation (简拼) exact matches (e.g. "zw" -> "中文", "nh" -> "你好")
        if let Some(initials) = typed.initials.as_ref().filter(|initials| initials.len() <= 5) {
            words.lookup(INITIALS, initials, 12, &mut |word| {
                cands.push(word, total_len, kana::EDGE);
            });
        }

        // 5. Prefix-phrase candidates for partial selection (e.g. pick "我是" from "woshizhongguoren")
        for span in (1..count.min(6)).rev() {
            let end = typed.all[span - 1].0;
            let key = typed.key(0..span);
            words.user_words(&key, 2, &mut |word| cands.push(word, end, kana::EDGE));
            let limit = if span == 1 { 12 } else { 4 };
            words.lookup(FULL, &key, limit, &mut |word| cands.push(word, end, kana::EDGE));
        }

        // 6. Prefix completion in full table (e.g. "zhongg" -> "中国", "中共")
        if cands.len() < 10 {
            for word in words.lookup_prefix(&typed.prefix).words() {
                cands.push(word, total_len, kana::EDGE);
                if cands.len() >= 25 {
                    break;
                }
            }
        }
    }

    fn japanese_candidates(&mut self) {
        let reading = kana::Reading::new(&self.preedit);
        let kana = reading.kana.as_slice();
        if kana.is_empty() {
            return;
        }
        let (lattice, cands) = self.candidates.both();
        let (dict, userdb) = (&mut self.dict, &self.userdb);
        let push_chosen = |cands: &mut Candidates, len: usize, most, class| {
            let words = userdb.lookup(&kana[..len].iter().collect::<Line>());
            words
                .take(most)
                .for_each(|entry| cands.push(entry.word(), reading.ends[len - 1], class));
        };

        // 1. All of it: what was chosen before, the best sentence, words, and as it is
        let all = kana.len();
        let total_len = reading.ends[all - 1];
        let sentence = lattice.convert(dict, kana, self.committed_class, userdb);
        push_chosen(cands, all, usize::MAX, sentence.class);
        cands.push(&sentence.text, total_len, sentence.class);
        cands.push_some(MAX_CANDIDATES / 2, |cands| {
            kana::words(dict, kana, &mut |word, class| cands.push(word, total_len, class));
        });
        cands.push(&kana.iter().collect::<Line>(), total_len, sentence.class);
        cands.push(&kana::katakana(kana), total_len, sentence.class);

        // 2. Longer words that start like that
        if all >= 2 {
            kana::completions(dict, kana, &mut |word, class| cands.push(word, total_len, class));
        }

        // 3. The start of it, first the first word of the sentence
        let first = sentence.first;
        let others =
            (1..all.min(12)).rev().filter(|&len| len != first && lattice.may_start_with(len));
        for len in core::iter::once(first).filter(|&len| len < all).chain(others) {
            let end = reading.ends[len - 1];
            push_chosen(cands, len, 2, sentence.class);
            cands.push_some(if len == first { 16 } else { 4 }, |cands| {
                kana::words(dict, &kana[..len], &mut |word, class| cands.push(word, end, class));
            });
        }
    }

    /// What a candidate is recorded under in the `UserDb`: Pinyin or Hiragana.
    fn key_of(&self, candidate: Candidate) -> Line {
        let is_in = |end: usize| end <= usize::from(candidate.consumed);
        if self.method.is_japanese() {
            let reading = kana::Reading::new(&self.preedit);
            let len = reading.ends.partition_point(|&end| is_in(end));
            return reading.kana[..len].iter().collect();
        }
        let typed = self.syllables();
        typed.key(0..typed.all.partition_point(|(end, _)| is_in(*end)))
    }

    /// Everything as it was typed.
    fn commit_typed(&mut self) -> ImeAction {
        let mut typed = core::mem::take(&mut self.committed_prefix);
        let rest = match self.method {
            InputMethod::Japanese => kana::finished(&self.preedit),
            _ => self.preedit.clone(),
        };
        let _ = typed.push_str(&rest);
        self.clear();
        ImeAction::Commit(typed)
    }

    /// The highlighted candidate, or what was typed if there is none.
    fn commit_highlighted(&mut self) -> ImeAction {
        if self.candidates.second().len() == 0 {
            self.commit_typed()
        } else {
            self.commit_candidate_at_page_slot(self.page_cursor)
        }
    }

    fn record(&mut self, key: &str, word: &str) {
        self.userdb.record(&user_key(self.method.is_traditional(), key), word);
    }

    fn commit_candidate_at_page_slot(&mut self, slot: usize) -> ImeAction {
        let Some(&chosen) = self.current_page_slice().get(slot) else {
            return ImeAction::Consumed;
        };
        let text: Line = cut(self.candidates.second().text(chosen));
        let key = self.key_of(chosen);
        let consumed = usize::from(chosen.consumed);
        // Japanese sentences that were right at once would fill it in no time.
        let is_news = !self.method.is_japanese() || self.current_page > 0 || slot > 0;
        // Those who type codes know which one a word is.
        if !self.method.has_codes() && (is_news || self.has_user_word(&key)) {
            self.record(&key, &text);
        }

        if consumed >= self.preedit.len() {
            let mut full_word = core::mem::take(&mut self.committed_prefix);
            let _ = full_word.push_str(&text);
            let mut full_key = core::mem::take(&mut self.committed_key);
            let _ = full_key.push_str(&key);
            // Also learn the complete multi-segment phrase in UserDb!
            if full_key != key {
                self.record(&full_key, &full_word);
            }
            self.clear();
            ImeAction::Commit(full_word)
        } else {
            let _ = self.committed_prefix.push_str(&text);
            let _ = self.committed_key.push_str(&key);
            self.committed_class = chosen.class;
            self.choosing = true;
            self.preedit = cut(self.preedit[consumed..].trim_start_matches('\''));
            self.refresh_candidates();
            ImeAction::Consumed
        }
    }

    fn map_punctuation(&mut self, c: char) -> Option<&'static str> {
        if self.method == InputMethod::JapaneseKana {
            return kana::mark_of(c);
        }
        if self.method == InputMethod::Japanese {
            return Some(match c {
                ',' => "、",
                '.' => "。",
                '?' => "？",
                '!' => "！",
                ':' => "：",
                '(' => "（",
                ')' => "）",
                '[' => "「",
                ']' => "」",
                '{' => "『",
                '}' => "』",
                '/' => "・",
                '~' => "〜",
                '-' => "ー",
                _ => return None,
            });
        }
        let is_traditional = self.method.is_traditional();
        let mapped = match c {
            // The keys without `Shift` are symbols.
            '<' if self.method == InputMethod::Zhuyin => "，",
            '>' if self.method == InputMethod::Zhuyin => "。",
            '[' if is_traditional => "「",
            ']' if is_traditional => "」",
            '{' if is_traditional => "『",
            '}' if is_traditional => "』",
            ',' => "，",
            '.' => "。",
            '?' => "？",
            '!' => "！",
            ':' => "：",
            ';' => "；",
            '(' => "（",
            ')' => "）",
            '[' => "【",
            ']' => "】",
            '<' => "《",
            '>' => "》",
            '\\' => "、",
            '^' => "……",
            '_' => "——",
            '"' => {
                self.open_quotes[0] = !self.open_quotes[0];
                match (is_traditional, self.open_quotes[0]) {
                    (false, true) => "“",
                    (false, false) => "”",
                    (true, true) => "「",
                    (true, false) => "」",
                }
            }
            '\'' => {
                self.open_quotes[1] = !self.open_quotes[1];
                match (is_traditional, self.open_quotes[1]) {
                    (false, true) => "‘",
                    (false, false) => "’",
                    (true, true) => "『",
                    (true, false) => "』",
                }
            }
            _ => return None,
        };
        Some(mapped)
    }

    /// Handles a key event in Terminal mode.
    pub fn handle_key(&mut self, key: Key) -> ImeAction {
        // macOS keeps `Ctrl+Space` from the emulator. Programs get nothing for the other one anyway.
        if matches!(key, Key::Ctrl(' ' | '`')) && !self.methods.is_empty() {
            let was_enabled = self.enabled;
            let action =
                if self.is_composing() { self.commit_typed() } else { ImeAction::Consumed };
            self.next_method();
            let is_stuck = !was_enabled && !self.enabled;
            return if is_stuck { ImeAction::NoDictionary } else { action };
        }
        if !self.enabled {
            return ImeAction::PassThrough;
        }
        let is_composing = self.is_composing();
        if let Key::Char(c) = key
            && let Some(action) = self.type_char(c)
        {
            return action;
        }
        if is_composing {
            return self.handle_composing_key(key);
        }
        if let Key::Char(c) = key
            && let Some(mark) = self.map_punctuation(c)
        {
            return ImeAction::Commit(cut(mark));
        }
        ImeAction::PassThrough
    }

    /// Takes the character if it is part of what is written, and does not choose from it.
    fn type_char(&mut self, c: char) -> Option<ImeAction> {
        let is_composing = self.is_composing();
        let is_full = self.preedit.chars().count() >= MAX_PREEDIT;
        match self.method {
            InputMethod::Pinyin | InputMethod::PinyinHant => {
                if !(c.is_ascii_lowercase() || c == '\'' && is_composing) {
                    return None;
                }
                if !is_full {
                    let _ = self.preedit.push(c);
                }
            }
            InputMethod::Wubi | InputMethod::Cangjie => return self.type_code(c),
            InputMethod::Shuangpin(scheme) => {
                if !scheme.has_key(&self.preedit, c) {
                    return None;
                }
                if !is_full {
                    let _ = self.preedit.push(c);
                }
            }
            InputMethod::Zhuyin => {
                if self.choosing && matches!(c, '1'..='5') {
                    return None;
                }
                let last = zhuyin::syllables(&self.preedit).pop();
                let symbol = if c == ' ' {
                    // It ends a syllable, and only chooses after that.
                    let is_open = last.is_some_and(|last| !last.has_tone && last.is_whole());
                    let is_initials = self.syllables().initials.is_some();
                    (is_open && !is_initials && !self.choosing).then_some(zhuyin::FIRST_TONE)?
                } else {
                    zhuyin::symbol(c)?
                };
                if zhuyin::is_tone(symbol) {
                    let last = last.filter(|_| is_composing)?;
                    if !last.has_tone {
                        let _ = self.preedit.push(symbol);
                    }
                } else if !is_full {
                    let _ = self.preedit.push(symbol);
                }
            }
            InputMethod::Japanese | InputMethod::JapaneseKana => return self.type_japanese(c),
        }
        self.choosing = false;
        self.refresh_candidates();
        Some(ImeAction::Consumed)
    }

    /// Marks are a part of the sentence, too, once there is one.
    fn type_japanese(&mut self, c: char) -> Option<ImeAction> {
        let (is_composing, is_by_kana) =
            (self.is_composing(), self.method == InputMethod::JapaneseKana);
        if is_by_kana && self.choosing && matches!(c, '1'..='5') {
            return None;
        }
        let is_letter = match self.method {
            InputMethod::JapaneseKana => kana::is_key(c),
            _ => c.is_ascii_lowercase() || c == '\'' && is_composing,
        };
        let mark = if is_letter || !is_composing { None } else { self.map_punctuation(c) };
        if !is_letter && mark.is_none() {
            return None;
        }
        if self.choosing {
            // What was chosen is done.
            let mut text = Line::new();
            while self.is_composing() {
                if let ImeAction::Commit(done) = self.commit_highlighted() {
                    text = done;
                }
            }
            if let Some(mark) = mark {
                let _ = text.push_str(mark);
            } else if c != '\'' || is_by_kana {
                self.type_japanese(c);
            }
            return Some(ImeAction::Commit(text));
        }
        let is_full = self.preedit.chars().count() >= MAX_PREEDIT;
        if is_by_kana && kana::is_mark(c) {
            // It changes the last one, if there is one.
            kana::type_kana(&mut self.preedit, c);
        } else if is_full {
            // A letter could only make it longer, or a syllable of the letters before it.
        } else if let Some(mark) = mark {
            self.preedit = words!("{}{mark}", kana::finished(&self.preedit));
        } else if is_by_kana {
            kana::type_kana(&mut self.preedit, c);
        } else {
            kana::type_letter(&mut self.preedit, c);
        }
        self.refresh_candidates();
        Some(ImeAction::Consumed)
    }

    fn handle_composing_key(&mut self, key: Key) -> ImeAction {
        let is_japanese = self.method.is_japanese();
        if self.method.has_codes()
            && let Key::Char(c) = key
            && let Some(done) = self.finish_code(c)
        {
            return done;
        }
        match key {
            // Back from the candidates.
            Key::Backspace | Key::Esc if is_japanese && self.choosing => {
                self.choosing = false;
                self.current_page = 0;
                self.page_cursor = 0;
            }
            Key::Backspace => {
                self.choosing = false;
                self.preedit.pop();
                if self.preedit.is_empty() {
                    self.clear();
                }
                self.refresh_candidates();
            }
            Key::Esc => self.clear(),
            Key::Enter if self.method == InputMethod::Zhuyin || self.choosing && is_japanese => {
                return self.commit_highlighted();
            }
            Key::Enter => return self.commit_typed(),
            Key::Char(' ') if is_japanese && self.candidates.second().len() > 0 => {
                if core::mem::replace(&mut self.choosing, true) && !self.step_right() {
                    self.current_page = 0;
                    self.page_cursor = 0;
                }
            }
            Key::Char(' ') => return self.commit_highlighted(),
            Key::Char(d @ '1'..='5') => {
                return self.commit_candidate_at_page_slot((d as u8 - b'1') as usize);
            }
            // The first one only goes to the candidates, where the first is the one to start with.
            Key::Down | Key::PageDown | Key::Up | Key::PageUp | Key::Left | Key::Right
                if is_japanese && !self.choosing =>
            {
                self.choosing = self.candidates.second().len() > 0;
            }
            Key::Char('=' | '.') | Key::Down | Key::PageDown => {
                self.choosing = true;
                if self.current_page + 1 < self.page_starts.len() {
                    self.current_page += 1;
                    self.page_cursor = 0;
                }
            }
            Key::Char('-' | ',') | Key::Up | Key::PageUp => {
                self.choosing = true;
                if self.current_page > 0 {
                    self.current_page -= 1;
                    self.page_cursor = 0;
                }
            }
            Key::Right => {
                self.choosing = true;
                self.step_right();
            }
            Key::Left => {
                self.choosing = true;
                if self.page_cursor > 0 {
                    self.page_cursor -= 1;
                } else if self.current_page > 0 {
                    self.current_page -= 1;
                    let page_len = self.current_page_slice().len();
                    self.page_cursor = page_len.saturating_sub(1);
                }
            }
            _ => {}
        }
        ImeAction::Consumed
    }

    /// Returns whether there was another candidate.
    fn step_right(&mut self) -> bool {
        if self.page_cursor + 1 < self.current_page_slice().len() {
            self.page_cursor += 1;
        } else if self.current_page + 1 < self.page_starts.len() {
            self.current_page += 1;
            self.page_cursor = 0;
        } else {
            return false;
        }
        true
    }
}
