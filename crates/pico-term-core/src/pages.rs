//! The pages behind the list of panes: settings, Wi-Fi, servers and the keys. Each one turns keys
//! into actions for [`app`](crate::app), and itself into a [`View`].

use alloc::borrow::Cow;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::net::Ipv4Addr;

use crate::config::{PicoConfig, RexServerProfile, ServerKind, WifiAp, WifiNetwork};
use crate::key::Key;
use crate::protocol::ServerConnState;
use crate::ui::{Hint, Row, TextInput, Tone, View};

/// A page's list of things to select.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Selection {
    pub at: usize,
    /// The first visible row.
    pub top: usize,
}

impl Selection {
    /// Moves up or down. Returns `None` if the key is for something else, or whether it moved.
    pub fn handle_key(&mut self, key: Key, total: usize) -> Option<bool> {
        let last = total.saturating_sub(1);
        let to = match key {
            Key::Up => self.at.saturating_sub(1),
            // `Tab` alone goes around, as there is no key for the other way.
            Key::Tab if self.at >= last => 0,
            Key::Down | Key::Tab => self.at + 1,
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

const fn on_off(on: bool) -> &'static str {
    if on { "On" } else { "Off" }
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
    /// `cfg` has new brightness or sound.
    Changed,
    Wifi,
    Servers,
    Tailscale,
    Help,
    Update,
}

pub struct SettingsPage {
    pub cfg: PicoConfig,
    /// Whether `cfg` has changes that are not saved.
    pub unsaved: bool,
    /// Facts about the device.
    pub about: Vec<(&'static str, String)>,
    pub selection: Selection,
}

impl SettingsPage {
    const THEME: usize = 0;
    const FONT: usize = 1;
    const SCREEN_LIGHT: usize = 2;
    const KEY_LIGHT: usize = 3;
    const SOUND: usize = 4;
    const WIFI: usize = 5;
    const SERVERS: usize = 6;
    const TAILSCALE: usize = 7;
    const HELP: usize = 8;
    const UPDATE: usize = 9;
    const TOTAL: usize = 10;

    #[must_use]
    pub fn new(cfg: PicoConfig, about: Vec<(&'static str, String)>) -> Self {
        Self { cfg, unsaved: false, about, selection: Selection::default() }
    }

    pub fn handle_key(&mut self, key: Key) -> SettingsAction {
        let action = self.action(key);
        self.unsaved |= action == SettingsAction::Changed;
        action
    }

    fn action(&mut self, key: Key) -> SettingsAction {
        if let Some(moved) = self.selection.handle_key(key, Self::TOTAL) {
            return if moved { SettingsAction::Redraw } else { SettingsAction::None };
        }
        // From one end, `Enter` goes on at the other.
        let step = |value: u8, by: u8| match key {
            Key::Left => value.saturating_sub(by),
            Key::Enter if value >= 100 => 0,
            _ => (value + by).min(100),
        };
        match (key, self.selection.at) {
            (Key::Esc | Key::F(1), _) => SettingsAction::Back,
            (Key::Enter | Key::Left | Key::Right, Self::THEME) => SettingsAction::Theme,
            (Key::Enter | Key::Left | Key::Right, Self::FONT) => SettingsAction::Font,
            (Key::Enter | Key::Left | Key::Right, Self::SCREEN_LIGHT) => {
                self.cfg.screen_light = step(self.cfg.screen_light, 2);
                SettingsAction::Changed
            }
            (Key::Enter | Key::Left | Key::Right, Self::KEY_LIGHT) => {
                self.cfg.key_light = step(self.cfg.key_light, 10);
                SettingsAction::Changed
            }
            (Key::Enter | Key::Left | Key::Right, Self::SOUND) => {
                self.cfg.sound = !self.cfg.sound;
                SettingsAction::Changed
            }
            (Key::Enter, Self::WIFI) => SettingsAction::Wifi,
            (Key::Enter, Self::SERVERS) => SettingsAction::Servers,
            (Key::Enter, Self::TAILSCALE) => SettingsAction::Tailscale,
            (Key::Enter, Self::HELP) => SettingsAction::Help,
            (Key::Enter, Self::UPDATE) => SettingsAction::Update,
            _ => SettingsAction::None,
        }
    }

    #[must_use]
    pub fn view(&self) -> View<'_> {
        let cfg = &self.cfg;
        let font = cfg.font;
        let more = |label, value: String| Row::new(label).fixed(value).badge("▸", Tone::Dim);
        let mut rows = alloc::vec![
            Row::heading("Screen and sound"),
            Row::new("Theme").value(cfg.theme.label()),
            Row::new("Text size").value(format!("{} ({}×{})", font.label(), font.cols(), font.rows())),
            Row::new("Screen light").value(format!("{}%", cfg.screen_light)),
            Row::new("Key light").value(format!("{}%", cfg.key_light)),
            Row::new("Sound").value(on_off(cfg.sound)),
            Row::default(),
            Row::heading("Connections"),
            more("Wi-Fi", cfg.wifi_ssid.clone()),
            more("Servers", cfg.servers.len().to_string()),
            more("Tailscale", String::from(on_off(cfg.tailscale))),
            Row::default(),
            Row::heading("About"),
            more("Keys", String::from("what they all do")),
            more("Update", String::from("from a server, over Wi-Fi")),
        ];
        for (name, value) in &self.about {
            rows.push(Row::new(*name).tone(Tone::Dim).fixed(value.as_str()));
        }
        let at = self.selection.at;
        let selected = match at {
            0..=Self::SOUND => at + 1,
            Self::HELP | Self::UPDATE => at + 5,
            _ => at + 3,
        };
        let is_value = at <= Self::SOUND;
        View {
            title: Cow::Borrowed("Settings"),
            status: Cow::Borrowed(""),
            status_tone: Tone::Dim,
            rows,
            selected: Some(selected),
            info: Cow::Borrowed(match at {
                Self::THEME => "Also switches the panes and the Rex apps on your servers",
                Self::FONT => "How much fits in a terminal",
                Self::SOUND => "For bells and notifications",
                _ => "",
            }),
            info_tone: Tone::Dim,
            hints: if is_value {
                &[("←→", "Change"), ("↑↓", "Move"), ("Esc", "Back")]
            } else {
                &[("Enter", "Open"), ("↑↓", "Move"), ("Esc", "Back")]
            },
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

pub struct WifiPage {
    ssid: TextInput,
    pass: TextInput,
    known: Vec<WifiNetwork>,
    /// `None` until the first scan is over.
    networks: Option<Vec<WifiAp>>,
    pub scanning: bool,
    pub selection: Selection,
    /// What went wrong, or what to do.
    pub message: String,
    /// There is nothing to go back to without Wi-Fi.
    pub mandatory: bool,
}

impl WifiPage {
    const SSID: usize = 0;
    const PASS: usize = 1;
    const JOIN: usize = 2;
    const NETWORKS: usize = 3;
    /// More would only be weaker.
    const MAX_NETWORKS: usize = 24;

    /// Begins with a scan.
    pub fn new(cfg: PicoConfig, message: impl Into<String>, mandatory: bool) -> Self {
        Self {
            ssid: TextInput::new(&cfg.wifi_ssid),
            pass: TextInput::new(&cfg.wifi_pass),
            known: cfg.known_wifi,
            networks: None,
            scanning: true,
            selection: Selection { at: Self::NETWORKS, top: 0 },
            message: message.into(),
            mandatory,
        }
    }

    /// Asks for another password.
    pub fn correct_password(&mut self) {
        self.scanning = false;
        self.selection.at = Self::PASS;
    }

    pub fn set_networks(&mut self, mut found: Vec<WifiAp>) {
        self.scanning = false;
        found.sort_by(|a, b| b.rssi.cmp(&a.rssi).then_with(|| a.ssid.cmp(&b.ssid)));
        let mut networks: Vec<WifiAp> = Vec::new();
        for network in found {
            if !network.ssid.is_empty()
                && networks.len() < Self::MAX_NETWORKS
                && !networks.iter().any(|n| n.ssid == network.ssid)
            {
                networks.push(network);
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
        cfg.wifi_ssid = String::from(self.ssid.text());
        cfg.wifi_pass = String::from(self.pass.text());
    }

    fn join(&mut self) -> WifiAction {
        // WPA has no shorter ones.
        if self.ssid.text().trim().is_empty() {
            self.selection.at = Self::SSID;
            self.message = String::from("Choose a network, or type its name");
        } else if (1..8).contains(&self.pass.text().len()) {
            self.selection.at = Self::PASS;
            self.message = String::from("Passwords have at least 8 characters");
        } else {
            return WifiAction::Join;
        }
        WifiAction::Redraw
    }

    fn choose(&mut self, idx: usize) -> WifiAction {
        let Some(network) = self.found().get(idx) else {
            return self.scan();
        };
        let ssid = network.ssid.clone();
        if ssid != self.ssid.text() {
            let known = self.known.iter().find(|k| k.ssid == ssid);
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

    pub fn handle_key(&mut self, key: Key) -> WifiAction {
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
            (Key::Esc | Key::F(1), _) if self.mandatory => {
                self.message = String::from("Nothing works without Wi-Fi yet: join a network");
                WifiAction::Redraw
            }
            (Key::Esc | Key::F(1), _) => WifiAction::Back,
            (Key::Enter, Self::SSID) => {
                self.selection.at = Self::PASS;
                WifiAction::Redraw
            }
            (Key::Enter, Self::PASS | Self::JOIN) => self.join(),
            (Key::Enter, at) => self.choose(at - Self::NETWORKS),
            (Key::Char('r' | 'R'), _) => self.scan(),
            _ => WifiAction::None,
        }
    }

    /// `joined` is the network we are in.
    #[must_use]
    pub fn view<'a>(&'a self, joined: Option<&'a str>) -> View<'a> {
        let at = self.selection.at;
        let field = |label, input, idx| Row {
            field: Some(match input {
                Some(input) => TextInput::field(input, "", at == idx, idx == Self::PASS),
                None => crate::ui::Field::default(),
            }),
            ..Row::new(label)
        };
        let mut rows = alloc::vec![
            field("Network", Some(&self.ssid), Self::SSID),
            field("Password", Some(&self.pass), Self::PASS),
            Row::new("Join").tone(Tone::Good),
            Row::default(),
            Row::heading("Networks nearby"),
        ];
        for network in self.found() {
            let (bars, tone) = match network.rssi {
                -55.. => ("▂▄▆█", Tone::Good),
                -67..-55 => ("▂▄▆  ", Tone::Good),
                -78..-67 => ("▂▄    ", Tone::Warn),
                _ => ("▂      ", Tone::Warn),
            };
            let note = if joined == Some(network.ssid.as_str()) {
                "connected"
            } else if self.known.iter().any(|k| k.ssid == network.ssid) {
                "saved"
            } else {
                ""
            };
            rows.push(Row::new(network.ssid.as_str()).detail(note).badge(bars, tone));
        }
        let scan = if self.scanning { "Scanning…" } else { "Scan again" };
        rows.push(Row::new(scan).tone(Tone::Dim));
        let selected = if at < Self::NETWORKS { at } else { at + 2 };
        let hints: &'static [Hint<'static>] = match at {
            Self::SSID => &[("Enter", "Next"), ("Ctrl+U", "Clear"), ("↑↓", "Move"), ("Esc", "Back")],
            Self::PASS => &[("Enter", "Join"), ("Ctrl+U", "Clear"), ("↑↓", "Move"), ("Esc", "Back")],
            Self::JOIN => &[("Enter", "Join"), ("R", "Scan"), ("↑↓", "Move"), ("Esc", "Back")],
            _ => &[("Enter", "Choose"), ("R", "Scan"), ("↑↓", "Move"), ("Esc", "Back")],
        };
        View {
            title: Cow::Borrowed("Wi-Fi"),
            status: Cow::Borrowed(joined.unwrap_or("Not connected")),
            status_tone: if joined.is_some() { Tone::Good } else { Tone::Warn },
            rows,
            selected: Some(selected),
            info: if self.message.is_empty() && at == Self::PASS {
                Cow::Borrowed("Leave it empty if the network has none")
            } else {
                Cow::Borrowed(&self.message)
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

pub struct ServersPage {
    pub cfg: PicoConfig,
    pub selection: Selection,
    /// The selected server is deleted if this is confirmed.
    pub deleting: bool,
}

impl ServersPage {
    #[must_use]
    pub fn new(cfg: PicoConfig) -> Self {
        Self { cfg, selection: Selection::default(), deleting: false }
    }

    pub fn handle_key(&mut self, key: Key) -> ServersAction {
        let at = self.selection.at;
        let count = self.cfg.servers.len();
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
            Key::Esc | Key::F(1) => ServersAction::Back,
            Key::Enter if at < count => ServersAction::Open(at),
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
    pub fn view(&self, state: impl Fn(usize) -> Option<ServerConnState>) -> View<'_> {
        let at = self.selection.at;
        let count = self.cfg.servers.len();
        let mut info = (Cow::Borrowed(""), Tone::Dim);
        let mut rows = Vec::new();
        for (idx, server) in self.cfg.servers.iter().enumerate() {
            let state = state(idx).unwrap_or(ServerConnState::Disconnected);
            let (icon, badge, tone) = server_look(&state);
            if let (ServerConnState::Error(error), true) = (state, idx == at) {
                info = (Cow::Owned(error), Tone::Warn);
            }
            let name = server.display_name();
            let endpoint = server.endpoint_label();
            rows.push(
                Row::new(name)
                    .icon(icon, tone)
                    .detail(if endpoint == name { String::new() } else { endpoint })
                    .badge(badge, tone),
            );
        }
        rows.push(Row::new("Add a server").icon('＋', Tone::Good).tone(Tone::Good));
        if self.deleting {
            let name = self.cfg.servers.get(at).map_or("", RexServerProfile::display_name);
            info = (Cow::Owned(format!("Delete {name}? What runs there goes on")), Tone::Warn);
        }
        View {
            title: Cow::Borrowed("Servers"),
            status: Cow::Borrowed(""),
            status_tone: Tone::Dim,
            rows,
            selected: Some(at),
            info: info.0,
            info_tone: info.1,
            hints: if self.deleting {
                &[("Enter", "Delete"), ("Esc", "Keep")]
            } else if at < count {
                &[
                    ("Enter", "Connect"),
                    ("E", "Edit"),
                    ("D", "Delete"),
                    ("N", "Add"),
                    ("Esc", "Back"),
                ]
            } else {
                &[("Enter", "Add"), ("Esc", "Back")]
            },
        }
    }
}

/// Icon, state and color of a server.
#[must_use]
pub const fn server_look(state: &ServerConnState) -> (char, &'static str, Tone) {
    match state {
        ServerConnState::Connected => ('◆', "Connected", Tone::Good),
        ServerConnState::Connecting => ('◈', "Connecting…", Tone::Session),
        ServerConnState::Disconnected => ('◇', "Offline", Tone::Dim),
        ServerConnState::Error(_) => ('◇', "Failed", Tone::Warn),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormAction {
    None,
    Redraw,
    Back,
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
    error: &'static str,
    /// What was typed is lost if this is confirmed.
    discarding: bool,
}

impl ServerForm {
    const HOST: usize = 0;
    const USER: usize = 1;
    const PASS: usize = 2;
    const NAME: usize = 3;
    const KIND: usize = 4;
    const SAVE: usize = 5;
    const LABELS: [&str; 4] = ["Address", "User", "Password", "Name"];

    #[must_use]
    pub fn new(index: Option<usize>, profile: RexServerProfile) -> Self {
        let inputs = [&profile.host, &profile.user, &profile.pass, &profile.alias];
        Self {
            index,
            inputs: inputs.map(|text| TextInput::new(text)),
            kind: profile.kind,
            original: profile,
            selection: Selection::default(),
            error: "",
            discarding: false,
        }
    }

    /// For a device of the Tailscale network, whose user is all that is missing.
    #[must_use]
    pub fn for_device(name: &str, address: Ipv4Addr) -> Self {
        let mut form = Self::new(
            None,
            RexServerProfile {
                alias: String::from(name),
                host: address.to_string(),
                ..RexServerProfile::default()
            },
        );
        form.selection.at = Self::USER;
        form
    }

    #[must_use]
    pub fn profile(&self) -> RexServerProfile {
        let text = |at: usize| String::from(self.inputs[at].text());
        RexServerProfile {
            alias: text(Self::NAME),
            host: text(Self::HOST),
            user: text(Self::USER),
            pass: text(Self::PASS),
            kind: self.kind,
        }
    }

    /// What is wrong with it, and where.
    fn check(profile: &RexServerProfile) -> Result<(), (usize, &'static str)> {
        let address = profile.ws_addr().unwrap_or(profile.host.trim());
        let (ip, port) = address.split_once(':').unwrap_or((address, "22"));
        if address.is_empty() {
            Err((Self::HOST, "The address is missing"))
        } else if ip.parse::<Ipv4Addr>().is_err() || port.parse::<u16>().is_err() {
            Err((Self::HOST, "This has to be an IP address, such as 192.168.1.50"))
        } else if profile.is_ws() && profile.kind == ServerKind::HerdrCore {
            Err((Self::HOST, "herdr-core needs SSH, not ws://"))
        } else if !profile.is_ws() && profile.user.trim().is_empty() {
            Err((Self::USER, "SSH needs a user"))
        } else {
            Ok(())
        }
    }

    pub fn handle_key(&mut self, key: Key) -> FormAction {
        if core::mem::take(&mut self.discarding) {
            return match key {
                Key::Enter | Key::Char('y' | 'Y') => FormAction::Back,
                _ => FormAction::Redraw,
            };
        }
        let at = self.selection.at;
        if self.inputs.get_mut(at).is_some_and(|input| input.handle_key(key)) {
            self.error = "";
            return FormAction::Redraw;
        }
        if let Some(moved) = self.selection.handle_key(key, Self::SAVE + 1) {
            return if moved { FormAction::Redraw } else { FormAction::None };
        }
        match key {
            Key::Esc | Key::F(1) if self.profile() != self.original => {
                self.discarding = true;
                FormAction::Redraw
            }
            Key::Esc | Key::F(1) => FormAction::Back,
            Key::Enter if at == Self::SAVE => {
                let profile = self.profile();
                match Self::check(&profile) {
                    Ok(()) => FormAction::Save(profile),
                    Err((field, error)) => {
                        self.selection.at = field;
                        self.error = error;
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

    #[must_use]
    pub fn view(&self) -> View<'_> {
        let at = self.selection.at;
        let mut rows: Vec<Row<'_>> = Vec::new();
        for (idx, (label, input)) in Self::LABELS.iter().zip(&self.inputs).enumerate() {
            let placeholder = match idx {
                Self::HOST => "192.168.1.50",
                Self::NAME => "optional",
                _ => "",
            };
            let field = input.field(placeholder, at == idx, idx == Self::PASS);
            rows.push(Row { field: Some(field), ..Row::new(*label) });
        }
        rows.push(Row::new("Runs").value(self.kind.label()));
        rows.push(Row::default());
        rows.push(Row::new("Save and connect").tone(Tone::Good));
        let help = match at {
            Self::HOST => "IP or IP:port for SSH, ws://IP:port for Rex without it",
            Self::USER => "Your name on the server, for SSH",
            Self::PASS => "Leave it empty to use /PICOTERM/SSH.KEY on the card",
            Self::NAME => "What to call it in the list",
            Self::KIND => "Which program has the terminals",
            _ => "",
        };
        let (info, info_tone) = if self.discarding {
            ("Leave without saving?", Tone::Warn)
        } else if self.error.is_empty() {
            (help, Tone::Dim)
        } else {
            (self.error, Tone::Warn)
        };
        View {
            title: Cow::Borrowed(if self.index.is_some() { "Edit server" } else { "New server" }),
            status: Cow::Borrowed(""),
            status_tone: Tone::Dim,
            rows,
            selected: Some(if at == Self::SAVE { at + 1 } else { at }),
            info: Cow::Borrowed(info),
            info_tone,
            hints: match at {
                _ if self.discarding => &[("Enter", "Leave"), ("Esc", "Go on editing")],
                Self::KIND => &[("←→", "Change"), ("Enter", "Next"), ("↑↓", "Move"), ("Esc", "Back")],
                Self::SAVE => &[("Enter", "Save"), ("↑↓", "Move"), ("Esc", "Back")],
                _ => &[("Enter", "Next"), ("Ctrl+U", "Clear"), ("↑↓", "Move"), ("Esc", "Back")],
            },
        }
    }
}

// ============================================================================
// Update
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateAction {
    None,
    Redraw,
    Back,
    /// Read this file from the server with this index.
    Start(usize, String),
}

/// Where to get a new firmware from.
pub struct UpdatePage {
    /// Index and name of those that can have it.
    servers: Vec<(usize, String)>,
    chosen: usize,
    file: TextInput,
    pub selection: Selection,
}

impl UpdatePage {
    const SERVER: usize = 0;
    const FILE: usize = 1;
    const START: usize = 2;

    /// Only SSH says who the server is and keeps others from changing what it sends.
    #[must_use]
    pub fn new(cfg: &PicoConfig) -> Self {
        let servers = cfg.servers.iter().enumerate().filter(|(_, s)| s.is_valid() && !s.is_ws());
        let servers: Vec<_> =
            servers.map(|(idx, server)| (idx, String::from(server.display_name()))).collect();
        Self {
            chosen: servers.iter().position(|(idx, _)| *idx == cfg.active_server).unwrap_or(0),
            servers,
            file: TextInput::new(&cfg.update_file),
            selection: Selection { at: Self::START, top: 0 },
        }
    }

    pub fn handle_key(&mut self, key: Key) -> UpdateAction {
        if matches!(key, Key::Esc | Key::F(1)) {
            return UpdateAction::Back;
        }
        if self.servers.is_empty() {
            return UpdateAction::None;
        }
        let at = self.selection.at;
        if at == Self::FILE && self.file.handle_key(key) {
            return UpdateAction::Redraw;
        }
        if let Some(moved) = self.selection.handle_key(key, Self::START + 1) {
            return if moved { UpdateAction::Redraw } else { UpdateAction::None };
        }
        let count = self.servers.len();
        match key {
            Key::Enter if at == Self::START => {
                let file = self.file.text().trim();
                if file.is_empty() {
                    self.selection.at = Self::FILE;
                    return UpdateAction::Redraw;
                }
                UpdateAction::Start(self.servers[self.chosen].0, String::from(file))
            }
            Key::Enter => {
                self.selection.at += 1;
                UpdateAction::Redraw
            }
            Key::Left if at == Self::SERVER => {
                self.chosen = (self.chosen + count - 1) % count;
                UpdateAction::Redraw
            }
            Key::Right if at == Self::SERVER => {
                self.chosen = (self.chosen + 1) % count;
                UpdateAction::Redraw
            }
            _ => UpdateAction::None,
        }
    }

    #[must_use]
    pub fn view(&self) -> View<'_> {
        let at = self.selection.at;
        let server = self.servers.get(self.chosen);
        let (rows, info, hints): (_, _, &[Hint<'_>]) = if let Some((_, name)) = server {
            let file = self.file.field("pico-term.uf2", at == Self::FILE, false);
            let rows = alloc::vec![
                Row::new("Server").value(name.as_str()),
                Row { field: Some(file), ..Row::new("File") },
                Row::default(),
                Row::new("Get it").tone(Tone::Good),
            ];
            let info = match at {
                Self::SERVER => "One that is reached over SSH",
                Self::FILE => "In your home folder there, or a whole path",
                _ => "Asks again before it installs anything",
            };
            let hints: &[Hint<'_>] = match at {
                Self::SERVER => &[("←→", "Change"), ("Enter", "Next"), ("↑↓", "Move"), ("Esc", "Back")],
                Self::FILE => &[("Enter", "Next"), ("Ctrl+U", "Clear"), ("↑↓", "Move"), ("Esc", "Back")],
                _ => &[("Enter", "Get it"), ("↑↓", "Move"), ("Esc", "Back")],
            };
            (rows, info, hints)
        } else {
            let row = Row::new("This needs a server that is reached over SSH").tone(Tone::Dim);
            (alloc::vec![row], "", &[("Esc", "Back")])
        };
        View {
            title: Cow::Borrowed("Update"),
            status: Cow::Borrowed(""),
            status_tone: Tone::Dim,
            rows,
            selected: server.map(|_| if at == Self::START { at + 1 } else { at }),
            info: Cow::Borrowed(info),
            info_tone: Tone::Dim,
            hints,
        }
    }
}

// ============================================================================
// Keys
// ============================================================================

/// Headings have no key.
const KEYS: &[(&str, &str)] = &[
    ("", "List of panes"),
    ("Enter", "Open the pane, connect, fold or unfold"),
    ("F2-F10", "Open the pane with that key"),
    ("F1", "Back to the last pane"),
    ("← →", "Fold and unfold"),
    ("PgUp PgDn", "Page up and down (Shift+↑ Shift+↓)"),
    ("/", "Find a pane by its name, session or server"),
    ("N", "New shell in this session, or a new session"),
    ("X", "Close the pane"),
    ("R", "Read the list again"),
    ("", "Settings"),
    ("S", "All settings"),
    ("C", "Servers"),
    ("W", "Wi-Fi"),
    ("T", "Dark or light theme"),
    ("F", "Text size"),
    ("", "In a terminal"),
    ("F1", "List of panes"),
    ("F2-F10", "Switch to that pane"),
    ("Shift+← →", "To the pane before or after in the list"),
    ("Shift+Esc", "To the pane with news, or the one before"),
    ("Shift+↑", "Scroll back; Esc returns"),
    ("Ctrl+Space", "Chinese input, also Shift+Space"),
    ("", "For the program in it"),
    ("Alt+F1-F10", "F1 to F10"),
    ("Ctrl+Tab", "Shift+Tab"),
    ("Shift+Enter", "New line, where Enter sends"),
    ("Ctrl Alt ←→", "Move by words"),
    ("Alt+Bksp", "Delete a word"),
];

pub struct HelpPage {
    pub top: usize,
}

impl HelpPage {
    /// Returns whether to go back, or `None` if the key does nothing.
    pub fn handle_key(&mut self, key: Key, visible: usize) -> Option<bool> {
        let last = KEYS.len().saturating_sub(visible);
        let to = match key {
            Key::Esc | Key::F(1) | Key::Enter | Key::Char('?' | 'q' | 'Q') => return Some(true),
            Key::Up => self.top.saturating_sub(1),
            Key::Down => self.top + 1,
            Key::PageUp | Key::Home => 0,
            Key::PageDown | Key::End => last,
            _ => return None,
        };
        self.top = to.min(last);
        Some(false)
    }

    #[must_use]
    pub fn view(&self) -> View<'static> {
        let row = |&(key, does): &(&'static str, &'static str)| {
            if key.is_empty() {
                Row::heading(does)
            } else {
                Row::new(format!("  {key}")).fixed(does)
            }
        };
        View {
            title: Cow::Borrowed("Keys"),
            status: Cow::Borrowed(""),
            status_tone: Tone::Dim,
            rows: KEYS.iter().map(row).collect(),
            selected: None,
            info: Cow::Borrowed(""),
            info_tone: Tone::Dim,
            hints: &[("Esc", "Back"), ("↑↓", "Scroll")],
        }
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        wifi_page_joins_what_is_chosen,
        server_form_checks_what_was_typed,
        servers_are_deleted_only_when_confirmed,
        settings_stay_in_range,
        updates_come_from_ssh_servers,
    ];

    fn type_text(text: &str, mut press: impl FnMut(Key)) {
        text.chars().for_each(|c| press(Key::Char(c)));
    }

    fn wifi_page_joins_what_is_chosen() {
        let mut cfg = PicoConfig::default();
        (cfg.wifi_ssid, cfg.wifi_pass) = (String::from("Phone"), String::from("phonephone"));
        cfg.remember_wifi();
        (cfg.wifi_ssid, cfg.wifi_pass) = (String::from("Home"), String::from("homehome"));
        let mut page = WifiPage::new(cfg.clone(), "", true);
        let ap = |ssid: &str, rssi| WifiAp { ssid: String::from(ssid), rssi };
        page.set_networks(alloc::vec![
            ap("Weak", -80),
            ap("Phone", -42),
            ap("Phone", -55),
            ap("", -30),
        ]);
        assert_eq!(page.found(), [ap("Phone", -42), ap("Weak", -80)]);
        // The list is what one wants, and it has a saved password.
        assert_eq!(page.selection.at, WifiPage::NETWORKS);
        assert_eq!(page.handle_key(Key::Enter), WifiAction::Redraw);
        assert_eq!(page.handle_key(Key::Enter), WifiAction::Join);
        page.apply(&mut cfg);
        assert_eq!((cfg.wifi_ssid.as_str(), cfg.wifi_pass.as_str()), ("Phone", "phonephone"));

        // That of another network does not stay.
        page.selection.at = WifiPage::NETWORKS + 1;
        page.handle_key(Key::Enter);
        assert_eq!((page.selection.at, page.pass.text()), (WifiPage::PASS, ""));
        type_text("short", |key| {
            page.handle_key(key);
        });
        assert_eq!(page.handle_key(Key::Enter), WifiAction::Redraw);
        assert_ne!(page.message, "");
        // `r` is a letter here, and scans elsewhere.
        assert_eq!(page.handle_key(Key::Char('r')), WifiAction::Redraw);
        page.handle_key(Key::Down);
        assert_eq!(page.handle_key(Key::Char('r')), WifiAction::Scan);
        assert_eq!(page.handle_key(Key::Esc), WifiAction::Redraw);
        page.mandatory = false;
        assert_eq!(page.handle_key(Key::Esc), WifiAction::Back);
        page.set_networks(Vec::new());
        assert_eq!(page.total(), WifiPage::NETWORKS + 1);
        assert_eq!(page.view(None).rows.len(), 6);
    }

    fn server_form_checks_what_was_typed() {
        let mut form = ServerForm::new(None, RexServerProfile::default());
        assert_eq!(form.handle_key(Key::Esc), FormAction::Back);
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

        // What was typed is not lost by accident.
        assert_eq!(form.handle_key(Key::Esc), FormAction::Redraw);
        assert_eq!(form.handle_key(Key::Esc), FormAction::Redraw);
        assert_eq!(form.handle_key(Key::Esc), FormAction::Redraw);
        assert_eq!(form.handle_key(Key::Enter), FormAction::Back);

        for (host, user, kind, field) in [
            ("ws://10.0.0.5:7297", "", ServerKind::Rex, None),
            ("ws://10.0.0.5:7297", "me", ServerKind::HerdrCore, Some(ServerForm::HOST)),
            ("10.0.0.5:x", "me", ServerKind::Rex, Some(ServerForm::HOST)),
            (" 10.0.0.5 ", "me", ServerKind::Rex, None),
            ("", "me", ServerKind::Rex, Some(ServerForm::HOST)),
        ] {
            let profile = RexServerProfile {
                host: String::from(host),
                user: String::from(user),
                kind,
                ..RexServerProfile::default()
            };
            assert_eq!(ServerForm::check(&profile).err().map(|e| e.0), field, "{host}");
        }
    }

    fn servers_are_deleted_only_when_confirmed() {
        let mut cfg = PicoConfig::default();
        cfg.servers.push(RexServerProfile::default());
        let mut page = ServersPage::new(cfg);
        assert_eq!(page.handle_key(Key::Enter), ServersAction::Open(0));
        for (answer, action) in [(Key::Esc, ServersAction::Redraw), (Key::Enter, ServersAction::Delete(0))] {
            assert_eq!(page.handle_key(Key::Char('d')), ServersAction::Redraw);
            assert_eq!(page.handle_key(answer), action);
        }
        page.handle_key(Key::Down);
        assert_eq!(page.handle_key(Key::Char('d')), ServersAction::None);
        assert_eq!(page.handle_key(Key::Enter), ServersAction::New);
        assert_eq!(page.view(|_| None).rows.len(), 2);
    }

    fn settings_stay_in_range() {
        let mut page = SettingsPage::new(PicoConfig::default(), Vec::new());
        page.selection.at = SettingsPage::SCREEN_LIGHT;
        for _ in 0..50 {
            assert_eq!(page.handle_key(Key::Left), SettingsAction::Changed);
        }
        assert_eq!(page.cfg.screen_light, 0);
        for _ in 0..50 {
            page.handle_key(Key::Right);
        }
        assert_eq!(page.cfg.screen_light, 100);
        page.handle_key(Key::Enter);
        assert_eq!(page.cfg.screen_light, 0);
        page.selection.at = SettingsPage::KEY_LIGHT;
        page.handle_key(Key::Right);
        assert_eq!(page.cfg.key_light, PicoConfig::default().key_light + 10);
        // Each thing to select has its row.
        for (at, label) in [(0, "Theme"), (4, "Sound"), (5, "Wi-Fi"), (7, "Tailscale"), (8, "Keys"), (9, "Update")] {
            page.selection.at = at;
            let view = page.view();
            assert_eq!(view.rows[view.selected.unwrap()].label, label);
        }
    }

    fn updates_come_from_ssh_servers() {
        let mut cfg = PicoConfig::default();
        let mut page = UpdatePage::new(&cfg);
        assert_eq!(page.handle_key(Key::Enter), UpdateAction::None);
        assert_eq!(page.view().selected, None);
        for host in ["ws://10.0.0.5", "10.0.0.6", "10.0.0.7"] {
            cfg.servers.push(RexServerProfile { host: String::from(host), ..RexServerProfile::default() });
        }
        cfg.active_server = 2;
        page = UpdatePage::new(&cfg);
        let file = String::from("pico-term.uf2");
        assert_eq!(page.handle_key(Key::Enter), UpdateAction::Start(2, file));
        page.handle_key(Key::Home);
        page.handle_key(Key::Right);
        page.handle_key(Key::Down);
        page.handle_key(Key::Ctrl('u'));
        page.handle_key(Key::Down);
        // It needs a name.
        assert_eq!(page.handle_key(Key::Enter), UpdateAction::Redraw);
        type_text("/a", |key| {
            page.handle_key(key);
        });
        page.handle_key(Key::Enter);
        assert_eq!(page.handle_key(Key::Enter), UpdateAction::Start(1, String::from("/a")));
        assert_eq!(page.handle_key(Key::Esc), UpdateAction::Back);
    }
}
