//! What the user set: Wi-Fi, servers, and how things look and sound. It is kept as JSON on the SD
//! card at `/PICOTERM/CONFIG.JSN`. The pages that change it are in [`pages`](crate::pages).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;

use crate::font::FontSize;
use crate::i18n::{Language, Text};
use crate::ime::InputMethod;
use crate::json::{Array, Json, Object, Quoted, array_at, number_at, str_at, string_at};
use crate::text;

/// The most bytes of a host, name or password.
pub const MAX_TEXT: usize = 64;
/// The most servers that are saved.
pub const MAX_SERVERS: usize = 8;

/// Which of the `choices` it is that the string at `key` names.
fn choice_at<T: Copy, const N: usize>(
    value: Json<'_>,
    key: &str,
    choices: [T; N],
    name: fn(T) -> &'static str,
) -> Option<T> {
    let chosen = str_at(value, key)?;
    choices.into_iter().find(|choice| chosen == name(*choice))
}

/// UI & Rex terminal color scheme (`Dark` or `Light`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

impl ThemeMode {
    pub const ALL: [Self; 2] = [Self::Dark, Self::Light];

    #[must_use]
    pub const fn toggle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }

    #[must_use]
    pub const fn as_scheme(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    #[must_use]
    pub const fn label(self) -> Text {
        match self {
            Self::Dark => text::DARK,
            Self::Light => text::LIGHT,
        }
    }
}

/// What a saved server runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ServerKind {
    #[default]
    Rex,
    /// herdr-core, reached with `hc connect` over SSH.
    HerdrCore,
}

impl ServerKind {
    /// What the configuration calls it.
    const fn key(self) -> &'static str {
        match self {
            Self::Rex => "rex",
            Self::HerdrCore => "herdr-core",
        }
    }

    #[must_use]
    pub const fn toggle(self) -> Self {
        match self {
            Self::Rex => Self::HerdrCore,
            Self::HerdrCore => Self::Rex,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rex => "Rex",
            Self::HerdrCore => "herdr-core",
        }
    }
}

/// Which server something is on, see [`RexServerProfile::server_id`]. It has a hash of what makes a
/// server another one, so it can be copied and says nothing about the password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerId {
    kind: ServerKind,
    hash: u64,
}

impl ServerId {
    const HERDR_CORE_PREFIX: &str = "herdr-core|";

    /// `text` is what the saved tags of panes call the server.
    #[must_use]
    pub fn of(text: &str) -> Self {
        match text.strip_prefix(Self::HERDR_CORE_PREFIX) {
            Some(rest) => Self::new(ServerKind::HerdrCore, rest),
            None => Self::new(ServerKind::Rex, text),
        }
    }

    pub(crate) const fn new(kind: ServerKind, text: &str) -> Self {
        Self { kind, hash: 0xcbf2_9ce4_8422_2325 }.and(text)
    }

    /// With more text at the end. This is FNV-1a.
    const fn and(mut self, text: &str) -> Self {
        let mut rest = text.as_bytes();
        while let [byte, after @ ..] = rest {
            self.hash = (self.hash ^ *byte as u64).wrapping_mul(0x0100_0000_01b3);
            rest = after;
        }
        self
    }

    #[must_use]
    pub const fn kind(self) -> ServerKind {
        self.kind
    }

    /// A hash for something on the server. Those of different kinds can be on the same computer.
    pub(crate) const fn hash_of(self, inside: &str) -> u64 {
        self.and("|").and(self.kind.key()).and("|").and(inside).hash
    }
}

/// One saved Rex server connection profile with a user-defined alias.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RexServerProfile {
    /// Human-friendly alias shown in the row of the server in the homepage tree
    /// (e.g. `"MacBook"`, `"Home Lab"`, `"Local"`).
    pub alias: String,
    /// Target host:
    /// - SSH (default): `"192.168.1.50"` or `"192.168.1.50:2222"`
    /// - Plain LAN WebSocket: `"ws://192.168.1.50:7297"`
    pub host: String,
    /// SSH username (unused for `ws://`).
    pub user: String,
    /// SSH password (optional if `/PICOTERM/SSH.KEY` or host SSH key is used).
    pub pass: String,
    pub kind: ServerKind,
    /// The fingerprint of its SSH host key, as `ssh-keygen -l` shows it, once the user said that it is
    /// the right one. Another key is refused.
    pub host_key: String,
}

