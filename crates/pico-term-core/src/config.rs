//! What the user set: Wi-Fi, servers, and how things look and sound. It is kept as JSON on the SD
//! card at `/PICOTERM/CONFIG.JSN`. The pages that change it are in [`pages`](crate::pages).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::font::FontSize;
use crate::i18n::{Language, Text};
use crate::ime::InputMethod;
use crate::text;

/// UI & Rex terminal color scheme (`Dark` or `Light`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

impl ThemeMode {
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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServerKind {
    #[default]
    Rex,
    /// herdr-core, reached with `hc connect` over SSH.
    HerdrCore,
}

impl ServerKind {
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

    /// The kind of server that has this [`RexServerProfile::server_id`].
    #[must_use]
    pub fn of_server_id(server_id: &str) -> Self {
        if server_id.starts_with(HERDR_CORE_ID_PREFIX) { Self::HerdrCore } else { Self::Rex }
    }
}

const HERDR_CORE_ID_PREFIX: &str = "herdr-core|";

/// One saved Rex server connection profile with a user-defined alias.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RexServerProfile {
    /// Human-friendly alias shown in the row of the server in the homepage tree
    /// (e.g. `"MacBook"`, `"Home Lab"`, `"Local"`).
    #[serde(default)]
    pub alias: String,
    /// Target host:
    /// - SSH (default): `"192.168.1.50"` or `"192.168.1.50:2222"`
    /// - Plain LAN WebSocket: `"ws://192.168.1.50:7297"`
    #[serde(default)]
    pub host: String,
    /// SSH username (unused for `ws://`).
    #[serde(default)]
    pub user: String,
    /// SSH password (optional if `/PICOTERM/SSH.KEY` or host SSH key is used).
    #[serde(default)]
    pub pass: String,
    #[serde(default)]
    pub kind: ServerKind,
    /// The fingerprint of its SSH host key, as `ssh-keygen -l` shows it, once the user said that it is
    /// the right one. Another key is refused.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host_key: String,
}

impl RexServerProfile {
    /// Stable key identifying a server endpoint (preserved across alias edits & list reorders).
    #[must_use]
    pub fn server_id(&self) -> String {
        let prefix = match self.kind {
            ServerKind::Rex => "",
            ServerKind::HerdrCore => HERDR_CORE_ID_PREFIX,
        };
        format!("{prefix}{}|{}|{}", self.host.trim(), self.user.trim(), self.pass)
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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiNetwork {
    pub ssid: String,
    #[serde(default)]
    pub pass: String,
}

/// A pane that has one of the keys `F6` to `F10`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneTag {
    /// 6 to 10.
    pub key: u8,
    /// [`RexServerProfile::server_id`].
    pub server: String,
    pub block: String,
}

/// Everything that is kept, in the JSON file on the SD card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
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
    #[serde(skip_serializing_if = "core::ops::Not::not")]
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
    // Legacy single-server fields (auto-migrated into `servers` on load).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub ssh_host: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub ssh_user: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub ssh_pass: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub ws_server: String,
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
            ssh_host: String::new(),
            ssh_user: String::new(),
            ssh_pass: String::new(),
            ws_server: String::new(),
        }
    }
}

impl PicoConfig {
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

    #[must_use]
    pub fn from_json_bytes(bytes: &[u8]) -> Self {
        let mut cfg: Self = serde_json::from_slice(bytes).unwrap_or_default();
        cfg.migrate_legacy();
        cfg
    }

    fn migrate_legacy(&mut self) {
        if self.servers.is_empty() {
            if !self.ssh_host.trim().is_empty() {
                self.servers.push(RexServerProfile {
                    alias: String::new(),
                    host: self.ssh_host.trim().to_string(),
                    user: self.ssh_user.trim().to_string(),
                    pass: self.ssh_pass.clone(),
                    kind: ServerKind::Rex,
                    host_key: String::new(),
                });
                self.active_server = 0;
            } else if !self.ws_server.trim().is_empty() {
                let raw = self.ws_server.trim();
                let host =
                    if raw.starts_with("ws://") { raw.to_string() } else { format!("ws://{raw}") };
                self.servers.push(RexServerProfile {
                    alias: String::new(),
                    host,
                    user: String::new(),
                    pass: String::new(),
                    kind: ServerKind::Rex,
                    host_key: String::new(),
                });
                self.active_server = 0;
            }
        }
        self.ssh_host.clear();
        self.ssh_user.clear();
        self.ssh_pass.clear();
        self.ws_server.clear();
        if !self.servers.is_empty() && self.active_server >= self.servers.len() {
            self.active_server = 0;
        }
    }

