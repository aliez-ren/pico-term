//! Wubi (五笔) and Cangjie (倉頡): each word has a code of some letters, by the shape of its characters. They are
//! typed without looking, so the same keys always write the same.

use crate::fixed::{Line, cut};

use super::dict::{CODES, DictSource, Script};
use super::{Ime, ImeAction, InputMethod, kana};

/// The part of a character that a letter stands for in Cangjie.
pub const fn cangjie_part(letter: char) -> &'static str {
    match letter {
        'a' => "日",
        'b' => "月",
        'c' => "金",
        'd' => "木",
        'e' => "水",
        'f' => "火",
        'g' => "土",
        'h' => "竹",
        'i' => "戈",
        'j' => "十",
        'k' => "大",
        'l' => "中",
        'm' => "一",
        'n' => "弓",
        'o' => "人",
        'p' => "心",
        'q' => "手",
        'r' => "口",
        's' => "尸",
        't' => "廿",
        'u' => "山",
        'v' => "女",
        'w' => "田",
        'x' => "難",
        'y' => "卜",
        _ => "",
    }
}

impl<S: DictSource> Ime<S> {
    /// The dictionary has them in their order, also for the beginning of a code.
    pub(super) fn code_candidates(&mut self) {
        let len = self.preedit.len();
        let ((), cands) = self.candidates.both();
        let found = &mut |word: &str, _| cands.push(word, len, kana::EDGE);
        self.dict.lookup(CODES, &self.preedit, Script::Simplified, usize::MAX, found);
    }

    /// Takes a letter of a code.
    pub(super) fn type_code(&mut self, c: char) -> Option<ImeAction> {
        if !c.is_ascii_lowercase() || c == 'z' {
            return None;
        }
        let is_wubi = self.method == InputMethod::Wubi;
        let most = if is_wubi { 4 } else { 5 };
        let mut done = ImeAction::Consumed;
        if self.preedit.len() >= most {
            if !is_wubi {
                return Some(done);
            }
            // The next one begins.
            done = self.commit_code();
        }
        let _ = self.preedit.push(c);
        self.choosing = false;
        self.refresh_candidates();
        // Nothing else has that code, and no longer one follows.
        if is_wubi && self.preedit.len() == most && self.candidates.second().len() == 1 {
            done = self.commit_highlighted();
        }
        Some(done)
    }

    /// What the character does that is no letter of a code, if it ends that.
    pub(super) fn finish_code(&mut self, c: char) -> Option<ImeAction> {
        if c == ' ' {
            return Some(self.commit_code());
        }
        let mark = self.map_punctuation(c)?;
        let mut text = Line::new();
        if let ImeAction::Commit(word) = self.commit_code() {
            text = word;
        }
        let _ = text.push_str(mark);
        Some(ImeAction::Commit(cut(&text)))
    }

    /// The highlighted word, or nothing if there is none with that code.
    fn commit_code(&mut self) -> ImeAction {
        if self.candidates.second().len() > 0 {
            return self.commit_highlighted();
        }
        self.clear();
        ImeAction::Consumed
    }
}
