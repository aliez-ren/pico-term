//! The pages behind the list of panes: settings, Wi-Fi, servers and the keys. Each one turns keys
//! into actions for [`app`](crate::app), and itself into a [`View`].

use core::net::Ipv4Addr;

use heapless::Vec;

use crate::config::{
    PicoConfig, RexServerProfile, ServerId, ServerKind, Typed, WifiAp, WifiNetwork,
};
use crate::fixed::{Line, Short, Words, cut};
use crate::i18n::{self, Language, Text};
use crate::ime::{DictFile, DictState, InputMethod};
use crate::key::Key;
use crate::theme::{self, CardThemes, ThemeName};
use crate::tree::ServerConnState;
use crate::ui::{Hint, Logo, Row, Rows, TextInput, Tone, View, row_after, signal_level};
use crate::{text, words};

/// A page's list of things to select.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Selection {
    pub at: usize,
    /// The first visible row.
    pub top: usize,
}

impl Selection {
    /// Moves up or down, and around at the ends. Returns `None` if the key is for something else, or whether it moved.
    pub fn handle_key(&mut self, key: Key, total: usize) -> Option<bool> {
        let last = total.saturating_sub(1);
        let to = match key {
            Key::Up => row_after(self.at, total, false),
            Key::Down | Key::Tab => row_after(self.at, total, true),
            Key::PageUp => self.at.saturating_sub(10),
            Key::PageDown => self.at + 10,
            Key::Home => 0,
            Key::End => last,
            _ => return None,
        };
        let to = to.min(last);
        Some(core::mem::replace(&mut self.at, to) != to)
    }
}

const fn on_off(on: bool) -> Text {
    if on { text::ON } else { text::OFF }
}

// ============================================================================
// Settings
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsAction {
    None,
    Redraw,
    Back,
    Theme,
    Font,
    /// The configuration has another language.
    Language,
    /// It has new brightness, sound or time until standby.
    Changed,
    Inputs,
    Wifi,
    Servers,
    Tailscale,
    Help,
    Update,
}

/// Facts about the device.
pub type About = Vec<(Text, Short), 4>;

pub struct SettingsPage {
    /// Whether the configuration has changes that are not saved.
    pub unsaved: bool,
    pub about: About,
    pub selection: Selection,
}

impl SettingsPage {
    const THEME: usize = 0;
    const FONT: usize = 1;
    const LANGUAGE: usize = 2;
    const SCREEN_LIGHT: usize = 3;
    const KEY_LIGHT: usize = 4;
    const STANDBY_AFTER: usize = 5;
    const SOUND: usize = 6;
    const INPUTS: usize = 7;
    const WIFI: usize = 8;
    const SERVERS: usize = Self::WIFI + 1;
    const TAILSCALE: usize = Self::WIFI + 2;
    const HELP: usize = Self::WIFI + 3;
    const UPDATE: usize = Self::WIFI + 4;
    const TOTAL: usize = Self::WIFI + 5;

    #[must_use]
    pub fn new(about: About) -> Self {
        Self { unsaved: false, about, selection: Selection::default() }
    }

    /// With the input methods selected.
    #[must_use]
    pub fn for_inputs(about: About) -> Self {
        let mut page = Self::new(about);
        page.selection.at = Self::INPUTS;
        page
    }

    pub fn handle_key(&mut self, key: Key, cfg: &mut PicoConfig) -> SettingsAction {
        let action = self.action(key, cfg);
        self.unsaved |= matches!(action, SettingsAction::Changed | SettingsAction::Language);
        action
    }

    fn action(&mut self, key: Key, cfg: &mut PicoConfig) -> SettingsAction {
        if let Some(moved) = self.selection.handle_key(key, Self::TOTAL) {
            return if moved { SettingsAction::Redraw } else { SettingsAction::None };
        }
        // From one end, `Enter` goes on at the other.
        let step = |value: u8, by: u8, max: u8| match key {
            Key::Left => value.saturating_sub(by),
            Key::Enter if value >= max => 0,
            _ => value.saturating_add(by).min(max),
        };
        match (key, self.selection.at) {
            (Key::Esc | Key::F(1 | 2), _) => SettingsAction::Back,
            (Key::Enter, Self::THEME) => SettingsAction::Theme,
            (Key::Enter | Key::Left | Key::Right, Self::FONT) => SettingsAction::Font,
            (Key::Enter | Key::Left | Key::Right, Self::LANGUAGE) => {
                let language = cfg.language.unwrap_or_default();
                cfg.language =
                    Some(if key == Key::Left { language.previous() } else { language.next() });
                SettingsAction::Language
            }
            (Key::Enter | Key::Left | Key::Right, Self::SCREEN_LIGHT) => {
                cfg.screen_light = step(cfg.screen_light, 2, 100);
                SettingsAction::Changed
            }
            (Key::Enter | Key::Left | Key::Right, Self::KEY_LIGHT) => {
                cfg.key_light = step(cfg.key_light, 10, 100);
                SettingsAction::Changed
            }
            (Key::Enter | Key::Left | Key::Right, Self::STANDBY_AFTER) => {
                cfg.standby_after = step(cfg.standby_after, 1, 60);
                SettingsAction::Changed
            }
            (Key::Enter | Key::Left | Key::Right, Self::SOUND) => {
                cfg.sound = !cfg.sound;
                SettingsAction::Changed
            }
            (Key::Enter, Self::INPUTS) => SettingsAction::Inputs,
            (Key::Enter, Self::WIFI) => SettingsAction::Wifi,
            (Key::Enter, Self::SERVERS) => SettingsAction::Servers,
            (Key::Enter, Self::TAILSCALE) => SettingsAction::Tailscale,
            (Key::Enter, Self::HELP) => SettingsAction::Help,
            (Key::Enter, Self::UPDATE) => SettingsAction::Update,
            _ => SettingsAction::None,
        }
    }