    #[must_use]
    pub fn to_json_bytes(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(self).unwrap_or_default()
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

    /// Inserts or updates a server profile and marks it active.
    pub fn upsert_server(
        &mut self,
        edit_idx: Option<usize>,
        mut profile: RexServerProfile,
    ) -> usize {
        profile.alias = profile.alias.trim().to_string();
        profile.host = profile.host.trim().to_string();
        profile.user = profile.user.trim().to_string();

        if let Some(idx) = edit_idx.filter(|&idx| idx < self.servers.len()) {
            self.replace_server(idx, profile);
            return idx;
        }
        if let Some(existing) = self.servers.iter().position(|s| {
            s.host == profile.host && s.user == profile.user && s.kind == profile.kind
        }) {
            if profile.host_key.is_empty() {
                profile.host_key.clone_from(&self.servers[existing].host_key);
            }
            self.replace_server(existing, profile);
            return existing;
        }
        self.servers.push(profile);
        let idx = self.servers.len() - 1;
        self.active_server = idx;
        idx
    }

    /// Notes that this is the key of the server. Returns which one that is, if it is still there.
    pub fn trust_key(&mut self, server_id: &str, fingerprint: String) -> Option<usize> {
        let idx = self.servers.iter().position(|server| server.server_id() == server_id)?;
        self.servers[idx].host_key = fingerprint;
        Some(idx)
    }

    /// Its panes keep their tags, also if the address or the password is another one now.
    fn replace_server(&mut self, idx: usize, profile: RexServerProfile) {
        let new_id = profile.server_id();
        let old_id = core::mem::replace(&mut self.servers[idx], profile).server_id();
        for tag in self.tags.iter_mut().filter(|tag| tag.server == old_id) {
            tag.server.clone_from(&new_id);
        }
        self.active_server = idx;
    }

    /// Gives the pane this key, instead of the one that it had and of the pane that had the key. If
    /// that is what it has already, takes it away. Returns whether the pane has the key now.
    pub fn toggle_tag(&mut self, key: u8, server_id: &str, block_id: &str) -> bool {
        let tag = PaneTag { key, server: server_id.to_string(), block: block_id.to_string() };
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
    ];

    fn config_survives_the_card() {
        let mut cfg = PicoConfig {
            wifi_ssid: String::from("Home"),
            theme: ThemeMode::Light,
            font: FontSize::Px10,
            screen_light: 30,
            sound: false,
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
        let rex_id = RexServerProfile { kind: ServerKind::Rex, ..profile.clone() }.server_id();
        assert_ne!(profile.server_id(), rex_id);
        for id in [&rex_id, &profile.server_id()] {
            assert_eq!(ServerKind::of_server_id(id) == ServerKind::Rex, *id == rex_id);
        }
        assert_eq!(cfg.upsert_server(None, profile), 0);
        assert_eq!(cfg.active_profile().unwrap().tree_label(), "MacBook · user@192.168.1.50 [hc]");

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
        let ids: Vec<String> = cfg.servers.iter().map(RexServerProfile::server_id).collect();
        let tags = |cfg: &PicoConfig| -> Vec<(u8, String)> {
            cfg.tags.iter().map(|tag| (tag.key, tag.block.clone())).collect()
        };
        let tag = |key, block: &str| (key, String::from(block));

        assert!(cfg.toggle_tag(6, &ids[0], "a"));
        assert!(cfg.toggle_tag(7, &ids[1], "a"));
        // The key goes to another pane, and the pane gets another key.
        assert!(cfg.toggle_tag(6, &ids[0], "b"));
        assert!(cfg.toggle_tag(8, &ids[0], "b"));
        assert_eq!(tags(&cfg), [tag(7, "a"), tag(8, "b")]);
        assert_eq!(PicoConfig::from_json_bytes(&cfg.to_json_bytes()), cfg);
        // Once more takes it away.
        assert!(!cfg.toggle_tag(7, &ids[1], "a"));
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
        assert_eq!(cfg.trust_key(&id, String::from("SHA256:a")), Some(1));
        assert_eq!(cfg.trust_key("gone", String::from("SHA256:b")), None);
        assert_eq!(PicoConfig::from_json_bytes(&cfg.to_json_bytes()), cfg);
        // Adding it once more is no way around the question.
        assert_eq!(cfg.upsert_server(None, server("10.0.0.6")), 1);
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
    }
}
