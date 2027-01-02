//! The pages over the list.

use pico_term_vt::{Test, test_list};

use crate::app::pages::Page;
use crate::app::{AppMode, HalServerInfo};
use crate::config::RexServerProfile;
use crate::fixed::cut;
use crate::i18n;
use crate::i18n::Language;
use crate::ime::{DictFile, InputMethod};
use crate::key::Key;
use crate::selftest::Board;
use crate::text;
use crate::tree::ServerConnState;

use super::fakes::{BlobHal, blob, test_hal};
use super::{TestApp, block_on, methods, press, settle, test_app, test_app_with};

pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
    config_pages_let_other_tasks_run,
    settings_are_saved_when_leaving,
    first_start_asks_for_the_language,
    rows_change_with_the_language,
    new_host_keys_are_asked_about,
    dictionaries_are_downloaded_on_request,
];

/// The keyboard is read by another task, so a page that never waits gets no keys.
fn config_pages_let_other_tasks_run(board: &Board) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    for command in ['n', 's', '?'] {
        app.mode = AppMode::Picker;
        for key in [Some(Key::Char(command)), None, Some(Key::Down)] {
            hal.keys.extend(key);
            assert!(block_on(app.step(&mut hal)));
        }
        assert!(matches!(app.mode, AppMode::Pages(_)));
    }
    assert_eq!(hal.idles, 6);
    // Back to where the page was opened.
    app.mode = AppMode::Picker;
    hal.keys = [Key::Char('s'), Key::End, Key::Up, Key::Enter].into();
    (0..2).for_each(|_| assert!(block_on(app.step(&mut hal))));
    assert!(matches!(&app.mode, AppMode::Pages(pages) if pages.len() == 2));
    for left in [Some(1), None] {
        hal.keys.push_back(Key::Esc);
        assert!(block_on(app.step(&mut hal)));
        let pages = match &app.mode {
            AppMode::Pages(pages) => Some(pages.len()),
            _ => None,
        };
        assert_eq!(pages, left);
    }
    // `F1` and `F2` go to their list, wherever the page was opened.
    let servers = [Key::Char('s'), Key::End, Key::Up, Key::Up, Key::Up, Key::Enter];
    let up = Key::Up;
    let wifi = [Key::Char('s'), Key::End, up, up, up, up, Key::Enter];
    let new_server = [&servers[..], &[Key::Char('n')]].concat();
    let typed = [&new_server[..], &[Key::Char('1')]].concat();
    for (open, question) in [
        (&[Key::Char('s')][..], false),
        (&wifi, false),
        (&[Key::Char('?')], false),
        (&servers, false),
        (&new_server, false),
        (&typed, true),
    ] {
        for (key, shows_agents) in [(Key::F(1), false), (Key::F(2), true)] {
            for from_agents in [false, true] {
                app.shows_agents = from_agents;
                // One by one, as what follows a page is read in the next step.
                for &key in open {
                    press(&mut app, &mut hal, [key]);
                }
                assert!(matches!(app.mode, AppMode::Pages(_)));
                press(&mut app, &mut hal, [key]);
                if question {
                    assert!(matches!(app.mode, AppMode::Pages(_)));
                    press(&mut app, &mut hal, [Key::Enter]);
                }
                assert!(matches!(app.mode, AppMode::Picker));
                assert_eq!(app.shows_agents, shows_agents);
            }
        }
    }
    app.shows_agents = false;
    // The app stops for an update.
    hal.keys = [Key::Char('s'), Key::End, Key::Enter].into();
    assert!((0..2).any(|_| !block_on(app.step(&mut hal))));
}