    pub fn view<'a>(&'a self, cfg: &'a PicoConfig, rows: Rows<'_, 'a>) -> View<'a> {
        let font = cfg.font;
        let more = |label, value: Words<'a>| Row::new(label).fixed(value).badge("▸", Tone::Dim);
        let size = words!("{} ({}×{})", font.label(), font.cols(), font.rows());
        // One after another, as all of them are too much for the stack.
        rows(Row::heading(text::SCREEN_AND_SOUND));
        rows(more(text::THEME, (&cfg.theme.name).into()));
        rows(Row::new(text::TEXT_SIZE).value(size));
        rows(Row::new(text::LANGUAGE).value(cfg.language.unwrap_or_default().label()));
        rows(Row::new(text::SCREEN_LIGHT).value(words!("{}%", cfg.screen_light)));
        rows(Row::new(text::KEY_LIGHT).value(words!("{}%", cfg.key_light)));
        let standby_after = Row::new(text::STANDBY_AFTER);
        rows(match cfg.standby_after {
            0 => standby_after.value(text::NEVER),
            minutes => standby_after.value(text::minutes(minutes)),
        });
        rows(Row::new(text::SOUND).value(on_off(cfg.sound)));
        let marks = cfg.input_methods();
        let marks: Line = marks.iter().flat_map(|method| [method.mark(), " "]).collect();
        rows(more(text::INPUTS, words!("{}", marks.trim_end()).into()));
        rows(Row::default());
        rows(Row::heading(text::CONNECTIONS));
        rows(more(text::WIFI, (&cfg.wifi_ssid).into()));
        rows(more(text::SERVERS, words!("{}", cfg.servers.len()).into()));
        rows(more(text::TAILSCALE, on_off(cfg.tailscale).into()));
        rows(Row::default());
        rows(Row::heading(text::ABOUT));
        rows(more(text::HELP, text::WHAT_KEYS_DO.into()));
        rows(more(text::UPDATE, text::UPDATE_FROM.into()));
        for (name, value) in &self.about {
            rows(Row::new(*name).tone(Tone::Dim).fixed(value));
        }
        let at = self.selection.at;
        let selected = match at {
            0..=Self::INPUTS => at + 1,
            Self::WIFI..Self::HELP => at + 3,
            _ => at + 5,
        };
        let is_value = (Self::FONT..Self::INPUTS).contains(&at);
        View {
            title: text::SETTINGS.into(),
            status: Words::Given(""),
            status_tone: Tone::Dim,
            battery: None,
            selected: Some(selected),
            info: Words::Given(""),
            info_tone: Tone::Dim,
            hints: if is_value {
                &[("←→", text::CHANGE), ("↑↓", text::MOVE), ("Esc", text::BACK)]
            } else {
                &[("↲", text::OPEN), ("↑↓", text::MOVE), ("Esc", text::BACK)]
            },
        }
    }
}

// ============================================================================
// Themes
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemesAction {
    None,
    /// Another one is selected, and the page should have its colors.
    Show,
    Back,
    Choose,
}

/// The themes that are built in, and then those on the card. The page has the colors of the one that is
/// selected.
pub struct ThemesPage {
    pub selection: Selection,
    on_card: CardThemes,
    /// Whether the one that is selected has no colors.
    pub is_unreadable: bool,
}

impl ThemesPage {
    /// With the theme of this name selected.
    #[must_use]
    pub fn new(name: &str, on_card: CardThemes) -> Self {
        let mut page = Self { selection: Selection::default(), on_card, is_unreadable: false };
        let at = page.names().position(|other| other == name);
        page.selection.at = at.unwrap_or(0);
        page
    }

    fn names(&self) -> impl Iterator<Item = &str> {
        let built_in = theme::BUILT_IN.iter().map(|(name, _)| *name);
        built_in.chain(self.on_card.names().iter().map(ThemeName::as_str))
    }

    /// The one that is selected.
    #[must_use]
    pub fn name(&self) -> &str {
        self.names().nth(self.selection.at).unwrap_or_default()
    }

    pub fn handle_key(&mut self, key: Key) -> ThemesAction {
        let total = theme::BUILT_IN.len() + self.on_card.names().len();
        match (key, self.selection.handle_key(key, total)) {
            (_, Some(true)) => ThemesAction::Show,
            (Key::Esc | Key::F(1 | 2), _) => ThemesAction::Back,
            (Key::Enter, _) if !self.is_unreadable => ThemesAction::Choose,
            _ => ThemesAction::None,
        }
    }

    pub fn view<'a>(&'a self, cfg: &PicoConfig, rows: Rows<'_, 'a>) -> View<'a> {
        for (at, name) in self.names().enumerate() {
            let kind = match theme::BUILT_IN.get(at) {
                Some((_, colors)) if colors.is_dark() => text::DARK,
                Some(_) => text::LIGHT,
                None => text::SD_CARD,
            };
            let in_use = if cfg.theme.name == name { text::THEME_IN_USE.get() } else { "" };
            let palette = at == self.selection.at && !self.is_unreadable;
            rows(Row { palette, ..Row::new(name).detail(in_use).badge(kind, Tone::Dim) });
        }
        let (info, info_tone) = if self.is_unreadable {
            (text::THEME_UNREADABLE, Tone::Warn)
        } else {
            (text::THEMES_INFO, Tone::Dim)
        };
        View {
            title: text::THEME.into(),
            status: Words::Given(""),
            status_tone: Tone::Dim,
            battery: None,
            selected: Some(self.selection.at),
            info: info.into(),
            info_tone,
            hints: &[("↲", text::CHOOSE), ("↑↓", text::MOVE), ("Esc", text::BACK)],
        }
    }
}

// ============================================================================
// Input methods
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputsAction {
    None,
    Redraw,
    Back,
    /// The configuration has other ones.
    Changed,
    /// The one that is on now, at that place, needs it.
    Download(DictFile, usize),
}

pub type DictStates = [DictState; DictFile::ALL.len()];

/// What the page says until the next key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputsNews {
    /// There is no place for dictionaries.
    NoCard,
    /// A dictionary came in so many seconds, and so many of them were for the card.
    Downloaded(u64, u64),
}

pub struct InputsPage {
    pub selection: Selection,
    /// Of [`DictFile::ALL`].
    states: DictStates,
    /// Whether there is a place for dictionaries.
    has_card: bool,
    news: Option<InputsNews>,
}

impl InputsPage {
    #[must_use]
    pub fn new(states: DictStates, has_card: bool, news: Option<InputsNews>) -> Self {
        Self { selection: Selection::default(), states, has_card, news }
    }

    /// Of what the method needs.
    fn state(&self, method: InputMethod) -> DictState {
        let which = DictFile::ALL.iter().position(|file| Some(*file) == method.dictionary());
        which.map_or(DictState::Ready, |which| self.states[which])
    }

    pub fn handle_key(&mut self, key: Key, cfg: &mut PicoConfig) -> InputsAction {
        if let Some(moved) = self.selection.handle_key(key, InputMethod::ALL.len()) {
            let had_message = self.news.take().is_some();
            return if moved || had_message { InputsAction::Redraw } else { InputsAction::None };
        }
        let method = InputMethod::ALL[self.selection.at];
        match (key, method.dictionary()) {
            (Key::Esc | Key::F(1 | 2), _) => InputsAction::Back,
            (Key::Enter, Some(file)) if self.state(method) != DictState::Ready => {
                if !self.has_card {
                    self.news = Some(InputsNews::NoCard);
                    return InputsAction::Redraw;
                }
                if !cfg.has_input(method) {
                    cfg.toggle_input(method);
                }
                InputsAction::Download(file, self.selection.at)
            }
            (Key::Enter | Key::Left | Key::Right, _) if self.state(method) == DictState::Ready => {
                cfg.toggle_input(method);
                InputsAction::Changed
            }
            _ => InputsAction::None,
        }
    }