impl RexServerProfile {
    fn read(server: Json<'_>) -> Self {
        let kinds = [ServerKind::Rex, ServerKind::HerdrCore];
        Self {
            alias: string_at(server, "alias"),
            host: string_at(server, "host"),
            user: string_at(server, "user"),
            pass: string_at(server, "pass"),
            kind: choice_at(server, "kind", kinds, ServerKind::key).unwrap_or_default(),
            host_key: string_at(server, "host_key"),
        }
    }

    fn write(&self) -> Object {
        let written = Object::new()
            .text("alias", &self.alias)
            .text("host", &self.host)
            .text("user", &self.user)
            .text("pass", &self.pass)
            .text("kind", self.kind.key());
        if self.host_key.is_empty() { written } else { written.text("host_key", &self.host_key) }
    }

    /// Stable key identifying a server endpoint (preserved across alias edits & list reorders).
    #[must_use]
    pub fn server_id(&self) -> ServerId {
        self.id_parts().into_iter().fold(ServerId::new(self.kind, ""), ServerId::and)
    }

    fn id_parts(&self) -> [&str; 5] {
        [self.host.trim(), "|", self.user.trim(), "|", &self.pass]
    }

    /// What tags of its panes call it, see [`ServerId::of`].
    fn id_text(&self) -> String {
        let prefix = match self.kind {
            ServerKind::Rex => "",
            ServerKind::HerdrCore => ServerId::HERDR_CORE_PREFIX,
        };
        [prefix, &self.id_parts().concat()].concat()
    }

    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self.host.trim().is_empty()
    }

    #[must_use]
    pub fn is_ws(&self) -> bool {
        self.host.trim().starts_with("ws://")
    }

    #[must_use]
    pub fn ws_addr(&self) -> Option<&str> {
        self.host
            .trim()
            .strip_prefix("ws://")
            .map(|s| s.split('/').next().unwrap_or("").trim())
            .filter(|s| !s.is_empty())
    }

    #[must_use]
    pub fn display_name(&self) -> &str {
        let a = self.alias.trim();
        if !a.is_empty() {
            return a;
        }
        let h = self.host.trim();
        if !h.is_empty() {
            return h;
        }
        text::UNNAMED.get()
    }

    /// Compact address summary (e.g. `user@192.168.1.50`, with ` [hc]` for herdr-core, or `ws://...`).
    #[must_use]
    pub fn endpoint_label(&self) -> String {
        let h = self.host.trim();
        if self.is_ws() {
            return h.to_string();
        }
        let u = self.user.trim();
        let mut label =
            if !u.is_empty() && !h.is_empty() { format!("{u}@{h}") } else { h.to_string() };
        if self.kind == ServerKind::HerdrCore {
            label.push_str(" [hc]");
        }
        label
    }

    /// Label shown on the Server node in the homepage tree (`Alias · user@host` or `user@host`).
    #[must_use]
    pub fn tree_label(&self) -> String {
        let ep = self.endpoint_label();
        let a = self.alias.trim();
        if !a.is_empty() && !ep.is_empty() && a != ep {
            format!("{a} · {ep}")
        } else if !a.is_empty() {
            a.to_string()
        } else if !ep.is_empty() {
            ep
        } else {
            text::UNNAMED.into()
        }
    }
}

/// A Wi-Fi network that was joined before.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WifiNetwork {
    pub ssid: String,
    pub pass: String,
}

/// A pane that has one of the keys `F6` to `F10`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneTag {
    /// 6 to 10.
    pub key: u8,
    pub server: ServerId,
    pub block: String,
}

