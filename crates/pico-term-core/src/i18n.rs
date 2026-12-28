//! The languages of the app. What it says is in [`text`](crate::text).

use alloc::borrow::Cow;
use alloc::string::String;
use core::fmt;
use core::sync::atomic::{AtomicU8, Ordering};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    En,
    ZhHans,
    ZhHant,
    Ja,
}

impl Language {
    /// What the configuration calls it.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::ZhHans => "zh-hans",
            Self::ZhHant => "zh-hant",
            Self::Ja => "ja",
        }
    }

    /// In the order of the texts in a [`Text`].
    pub const ALL: [Self; 4] = [Self::En, Self::ZhHans, Self::ZhHant, Self::Ja];

    #[must_use]
    pub const fn next(self) -> Self {
        Self::ALL[(self as usize + 1) % Self::ALL.len()]
    }

    #[must_use]
    pub const fn previous(self) -> Self {
        Self::ALL[(self as usize + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    /// What those who speak it call it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::ZhHans => "简体中文",
            Self::ZhHant => "繁體中文",
            Self::Ja => "日本語",
        }
    }
}

/// There is one screen, so all of the app has the same language.
static LANGUAGE: AtomicU8 = AtomicU8::new(Language::En as u8);

#[must_use]
pub fn language() -> Language {
    Language::ALL[usize::from(LANGUAGE.load(Ordering::Relaxed))]
}

/// Texts that were made before keep their language.
pub fn set_language(language: Language) {
    LANGUAGE.store(language as u8, Ordering::Relaxed);
}

/// Something to say, in each language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Text(pub(crate) [&'static str; Language::ALL.len()]);

impl Text {
    /// A name that is the same everywhere.
    #[must_use]
    pub const fn name(name: &'static str) -> Self {
        Self([name; Language::ALL.len()])
    }

    /// In the current language.
    #[must_use]
    pub fn get(self) -> &'static str {
        self.0[language() as usize]
    }
}

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.get())
    }
}

impl From<Text> for Cow<'_, str> {
    fn from(text: Text) -> Self {
        Self::Borrowed(text.get())
    }
}

impl From<Text> for String {
    fn from(text: Text) -> Self {
        Self::from(text.get())
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::font::{FontSize, has_glyph};
    use crate::text;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        languages_take_turns,
        texts_can_be_drawn_and_fit,
        formats_put_words_in_their_place,
    ];

    fn languages_take_turns() {
        for language in Language::ALL {
            assert_eq!(language.next().previous(), language);
            assert_eq!(Language::ALL[language as usize], language);
        }
        assert_eq!(Language::ZhHant.key(), "zh-hant");
    }

    fn texts_can_be_drawn_and_fit() {
        for font in FontSize::ALL {
            // One cell is free on each side.
            let room = usize::from(font.cols()) - 2;
            for texts in text::TEXTS.iter().map(|text| &text.0).chain(text::FORMATS) {
                for text in texts {
                    assert!(!text.is_empty(), "{texts:?}");
                    assert!(font.text_cells(text) <= room, "too long: {text}");
                    for ch in text.chars() {
                        assert!(has_glyph(ch, font), "{ch} in {text}");
                    }
                }
            }
        }
    }

    fn formats_put_words_in_their_place() {
        let said = Language::ALL.map(|language| {
            set_language(language);
            (text::could_not_start(text::TAB), text::sessions(2, "s"))
        });
        set_language(Language::En);
        let said = said.each_ref().map(|(start, count)| (start.as_str(), count.as_str()));
        assert_eq!(
            said,
            [
                ("Could not start a new tab", "2 sessions"),
                ("无法新建标签页", "2 个会话"),
                ("無法新增分頁", "2 個工作階段"),
                ("新しいタブを開始できませんでした", "2 セッション"),
            ]
        );
    }
}