    pub fn view<'a>(&self, cfg: &PicoConfig, rows: Rows<'_, 'a>) -> View<'a> {
        for method in InputMethod::ALL {
            let row = Row::new(method.label());
            rows(match self.state(method) {
                DictState::Ready => row.value(on_off(cfg.has_input(method))),
                DictState::Missing => row.fixed(text::TO_DOWNLOAD).tone(Tone::Dim),
                DictState::Unusable => row.fixed(text::TO_DOWNLOAD_AGAIN).tone(Tone::Dim),
            });
        }
        let is_ready = self.state(InputMethod::ALL[self.selection.at]) == DictState::Ready;
        let (info, info_tone): (Words<'a>, _) = match self.news {
            Some(InputsNews::NoCard) => (text::DICTIONARY_NEEDS_CARD.into(), Tone::Warn),
            Some(InputsNews::Downloaded(all, card)) => {
                (text::downloaded(all, card).into(), Tone::Good)
            }
            None => (text::INPUTS_INFO.into(), Tone::Dim),
        };
        View {
            title: text::INPUTS.into(),
            status: Words::Given(""),
            status_tone: Tone::Dim,
            battery: None,
            selected: Some(self.selection.at),
            info,
            info_tone,
            hints: if is_ready {
                &[("←→", text::CHANGE), ("↑↓", text::MOVE), ("Esc", text::BACK)]
            } else {
                &[("↲", text::DOWNLOAD), ("↑↓", text::MOVE), ("Esc", text::BACK)]
            },
        }
    }
}

// ============================================================================
// Language
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanguageAction {
    None,
    /// Another one is selected, and the page is in that one.
    Redraw,
    Choose(Language),
}

/// Asks for the language on the first start, before anything else.
#[derive(Default)]
pub struct LanguagePage {
    pub selection: Selection,
}

impl LanguagePage {
    pub fn handle_key(&mut self, key: Key) -> LanguageAction {
        let moved = self.selection.handle_key(key, Language::ALL.len());
        let language = Language::ALL[self.selection.at];
        match (key, moved) {
            (_, Some(true)) => {
                i18n::set_language(language);
                LanguageAction::Redraw
            }
            (Key::Enter, _) => LanguageAction::Choose(language),
            _ => LanguageAction::None,
        }
    }

    pub fn view<'a>(&self, rows: Rows<'_, 'a>) -> View<'a> {
        Language::ALL.iter().map(|language| Row::new(language.label())).for_each(rows);
        View {
            title: text::LANGUAGE.into(),
            status: Words::Given(""),
            status_tone: Tone::Dim,
            battery: None,
            selected: Some(self.selection.at),
            info: text::LANGUAGE_INFO.into(),
            info_tone: Tone::Dim,
            hints: &[("↲", text::CHOOSE), ("↑↓", text::MOVE)],
        }
    }
}

// ============================================================================
// Wi-Fi
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiAction {
    None,
    Redraw,
    Back,
    Scan,
    Join,
}

/// More would only be weaker.
const MAX_NETWORKS: usize = 24;

pub struct WifiPage {
    ssid: TextInput,
    pass: TextInput,
    /// `None` until the first scan is over.
    networks: Option<Vec<WifiAp, MAX_NETWORKS>>,
    pub scanning: bool,
    pub selection: Selection,
    /// What went wrong, or what to do.
    pub message: Line,
    /// There is nothing to go back to without Wi-Fi.
    pub mandatory: bool,
}

impl WifiPage {
    const SSID: usize = 0;
    const PASS: usize = 1;
    const JOIN: usize = 2;
    const NETWORKS: usize = 3;

    /// Begins with a scan.
    #[must_use]
    pub fn new(cfg: &PicoConfig, message: &str, mandatory: bool) -> Self {
        Self {
            ssid: TextInput::new(&cfg.wifi_ssid),
            pass: TextInput::new(&cfg.wifi_pass),
            networks: None,
            scanning: true,
            selection: Selection { at: Self::NETWORKS, top: 0 },
            message: cut(message),
            mandatory,
        }
    }

    /// Asks for another password.
    pub fn correct_password(&mut self) {
        self.scanning = false;
        self.selection.at = Self::PASS;
    }

    pub fn set_networks(&mut self, found: &mut [WifiAp]) {
        self.scanning = false;
        found.sort_unstable_by(|a, b| b.rssi.cmp(&a.rssi).then_with(|| a.ssid.cmp(&b.ssid)));
        let mut networks: Vec<WifiAp, MAX_NETWORKS> = Vec::new();
        for network in found {
            if !network.ssid.is_empty()
                && !networks.iter().any(|n| n.ssid == network.ssid)
                && networks.push(network.clone()).is_err()
            {
                break;
            }
        }
        // Nobody wants to type what is on the list.
        let choose = self.networks.is_none() && self.selection.at >= Self::NETWORKS;
        self.networks = Some(networks);
        if choose {
            let list = self.networks.iter().flatten();
            let current = list.clone().position(|n| n.ssid == self.ssid.text());
            self.selection.at = match list.count() {
                0 => Self::SSID,
                _ => Self::NETWORKS + current.unwrap_or(0),
            };
        }
        self.selection.at = self.selection.at.min(self.total() - 1);
    }

    fn found(&self) -> &[WifiAp] {
        self.networks.as_deref().unwrap_or_default()
    }

    /// The networks are followed by the row that scans again.
    fn total(&self) -> usize {
        Self::NETWORKS + self.found().len() + 1
    }

    /// Writes the network to join into `cfg`.
    pub fn apply(&self, cfg: &mut PicoConfig) {
        cfg.wifi_ssid = cut(self.ssid.text());
        cfg.wifi_pass = cut(self.pass.text());
    }

    fn join(&mut self) -> WifiAction {
        // WPA has no shorter ones.
        if self.ssid.text().trim().is_empty() {
            self.selection.at = Self::SSID;
            self.message = text::CHOOSE_A_NETWORK.into();
        } else if (1..8).contains(&self.pass.text().len()) {
            self.selection.at = Self::PASS;
            self.message = text::PASSWORD_TOO_SHORT.into();
        } else {
            return WifiAction::Join;
        }
        WifiAction::Redraw
    }

    fn choose(&mut self, idx: usize, known: &[WifiNetwork]) -> WifiAction {
        let Some(network) = self.found().get(idx) else {
            return self.scan();
        };
        let ssid = network.ssid.clone();
        if ssid.as_str() != self.ssid.text() {
            let known = known.iter().find(|k| k.ssid == ssid.as_str());
            self.pass = known.map_or_else(TextInput::default, |k| TextInput::new(&k.pass));
            self.ssid = TextInput::new(&ssid);
        }
        self.message.clear();
        // The password is all that is left, unless it is known.
        self.selection.at = if self.pass.text().is_empty() { Self::PASS } else { Self::JOIN };
        WifiAction::Redraw
    }

    fn scan(&mut self) -> WifiAction {
        self.scanning = true;
        WifiAction::Scan
    }

