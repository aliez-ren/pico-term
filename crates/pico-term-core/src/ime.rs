//! The input methods: Chinese by Pinyin (Simplified or Traditional) or Zhuyin, and Japanese by Latin
//! letters.
//!
//! - Dictionaries in the firmware ([`table`]) for all of them. The full Chinese one of Rime `rime-ice`,
//!   a `PRDB` file of the SD card in a cache in the PSRAM, takes the place of the one for Chinese
//! - Chinese by syllables, their beginning, or initials (简拼), and sentences of several words. All
//!   methods for it share the Simplified dictionary, see [`hant`] and [`zhuyin`]
//! - Japanese sentences ([`kana`])
//! - Words that were chosen before come first (`PRUD` file)
//! - Punctuation (`，。？！：；（）“”‘’《》、……——`)
//! - Pages of candidates that fit into the status bar

pub(crate) mod dict;
pub mod hant;
pub mod kana;
mod pinyin;
pub mod table;
#[cfg(feature = "selftest")]
pub mod tests;
mod userdb;
pub mod zhuyin;

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::{format, vec};
use core::ops::Range;

use crate::font::FontSize;
use crate::i18n::{Language, Text};
use crate::key::Key;

use dict::sort_by_weight;

pub use dict::{DictSource, PrdbDict, PsramCachedDict, SliceDictSource};
pub use pinyin::segment_pinyin;
pub use userdb::{UserDb, UserDbEntry};

/// One candidate item shown in the 8px status bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImeCandidate {
    pub text: String,
    /// Number of leading bytes of `preedit` consumed if this candidate is picked.
    pub consumed_bytes: usize,
    /// What it is recorded under in the `UserDb`: Pinyin or Hiragana.
    pub key: String,
    /// What the next word has to go with, in Japanese.
    class: u8,
}

/// View snapshot rendered inside the shared 320x8 bottom status bar when composing.
pub struct ImeBarView<'a> {
    pub preedit_display: String,
    pub candidates: &'a [ImeCandidate],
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
    Commit(String),
}

/// What the letters stand for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InputMethod {
    /// Simplified Chinese.
    #[default]
    Pinyin,
    /// Traditional Chinese.
    PinyinHant,
    /// Traditional Chinese.
    Zhuyin,
    Japanese,
}

impl InputMethod {
    /// What the configuration calls it.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Pinyin => "pinyin",
            Self::PinyinHant => "pinyin-hant",
            Self::Zhuyin => "zhuyin",
            Self::Japanese => "japanese",
        }
    }

    pub const ALL: [Self; 4] = [Self::Pinyin, Self::PinyinHant, Self::Zhuyin, Self::Japanese];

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
            Self::Zhuyin => "注音",
            Self::Japanese => "日本語（ローマ字）",
        })
    }

    /// For the status bar.
    #[must_use]
    pub const fn mark(self) -> &'static str {
        match self {
            Self::Pinyin => "简",
            Self::PinyinHant => "繁",
            Self::Zhuyin => "注",
            Self::Japanese => "あ",
        }
    }

    const fn is_traditional(self) -> bool {
        matches!(self, Self::PinyinHant | Self::Zhuyin)
    }
}

/// Characters that can be typed before something is chosen.
const MAX_PREEDIT: usize = 32;

/// Stateful `#![no_std]` IME engine.
pub struct Ime<S: DictSource> {
    /// The full Chinese dictionary, if there is one on the SD card.
    dict: Option<PrdbDict<S>>,
    userdb: UserDb,
    /// Those that `Ctrl+Space` goes through.
    methods: Vec<InputMethod>,
    enabled: bool,
    method: InputMethod,
    /// Text already chosen for earlier segments of a multi-segment sentence.
    committed_prefix: String,
    /// The keys of that text.
    committed_key: String,
    /// What the next word has to go with, in Japanese.
    committed_class: u8,
    /// What is being typed: Pinyin (`a-z` and `'`), Zhuyin, or Hiragana with letters at the end.
    preedit: String,
    /// All ranked candidates for current `preedit`.
    candidates: Vec<ImeCandidate>,
    /// Whether the user went on from typing to the candidates. In Zhuyin and Japanese, some keys do
    /// something else then.
    choosing: bool,
    /// Start index of each pixel-fitted page in `candidates`.
    page_starts: Vec<usize>,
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
    all: Vec<(usize, String)>,
    /// If these may be the initials of a word.
    initials: Option<String>,
    /// How the Pinyin of a longer word would start.
    prefix: String,
}