/// Everything that is kept, in the JSON file on the SD card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PicoConfig {
    pub wifi_ssid: String,
    pub wifi_pass: String,
    pub servers: Vec<RexServerProfile>,
    pub active_server: usize,
    pub theme: ThemeMode,
    pub font: FontSize,
    /// `None` until it was chosen.
    pub language: Option<Language>,
    /// Those that `Ctrl+Space` goes through. `None` until they were chosen: the one of the language.
    pub inputs: Option<Vec<InputMethod>>,
    /// Whether servers at Tailscale's addresses (100.64.0.0/10) are reached through Tailscale.
    pub tailscale: bool,
    /// Set by the web page, which is in the Tailscale network itself. Not for a PicoCalc.
    pub web: bool,
    /// Networks joined before, the last one first.
    pub known_wifi: Vec<WifiNetwork>,
    /// Brightness in percent.
    pub screen_light: u8,
    pub key_light: u8,
    /// Whether bells and notifications make a sound.
    pub sound: bool,
    /// At most one for each key and each pane.
    pub tags: Vec<PaneTag>,
}

impl Default for PicoConfig {
    fn default() -> Self {
        Self {
            wifi_ssid: String::new(),
            wifi_pass: String::new(),
            servers: Vec::new(),
            active_server: 0,
            theme: ThemeMode::default(),
            font: FontSize::default(),
            language: None,
            inputs: None,
            tailscale: false,
            web: false,
            known_wifi: Vec::new(),
            screen_light: 70,
            key_light: 20,
            sound: true,
            tags: Vec::new(),
        }
    }
}

impl PicoConfig {
    /// The most bytes that the file has. All that can be typed fits.
    pub const MAX_FILE: usize = 16 * 1024;
    /// More than anyone needs, and little on the card.
    const MAX_KNOWN_WIFI: usize = 8;

    #[must_use]
    pub fn has_input(&self, method: InputMethod) -> bool {
        match &self.inputs {
            Some(inputs) => inputs.contains(&method),
            None => method == InputMethod::of_language(self.language.unwrap_or_default()),
        }
    }

    /// In the order of the settings.
    #[must_use]
    pub fn input_methods(&self) -> Vec<InputMethod> {
        InputMethod::ALL.into_iter().filter(|&method| self.has_input(method)).collect()
    }

    pub fn toggle_input(&mut self, method: InputMethod) {
        let is_on = |other: &InputMethod| self.has_input(*other) != (*other == method);
        self.inputs = Some(InputMethod::ALL.into_iter().filter(is_on).collect());
    }

    /// Notes that the network could be joined.
    pub fn remember_wifi(&mut self) {
        let network = WifiNetwork { ssid: self.wifi_ssid.clone(), pass: self.wifi_pass.clone() };
        self.known_wifi.retain(|known| known.ssid != network.ssid);
        self.known_wifi.insert(0, network);
        self.known_wifi.truncate(Self::MAX_KNOWN_WIFI);
    }