    /// `known` are the networks joined before.
    pub fn handle_key(&mut self, key: Key, known: &[WifiNetwork]) -> WifiAction {
        let input = match self.selection.at {
            Self::SSID => Some(&mut self.ssid),
            Self::PASS => Some(&mut self.pass),
            _ => None,
        };
        if input.is_some_and(|input| input.handle_key(key)) {
            self.message.clear();
            return WifiAction::Redraw;
        }
        if let Some(moved) = self.selection.handle_key(key, self.total()) {
            return if moved { WifiAction::Redraw } else { WifiAction::None };
        }
        match (key, self.selection.at) {
            (Key::Esc, _) if self.mandatory => {
                self.message = text::NOTHING_WITHOUT_WIFI.into();
                WifiAction::Redraw
            }
            // There are no lists to go to.
            (Key::F(_), _) if self.mandatory => WifiAction::None,
            (Key::Esc | Key::F(1 | 2), _) => WifiAction::Back,
            (Key::Enter, Self::SSID) => {
                self.selection.at = Self::PASS;
                WifiAction::Redraw
            }
            (Key::Enter, Self::PASS | Self::JOIN) => self.join(),
            (Key::Enter, at) => self.choose(at - Self::NETWORKS, known),
            (Key::Char('r' | 'R'), _) => self.scan(),
            _ => WifiAction::None,
        }
    }

    /// `joined` is the network we are in.
    pub fn view<'a>(
        &'a self,
        joined: Option<&'a str>,
        known: &[WifiNetwork],
        rows: Rows<'_, 'a>,
    ) -> View<'a> {
        let at = self.selection.at;
        let field = |label, input, idx| Row {
            field: Some(match input {
                Some(input) => TextInput::field(input, "", at == idx, idx == Self::PASS),
                None => crate::ui::Field::default(),
            }),
            ..Row::new(label)
        };
        rows(field(text::NETWORK, Some(&self.ssid), Self::SSID));
        rows(field(text::PASSWORD, Some(&self.pass), Self::PASS));
        rows(Row::new(text::JOIN).tone(Tone::Good));
        rows(Row::default());
        rows(Row::heading(text::NETWORKS_NEARBY));
        for network in self.found() {
            let (bars, tone) = match signal_level(network.rssi) {
                4 => ("▂▄▆█", Tone::Good),
                3 => ("▂▄▆  ", Tone::Good),
                2 => ("▂▄    ", Tone::Warn),
                _ => ("▂      ", Tone::Warn),
            };
            let note = if joined == Some(network.ssid.as_str()) {
                text::NETWORK_CONNECTED.get()
            } else if known.iter().any(|k| k.ssid == network.ssid.as_str()) {
                text::NETWORK_SAVED.get()
            } else {
                ""
            };
            rows(Row::new(&network.ssid).detail(note).badge(bars, tone));
        }
        let scan = if self.scanning { text::SCANNING } else { text::SCAN_AGAIN };
        rows(Row::new(scan).tone(Tone::Dim));
        let selected = if at < Self::NETWORKS { at } else { at + 2 };
        let hints: &'static [Hint<'static>] = match at {
            Self::SSID => &[
                ("↲", text::NEXT),
                ("Ctrl+U", text::CLEAR),
                ("↑↓", text::MOVE),
                ("Esc", text::BACK),
            ],
            Self::PASS => &[
                ("↲", text::JOIN),
                ("Ctrl+U", text::CLEAR),
                ("↑↓", text::MOVE),
                ("Esc", text::BACK),
            ],
            Self::JOIN => {
                &[("↲", text::JOIN), ("R", text::SCAN), ("↑↓", text::MOVE), ("Esc", text::BACK)]
            }
            _ => &[("↲", text::CHOOSE), ("R", text::SCAN), ("↑↓", text::MOVE), ("Esc", text::BACK)],
        };
        View {
            title: text::WIFI.into(),
            status: Words::Given(joined.unwrap_or(text::NOT_CONNECTED.get())),
            status_tone: if joined.is_some() { Tone::Good } else { Tone::Warn },
            battery: None,
            selected: Some(selected),
            info: if self.message.is_empty() && at == Self::PASS {
                text::NO_PASSWORD_INFO.into()
            } else {
                Words::Given(&self.message)
            },
            info_tone: if self.message.is_empty() { Tone::Dim } else { Tone::Warn },
            // `Esc` only works if there is something to go back to.
            hints: &hints[..hints.len() - usize::from(self.mandatory)],
        }
    }
}

// ============================================================================
// Servers
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServersAction {
    None,
    Redraw,
    Back,
    /// Connect to it, if it is not, and show its panes.
    Open(usize),
    Edit(usize),
    New,
    Delete(usize),
}

#[derive(Default)]
pub struct ServersPage {
    pub selection: Selection,
    /// The selected server is deleted if this is confirmed.
    pub deleting: bool,
}

impl ServersPage {
    pub fn handle_key(&mut self, key: Key, cfg: &PicoConfig) -> ServersAction {
        let at = self.selection.at;
        let count = cfg.servers.len();
        if core::mem::take(&mut self.deleting) {
            return match key {
                Key::Enter | Key::Char('y' | 'Y') if at < count => ServersAction::Delete(at),
                _ => ServersAction::Redraw,
            };
        }
        // The last row is a new one.
        if let Some(moved) = self.selection.handle_key(key, count + 1) {
            return if moved { ServersAction::Redraw } else { ServersAction::None };
        }
        match key {
            Key::Esc | Key::F(1 | 2) => ServersAction::Back,
            Key::Enter if at < count => ServersAction::Open(at),
            // The last row says why there is no other one.
            Key::Enter | Key::Char('n' | 'N') if cfg.is_full() => {
                self.selection.at = count;
                ServersAction::Redraw
            }
            Key::Enter | Key::Char('n' | 'N') => ServersAction::New,
            Key::Char('e' | 'E') if at < count => ServersAction::Edit(at),
            Key::Char('d' | 'D' | 'x' | 'X') | Key::Delete if at < count => {
                self.deleting = true;
                ServersAction::Redraw
            }
            _ => ServersAction::None,
        }
    }