impl Syllables {
    /// The Pinyin of the syllables in the range.
    fn key(&self, range: Range<usize>) -> String {
        self.all[range].iter().map(|(_, pinyin)| pinyin.as_str()).collect()
    }
}

/// Adds it, unless the same is there already.
fn push_unique(out: &mut Vec<ImeCandidate>, candidate: ImeCandidate) {
    if !out.iter().any(|c| c.text == candidate.text && c.consumed_bytes == candidate.consumed_bytes)
    {
        out.push(candidate);
    }
}

/// Words with their weight, as `PrdbDict` has them.
fn weighed(words: table::Words, max_out: usize) -> impl Iterator<Item = (String, u16)> {
    words.take(max_out).map(|word| (table::decoded(word.text), u16::from(u8::MAX - word.cost)))
}

impl<S: DictSource> Ime<S> {
    /// Without `dict`, Chinese words come from the firmware.
    #[must_use]
    pub fn new(dict: Option<PrdbDict<S>>, userdb: UserDb) -> Self {
        Self {
            dict,
            userdb,
            methods: vec![InputMethod::default()],
            enabled: false,
            method: InputMethod::default(),
            committed_prefix: String::new(),
            committed_key: String::new(),
            committed_class: kana::EDGE,
            preedit: String::new(),
            candidates: Vec::new(),
            choosing: false,
            page_starts: vec![0],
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
    pub fn set_methods(&mut self, methods: Vec<InputMethod>) {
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

    /// Turns on the first one, then each of the others, and then none.
    fn next_method(&mut self) {
        let next = if self.enabled {
            self.methods.iter().skip_while(|&&method| method != self.method).nth(1)
        } else {
            self.methods.first()
        };
        self.enabled = next.is_some();
        self.method = next.copied().unwrap_or(self.method);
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
        self.candidates.clear();
        self.choosing = false;
        self.page_starts.clear();
        self.page_starts.push(0);
        self.current_page = 0;
        self.page_cursor = 0;
    }

    fn lookup_full(&mut self, key: &str, max_out: usize) -> Vec<(String, u16)> {
        match &mut self.dict {
            Some(dict) => dict.lookup_full(key, max_out),
            None => weighed(table::ZH.find(key.as_bytes()), max_out).collect(),
        }
    }

    fn lookup_abbr(&mut self, key: &str, max_out: usize) -> Vec<(String, u16)> {
        match &mut self.dict {
            Some(dict) => dict.lookup_abbr(key, max_out),
            None => weighed(table::ZH_ABBR.find(key.as_bytes()), max_out).collect(),
        }
    }

    fn lookup_prefix(
        &mut self,
        prefix: &str,
        max_keys: usize,
        max_per_key: usize,
    ) -> Vec<(String, u16)> {
        if let Some(dict) = &mut self.dict {
            return dict.lookup_prefix(prefix, max_keys, max_per_key);
        }
        let mut out: Vec<_> = table::ZH
            .starting_with(prefix.as_bytes())
            .filter(|(key, _)| key.len() > prefix.len())
            .take(max_keys)
            .flat_map(|(_, words)| weighed(words, max_per_key))
            .collect();
        sort_by_weight(&mut out);
        out
    }

    /// Splits the `preedit`, if it is Chinese.
    fn syllables(&self) -> Syllables {
        if self.method == InputMethod::Zhuyin {
            let typed = zhuyin::syllables(&self.preedit);
            let is_initials = typed.len() >= 2 && typed.iter().all(zhuyin::Syllable::is_initial);
            let initials =
                || typed.iter().filter_map(|syllable| syllable.initial().chars().next()).collect();
            let mut prefix: String = typed.iter().map(zhuyin::Syllable::pinyin).collect();
            if let Some(last) = typed.last().filter(|last| last.is_initial()) {
                prefix.truncate(prefix.len() - last.pinyin().len() + last.initial().len());
            }
            return Syllables {
                all: typed.iter().map(|syllable| (syllable.end, syllable.pinyin())).collect(),
                initials: is_initials.then(initials),
                prefix,
            };
        }
        let letters: String = self.preedit.chars().filter(char::is_ascii_lowercase).collect();
        Syllables {
            all: segment_pinyin(&self.preedit)
                .into_iter()
                .map(|(start, end)| (end, self.preedit[start..end].to_string()))
                .collect(),
            initials: Some(letters.clone()).filter(|letters| letters.len() >= 2),
            prefix: letters,
        }
    }

    /// Formats `committed_prefix + segmented preedit` (e.g. `"zhong'wen"`),
    /// trimmed from the left so that the candidates keep most of the status bar.
    fn format_preedit_display(&self) -> String {
        let max_cells = usize::from(self.font.cols()) * 3 / 10;
        let mut out = self.committed_prefix.clone();
        match self.method {
            InputMethod::Pinyin | InputMethod::PinyinHant => {
                for (i, (s, e)) in segment_pinyin(&self.preedit).into_iter().enumerate() {
                    if i > 0 {
                        out.push('\'');
                    }
                    out.push_str(&self.preedit[s..e]);
                }
            }
            InputMethod::Japanese if self.preedit.ends_with("nn") => {
                out += &kana::finished(&self.preedit);
            }
            InputMethod::Zhuyin | InputMethod::Japanese => out += &self.preedit,
        }
        if self.font.text_cells(&out) <= max_cells {
            return out;
        }
        let chars: Vec<char> = out.chars().collect();
        let mut start = 0usize;
        while start + 1 < chars.len() {
            let tail: String = chars[start..].iter().collect();
            if self.font.text_cells(&tail) <= max_cells - 2 {
                return format!("..{tail}");
            }
            start += 1;
        }
        out
    }

    /// Computes the pages of up to 5 candidates that fit in the status bar.
    fn compute_pages(&mut self) {
        self.page_starts.clear();
        self.page_starts.push(0);
        if self.candidates.is_empty() {
            return;
        }

        // Around the candidates are a margin, the preedit, a bar between two blanks, two arrows and
        // a margin. `StripRenderer::draw_ime_status_bar` draws it like that.
        let around = self.font.text_cells(&self.format_preedit_display()) + 7;
        let room = usize::from(self.font.cols()).saturating_sub(around);

        let mut idx = 0usize;
        while idx < self.candidates.len() {
            let mut used = 0usize;
            let mut on_page = 0usize;
            while idx + on_page < self.candidates.len() && on_page < 5 {
                let label = format!("{}{}", on_page + 1, self.candidates[idx + on_page].text);
                let cells = self.font.text_cells(&label) + 1; // with the blank after it
                if on_page > 0 && used + cells > room {
                    break;
                }
                used += cells;
                on_page += 1;
            }
            let step = on_page.max(1);
            idx += step;
            if idx < self.candidates.len() {
                self.page_starts.push(idx);
            }
        }
    }

    fn current_page_slice(&self) -> &[ImeCandidate] {
        let start = *self.page_starts.get(self.current_page).unwrap_or(&0);
        let end = *self.page_starts.get(self.current_page + 1).unwrap_or(&self.candidates.len());
        &self.candidates[start.min(self.candidates.len())..end.min(self.candidates.len())]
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
            candidates: slice,
            highlighted: (self.method != InputMethod::Japanese || self.choosing)
                .then_some(highlighted),
            numbered: self.method != InputMethod::Zhuyin || self.choosing,
            has_prev_page: self.current_page > 0,
            has_next_page: self.current_page + 1 < self.page_starts.len(),
        })
    }

    /// Chosen words are Traditional or Simplified, and only come back as such.
    fn user_key(&self, key: &str) -> String {
        if self.method.is_traditional() { format!("+{key}") } else { key.to_string() }
    }

    fn user_words(&self, key: &str, max_out: usize) -> Vec<String> {
        self.userdb
            .lookup(&self.user_key(key))
            .into_iter()
            .take(max_out)
            .map(|e| e.word.clone())
            .collect()
    }

    /// The word from the dictionary as the input method writes it, maybe in several ways.
    fn forms(&self, word: String) -> Vec<String> {
        if self.method.is_traditional() { hant::forms(&word) } else { vec![word] }
    }

    fn best_word_for_key(&mut self, key: &str) -> Option<String> {
        if let Some(word) = self.user_words(key, 1).pop() {
            return Some(word);
        }
        let (word, _) = self.lookup_full(key, 1).pop()?;
        self.forms(word).into_iter().next()
    }

    /// Rebuilds the ranked candidate list for the current `preedit`.
    fn refresh_candidates(&mut self) {
        self.current_page = 0;
        self.page_cursor = 0;
        self.candidates = match self.method {
            _ if self.preedit.is_empty() => Vec::new(),
            InputMethod::Japanese => self.japanese_candidates(),
            _ => self.chinese_candidates(),
        };
        self.compute_pages();
    }

    fn chinese_candidates(&mut self) -> Vec<ImeCandidate> {
        let typed = self.syllables();
        let count = typed.all.len();
        let norm = typed.key(0..count);
        if norm.is_empty() {
            return Vec::new();
        }
        let total_len = self.preedit.len();
        let mut cands = Vec::new();
        let candidate = |text: String, consumed_bytes: usize, key: &str| ImeCandidate {
            text,
            consumed_bytes,
            key: key.to_string(),
            class: kana::EDGE,
        };

        // 1. User-learned exact matches (highest priority!)
        for w in self.user_words(&norm, usize::MAX) {
            push_unique(&mut cands, candidate(w, total_len, &norm));
        }

        // 2. Exact full-pinyin dictionary matches
        for (w, _) in self.lookup_full(&norm, 48) {
            for w in self.forms(w) {
                push_unique(&mut cands, candidate(w, total_len, &norm));
            }
        }

        // 3. Greedy multi-syllable sentence composition (for multi-word input not in dict)
        if count >= 2 && cands.is_empty() {
            let mut sentence = String::new();
            let mut i = 0usize;
            while i < count {
                let found = (1..=(count - i).min(6)).rev().find_map(|span| {
                    self.best_word_for_key(&typed.key(i..i + span)).map(|word| (span, word))
                });
                let Some((span, word)) = found else {
                    sentence.clear();
                    break;
                };
                sentence.push_str(&word);
                i += span;
            }
            if !sentence.is_empty() {
                push_unique(&mut cands, candidate(sentence, total_len, &norm));
            }
        }

        // 4. Initial abbreviation (简拼) exact matches (e.g. "zw" -> "中文", "nh" -> "你好")
        if let Some(initials) = typed.initials.as_ref().filter(|initials| initials.len() <= 5) {
            for (w, _) in self.lookup_abbr(initials, 12) {
                for w in self.forms(w) {
                    push_unique(&mut cands, candidate(w, total_len, &norm));
                }
            }
        }

        // 5. Prefix-phrase candidates for partial selection (e.g. pick "我是" from "woshizhongguoren")
        for span in (1..count.min(6)).rev() {
            let end_byte = typed.all[span - 1].0;
            let k = typed.key(0..span);
            for w in self.user_words(&k, 2) {
                push_unique(&mut cands, candidate(w, end_byte, &k));
            }
            let limit = if span == 1 { 12 } else { 4 };
            for (w, _) in self.lookup_full(&k, limit) {
                for w in self.forms(w) {
                    push_unique(&mut cands, candidate(w, end_byte, &k));
                }
            }
        }

        // 6. Prefix completion in full table (e.g. "zhongg" -> "中国", "中共")
        if cands.len() < 10 {
            for (w, _) in self.lookup_prefix(&typed.prefix, 8, 3) {
                for w in self.forms(w) {
                    push_unique(&mut cands, candidate(w, total_len, &norm));
                }
                if cands.len() >= 25 {
                    break;
                }
            }
        }
        cands
    }

    fn japanese_candidates(&self) -> Vec<ImeCandidate> {
        let reading = kana::Reading::new(&self.preedit);
        let kana = reading.kana.as_slice();
        if kana.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut push = |(text, class): (String, u8), len: usize| {
            let key = kana[..len].iter().collect();
            push_unique(
                &mut out,
                ImeCandidate { text, consumed_bytes: reading.ends[len - 1], key, class },
            );
        };

        // 1. All of it: what was chosen before, the best sentence, words, and as it is
        let all = kana.len();
        let sentence = kana::convert(kana, self.committed_class, &self.userdb);
        for word in self.user_words(&kana.iter().collect::<String>(), usize::MAX) {
            push((word, sentence.class), all);
        }
        push((sentence.text, sentence.class), all);
        for word in kana::words(kana) {
            push(word, all);
        }
        push((kana.iter().collect(), sentence.class), all);
        push((kana::katakana(kana), sentence.class), all);

        // 2. Longer words that start like that
        if all >= 2 {
            for word in kana::completions(kana, 4) {
                push(word, all);
            }
        }

        // 3. The start of it, first the first word of the sentence
        let first = sentence.first;
        for len in core::iter::once(first).chain((1..all.min(12)).rev().filter(|&len| len != first))
        {
            if len >= all {
                continue;
            }
            for word in self.user_words(&kana[..len].iter().collect::<String>(), 2) {
                push((word, sentence.class), len);
            }
            let limit = if len == first { 16 } else { 4 };
            for word in kana::words(&kana[..len]).into_iter().take(limit) {
                push(word, len);
            }
        }
        out
    }

    /// Everything as it was typed.
    fn commit_typed(&mut self) -> ImeAction {
        let mut typed = core::mem::take(&mut self.committed_prefix);
        if self.method == InputMethod::Japanese {
            typed += &kana::finished(&self.preedit);
        } else {
            typed += &self.preedit;
        }
        self.clear();
        ImeAction::Commit(typed)
    }

    /// The highlighted candidate, or what was typed if there is none.
    fn commit_highlighted(&mut self) -> ImeAction {
        if self.candidates.is_empty() {
            self.commit_typed()
        } else {
            self.commit_candidate_at_page_slot(self.page_cursor)
        }
    }

    fn record(&mut self, key: &str, word: &str) {
        let key = self.user_key(key);
        self.userdb.record(&key, word);
    }

    fn commit_candidate_at_page_slot(&mut self, slot: usize) -> ImeAction {
        let Some(chosen) = self.current_page_slice().get(slot).cloned() else {
            return ImeAction::Consumed;
        };
        // Japanese sentences that were right at once would fill it in no time.
        let is_news = self.method != InputMethod::Japanese || self.current_page > 0 || slot > 0;
        if is_news || !self.user_words(&chosen.key, 1).is_empty() {
            self.record(&chosen.key, &chosen.text);
        }

        if chosen.consumed_bytes >= self.preedit.len() {
            let mut full_word = core::mem::take(&mut self.committed_prefix);
            full_word.push_str(&chosen.text);
            let mut full_key = core::mem::take(&mut self.committed_key);
            full_key.push_str(&chosen.key);
            // Also learn the complete multi-segment phrase in UserDb!
            if full_key != chosen.key {
                self.record(&full_key, &full_word);
            }
            self.clear();
            ImeAction::Commit(full_word)
        } else {
            self.committed_prefix.push_str(&chosen.text);
            self.committed_key.push_str(&chosen.key);
            self.committed_class = chosen.class;
            self.choosing = true;
            let rest = self.preedit[chosen.consumed_bytes..].trim_start_matches('\'').to_string();
            self.preedit = rest;
            self.refresh_candidates();
            ImeAction::Consumed
        }
    }

    fn map_punctuation(&mut self, c: char) -> Option<&'static str> {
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
            let action =
                if self.is_composing() { self.commit_typed() } else { ImeAction::Consumed };
            self.next_method();
            return action;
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
            return ImeAction::Commit(mark.to_string());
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
                    self.preedit.push(c);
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
                        self.preedit.push(symbol);
                    }
                } else if !is_full {
                    self.preedit.push(symbol);
                }
            }
            InputMethod::Japanese => {
                let is_letter = c.is_ascii_lowercase() || c == '\'' && is_composing;
                let mark = if is_letter || !is_composing { None } else { self.map_punctuation(c) };
                if !is_letter && mark.is_none() {
                    return None;
                }
                if self.choosing {
                    // What was chosen is done.
                    let mut text = String::new();
                    while self.is_composing() {
                        if let ImeAction::Commit(done) = self.commit_highlighted() {
                            text = done;
                        }
                    }
                    if let Some(mark) = mark {
                        text += mark;
                    } else if c != '\'' {
                        self.type_char(c);
                    }
                    return Some(ImeAction::Commit(text));
                }
                if is_full {
                    // A letter could only make it longer, or a syllable of the letters before it.
                } else if let Some(mark) = mark {
                    self.preedit = kana::finished(&self.preedit) + mark;
                } else {
                    kana::type_letter(&mut self.preedit, c);
                }
            }
        }
        self.choosing = false;
        self.refresh_candidates();
        Some(ImeAction::Consumed)
    }

    fn handle_composing_key(&mut self, key: Key) -> ImeAction {
        let is_japanese = self.method == InputMethod::Japanese;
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
            Key::Char(' ') if is_japanese && !self.candidates.is_empty() => {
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
                self.choosing = !self.candidates.is_empty();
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