    /// What is missing in it, or damaged, is as in a new one.
    #[must_use]
    pub fn from_json_bytes(bytes: &[u8]) -> Self {
        let Some(json) = Json::parse(bytes) else {
            return Self::default();
        };
        let new = Self::default();
        let yes = |key, otherwise| json.get(key).map_or(otherwise, Json::is_true);
        let inputs = json.get("inputs").filter(|inputs| !inputs.is_null()).map(|inputs| {
            let is_in = |method: &InputMethod| {
                inputs.items().filter_map(Json::as_str).any(|name| name == method.key())
            };
            InputMethod::ALL.into_iter().filter(is_in).collect()
        });
        let mut cfg = Self {
            wifi_ssid: string_at(json, "wifi_ssid"),
            wifi_pass: string_at(json, "wifi_pass"),
            servers: array_at(json, "servers").map(RexServerProfile::read).collect(),
            active_server: number_at(json, "active_server").unwrap_or_default(),
            theme: choice_at(json, "theme", ThemeMode::ALL, ThemeMode::as_scheme)
                .unwrap_or_default(),
            font: choice_at(json, "font", FontSize::ALL, FontSize::key).unwrap_or_default(),
            language: choice_at(json, "language", Language::ALL, Language::key),
            inputs,
            tailscale: yes("tailscale", new.tailscale),
            web: yes("web", new.web),
            known_wifi: array_at(json, "known_wifi")
                .map(|known| WifiNetwork {
                    ssid: string_at(known, "ssid"),
                    pass: string_at(known, "pass"),
                })
                .collect(),
            screen_light: number_at(json, "screen_light").unwrap_or(new.screen_light),
            key_light: number_at(json, "key_light").unwrap_or(new.key_light),
            sound: yes("sound", new.sound),
            tags: array_at(json, "tags")
                .filter_map(|tag| {
                    let key = number_at(tag, "key")?;
                    Some(PaneTag {
                        key,
                        server: ServerId::of(&string_at(tag, "server")),
                        block: string_at(tag, "block"),
                    })
                })
                .collect(),
        };
        if cfg.servers.is_empty() {
            cfg.servers.extend(Self::read_only_server(json));
        }
        if cfg.active_server >= cfg.servers.len() {
            cfg.active_server = 0;
        }
        cfg
    }

    /// The server of a configuration from when there was only one.
    fn read_only_server(json: Json<'_>) -> Option<RexServerProfile> {
        let text = |key| Some(string_at(json, key).trim().to_string()).filter(|it| !it.is_empty());
        if let Some(host) = text("ssh_host") {
            let (user, pass) = (text("ssh_user").unwrap_or_default(), string_at(json, "ssh_pass"));
            return Some(RexServerProfile { host, user, pass, ..Default::default() });
        }
        let address = text("ws_server")?;
        let host = if address.starts_with("ws://") { address } else { format!("ws://{address}") };
        Some(RexServerProfile { host, ..Default::default() })
    }

    /// With a line for each member, as people may edit it.
    #[must_use]
    pub fn to_json_bytes(&self) -> Vec<u8> {
        let mut json = String::new();
        let mut line = |key: &str, value: &dyn core::fmt::Display| {
            let before = if json.is_empty() { "{" } else { "," };
            // Nothing here fails.
            let _ = write!(json, "{before}\n  \"{key}\": {value}");
        };
        line("wifi_ssid", &Quoted(Some(&self.wifi_ssid)));
        line("wifi_pass", &Quoted(Some(&self.wifi_pass)));
        line("servers", &Array(self.servers.iter().map(RexServerProfile::write)));
        line("active_server", &self.active_server);
        line("theme", &Quoted(Some(self.theme.as_scheme())));
        line("font", &Quoted(Some(self.font.key())));
        line("language", &Quoted(self.language.map(Language::key)));
        if let Some(inputs) = &self.inputs {
            line("inputs", &Array(inputs.iter().map(|method| Quoted(Some(method.key())))));
        }
        line("tailscale", &self.tailscale);
        if self.web {
            line("web", &true);
        }
        let known =
            |known: &WifiNetwork| Object::new().text("ssid", &known.ssid).text("pass", &known.pass);
        line("known_wifi", &Array(self.known_wifi.iter().map(known)));
        line("screen_light", &self.screen_light);
        line("key_light", &self.key_light);
        line("sound", &self.sound);
        let tag = |tag: &PaneTag| {
            let server = self.servers.iter().find(|server| server.server_id() == tag.server)?;
            let written = Object::new().with("key", tag.key);
            Some(written.text("server", &server.id_text()).text("block", &tag.block))
        };
        line("tags", &Array(self.tags.iter().filter_map(tag)));
        json += "\n}\n";
        json.into_bytes()
    }

    #[must_use]
    pub fn has_wifi(&self) -> bool {
        !self.wifi_ssid.trim().is_empty()
    }