    /// `state` is that of the server with this index, if it is known.
    pub fn view<'a>(
        &'a self,
        cfg: &'a PicoConfig,
        state: impl Fn(usize) -> Option<&'a ServerConnState>,
        rows: Rows<'_, 'a>,
    ) -> View<'a> {
        let at = self.selection.at;
        let count = cfg.servers.len();
        let mut info = (Words::Given(""), Tone::Dim);
        for (idx, server) in cfg.servers.iter().enumerate() {
            let state = state(idx).unwrap_or(&ServerConnState::Disconnected);
            let (badge, tone) = server_look(state);
            if let (ServerConnState::Error(error), true) = (state, idx == at) {
                info = (error.into(), Tone::Warn);
            }
            let name = server.display_name();
            let endpoint = server.endpoint_label();
            rows(Row {
                logo: Some(Logo::Server(server.kind, tone)),
                ..Row::new(name)
                    .detail(if endpoint == name { Line::new() } else { endpoint })
                    .badge(badge, tone)
            });
        }
        rows(Row::new(text::ADD_SERVER).icon('＋', Tone::Good).tone(Tone::Good));
        if self.deleting {
            let name = cfg.servers.get(at).map_or("", RexServerProfile::display_name);
            info = (Words::Made(text::ask_delete(name)), Tone::Warn);
        } else if at == count && cfg.is_full() {
            info = (Words::Given(text::SERVERS_FULL.get()), Tone::Warn);
        }
        View {
            title: text::SERVERS.into(),
            status: Words::Given(""),
            status_tone: Tone::Dim,
            battery: None,
            selected: Some(at),
            info: info.0,
            info_tone: info.1,
            hints: if self.deleting {
                &[("↲", text::DELETE), ("Esc", text::KEEP)]
            } else if at < count {
                &[
                    ("↲", text::CONNECT),
                    ("E", text::EDIT),
                    ("D", text::DELETE),
                    ("N", text::NEW_SERVER),
                    ("Esc", text::BACK),
                ]
            } else if cfg.is_full() {
                &[("Esc", text::BACK)]
            } else {
                &[("↲", text::NEW_SERVER), ("Esc", text::BACK)]
            },
        }
    }
}

/// State and color of a server.
#[must_use]
pub const fn server_look(state: &ServerConnState) -> (Text, Tone) {
    match state {
        ServerConnState::Connected => (text::CONNECTED, Tone::Good),
        ServerConnState::Connecting => (text::CONNECTING, Tone::Session),
        ServerConnState::Disconnected => (text::OFFLINE, Tone::Dim),
        ServerConnState::NewKey(_) => (text::CHECK_KEY, Tone::Warn),
        ServerConnState::Error(_) => (text::FAILED, Tone::Warn),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(clippy::large_enum_variant, reason = "there is no heap, and only one at a time")]
pub enum FormAction {
    None,
    Redraw,
    /// With the key that asked for it, which may be the one before the answer.
    Back(Key),
    Save(RexServerProfile),
}

/// One server.
pub struct ServerForm {
    /// Which of the saved servers this is, if it is not a new one.
    pub index: Option<usize>,
    /// What was there before.
    original: RexServerProfile,
    /// Host, user, password and name.
    inputs: [TextInput; 4],
    kind: ServerKind,
    pub selection: Selection,
    error: Option<Text>,
    /// The key that leaves the page. What was typed is lost if this is confirmed.
    discarding: Option<Key>,
}

impl ServerForm {
    const HOST: usize = 0;
    const USER: usize = 1;
    const PASS: usize = 2;
    const NAME: usize = 3;
    const KIND: usize = 4;
    const SAVE: usize = 5;
    const LABELS: [Text; 4] = [text::ADDRESS, text::USER, text::PASSWORD, text::NAME];

    #[must_use]
    pub fn new(index: Option<usize>, profile: RexServerProfile) -> Self {
        let inputs = [&profile.host, &profile.user, &profile.pass, &profile.alias];
        Self {
            index,
            inputs: inputs.map(|text| TextInput::new(text)),
            kind: profile.kind,
            original: profile,
            selection: Selection::default(),
            error: None,
            discarding: None,
        }
    }

    /// Says that there are too many servers for a new one.
    pub const fn refuse(&mut self) {
        self.error = Some(text::SERVERS_FULL);
    }

    /// For a device of the Tailscale network, whose user is all that is missing.
    #[must_use]
    pub fn for_device(name: &str, address: Ipv4Addr) -> Self {
        let mut form = Self::new(
            None,
            RexServerProfile {
                alias: cut(name),
                host: cut(address),
                ..RexServerProfile::default()
            },
        );
        form.selection.at = Self::USER;
        form
    }

    #[must_use]
    pub fn profile(&self) -> RexServerProfile {
        let text = |at: usize| cut(self.inputs[at].text());
        RexServerProfile {
            alias: text(Self::NAME),
            host: text(Self::HOST),
            user: text(Self::USER),
            pass: text(Self::PASS),
            kind: self.kind,
            // Another address is another server.
            host_key: if self.inputs[Self::HOST].text().trim() == self.original.host.trim() {
                self.original.host_key.clone()
            } else {
                Typed::new()
            },
        }
    }

    /// What is wrong with it, and where.
    fn check(profile: &RexServerProfile) -> Result<(), (usize, Text)> {
        let address = profile.ws_addr().unwrap_or(profile.host.trim());
        let (ip, port) = address.split_once(':').unwrap_or((address, "22"));
        if address.is_empty() {
            Err((Self::HOST, text::ADDRESS_MISSING))
        } else if ip.parse::<Ipv4Addr>().is_err() || port.parse::<u16>().is_err() {
            Err((Self::HOST, text::ADDRESS_NOT_IP))
        } else if profile.is_ws() && profile.kind == ServerKind::HerdrCore {
            Err((Self::HOST, text::HERDR_NEEDS_SSH))
        } else if !profile.is_ws() && profile.user.trim().is_empty() {
            Err((Self::USER, text::SSH_NEEDS_USER))
        } else {
            Ok(())
        }
    }

    pub fn handle_key(&mut self, key: Key) -> FormAction {
        if let Some(way_out) = self.discarding.take() {
            return match key {
                Key::Enter | Key::Char('y' | 'Y') => FormAction::Back(way_out),
                _ => FormAction::Redraw,
            };
        }
        let at = self.selection.at;
        if self.inputs.get_mut(at).is_some_and(|input| input.handle_key(key)) {
            self.error = None;
            return FormAction::Redraw;
        }
        if let Some(moved) = self.selection.handle_key(key, Self::SAVE + 1) {
            return if moved { FormAction::Redraw } else { FormAction::None };
        }
        match key {
            Key::Esc | Key::F(1 | 2) if self.profile() != self.original => {
                self.discarding = Some(key);
                FormAction::Redraw
            }
            Key::Esc | Key::F(1 | 2) => FormAction::Back(key),
            Key::Enter if at == Self::SAVE => {
                let profile = self.profile();
                match Self::check(&profile) {
                    Ok(()) => FormAction::Save(profile),
                    Err((field, error)) => {
                        self.selection.at = field;
                        self.error = Some(error);
                        FormAction::Redraw
                    }
                }
            }
            Key::Enter => {
                self.selection.at += 1;
                FormAction::Redraw
            }
            Key::Left | Key::Right | Key::Char(' ') if at == Self::KIND => {
                self.kind = self.kind.toggle();
                FormAction::Redraw
            }
            _ => FormAction::None,
        }
    }

    pub fn view<'a>(&'a self, rows: Rows<'_, 'a>) -> View<'a> {
        let at = self.selection.at;
        for (idx, (label, input)) in Self::LABELS.iter().zip(&self.inputs).enumerate() {
            let placeholder = match idx {
                Self::HOST => "192.168.1.50",
                Self::NAME => text::OPTIONAL.get(),
                _ => "",
            };
            let field = input.field(placeholder, at == idx, idx == Self::PASS);
            rows(Row { field: Some(field), ..Row::new(*label) });
        }
        rows(Row::new(text::RUNS).value(self.kind.label()));
        rows(Row::default());
        rows(Row::new(text::SAVE_AND_CONNECT).tone(Tone::Good));
        let help = match at {
            Self::HOST => text::HOST_INFO.get(),
            Self::USER => text::USER_INFO.get(),
            Self::PASS => text::PASS_INFO.get(),
            Self::NAME => text::NAME_INFO.get(),
            Self::KIND => text::KIND_INFO.get(),
            _ => "",
        };
        let (info, info_tone) = if self.discarding.is_some() {
            (text::LEAVE_WITHOUT_SAVING.get(), Tone::Warn)
        } else if let Some(error) = self.error {
            (error.get(), Tone::Warn)
        } else {
            (help, Tone::Dim)
        };
        View {
            title: if self.index.is_some() { text::EDIT_SERVER } else { text::NEW_SERVER }.into(),
            status: Words::Given(""),
            status_tone: Tone::Dim,
            battery: None,
            selected: Some(if at == Self::SAVE { at + 1 } else { at }),
            info: Words::Given(info),
            info_tone,
            hints: match at {
                _ if self.discarding.is_some() => {
                    &[("↲", text::LEAVE), ("Esc", text::GO_ON_EDITING)]
                }
                Self::KIND => &[
                    ("←→", text::CHANGE),
                    ("↲", text::NEXT),
                    ("↑↓", text::MOVE),
                    ("Esc", text::BACK),
                ],
                Self::SAVE => &[("↲", text::SAVE), ("↑↓", text::MOVE), ("Esc", text::BACK)],
                _ => &[
                    ("↲", text::NEXT),
                    ("Ctrl+U", text::CLEAR),
                    ("↑↓", text::MOVE),
                    ("Esc", text::BACK),
                ],
            },
        }
    }
}