fn settings_are_saved_when_leaving(board: &Board) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    app.init(&mut hal);
    // Without a server, it asks for one.
    assert!(matches!(&app.mode, AppMode::Pages(pages) if matches!(pages[..], [Page::Server(_)])));
    let typed = "10.0.0.5".chars().map(Key::Char);
    hal.keys = typed.chain([Key::Enter, Key::Char('m'), Key::End]).collect();
    assert!(block_on(app.step(&mut hal)));
    // `End` belongs to the text.
    hal.keys = [Key::Down, Key::Down, Key::Down, Key::Down, Key::Enter].into();
    assert!(block_on(app.step(&mut hal)));
    assert_eq!(hal.saved.servers[0].endpoint_label(), "m@10.0.0.5");
    assert!(matches!(app.mode, AppMode::Picker));

    let (light, saves) = (hal.saved.screen_light, hal.saves);
    hal.keys = [Key::Char('s'), Key::Down, Key::Down, Key::Down, Key::Right, Key::Right].into();
    (0..2).for_each(|_| assert!(block_on(app.step(&mut hal))));
    assert_eq!((hal.saved.screen_light, hal.saves), (light + 4, saves));
    hal.keys.push_back(Key::Esc);
    assert!(block_on(app.step(&mut hal)));
    assert_eq!((hal.saved.screen_light, hal.saves), (light + 4, saves + 1));

    // The input method is that of the language until others are chosen.
    let next = |app: &mut TestApp| {
        app.ime.handle_key(Key::Ctrl(' '));
        app.ime.method()
    };
    assert_eq!((next(&mut app), next(&mut app)), (Some(InputMethod::Pinyin), None));
    press(&mut app, &mut hal, [Key::Char('s')]);
    press(&mut app, &mut hal, [Key::Down, Key::Down, Key::Right, Key::Right]);
    assert_eq!((next(&mut app), next(&mut app)), (Some(InputMethod::PinyinHant), None));
    assert_eq!(hal.saved.inputs, None);
    press(&mut app, &mut hal, [Key::Down, Key::Down, Key::Down, Key::Down, Key::Down, Key::Enter]);
    press(&mut app, &mut hal, [Key::Enter, Key::Esc]);
    assert_eq!(hal.saved.inputs, Some(methods(&[InputMethod::Pinyin, InputMethod::PinyinHant])));
    assert_eq!(
        [(); 3].map(|()| next(&mut app)),
        [Some(InputMethod::Pinyin), Some(InputMethod::PinyinHant), None]
    );
    i18n::set_language(Language::En);
}

fn first_start_asks_for_the_language(board: &Board) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    app.init_wifi_config(&mut hal, "", false);
    assert!(matches!(&app.mode, AppMode::Pages(pages) if matches!(pages[..], [Page::Language(_)])));
    press(&mut app, &mut hal, [Key::Esc, Key::Down, Key::Down]);
    assert_eq!((i18n::language(), hal.saved.language), (Language::ZhHant, None));
    press(&mut app, &mut hal, [Key::Enter]);
    assert_eq!(hal.saved.language, Some(Language::ZhHant));
    let is_wifi = |app: &TestApp| matches!(&app.mode, AppMode::Pages(pages) if matches!(pages[..], [Page::Language(_), Page::Wifi(_)]));
    assert!(is_wifi(&app));
    // There are no lists to go to yet.
    press(&mut app, &mut hal, [Key::F(1), Key::F(2)]);
    assert!(is_wifi(&app));
    // Back to choose another one.
    press(&mut app, &mut hal, [Key::Esc, Key::F(1), Key::F(2)]);
    assert!(matches!(&app.mode, AppMode::Pages(pages) if matches!(pages[..], [Page::Language(_)])));
    press(&mut app, &mut hal, [Key::Down, Key::Enter]);
    assert!(is_wifi(&app));
    assert_eq!((i18n::language(), hal.saved.language), (Language::Ja, Some(Language::Ja)));

    // From then on, the Wi-Fi page comes first, as it does if there was a network already.
    for (language, ssid) in [(Some(Language::En), ""), (None, "Home")] {
        (hal.saved.language, hal.saved.wifi_ssid) = (language, cut(ssid));
        app.init_wifi_config(&mut hal, "", false);
        press(&mut app, &mut hal, [Key::F(1), Key::F(2)]);
        assert!(matches!(&app.mode, AppMode::Pages(pages) if matches!(pages[..], [Page::Wifi(_)])));
        assert_eq!(i18n::language(), Language::En);
    }
}