    #[must_use]
    pub fn active_profile(&self) -> Option<&RexServerProfile> {
        self.servers
            .get(self.active_server)
            .or_else(|| self.servers.first())
            .filter(|p| p.is_valid())
    }

    /// Inserts or updates a server profile and marks it active. `None` if there are [`MAX_SERVERS`].
    pub fn upsert_server(
        &mut self,
        edit_idx: Option<usize>,
        mut profile: RexServerProfile,
    ) -> Option<usize> {
        profile.alias = profile.alias.trim().to_string();
        profile.host = profile.host.trim().to_string();
        profile.user = profile.user.trim().to_string();

        if let Some(idx) = edit_idx.filter(|&idx| idx < self.servers.len()) {
            self.replace_server(idx, profile);
            return Some(idx);
        }
        if let Some(existing) = self.servers.iter().position(|s| {
            s.host == profile.host && s.user == profile.user && s.kind == profile.kind
        }) {
            if profile.host_key.is_empty() {
                profile.host_key.clone_from(&self.servers[existing].host_key);
            }
            self.replace_server(existing, profile);
            return Some(existing);
        }
        if self.is_full() {
            return None;
        }
        self.servers.push(profile);
        let idx = self.servers.len() - 1;
        self.active_server = idx;
        Some(idx)
    }

    /// Whether no other server can be added. A configuration from before may have more of them, which
    /// stay.
    #[must_use]
    pub const fn is_full(&self) -> bool {
        self.servers.len() >= MAX_SERVERS
    }

    /// Notes that this is the key of the server. Returns which one that is, if it is still there.
    pub fn trust_key(&mut self, server_id: ServerId, fingerprint: String) -> Option<usize> {
        let idx = self.servers.iter().position(|server| server.server_id() == server_id)?;
        self.servers[idx].host_key = fingerprint;
        Some(idx)
    }

    /// Its panes keep their tags, also if the address or the password is another one now.
    fn replace_server(&mut self, idx: usize, profile: RexServerProfile) {
        let new_id = profile.server_id();
        let old_id = core::mem::replace(&mut self.servers[idx], profile).server_id();
        for tag in self.tags.iter_mut().filter(|tag| tag.server == old_id) {
            tag.server = new_id;
        }
        self.active_server = idx;
    }

    /// Gives the pane this key, instead of the one that it had and of the pane that had the key. If
    /// that is what it has already, takes it away. Returns whether the pane has the key now.
    pub fn toggle_tag(&mut self, key: u8, server_id: ServerId, block_id: &str) -> bool {
        let tag = PaneTag { key, server: server_id, block: block_id.to_string() };
        let is_new = !self.tags.contains(&tag);
        self.tags.retain(|t| t.key != key && (t.server != tag.server || t.block != tag.block));
        if is_new {
            self.tags.push(tag);
        }
        is_new
    }

    pub fn remove_server(&mut self, idx: usize) {
        if idx >= self.servers.len() {
            return;
        }
        let gone = self.servers.remove(idx).server_id();
        self.tags.retain(|tag| tag.server != gone);
        if self.servers.is_empty() {
            self.active_server = 0;
        } else if self.active_server >= self.servers.len() {
            self.active_server = self.servers.len() - 1;
        } else if idx < self.active_server {
            self.active_server -= 1;
        }
    }
}