// ============================================================================
// Keys
// ============================================================================

/// Headings have no key.
const KEYS: &[(&str, Text)] = &[
    ("", text::KEYS_LIST),
    ("Enter", text::KEYS_OPEN),
    ("F1", text::KEYS_LAST),
    ("F2", text::KEYS_AGENTS),
    ("F6-F10", text::KEYS_TAG),
    ("← →", text::KEYS_FOLD),
    ("PgUp PgDn", text::KEYS_PAGE),
    ("/", text::KEYS_FIND),
    ("N", text::KEYS_NEW),
    ("X", text::KEYS_CLOSE),
    ("R", text::KEYS_READ_AGAIN),
    ("", text::KEYS_IN_PANE),
    ("F1", text::KEYS_LIST),
    ("F2", text::KEYS_AGENTS),
    ("F3", text::KEYS_BEFORE),
    ("F4", text::KEYS_AFTER),
    ("F5", text::KEYS_NEWS),
    ("F6-F10", text::KEYS_SWITCH),
    ("Shift+↑", text::KEYS_SCROLL),
    ("Ctrl+Space", text::KEYS_IME),
    ("", text::KEYS_FOR_PROGRAM),
    ("Alt+F1-F10", text::KEYS_F1_F10),
    ("Ctrl+Tab", Text::name("Shift+Tab")),
    ("", text::KEYS_ANYWHERE),
    ("ON/OFF", text::KEYS_STANDBY),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyAction {
    None,
    Back,
    Trust,
}

/// Asks whether a server that is new has the right SSH host key, before it gets the password.
pub struct HostKeyPage {
    pub server_id: ServerId,
    pub fingerprint: Typed,
    label: Line,
    pub top: usize,
}

impl HostKeyPage {
    #[must_use]
    pub const fn new(server_id: ServerId, label: Line, fingerprint: Typed) -> Self {
        Self { server_id, fingerprint, label, top: 0 }
    }

    /// Not `Enter`: the page comes by itself, and the user may be about to press that.
    #[must_use]
    pub const fn handle_key(&self, key: Key) -> HostKeyAction {
        match key {
            Key::Char('y' | 'Y') => HostKeyAction::Trust,
            Key::Esc | Key::F(1 | 2) => HostKeyAction::Back,
            _ => HostKeyAction::None,
        }
    }

    pub fn view<'a>(&'a self, rows: Rows<'_, 'a>) -> View<'a> {
        // The only kind of key that we take from servers.
        const COMMAND: &str = "ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub";
        rows(Row::heading(&self.label));
        rows(Row::new(text::KEY_IS));
        rows(Row::new(&self.fingerprint).tone(Tone::Good));
        rows(Row::new(""));
        rows(Row::new(text::KEY_COMPARE));
        rows(Row::new(COMMAND).tone(Tone::Good));
        View {
            title: text::IS_IT_YOURS.into(),
            status: Words::Given(""),
            status_tone: Tone::Dim,
            battery: None,
            selected: None,
            info: text::KEY_DIFFERS.into(),
            info_tone: Tone::Warn,
            hints: &[("Y", text::TRUST), ("Esc", text::BACK)],
        }
    }
}

pub struct HelpPage {
    pub top: usize,
}

impl HelpPage {
    /// Returns whether to go back, or `None` if the key does nothing.
    pub fn handle_key(&mut self, key: Key, visible: usize) -> Option<bool> {
        let last = KEYS.len().saturating_sub(visible);
        let to = match key {
            Key::Esc | Key::F(1 | 2) | Key::Enter | Key::Char('?' | 'q' | 'Q') => {
                return Some(true);
            }
            Key::Up => self.top.saturating_sub(1),
            Key::Down => self.top + 1,
            Key::PageUp | Key::Home => 0,
            Key::PageDown | Key::End => last,
            _ => return None,
        };
        self.top = to.min(last);
        Some(false)
    }

    pub fn view<'a>(&self, rows: Rows<'_, 'a>) -> View<'a> {
        let row = |&(key, does): &(&'static str, Text)| {
            if key.is_empty() {
                Row::heading(does)
            } else {
                Row::new(words!("  {key}")).fixed(does)
            }
        };
        KEYS.iter().map(row).for_each(rows);
        View {
            title: text::HELP.into(),
            status: Words::Given(""),
            status_tone: Tone::Dim,
            battery: None,
            selected: None,
            info: Words::Given(""),
            info_tone: Tone::Dim,
            hints: &[("Esc", text::BACK), ("↑↓", text::SCROLL)],
        }
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::vec::Vec;

    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        language_page_speaks_what_is_selected,
        wifi_page_joins_what_is_chosen,
        server_form_checks_what_was_typed,
        servers_are_deleted_only_when_confirmed,
        settings_stay_in_range,
        themes_page_has_those_on_the_card,
        input_methods_need_their_dictionary,
        input_methods_need_their_dictionary,
    ];

    fn type_text(text: &str, mut press: impl FnMut(Key)) {
        text.chars().for_each(|c| press(Key::Char(c)));
    }

