//! Runs on the board. See `scripts/test.sh`.

use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};

use pico_term_vt::{Test, test_list};

use crate::config::InputMethods;
use crate::fixed::cut;
use crate::i18n::Language;
use crate::key::Key;

use super::dict::{SliceDictSource, tests::FILES};
use super::pinyin::segment_pinyin;
use super::shuangpin::Scheme;
use super::userdb::UserDb;
use super::{DictFile, DictState, Ime, ImeAction, InputMethod, MAX_PREEDIT};

pub const TESTS: &[Test] = &test_list![
    segment_pinyin_handles_common_phrases_and_apostrophe,
    pinyin_finds_words_abbr_sentence_and_userdb,
    traditional_chinese_is_chosen_and_learned_on_its_own,
    zhuyin_types_with_and_without_tones,
    japanese_is_converted_and_chosen,
    japanese_takes_what_was_typed_and_marks,
    methods_take_turns,
    methods_need_their_dictionary,
    shuangpin_finds_the_words_of_pinyin,
    wubi_goes_on_by_itself,
    cangjie_waits_for_the_blank,
    japanese_has_a_key_for_each_kana,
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

fn new_ime() -> TestIme {
    Ime::new(SliceDictSource::new(FILES), UserDb::new(64))
}

fn ime(method: InputMethod) -> TestIme {
    let mut ime = new_ime();
    ime.set_methods(methods(&[method]));
    ime.handle_key(Key::Ctrl(' '));
    ime
}

fn methods(methods: &[InputMethod]) -> InputMethods {
    methods.iter().copied().collect()
}

fn text_of(action: ImeAction) -> Option<String> {
    if let ImeAction::Commit(text) = action { Some(text.as_str().into()) } else { None }
}

/// All candidates.
fn found(ime: &TestIme) -> Vec<&str> {
    ime.candidates.second().texts().collect()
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
            ImeAction::Consumed | ImeAction::NoDictionary => {}
            ImeAction::PassThrough => out += &key.to_vt_string(false).unwrap(),
        }
    }
    out
}

/// The candidates of the page.
fn page(ime: &TestIme) -> Vec<&str> {
    ime.current_page_slice().iter().map(|it| ime.candidates.second().text(*it)).collect()
}

fn pinyin_finds_words_abbr_sentence_and_userdb() {
    let mut ime = new_ime();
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
    drop(view);
    assert!(page(&ime).contains(&"中文"), "expected 中文 in {:?}", page(&ime));
    assert_eq!(type_keys(&mut ime, " ,"), "中文，");
    assert!(!ime.is_composing());

    // Initial abbreviation: "zw" -> includes "中文"
    type_keys(&mut ime, "zw");
    assert!(found(&ime).contains(&"中文"));
    // `Enter` takes the letters.
    assert_eq!(type_keys(&mut ime, "\x1bzhongg\n"), "zhongg");

    // Sentence composition: "woshizhongguoren" -> "我是中国人"
    assert_eq!(type_keys(&mut ime, "woshizhongguoren1"), "我是中国人");
    // Commit & verify UserDb persistence roundtrip
    let (header, entries) = ime.userdb().file();
    let mut file = header.iter().chain(entries).copied();
    let mut read =
        |part: &mut [u8]| part.iter_mut().all(|to| file.next().map(|byte| *to = byte).is_some());
    let reloaded = UserDb::load(&mut read, 64);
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
    ime.set_methods(methods(&[InputMethod::Pinyin]));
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
    drop(view);
    assert_eq!(type_keys(&mut ime, " <"), "你好，");
    assert_eq!(type_keys(&mut ime, "sucl\n"), "你好");
    // `Space` is the first tone first, and then chooses.
    assert_eq!(type_keys(&mut ime, "5j/ "), "");
    assert_eq!(ime.preedit, "ㄓㄨㄥˉ");
    assert_eq!(type_keys(&mut ime, "jp6 >"), "中文。");
    // Initials alone are those of a word.
    type_keys(&mut ime, "sc");
    assert!(found(&ime).contains(&"你好"));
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
        (view.highlighted, view.numbered, view.candidates[0]),
        (None, true, "日本語を入力します")
    );
    drop(view);
    // The first `Space` goes to the candidates, the next ones go on.
    type_keys(&mut ime, " ");
    assert_eq!(ime.bar_view().unwrap().highlighted, Some(0));
    assert_eq!(type_keys(&mut ime, "\n"), "日本語を入力します");
    assert!(ime.userdb.is_empty());

    type_keys(&mut ime, "hashi");
    let words: Vec<_> = found(&ime).into_iter().map(String::from).collect();
    for word in ["橋", "箸", "走り", "はし", "ハシ"] {
        assert!(words.iter().any(|other| other == word), "{word} in {words:?}");
    }
    let at = words.iter().position(|word| word == "箸").unwrap();
    assert_eq!(type_keys(&mut ime, &(" ".repeat(at + 1) + "\n")), "箸");
    // It is remembered, also in a sentence.
    assert_eq!(type_keys(&mut ime, "hashi \n"), "箸");
    assert_eq!(type_keys(&mut ime, "hashidetaberu \n"), "箸で食べる");

    // After all candidates comes the first one again.
    type_keys(&mut ime, "neko");
    let count = found(&ime).len();
    assert_eq!(type_keys(&mut ime, &(" ".repeat(count + 1) + "\n")), "猫");

    // A part, and then the rest.
    type_keys(&mut ime, "watashihagakuseidesu");
    let at = found(&ime).iter().position(|text| *text == "私").unwrap();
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
    assert_eq!(text_of(ime.handle_key(Key::Ctrl(' '))), Some("あ".repeat(MAX_PREEDIT)));
}