/// One discovered Wi-Fi access point from a hardware/host scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiAp {
    pub ssid: String,
    pub rssi: i16,
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        config_survives_the_card,
        old_configs_still_work,
        tags_belong_to_one_pane_and_follow_its_server,
        host_keys_stay_with_their_server,
        the_longest_config_fits_the_file,
    ];

    fn the_longest_config_fits_the_file() {
        // Each of these takes two bytes in the file.
        let long = || "\"".repeat(MAX_TEXT);
        let mut cfg = PicoConfig::default();
        for _ in 0..=PicoConfig::MAX_KNOWN_WIFI {
            // Another name each time.
            cfg.wifi_ssid = format!("{}{}", cfg.known_wifi.len(), &long()[1..]);
            cfg.wifi_pass = long();
            cfg.remember_wifi();
        }
        for n in 0..MAX_SERVERS {
            let profile = RexServerProfile {
                alias: long(),
                host: format!("{n}{}", &long()[1..]),
                user: long(),
                pass: long(),
                kind: ServerKind::HerdrCore,
                host_key: format!("SHA256:{}", "x".repeat(43)),
            };
            cfg.upsert_server(None, profile);
        }
        for key in 6..=10 {
            let server_id = cfg.servers[0].server_id();
            cfg.toggle_tag(key, server_id, &format!("{key}{}", "x".repeat(2 * MAX_TEXT)));
        }
        assert_eq!((cfg.servers.len(), cfg.tags.len()), (MAX_SERVERS, 5));
        let json = cfg.to_json_bytes();
        assert!(json.len() <= PicoConfig::MAX_FILE, "{} bytes", json.len());
        assert_eq!(PicoConfig::from_json_bytes(&json), cfg);
    }

    fn config_survives_the_card() {
        let mut cfg = PicoConfig {
            wifi_ssid: String::from("Home"),
            theme: ThemeMode::Light,
            font: FontSize::Px10,
            screen_light: 30,
            sound: false,
            language: Some(Language::ZhHant),
            web: true,
            ..PicoConfig::default()
        };
        let profile = RexServerProfile {
            alias: String::from(" MacBook "),
            host: String::from("192.168.1.50"),
            user: String::from("user"),
            pass: String::new(),
            kind: ServerKind::HerdrCore,
            host_key: String::new(),
        };
        // Tags are saved with the text, from before there was a hash.
        assert_eq!(profile.id_text(), "herdr-core|192.168.1.50|user|");
        let rex = RexServerProfile { kind: ServerKind::Rex, ..profile.clone() };
        assert_ne!(profile.server_id(), rex.server_id());
        for profile in [&rex, &profile] {
            let id = profile.server_id();
            assert_eq!((id, id.kind()), (ServerId::of(&profile.id_text()), profile.kind));
        }
        assert_eq!(cfg.upsert_server(None, profile), Some(0));
        assert_eq!(cfg.active_profile().unwrap().tree_label(), "MacBook · user@192.168.1.50 [hc]");

        cfg.toggle_input(InputMethod::Japanese);
        for ssid in ["Home", "Phone", "Home"] {
            cfg.wifi_ssid = String::from(ssid);
            cfg.remember_wifi();
        }
        let known: Vec<_> = cfg.known_wifi.iter().map(|known| known.ssid.as_str()).collect();
        assert_eq!(known, ["Home", "Phone"]);
        assert_eq!(PicoConfig::from_json_bytes(&cfg.to_json_bytes()), cfg);
    }

    fn tags_belong_to_one_pane_and_follow_its_server() {
        let mut cfg = PicoConfig::default();
        let server = |host: &str| RexServerProfile {
            host: String::from(host),
            ..RexServerProfile::default()
        };
        cfg.upsert_server(None, server("10.0.0.5"));
        cfg.upsert_server(None, server("10.0.0.6"));
        let ids: Vec<ServerId> = cfg.servers.iter().map(RexServerProfile::server_id).collect();
        let tags = |cfg: &PicoConfig| -> Vec<(u8, String)> {
            cfg.tags.iter().map(|tag| (tag.key, tag.block.clone())).collect()
        };
        let tag = |key, block: &str| (key, String::from(block));

        assert!(cfg.toggle_tag(6, ids[0], "a"));
        assert!(cfg.toggle_tag(7, ids[1], "a"));
        // The key goes to another pane, and the pane gets another key.
        assert!(cfg.toggle_tag(6, ids[0], "b"));
        assert!(cfg.toggle_tag(8, ids[0], "b"));
        assert_eq!(tags(&cfg), [tag(7, "a"), tag(8, "b")]);
        assert_eq!(PicoConfig::from_json_bytes(&cfg.to_json_bytes()), cfg);
        // Once more takes it away.
        assert!(!cfg.toggle_tag(7, ids[1], "a"));
        assert_eq!(tags(&cfg), [tag(8, "b")]);

        let changed = RexServerProfile { pass: String::from("new"), ..server("10.0.0.5") };
        cfg.upsert_server(Some(0), changed);
        assert_eq!(cfg.tags[0].server, cfg.servers[0].server_id());
        cfg.remove_server(1);
        assert_eq!(cfg.tags.len(), 1);
        cfg.remove_server(0);
        assert_eq!(cfg.tags.len(), 0);
    }

    fn host_keys_stay_with_their_server() {
        let mut cfg = PicoConfig::default();
        let server = |host: &str| RexServerProfile {
            host: String::from(host),
            ..RexServerProfile::default()
        };
        cfg.upsert_server(None, server("10.0.0.5"));
        cfg.upsert_server(None, server("10.0.0.6"));
        let id = cfg.servers[1].server_id();
        assert_eq!(cfg.trust_key(id, String::from("SHA256:a")), Some(1));
        assert_eq!(cfg.trust_key(ServerId::of("gone"), String::from("SHA256:b")), None);
        assert_eq!(PicoConfig::from_json_bytes(&cfg.to_json_bytes()), cfg);
        // Adding it once more is no way around the question.
        assert_eq!(cfg.upsert_server(None, server("10.0.0.6")), Some(1));

        // Only so many can be added, but those that are there can still be changed.
        for host in 7..=12 {
            assert!(cfg.upsert_server(None, server(&format!("10.0.0.{host}"))).is_some());
        }
        assert_eq!((cfg.servers.len(), cfg.is_full()), (MAX_SERVERS, true));
        assert_eq!(cfg.upsert_server(None, server("10.0.0.13")), None);
        assert_eq!(cfg.upsert_server(None, server("10.0.0.6")), Some(1));
        assert_eq!(cfg.upsert_server(Some(2), server("10.0.0.13")), Some(2));
        assert_eq!([0, 1].map(|at| cfg.servers[at].host_key.as_str()), ["", "SHA256:a"]);
    }

    fn old_configs_still_work() {
        // Legacy single-server JSON migrates cleanly into `servers[0]` (default Dark theme)
        let legacy = br#"{"wifi_ssid":"Net","ssh_host":"10.0.0.5","ssh_user":"bob"}"#;
        let migrated = PicoConfig::from_json_bytes(legacy);
        assert_eq!(migrated.servers.len(), 1);
        assert_eq!(migrated.servers[0].host, "10.0.0.5");
        assert_eq!(migrated.servers[0].user, "bob");
        // Servers saved before there was a choice are Rex servers.
        let old = PicoConfig::from_json_bytes(br#"{"servers":[{"host":"10.0.0.5"}]}"#);
        assert_eq!(old.servers[0].kind, ServerKind::Rex);
        assert_eq!((migrated.theme, migrated.font), (ThemeMode::Dark, FontSize::Px10));
        assert_eq!((migrated.screen_light, migrated.sound), (70, true));
        let web_socket = PicoConfig::from_json_bytes(br#"{"ws_server":"10.0.0.5:7297"}"#);
        assert_eq!(web_socket.servers[0].host, "ws://10.0.0.5:7297");
        // What is wrong does not take the rest with it.
        let damaged = br#"{"wifi_ssid":"Net","theme":7,"font":"9px","servers":[3],"active_server":4,"tags":[{}]}"#;
        let damaged = PicoConfig::from_json_bytes(damaged);
        let servers = alloc::vec![RexServerProfile::default()];
        let want = PicoConfig { wifi_ssid: String::from("Net"), servers, ..PicoConfig::default() };
        assert_eq!(damaged, want);
        assert_eq!(PicoConfig::from_json_bytes(b"{\"wifi_ssid\":\"Net\""), PicoConfig::default());
    }
}