fn rows_change_with_the_language(board: &Board) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    app.mode = AppMode::Picker;
    assert_eq!(app.tree.row(0).unwrap().label, "Add server");
    press(&mut app, &mut hal, [Key::Char('s'), Key::Down, Key::Down]);
    for (key, language, label) in [
        (Key::Right, Language::ZhHans, "添加服务器"),
        (Key::Left, Language::En, "Add server"),
        (Key::Left, Language::Ja, "サーバーを追加"),
        (Key::Enter, Language::En, "Add server"),
    ] {
        press(&mut app, &mut hal, [key]);
        assert_eq!((hal.saved.language, &*app.tree.row(0).unwrap().label), (Some(language), label));
    }
    // It is there from the start, too.
    hal.saved.language = Some(Language::Ja);
    app.init(&mut hal);
    assert_eq!(app.tree.row(0).unwrap().label, "サーバーを追加");
    i18n::set_language(Language::En);
}

fn new_host_keys_are_asked_about(board: &Board) {
    let mut app = test_app();
    let mut hal = test_hal(blob(board, [""]));
    for host in ["10.0.0.5", "10.0.0.6"] {
        let host = cut(host);
        hal.saved.servers.push(RexServerProfile { host, ..RexServerProfile::default() }).unwrap();
    }
    let servers = hal.saved.servers.iter().enumerate();
    let info = |(idx, server): (usize, &RexServerProfile)| HalServerInfo {
        server_id: server.server_id(),
        label: server.tree_label(),
        config_idx: Some(idx),
        state: ServerConnState::Connecting,
    };
    hal.servers = servers.map(info).collect();
    app.init(&mut hal);
    settle(&mut app, &mut hal);
    let asks = |app: &TestApp| matches!(&app.mode, AppMode::Pages(pages) if matches!(pages[..], [Page::HostKey(_)]));
    let keys = |hal: &BlobHal| [0, 1].map(|at| hal.saved.servers[at].host_key.clone());

    // It comes by itself for the selected server, and only once.
    press(&mut app, &mut hal, [Key::Home]);
    hal.servers[0].state = ServerConnState::NewKey(cut("SHA256:a"));
    settle(&mut app, &mut hal);
    assert!(asks(&app));
    press(&mut app, &mut hal, [Key::Enter]);
    assert!(asks(&app), "Enter is no answer");
    press(&mut app, &mut hal, [Key::Esc]);
    settle(&mut app, &mut hal);
    assert!(!asks(&app));
    assert_eq!(keys(&hal), ["", ""]);

    // The others wait until they are selected.
    hal.servers[1].state = ServerConnState::NewKey(cut("SHA256:b"));
    settle(&mut app, &mut hal);
    assert!(!asks(&app));
    press(&mut app, &mut hal, [Key::Down, Key::Enter]);
    assert!(asks(&app));
    press(&mut app, &mut hal, [Key::Char('y')]);
    assert!(!asks(&app));
    assert_eq!(keys(&hal), ["", "SHA256:b"]);
}

fn dictionaries_are_downloaded_on_request(board: &Board) {
    let mut app = test_app_with(&[]);
    let mut hal = test_hal(blob(board, [""]));
    hal.saved.servers.push(RexServerProfile::default()).unwrap();
    app.init(&mut hal);
    // It says where they are to be had.
    press(&mut app, &mut hal, [Key::Char('/')]);
    press(&mut app, &mut hal, [Key::Ctrl(' ')]);
    assert_eq!(app.toast.as_ref().unwrap().0, text::NO_DICTIONARY.get());
    press(&mut app, &mut hal, [Key::Esc]);

    press(&mut app, &mut hal, [Key::Char('s')]);
    hal.keys.extend([Key::Down; 7]);
    hal.keys.extend([Key::Enter, Key::Down, Key::Enter]);
    assert!((0..9).any(|_| !block_on(app.step(&mut hal))));
    assert_eq!(hal.wanted, Some(DictFile::Pinyin));
    assert_eq!(hal.saved.input_methods(), InputMethod::ALL[..2]);
    // Then it is on that page again, but only once.
    block_on(app.shutdown(&mut hal));
    app.init(&mut hal);
    let AppMode::Pages(pages) = &app.mode else { panic!("no page") };
    let [Page::Settings(_), Page::Inputs(page)] = pages.as_slice() else { panic!("another page") };
    assert_eq!(page.selection.at, 1);
    app.init(&mut hal);
    assert!(matches!(app.mode, AppMode::Picker));
}