    fn language_page_speaks_what_is_selected() {
        let mut page = LanguagePage::default();
        assert_eq!(page.handle_key(Key::Esc), LanguageAction::None);
        for language in [Language::ZhHans, Language::ZhHant, Language::Ja] {
            assert_eq!(page.handle_key(Key::Down), LanguageAction::Redraw);
            assert_eq!(i18n::language(), language);
        }
        let mut rows = Vec::new();
        let view = page.view(&mut |row| rows.push(row));
        assert_eq!((&*rows[3].label, view.hints[0].1.get()), ("日本語", "選択"));
        assert_eq!(page.handle_key(Key::Enter), LanguageAction::Choose(Language::Ja));
        i18n::set_language(Language::En);
    }

    fn wifi_page_joins_what_is_chosen() {
        let mut cfg = PicoConfig::default();
        (cfg.wifi_ssid, cfg.wifi_pass) = (cut("Phone"), cut("phonephone"));
        cfg.remember_wifi();
        (cfg.wifi_ssid, cfg.wifi_pass) = (cut("Home"), cut("homehome"));
        let saved = cfg.known_wifi.clone();
        let known = &saved[..];
        let mut page = WifiPage::new(&cfg, "", true);
        let ap = |ssid: &str, rssi| WifiAp { ssid: cut(ssid), rssi };
        page.set_networks(&mut [ap("Weak", -80), ap("Phone", -42), ap("Phone", -55), ap("", -30)]);
        assert_eq!(page.found(), [ap("Phone", -42), ap("Weak", -80)]);
        // The list is what one wants, and it has a saved password.
        assert_eq!(page.selection.at, WifiPage::NETWORKS);
        assert_eq!(page.handle_key(Key::Enter, known), WifiAction::Redraw);
        assert_eq!(page.handle_key(Key::Enter, known), WifiAction::Join);
        page.apply(&mut cfg);
        assert_eq!((cfg.wifi_ssid.as_str(), cfg.wifi_pass.as_str()), ("Phone", "phonephone"));

        // That of another network does not stay.
        page.selection.at = WifiPage::NETWORKS + 1;
        page.handle_key(Key::Enter, known);
        assert_eq!((page.selection.at, page.pass.text()), (WifiPage::PASS, ""));
        type_text("short", |key| {
            page.handle_key(key, known);
        });
        assert_eq!(page.handle_key(Key::Enter, known), WifiAction::Redraw);
        assert_ne!(page.message, "");
        // `r` is a letter here, and scans elsewhere.
        assert_eq!(page.handle_key(Key::Char('r'), known), WifiAction::Redraw);
        page.handle_key(Key::Down, known);
        assert_eq!(page.handle_key(Key::Char('r'), known), WifiAction::Scan);
        assert_eq!(page.handle_key(Key::Esc, known), WifiAction::Redraw);
        page.mandatory = false;
        assert_eq!(page.handle_key(Key::Esc, known), WifiAction::Back);
        page.set_networks(&mut []);
        assert_eq!(page.total(), WifiPage::NETWORKS + 1);
        let mut count = 0;
        page.view(None, known, &mut |_| count += 1);
        assert_eq!(count, 6);
    }

    fn server_form_checks_what_was_typed() {
        let mut form = ServerForm::new(None, RexServerProfile::default());
        assert_eq!(form.handle_key(Key::Esc), FormAction::Back(Key::Esc));
        type_text("macbook", |key| {
            form.handle_key(key);
        });
        let save = |form: &mut ServerForm| {
            form.selection.at = ServerForm::SAVE;
            form.handle_key(Key::Enter)
        };
        assert_eq!(save(&mut form), FormAction::Redraw);
        assert_eq!(form.selection.at, ServerForm::HOST);
        form.handle_key(Key::Ctrl('u'));
        type_text("192.168.1.50:2222", |key| {
            form.handle_key(key);
        });
        assert_eq!(save(&mut form), FormAction::Redraw);
        assert_eq!(form.selection.at, ServerForm::USER);
        type_text("me", |key| {
            form.handle_key(key);
        });
        // Enter goes from field to field.
        for _ in ServerForm::USER..ServerForm::KIND {
            form.handle_key(Key::Enter);
        }
        assert_eq!(form.handle_key(Key::Char('x')), FormAction::None);
        form.handle_key(Key::Right);
        form.handle_key(Key::Enter);
        let FormAction::Save(profile) = form.handle_key(Key::Enter) else {
            panic!("not saved");
        };
        assert_eq!(profile.endpoint_label(), "me@192.168.1.50:2222 [hc]");

        // Its key is only for the address that it was seen at.
        let known = RexServerProfile { host_key: cut("SHA256:a"), ..profile };
        let mut edited = ServerForm::new(Some(0), known);
        assert_eq!(edited.profile().host_key, "SHA256:a");
        edited.selection.at = ServerForm::HOST;
        edited.handle_key(Key::Backspace);
        assert_eq!(edited.profile().host_key, "");

        // What was typed is not lost by accident.
        assert_eq!(form.handle_key(Key::Esc), FormAction::Redraw);
        assert_eq!(form.handle_key(Key::Esc), FormAction::Redraw);
        assert_eq!(form.handle_key(Key::Esc), FormAction::Redraw);
        assert_eq!(form.handle_key(Key::Enter), FormAction::Back(Key::Esc));

        for (host, user, kind, field) in [
            ("ws://10.0.0.5:7297", "", ServerKind::Rex, None),
            ("ws://10.0.0.5:7297", "me", ServerKind::HerdrCore, Some(ServerForm::HOST)),
            ("10.0.0.5:x", "me", ServerKind::Rex, Some(ServerForm::HOST)),
            (" 10.0.0.5 ", "me", ServerKind::Rex, None),
            ("", "me", ServerKind::Rex, Some(ServerForm::HOST)),
        ] {
            let profile = RexServerProfile {
                host: cut(host),
                user: cut(user),
                kind,
                ..RexServerProfile::default()
            };
            assert_eq!(ServerForm::check(&profile).err().map(|e| e.0), field, "{host}");
        }
    }

    fn servers_are_deleted_only_when_confirmed() {
        let mut cfg = PicoConfig::default();
        cfg.servers.push(RexServerProfile::default()).unwrap();
        let mut page = ServersPage::default();
        assert_eq!(page.handle_key(Key::Enter, &cfg), ServersAction::Open(0));
        for (answer, action) in
            [(Key::Esc, ServersAction::Redraw), (Key::Enter, ServersAction::Delete(0))]
        {
            assert_eq!(page.handle_key(Key::Char('d'), &cfg), ServersAction::Redraw);
            assert_eq!(page.handle_key(answer, &cfg), action);
        }
        page.handle_key(Key::Down, &cfg);
        assert_eq!(page.handle_key(Key::Char('d'), &cfg), ServersAction::None);
        assert_eq!(page.handle_key(Key::Enter, &cfg), ServersAction::New);
        let mut count = 0;
        page.view(&cfg, |_| None, &mut |_| count += 1);
        assert_eq!(count, 2);

        // With as many as there can be, it says so.
        cfg.servers.resize(crate::config::MAX_SERVERS, RexServerProfile::default()).unwrap();
        page.selection.at = 0;
        assert_eq!(page.handle_key(Key::Char('n'), &cfg), ServersAction::Redraw);
        assert_eq!(page.view(&cfg, |_| None, &mut |_| {}).info, text::SERVERS_FULL.get());
        assert_eq!(page.handle_key(Key::Enter, &cfg), ServersAction::Redraw);
    }

