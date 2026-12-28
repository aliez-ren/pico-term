//! Runs on the board. See `scripts/test.sh`.

use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};

use pico_term_vt::{Test, test_list};

use crate::i18n::Language;
use crate::key::Key;

use super::dict::SliceDictSource;
use super::pinyin::segment_pinyin;
use super::userdb::UserDb;
use super::{Ime, ImeAction, InputMethod, MAX_PREEDIT};

pub const TESTS: &[Test] = &test_list![
    segment_pinyin_handles_common_phrases_and_apostrophe,
    pinyin_finds_words_abbr_sentence_and_userdb,
    traditional_chinese_is_chosen_and_learned_on_its_own,
    zhuyin_types_with_and_without_tones,
    japanese_is_converted_and_chosen,
    japanese_takes_what_was_typed_and_marks,
    methods_take_turns,
];

fn segment_pinyin_handles_common_phrases_and_apostrophe() {
    let segs: Vec<&str> =
        segment_pinyin("zhongwen").into_iter().map(|(s, e)| &"zhongwen"[s..e]).collect();
    assert_eq!(segs, vec!["zhong", "wen"]);

    let xian: Vec<&str> =
        segment_pinyin("xi'an").into_iter().map(|(s, e)| &"xi'an"[s..e]).collect();
    assert_eq!(xian, vec!["xi", "an"]);
}

type TestIme = Ime<SliceDictSource>;

fn ime(method: InputMethod) -> TestIme {
    let mut ime = Ime::new(None, UserDb::new(64));
    ime.set_methods(vec![method]);
    ime.handle_key(Key::Ctrl(' '));
    ime
}

/// Returns what all of the keys commit.
fn type_keys(ime: &mut TestIme, keys: &str) -> String {
    let mut out = String::new();
    for key in keys.chars() {
        let key = match key {
            '\n' => Key::Enter,
            '\x08' => Key::Backspace,
            '\x1b' => Key::Esc,
            '→' => Key::Right,
            '↓' => Key::Down,
            key => Key::Char(key),
        };
        match ime.handle_key(key) {
            ImeAction::Commit(text) => out += &text,
            ImeAction::Consumed => {}
            ImeAction::PassThrough => out += &key.to_vt_string(false).unwrap(),
        }
    }
    out
}

/// The candidates of the page.
fn page(ime: &TestIme) -> Vec<&str> {
    ime.current_page_slice().iter().map(|candidate| candidate.text.as_str()).collect()
}

fn pinyin_finds_words_abbr_sentence_and_userdb() {
    let mut ime = TestIme::new(None, UserDb::new(64));
    // F2 must pass through to terminal; Ctrl+Space toggles IME
    assert_eq!(ime.handle_key(Key::F(2)), ImeAction::PassThrough);
    assert!(!ime.is_enabled());
    for is_enabled in [true, false, true] {
        assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::Consumed);
        assert_eq!(ime.is_enabled(), is_enabled);
    }

    // Full pinyin: "zhongwen" -> "中文"
    assert_eq!(type_keys(&mut ime, "zhongwen"), "");
    let view = ime.bar_view().expect("bar_view active");
    assert_eq!(
        (view.preedit_display.as_str(), view.highlighted, view.numbered),
        ("zhong'wen", Some(0), true)
    );
    assert!(page(&ime).contains(&"中文"), "expected 中文 in {:?}", page(&ime));
    assert_eq!(type_keys(&mut ime, " ,"), "中文，");
    assert!(!ime.is_composing());

    // Initial abbreviation: "zw" -> includes "中文"
    type_keys(&mut ime, "zw");
    assert!(ime.candidates.iter().any(|c| c.text == "中文"));
    // `Enter` takes the letters.
    assert_eq!(type_keys(&mut ime, "\x1bzhongg\n"), "zhongg");

    // Sentence composition: "woshizhongguoren" -> "我是中国人"
    assert_eq!(type_keys(&mut ime, "woshizhongguoren1"), "我是中国人");
    // Commit & verify UserDb persistence roundtrip
    let reloaded = UserDb::from_bytes(&ime.userdb().to_bytes(), 64);
    assert!(reloaded.lookup("woshizhongguoren").iter().any(|e| e.word == "我是中国人"));
}