fn methods_take_turns() {
    let mut ime = new_ime();
    ime.set_methods(methods(&[InputMethod::Pinyin, InputMethod::Zhuyin, InputMethod::Japanese]));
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
    assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::Commit(cut("ni")));
    assert_eq!((ime.method(), ime.is_composing()), (Some(InputMethod::Zhuyin), false));
    // The one that is on stays on if it is still there.
    ime.set_methods(methods(&[InputMethod::Zhuyin]));
    assert_eq!(ime.method(), Some(InputMethod::Zhuyin));
    ime.set_methods(InputMethods::new());
    assert_eq!(ime.method(), None);
    assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::PassThrough);
    // Which is why that one is free to take.
    assert_eq!(Key::Ctrl('`').to_vt_string(false), None);
    assert_eq!(InputMethod::PinyinHant.key(), "pinyin-hant");
    assert_eq!(InputMethod::of_language(Language::Ja), InputMethod::Japanese);
}

fn methods_need_their_dictionary() {
    let mut ime = TestIme::new(SliceDictSource::new(&FILES[3..]), UserDb::new(64));
    ime.set_methods(methods(&[InputMethod::Pinyin, InputMethod::Zhuyin]));
    assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::NoDictionary);
    assert_eq!((ime.method(), ime.handle_key(Key::Char('n'))), (None, ImeAction::PassThrough));
    // The others still take turns.
    ime.set_methods(methods(&[InputMethod::Zhuyin, InputMethod::Japanese]));
    for method in [Some(InputMethod::Japanese), None, Some(InputMethod::Japanese)] {
        assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::Consumed);
        assert_eq!(ime.method(), method);
    }
    let [missing @ .., DictState::Ready] = ime.look_for_dictionaries() else {
        panic!("the only one is that for Japanese")
    };
    assert_eq!(missing, [DictState::Missing; 3]);
    assert_eq!(ime.method(), Some(InputMethod::Japanese));

    let mut ime = new_ime();
    ime.handle_key(Key::Ctrl(' '));
    assert_eq!(ime.look_for_dictionaries(), [DictState::Ready; DictFile::ALL.len()]);
    assert_eq!(type_keys(&mut ime, "nihao "), "你好");
}

fn shuangpin_finds_the_words_of_pinyin() {
    for (scheme, keys) in
        [(Scheme::Flypy, "vswf"), (Scheme::Ziranma, "vswf"), (Scheme::Microsoft, "vswf")]
    {
        let mut ime = ime(InputMethod::Shuangpin(scheme));
        assert_eq!(type_keys(&mut ime, keys), "");
        assert_eq!(ime.bar_view().unwrap().preedit_display, "zhong'wen");
        assert_eq!(type_keys(&mut ime, " "), "中文");
        // Only begun, and with keys that are no syllable.
        type_keys(&mut ime, "vsg");
        assert_eq!(ime.bar_view().unwrap().preedit_display, "zhong'g");
        assert_eq!(page(&ime)[0], "中");
        type_keys(&mut ime, "\u{8}bq");
        assert_eq!(ime.bar_view().unwrap().preedit_display, "zhong'bq");
        assert_eq!(type_keys(&mut ime, "\n"), "vsbq");
    }
    // One key is a mark, or the end of a syllable.
    let mut ime = ime(InputMethod::Shuangpin(Scheme::Microsoft));
    assert_eq!(type_keys(&mut ime, ";"), "；");
    assert_eq!(type_keys(&mut ime, "y;"), "");
    assert_eq!(ime.bar_view().unwrap().preedit_display, "ying");
    // What is chosen is known in Pinyin, too.
    let mut ime = new_ime();
    ime.set_methods(methods(&[InputMethod::Pinyin, InputMethod::Shuangpin(Scheme::Flypy)]));
    ime.handle_key(Key::Ctrl(' '));
    let second = {
        type_keys(&mut ime, "shi");
        String::from(page(&ime)[1])
    };
    assert_eq!(type_keys(&mut ime, "2"), second);
    ime.handle_key(Key::Ctrl(' '));
    type_keys(&mut ime, "ui");
    assert_eq!(page(&ime)[0], second);
}