    fn settings_stay_in_range() {
        let mut cfg = PicoConfig::default();
        let mut page = SettingsPage::new(About::new());
        page.selection.at = SettingsPage::SCREEN_LIGHT;
        for _ in 0..50 {
            assert_eq!(page.handle_key(Key::Left, &mut cfg), SettingsAction::Changed);
        }
        assert_eq!(cfg.screen_light, 0);
        for _ in 0..50 {
            page.handle_key(Key::Right, &mut cfg);
        }
        assert_eq!(cfg.screen_light, 100);
        page.handle_key(Key::Enter, &mut cfg);
        assert_eq!(cfg.screen_light, 0);
        page.selection.at = SettingsPage::KEY_LIGHT;
        page.handle_key(Key::Right, &mut cfg);
        assert_eq!(cfg.key_light, PicoConfig::default().key_light + 10);
        page.selection.at = SettingsPage::STANDBY_AFTER;
        for (key, minutes) in
            [(Key::Left, 0), (Key::Right, 1), (Key::Enter, 2), (Key::Left, 1), (Key::Left, 0)]
        {
            assert_eq!(page.handle_key(key, &mut cfg), SettingsAction::Changed);
            assert_eq!(cfg.standby_after, minutes);
        }
        for _ in 0..70 {
            page.handle_key(Key::Right, &mut cfg);
        }
        assert_eq!(cfg.standby_after, 60);
        page.handle_key(Key::Enter, &mut cfg);
        assert_eq!(cfg.standby_after, 0);
        // Each thing to select has its row.
        for (at, label) in [
            (0, "Theme"),
            (2, "Language"),
            (5, "Lights off after"),
            (6, "Sound"),
            (7, "Input methods"),
            (8, "Wi-Fi"),
            (10, "Tailscale"),
            (11, "Help"),
            (12, "Update"),
        ] {
            page.selection.at = at;
            let mut rows = Vec::new();
            let view = page.view(&cfg, &mut |row| rows.push(row));
            assert_eq!(rows[view.selected.unwrap()].label, label);
        }
    }

    fn themes_page_has_those_on_the_card() {
        let mut on_card = CardThemes::default();
        for name in ["b", "Nord", "a"] {
            on_card.add(name);
        }
        let mut cfg = PicoConfig::default();
        cfg.theme.name = cut("b");
        let mut page = ThemesPage::new("b", on_card);
        let all = theme::BUILT_IN.len() + 2;
        assert_eq!((page.selection.at, page.name()), (all - 1, "b"));
        let mut rows = Vec::new();
        page.view(&cfg, &mut |row| rows.push(row));
        assert_eq!((rows.len(), &*rows[all - 2].label), (all, "a"));
        assert_eq!((&*rows[all - 1].detail, rows[all - 1].palette), ("in use", true));
        assert_eq!(
            (&*rows[0].badge, &*rows[1].badge, &*rows[all - 1].badge),
            ("Dark", "Light", "SD card")
        );
        assert_eq!(page.handle_key(Key::Down), ThemesAction::Show);
        assert_eq!(page.name(), "Pico Dark");
        assert_eq!(page.handle_key(Key::Enter), ThemesAction::Choose);
        page.is_unreadable = true;
        assert_eq!(page.handle_key(Key::Enter), ThemesAction::None);
        assert_eq!(page.view(&cfg, &mut |_| {}).info, text::THEME_UNREADABLE.get());
        assert_eq!(page.handle_key(Key::Esc), ThemesAction::Back);
        // One that is not there any more.
        assert_eq!(ThemesPage::new("gone", CardThemes::default()).name(), "Pico Dark");
    }

    fn input_methods_need_their_dictionary() {
        let mut cfg = PicoConfig::default();
        let mut page = InputsPage::new([DictState::Ready; DictFile::ALL.len()], true, None);
        let at = |method| InputMethod::ALL.iter().position(|other| *other == method).unwrap();
        // The first one is that of the language, and the order stays the same.
        assert_eq!(cfg.input_methods(), [InputMethod::Pinyin]);
        for (method, inputs) in [
            (InputMethod::Japanese, &[InputMethod::Pinyin, InputMethod::Japanese][..]),
            (
                InputMethod::Zhuyin,
                &[InputMethod::Pinyin, InputMethod::Zhuyin, InputMethod::Japanese],
            ),
            (InputMethod::Pinyin, &[InputMethod::Zhuyin, InputMethod::Japanese]),
        ] {
            page.selection.at = at(method);
            assert_eq!(page.handle_key(Key::Enter, &mut cfg), InputsAction::Changed);
            assert_eq!(cfg.input_methods(), inputs);
        }

        for state in [DictState::Missing, DictState::Unusable] {
            let mut cfg = PicoConfig::default();
            let states = [state; DictFile::ALL.len()];
            let mut page = InputsPage::new(states, true, None);
            page.selection.at = at(InputMethod::Zhuyin);
            assert_eq!(page.handle_key(Key::Right, &mut cfg), InputsAction::None);
            let download = InputsAction::Download(DictFile::Pinyin, page.selection.at);
            assert_eq!(page.handle_key(Key::Enter, &mut cfg), download);
            assert_eq!(cfg.input_methods(), [InputMethod::Pinyin, InputMethod::Zhuyin]);
            // It stays on if that did not work the first time.
            assert_eq!(page.handle_key(Key::Enter, &mut cfg), download);
            assert_eq!(cfg.input_methods(), [InputMethod::Pinyin, InputMethod::Zhuyin]);

            let mut page = InputsPage::new(states, false, None);
            assert_eq!(page.handle_key(Key::Enter, &mut cfg), InputsAction::Redraw);
            let view = page.view(&cfg, &mut |_| {});
            assert_eq!(view.info, text::DICTIONARY_NEEDS_CARD.get());
        }

        // How the download went is there until the next key.
        let states = [DictState::Ready; DictFile::ALL.len()];
        let mut page = InputsPage::new(states, true, Some(InputsNews::Downloaded(40, 12)));
        assert_eq!(page.view(&cfg, &mut |_| {}).info, *text::downloaded(40, 12));
        assert_eq!(page.handle_key(Key::Down, &mut cfg), InputsAction::Redraw);
        assert_eq!(page.view(&cfg, &mut |_| {}).info, text::INPUTS_INFO.get());
    }
}