fn traditional_chinese_is_chosen_and_learned_on_its_own() {
    let mut ime = ime(InputMethod::PinyinHant);
    assert_eq!(type_keys(&mut ime, "toufa faxian [ganjing ]"), "頭髮發現「乾淨」");
    assert_eq!(type_keys(&mut ime, "womenshizhongguoren "), "我們是中國人");
    // Both ways to write 发 are there.
    type_keys(&mut ime, "fa");
    assert_eq!(page(&ime)[..2], ["發", "髮"]);
    assert_eq!(type_keys(&mut ime, "2"), "髮");
    type_keys(&mut ime, "fa");
    assert_eq!(page(&ime)[..2], ["髮", "發"]);
    // Simplified Chinese does not get them.
    ime.set_methods(vec![InputMethod::Pinyin]);
    assert!(!ime.is_composing() && !ime.is_enabled());
    ime.handle_key(Key::Ctrl(' '));
    assert_eq!(type_keys(&mut ime, "fa "), "发");
}

fn zhuyin_types_with_and_without_tones() {
    let mut ime = ime(InputMethod::Zhuyin);
    type_keys(&mut ime, "su3cl3");
    let view = ime.bar_view().unwrap();
    assert_eq!(
        (view.preedit_display.as_str(), view.highlighted, view.numbered),
        ("ㄋㄧˇㄏㄠˇ", Some(0), false)
    );
    assert_eq!(type_keys(&mut ime, " <"), "你好，");
    assert_eq!(type_keys(&mut ime, "sucl\n"), "你好");
    // `Space` is the first tone first, and then chooses.
    assert_eq!(type_keys(&mut ime, "5j/ "), "");
    assert_eq!(ime.preedit, "ㄓㄨㄥˉ");
    assert_eq!(type_keys(&mut ime, "jp6 >"), "中文。");
    // Initials alone are those of a word.
    type_keys(&mut ime, "sc");
    assert!(ime.candidates.iter().any(|c| c.text == "你好"));
    assert_ne!(type_keys(&mut ime, " "), "");
    // Digits are symbols until an arrow goes to the candidates.
    type_keys(&mut ime, "z8");
    assert_eq!(page(&ime)[..2], ["發", "髮"]);
    type_keys(&mut ime, "→");
    assert!(ime.bar_view().unwrap().numbered);
    assert_eq!(type_keys(&mut ime, "2"), "髮");
    assert_eq!(type_keys(&mut ime, "3 A"), "3 A");
    // A second tone does nothing.
    type_keys(&mut ime, "su34\x08");
    assert_eq!(ime.preedit, "ㄋㄧ");
}

fn japanese_is_converted_and_chosen() {
    let mut ime = ime(InputMethod::Japanese);
    type_keys(&mut ime, "nihongowonyuuryokushimasu");
    let view = ime.bar_view().unwrap();
    assert_eq!(
        (view.highlighted, view.numbered, view.candidates[0].text.as_str()),
        (None, true, "日本語を入力します")
    );
    // The first `Space` goes to the candidates, the next ones go on.
    type_keys(&mut ime, " ");
    assert_eq!(ime.bar_view().unwrap().highlighted, Some(0));
    assert_eq!(type_keys(&mut ime, "\n"), "日本語を入力します");
    assert!(ime.userdb.is_empty());

    type_keys(&mut ime, "hashi");
    let words: Vec<_> = ime.candidates.iter().map(|c| c.text.clone()).collect();
    for word in ["橋", "箸", "端", "はし", "ハシ"] {
        assert!(words.iter().any(|other| other == word), "{word} in {words:?}");
    }
    let at = words.iter().position(|word| word == "箸").unwrap();
    assert_eq!(type_keys(&mut ime, &(" ".repeat(at + 1) + "\n")), "箸");
    // It is remembered, also in a sentence.
    assert_eq!(type_keys(&mut ime, "hashi \n"), "箸");
    assert_eq!(type_keys(&mut ime, "hashidetaberu \n"), "箸で食べる");

    // After all candidates comes the first one again.
    type_keys(&mut ime, "neko");
    let count = ime.candidates.len();
    assert_eq!(type_keys(&mut ime, &(" ".repeat(count + 1) + "\n")), "猫");

    // A part, and then the rest.
    type_keys(&mut ime, "watashihagakuseidesu");
    let at = ime.candidates.iter().position(|c| c.text == "私").unwrap();
    type_keys(&mut ime, &" ".repeat(at + 1));
    assert_eq!(type_keys(&mut ime, "\n"), "");
    assert_eq!(ime.committed_prefix, "私");
    assert_eq!(type_keys(&mut ime, "\n"), "私は学生です");
}