fn wubi_goes_on_by_itself() {
    let mut ime = ime(InputMethod::Wubi);
    // The best one, by a blank or a mark.
    assert_eq!(type_keys(&mut ime, "k "), "中");
    assert_eq!(type_keys(&mut ime, "q,"), "我，");
    // Also those with a longer code, after those with this one.
    type_keys(&mut ime, "khk");
    assert_eq!(page(&ime)[0], "中");
    type_keys(&mut ime, "\u{8}");
    assert!(found(&ime)[0] == "中" && found(&ime).contains(&"中心"));
    type_keys(&mut ime, "\x1baaw");
    assert!(found(&ime).contains(&"工作"));
    // Four letters are a word if it is the only one, and otherwise the fifth goes on.
    assert_eq!(type_keys(&mut ime, "t"), "工作");
    assert!(!ime.is_composing());
    assert_eq!(type_keys(&mut ime, "wwwu"), "");
    assert_eq!(page(&ime), ["人们", "众"]);
    assert_eq!(type_keys(&mut ime, "k"), "人们");
    assert_eq!(ime.bar_view().unwrap().preedit_display, "k");
    // Nothing has such a code.
    assert_eq!(type_keys(&mut ime, "\x1bxxxv "), "");
    assert!(!ime.is_composing());
    assert_eq!(type_keys(&mut ime, "xxxvk "), "中");
    assert_eq!(type_keys(&mut ime, "xx\n"), "xx");
    // What was chosen does not change the order, nor is it known elsewhere.
    assert_eq!(type_keys(&mut ime, "wwwu2"), "众");
    type_keys(&mut ime, "wwwu");
    assert_eq!(page(&ime)[0], "人们");
    assert!(ime.userdb().is_empty());
}

fn cangjie_waits_for_the_blank() {
    let mut ime = ime(InputMethod::Cangjie);
    type_keys(&mut ime, "ab");
    assert_eq!(ime.bar_view().unwrap().preedit_display, "日月");
    assert_eq!(type_keys(&mut ime, " "), "明");
    // No code is longer than five letters.
    assert_eq!(type_keys(&mut ime, "bvvw"), "");
    assert_eq!(type_keys(&mut ime, "."), "腦。");
    assert_eq!(type_keys(&mut ime, "bvvwaaa"), "");
    assert_eq!(ime.bar_view().unwrap().preedit_display, "月女女田日");
}

fn japanese_has_a_key_for_each_kana() {
    let mut ime = ime(InputMethod::JapaneseKana);
    // Digits are Kana, but choose once there is something to choose from.
    type_keys(&mut ime, "iyb[");
    assert_eq!(ime.bar_view().unwrap().preedit_display, "にんご");
    assert_eq!(type_keys(&mut ime, "\x1biyfb[\x1b"), "");
    assert_eq!(type_keys(&mut ime, "if"), "");
    assert_eq!(ime.preedit, "には");
    assert_eq!(type_keys(&mut ime, "\x1bib \n"), type_keys(&mut ime, "ib 1"));
    assert_eq!(type_keys(&mut ime, "3l t"), "あり");
    assert_eq!((ime.preedit.as_str(), ime.choosing), ("か", false));
    // Those with `Shift`, and marks, which are a part of the sentence.
    assert_eq!(type_keys(&mut ime, "\x1bfE<0tlj:q>\n"), "はぃ、わかりま：た。");
    assert_eq!(type_keys(&mut ime, "{!}@"), "「！」？");
    // There is nothing to put them on, so these keys write nothing.
    assert_eq!(type_keys(&mut ime, "[]"), "");
    assert!(!ime.is_composing());
}