fn japanese_takes_what_was_typed_and_marks() {
    let mut ime = ime(InputMethod::Japanese);
    assert_eq!(type_keys(&mut ime, "arigatou\n"), "ありがとう");
    assert_eq!(type_keys(&mut ime, "hon\nhonn\n"), "ほんほん");
    type_keys(&mut ime, "honn");
    assert_eq!(ime.bar_view().unwrap().preedit_display, "ほん");
    assert_eq!(type_keys(&mut ime, " \n"), "本");
    assert_eq!(type_keys(&mut ime, "de-ta \n"), "データ");
    // Marks are part of the sentence, and after a choice they end it.
    assert_eq!(type_keys(&mut ime, "hai,wakarimasu.\n"), "はい、わかります。");
    assert_eq!(type_keys(&mut ime, "neko ."), "猫。");
    assert_eq!(type_keys(&mut ime, "neko inu \n"), "猫犬");
    assert_eq!(type_keys(&mut ime, "[-]?10A"), "「ー」？10A");
    // `Esc` and `Backspace` go back from the candidates first.
    for back in ["\x1b", "\x08"] {
        type_keys(&mut ime, &format!("neko →{back}"));
        assert_eq!((ime.preedit.as_str(), ime.choosing, ime.page_cursor), ("ねこ", false, 0));
        type_keys(&mut ime, "\x1b");
        assert!(!ime.is_composing());
    }
    // Letters without a vowel stay.
    assert_eq!(type_keys(&mut ime, "nek\n"), "ねk");
    // Too long, but still the best that there is.
    type_keys(&mut ime, &"a".repeat(50));
    assert_eq!(ime.preedit.chars().count(), MAX_PREEDIT);
    assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::Commit("あ".repeat(MAX_PREEDIT)));
}

fn methods_take_turns() {
    let mut ime = TestIme::new(None, UserDb::new(64));
    ime.set_methods(vec![InputMethod::Pinyin, InputMethod::Zhuyin, InputMethod::Japanese]);
    for method in
        [Some(InputMethod::Pinyin), Some(InputMethod::Zhuyin), Some(InputMethod::Japanese), None]
    {
        assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::Consumed);
        assert_eq!(ime.method(), method);
    }
    // What was typed stays as it is, and is not for the next one.
    type_keys(&mut ime, "x");
    ime.handle_key(Key::Ctrl('`'));
    type_keys(&mut ime, "ni");
    assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::Commit(String::from("ni")));
    assert_eq!((ime.method(), ime.is_composing()), (Some(InputMethod::Zhuyin), false));
    // The one that is on stays on if it is still there.
    ime.set_methods(vec![InputMethod::Zhuyin]);
    assert_eq!(ime.method(), Some(InputMethod::Zhuyin));
    ime.set_methods(Vec::new());
    assert_eq!(ime.method(), None);
    assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::PassThrough);
    // Which is why that one is free to take.
    assert_eq!(Key::Ctrl('`').to_vt_string(false), None);
    assert_eq!(serde_json::to_string(&InputMethod::PinyinHant).unwrap(), "\"pinyin-hant\"");
    assert_eq!(InputMethod::of_language(Language::Ja), InputMethod::Japanese);
}
