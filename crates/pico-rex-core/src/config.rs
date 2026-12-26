//! `#![no_std]` runtime Wi-Fi & Rex server configuration (`PicoConfig`),
//! plus interactive 8px-aligned screen state machines for:
//! - **`W` — Wi-Fi Configuration (`WifiConfigState`)**: SSID, password, CYW43/host AP scan.
//! - **`C` — Rex Server Configuration (`ServerConfigState`)**: server alias, host/SSH/WS
//!   credentials, and multi-server profile list.
//!
//! Persisted as JSON at `/PICO-REX/CONFIG.JSON` on PicoCalc's TF card, with zero
//! compile-time credential environment variables.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::font::FontSize;
use crate::key::Key;

/// UI & Rex terminal color scheme (`Dark` or `Light`), toggled with `T` on the homepage
/// and persisted in `CONFIG.JSON`.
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
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dark => "Dark",
            Self::Light => "Light",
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
        if server_id.starts_with(HERDR_CORE_ID_PREFIX) {
            Self::HerdrCore
        } else {
            Self::Rex
        }
    }
}

const HERDR_CORE_ID_PREFIX: &str = "herdr-core|";

/// One saved Rex server connection profile with a user-defined alias.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RexServerProfile {
    /// Human-friendly alias shown as the server root node in the homepage tree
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
    /// SSH password (optional if `/PICO-REX/ID_ED25519` or host SSH key is used).
    #[serde(default)]
    pub pass: String,
    #[serde(default)]
    pub kind: ServerKind,
}

impl RexServerProfile {
    /// Stable key identifying a server endpoint (preserved across alias edits & list reorders).
    #[must_use]
    pub fn server_id(&self) -> String {
        let prefix = match self.kind {
            ServerKind::Rex => "",
            ServerKind::HerdrCore => HERDR_CORE_ID_PREFIX,
        };
        format!(
            "{prefix}{}|{}|{}",
            self.host.trim(),
            self.user.trim(),
            self.pass
        )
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
        "(unnamed)"
    }

    /// Compact address summary (e.g. `user@192.168.1.50`, with ` [hc]` for herdr-core, or `ws://...`).
    #[must_use]
    pub fn endpoint_label(&self) -> String {
        let h = self.host.trim();
        if self.is_ws() {
            return h.to_string();
        }
        let u = self.user.trim();
        let mut label = if !u.is_empty() && !h.is_empty() {
            format!("{u}@{h}")
        } else {
            h.to_string()
        };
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
            String::from("(unnamed)")
        }
    }
}

/// Persisted Wi-Fi and Rex server configuration (JSON on TF card / host disk).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PicoConfig {
    #[serde(default)]
    pub wifi_ssid: String,
    #[serde(default)]
    pub wifi_pass: String,
    #[serde(default)]
    pub servers: Vec<RexServerProfile>,
    #[serde(default)]
    pub active_server: usize,
    #[serde(default)]
    pub theme: ThemeMode,
    #[serde(default)]
    pub font: FontSize,
    /// Whether servers at Tailscale's addresses (100.64.0.0/10) are reached through Tailscale.
    #[serde(default)]
    pub tailscale: bool,
    // Legacy single-server fields (auto-migrated into `servers` on load).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ssh_host: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ssh_user: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ssh_pass: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ws_server: String,
}

impl PicoConfig {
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
                });
                self.active_server = 0;
            } else if !self.ws_server.trim().is_empty() {
                let raw = self.ws_server.trim();
                let host = if raw.starts_with("ws://") {
                    raw.to_string()
                } else {
                    format!("ws://{raw}")
                };
                self.servers.push(RexServerProfile {
                    alias: String::new(),
                    host,
                    user: String::new(),
                    pass: String::new(),
                    kind: ServerKind::Rex,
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

    #[must_use]
    pub fn has_rex_target(&self) -> bool {
        self.active_profile().is_some()
    }

    /// Inserts or updates a server profile and marks it active.
    pub fn upsert_server(&mut self, edit_idx: Option<usize>, mut profile: RexServerProfile) -> usize {
        profile.alias = profile.alias.trim().to_string();
        profile.host = profile.host.trim().to_string();
        profile.user = profile.user.trim().to_string();

        if let Some(idx) = edit_idx
            && let Some(slot) = self.servers.get_mut(idx)
        {
            *slot = profile;
            self.active_server = idx;
            return idx;
        }
        if let Some(existing) = self.servers.iter().position(|s| {
            s.host == profile.host && s.user == profile.user && s.kind == profile.kind
        }) {
            self.servers[existing] = profile;
            self.active_server = existing;
            return existing;
        }
        self.servers.push(profile);
        let idx = self.servers.len() - 1;
        self.active_server = idx;
        idx
    }

    pub fn remove_server(&mut self, idx: usize) {
        if idx >= self.servers.len() {
            return;
        }
        self.servers.remove(idx);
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

// ============================================================================
// Page 1 (`W`): Wi-Fi Configuration
// ============================================================================

pub const WIFI_FIELD_SSID: usize = 0;
pub const WIFI_FIELD_PASS: usize = 1;
pub const WIFI_ACTION_SAVE: usize = 2;
pub const WIFI_ACTION_SCAN: usize = 3;
pub const WIFI_AP_LIST_START: usize = 4;

pub const WIFI_FIELD_LABELS: [&str; 2] = ["Wi-Fi SSID", "Wi-Fi Pass"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiConfigAction {
    None,
    Redraw,
    Back,
    ScanWifi,
    SaveAndConnect,
}

/// Stateful controller for the 8px-aligned Wi-Fi configuration page (`W`).
pub struct WifiConfigState {
    pub cfg: PicoConfig,
    pub selected: usize,
    pub editing: bool,
    pub scanned_aps: Vec<WifiAp>,
    pub status_msg: String,
    /// When true, `Esc`/`F1` is disabled because Wi-Fi is required before connecting.
    pub mandatory: bool,
}

impl WifiConfigState {
    pub fn new(cfg: PicoConfig, status_msg: impl Into<String>, mandatory: bool) -> Self {
        Self {
            cfg,
            selected: WIFI_FIELD_SSID,
            editing: false,
            scanned_aps: Vec::new(),
            status_msg: status_msg.into(),
            mandatory,
        }
    }

    #[must_use]
    pub fn total_items(&self) -> usize {
        WIFI_AP_LIST_START + self.scanned_aps.len()
    }

    #[must_use]
    pub fn field_value(&self, idx: usize) -> &str {
        match idx {
            WIFI_FIELD_SSID => &self.cfg.wifi_ssid,
            WIFI_FIELD_PASS => &self.cfg.wifi_pass,
            _ => "",
        }
    }

    fn field_value_mut(&mut self, idx: usize) -> Option<&mut String> {
        match idx {
            WIFI_FIELD_SSID => Some(&mut self.cfg.wifi_ssid),
            WIFI_FIELD_PASS => Some(&mut self.cfg.wifi_pass),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_secret_field(idx: usize) -> bool {
        idx == WIFI_FIELD_PASS
    }

    pub fn set_scanned_aps(&mut self, mut aps: Vec<WifiAp>) {
        aps.sort_by(|a, b| b.rssi.cmp(&a.rssi).then_with(|| a.ssid.cmp(&b.ssid)));
        let mut dedup: Vec<WifiAp> = Vec::new();
        for ap in aps {
            if ap.ssid.is_empty() {
                continue;
            }
            if !dedup.iter().any(|x| x.ssid == ap.ssid) {
                dedup.push(ap);
                if dedup.len() >= 24 {
                    break;
                }
            }
        }
        let n = dedup.len();
        self.scanned_aps = dedup;
        self.status_msg = if n == 0 {
            String::from("No Wi-Fi networks found")
        } else {
            format!("Found {n} Wi-Fi network(s)")
        };
        if self.selected >= self.total_items() {
            self.selected = self.total_items().saturating_sub(1);
        }
    }

    pub fn handle_key(&mut self, key: Key) -> WifiConfigAction {
        if self.editing {
            match key {
                Key::Esc => {
                    self.editing = false;
                    return WifiConfigAction::Redraw;
                }
                Key::Enter | Key::Tab => {
                    self.editing = false;
                    if self.selected < WIFI_ACTION_SAVE {
                        self.selected += 1;
                    }
                    return WifiConfigAction::Redraw;
                }
                Key::Up => {
                    self.editing = false;
                    if self.selected > 0 {
                        self.selected -= 1;
                    }
                    return WifiConfigAction::Redraw;
                }
                Key::Down => {
                    self.editing = false;
                    if self.selected + 1 < self.total_items() {
                        self.selected += 1;
                    }
                    return WifiConfigAction::Redraw;
                }
                Key::Backspace => {
                    if let Some(s) = self.field_value_mut(self.selected) {
                        s.pop();
                    }
                    return WifiConfigAction::Redraw;
                }
                Key::Ctrl('u') => {
                    if let Some(s) = self.field_value_mut(self.selected) {
                        s.clear();
                    }
                    return WifiConfigAction::Redraw;
                }
                Key::Char(c) if !c.is_control() => {
                    if let Some(s) = self.field_value_mut(self.selected)
                        && s.len() < 64
                    {
                        s.push(c);
                    }
                    return WifiConfigAction::Redraw;
                }
                _ => return WifiConfigAction::None,
            }
        }

        match key {
            Key::Esc | Key::F(1) => {
                if self.mandatory {
                    WifiConfigAction::None
                } else {
                    WifiConfigAction::Back
                }
            }
            Key::Up => {
                if self.selected > 0 {
                    self.selected -= 1;
                    WifiConfigAction::Redraw
                } else {
                    WifiConfigAction::None
                }
            }
            Key::Down | Key::Tab => {
                if self.selected + 1 < self.total_items() {
                    self.selected += 1;
                    WifiConfigAction::Redraw
                } else {
                    WifiConfigAction::None
                }
            }
            Key::Enter => match self.selected {
                WIFI_FIELD_SSID..=WIFI_FIELD_PASS => {
                    self.editing = true;
                    WifiConfigAction::Redraw
                }
                WIFI_ACTION_SAVE => WifiConfigAction::SaveAndConnect,
                WIFI_ACTION_SCAN => WifiConfigAction::ScanWifi,
                idx if idx >= WIFI_AP_LIST_START => {
                    let ap_idx = idx - WIFI_AP_LIST_START;
                    if let Some(ap) = self.scanned_aps.get(ap_idx) {
                        self.cfg.wifi_ssid = ap.ssid.clone();
                        self.status_msg = format!("Selected SSID: {}", ap.ssid);
                        self.selected = WIFI_FIELD_PASS;
                        self.editing = true;
                        WifiConfigAction::Redraw
                    } else {
                        WifiConfigAction::None
                    }
                }
                _ => WifiConfigAction::None,
            },
            Key::Backspace if self.selected <= WIFI_FIELD_PASS => {
                self.editing = true;
                if let Some(s) = self.field_value_mut(self.selected) {
                    s.pop();
                }
                WifiConfigAction::Redraw
            }
            Key::Char(c) if !c.is_control() && self.selected <= WIFI_FIELD_PASS => {
                self.editing = true;
                if let Some(s) = self.field_value_mut(self.selected)
                    && s.len() < 64
                {
                    s.push(c);
                }
                WifiConfigAction::Redraw
            }
            _ => WifiConfigAction::None,
        }
    }
}

// ============================================================================
// Page 2 (`C`): Rex Server Connection & Alias Manager
// ============================================================================

pub const SRV_FIELD_ALIAS: usize = 0;
pub const SRV_FIELD_HOST: usize = 1;
pub const SRV_FIELD_USER: usize = 2;
pub const SRV_FIELD_PASS: usize = 3;
/// Not typed: `Enter`, `←` and `→` switch it.
pub const SRV_FIELD_KIND: usize = 4;
pub const SRV_ACTION_SAVE_CONNECT: usize = 5;
pub const SRV_ACTION_NEW: usize = 6;
pub const SRV_ACTION_TAILSCALE: usize = 7;
pub const SRV_LIST_START: usize = 8;

pub const SRV_FIELD_LABELS: [&str; 5] = ["Alias", "Host", "SSH User", "SSH Pass", "Server"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerConfigAction {
    None,
    Redraw,
    Back,
    /// Save `draft` into `cfg.servers` (updating `editing_server_idx` or adding new) and connect.
    SaveAndConnect,
    /// Switch directly to saved server at `idx` and connect.
    ConnectSaved(usize),
    /// Delete saved server at `idx` and persist config.
    DeleteSaved(usize),
    /// Jump to Wi-Fi configuration page (useful while offline).
    OpenWifi,
    OpenTailscale,
}

/// Stateful controller for the 8px-aligned Rex Server configuration page (`C`).
pub struct ServerConfigState {
    pub cfg: PicoConfig,
    /// Draft server being edited in the top form.
    pub draft: RexServerProfile,
    /// Index in `cfg.servers` being edited, or `None` when adding a brand-new server.
    pub editing_server_idx: Option<usize>,
    pub selected: usize,
    pub editing: bool,
    pub status_msg: String,
    /// When true, `Esc`/`F1` is disabled because no Rex server is connected yet.
    pub mandatory: bool,
}

impl ServerConfigState {
    pub fn new(cfg: PicoConfig, status_msg: impl Into<String>, mandatory: bool) -> Self {
        let (editing_server_idx, draft) = if let Some(p) = cfg.active_profile() {
            let idx = if cfg.active_server < cfg.servers.len() {
                cfg.active_server
            } else {
                0
            };
            (Some(idx), p.clone())
        } else {
            (None, RexServerProfile::default())
        };
        Self {
            cfg,
            draft,
            editing_server_idx,
            selected: SRV_FIELD_ALIAS,
            editing: false,
            status_msg: status_msg.into(),
            mandatory,
        }
    }

    #[must_use]
    pub fn total_items(&self) -> usize {
        SRV_LIST_START + self.cfg.servers.len()
    }

    #[must_use]
    pub fn field_value(&self, idx: usize) -> &str {
        match idx {
            SRV_FIELD_ALIAS => &self.draft.alias,
            SRV_FIELD_HOST => &self.draft.host,
            SRV_FIELD_USER => &self.draft.user,
            SRV_FIELD_PASS => &self.draft.pass,
            SRV_FIELD_KIND => self.draft.kind.label(),
            _ => "",
        }
    }

    fn field_value_mut(&mut self, idx: usize) -> Option<&mut String> {
        match idx {
            SRV_FIELD_ALIAS => Some(&mut self.draft.alias),
            SRV_FIELD_HOST => Some(&mut self.draft.host),
            SRV_FIELD_USER => Some(&mut self.draft.user),
            SRV_FIELD_PASS => Some(&mut self.draft.pass),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_secret_field(idx: usize) -> bool {
        idx == SRV_FIELD_PASS
    }

    pub fn load_server_into_form(&mut self, idx: usize) {
        if let Some(p) = self.cfg.servers.get(idx).cloned() {
            self.status_msg = format!("Editing: {}", p.display_name());
            self.draft = p;
            self.editing_server_idx = Some(idx);
            self.selected = SRV_FIELD_ALIAS;
            self.editing = false;
        }
    }

    pub fn start_new_server(&mut self) {
        self.draft = RexServerProfile::default();
        self.editing_server_idx = None;
        self.selected = SRV_FIELD_ALIAS;
        self.editing = true;
        self.status_msg = String::from("New server: enter Alias & Host");
    }

    pub fn handle_key(&mut self, key: Key) -> ServerConfigAction {
        if self.editing {
            match key {
                Key::Esc => {
                    self.editing = false;
                    return ServerConfigAction::Redraw;
                }
                Key::Enter | Key::Tab => {
                    self.editing = false;
                    if self.selected < SRV_ACTION_SAVE_CONNECT {
                        self.selected += 1;
                    }
                    return ServerConfigAction::Redraw;
                }
                Key::Up => {
                    self.editing = false;
                    if self.selected > 0 {
                        self.selected -= 1;
                    }
                    return ServerConfigAction::Redraw;
                }
                Key::Down => {
                    self.editing = false;
                    if self.selected + 1 < self.total_items() {
                        self.selected += 1;
                    }
                    return ServerConfigAction::Redraw;
                }
                Key::Backspace => {
                    if let Some(s) = self.field_value_mut(self.selected) {
                        s.pop();
                    }
                    return ServerConfigAction::Redraw;
                }
                Key::Ctrl('u') => {
                    if let Some(s) = self.field_value_mut(self.selected) {
                        s.clear();
                    }
                    return ServerConfigAction::Redraw;
                }
                Key::Char(c) if !c.is_control() => {
                    if let Some(s) = self.field_value_mut(self.selected)
                        && s.len() < 64
                    {
                        s.push(c);
                    }
                    return ServerConfigAction::Redraw;
                }
                _ => return ServerConfigAction::None,
            }
        }

        match key {
            Key::Esc | Key::F(1) => {
                if self.mandatory {
                    ServerConfigAction::None
                } else {
                    ServerConfigAction::Back
                }
            }
            Key::Up => {
                if self.selected > 0 {
                    self.selected -= 1;
                    ServerConfigAction::Redraw
                } else {
                    ServerConfigAction::None
                }
            }
            Key::Down | Key::Tab => {
                if self.selected + 1 < self.total_items() {
                    self.selected += 1;
                    ServerConfigAction::Redraw
                } else {
                    ServerConfigAction::None
                }
            }
            Key::Enter | Key::Left | Key::Right if self.selected == SRV_FIELD_KIND => {
                self.draft.kind = self.draft.kind.toggle();
                ServerConfigAction::Redraw
            }
            Key::Enter => match self.selected {
                SRV_FIELD_ALIAS..=SRV_FIELD_PASS => {
                    self.editing = true;
                    ServerConfigAction::Redraw
                }
                SRV_ACTION_SAVE_CONNECT => {
                    if self.draft.is_valid() {
                        ServerConfigAction::SaveAndConnect
                    } else {
                        self.status_msg = String::from("Host cannot be empty");
                        ServerConfigAction::Redraw
                    }
                }
                SRV_ACTION_NEW => {
                    self.start_new_server();
                    ServerConfigAction::Redraw
                }
                SRV_ACTION_TAILSCALE => ServerConfigAction::OpenTailscale,
                idx if idx >= SRV_LIST_START => {
                    let srv_idx = idx - SRV_LIST_START;
                    if srv_idx < self.cfg.servers.len() {
                        ServerConfigAction::ConnectSaved(srv_idx)
                    } else {
                        ServerConfigAction::None
                    }
                }
                _ => ServerConfigAction::None,
            },
            Key::Char('e' | 'E') if self.selected >= SRV_LIST_START => {
                let srv_idx = self.selected - SRV_LIST_START;
                if srv_idx < self.cfg.servers.len() {
                    self.load_server_into_form(srv_idx);
                    ServerConfigAction::Redraw
                } else {
                    ServerConfigAction::None
                }
            }
            Key::Char('d' | 'D') | Key::Delete if self.selected >= SRV_LIST_START => {
                let srv_idx = self.selected - SRV_LIST_START;
                if srv_idx < self.cfg.servers.len() {
                    ServerConfigAction::DeleteSaved(srv_idx)
                } else {
                    ServerConfigAction::None
                }
            }
            Key::Char('w' | 'W') if self.selected >= SRV_ACTION_SAVE_CONNECT => {
                ServerConfigAction::OpenWifi
            }
            Key::Backspace if self.selected <= SRV_FIELD_PASS => {
                self.editing = true;
                if let Some(s) = self.field_value_mut(self.selected) {
                    s.pop();
                }
                ServerConfigAction::Redraw
            }
            Key::Char(c) if !c.is_control() && self.selected <= SRV_FIELD_PASS => {
                self.editing = true;
                if let Some(s) = self.field_value_mut(self.selected)
                    && s.len() < 64
                {
                    s.push(c);
                }
                ServerConfigAction::Redraw
            }
            _ => ServerConfigAction::None,
        }
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use pico_rex_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        wifi_and_server_config_roundtrip_and_profiles,
    ];

    fn wifi_and_server_config_roundtrip_and_profiles() {
        // 1. Wi-Fi page editing + AP selection
        let mut wst = WifiConfigState::new(PicoConfig::default(), "Init", false);
        for c in "HomeWiFi".chars() {
            assert_eq!(wst.handle_key(Key::Char(c)), WifiConfigAction::Redraw);
        }
        assert!(wst.editing);
        assert_eq!(wst.handle_key(Key::Enter), WifiConfigAction::Redraw);
        assert_eq!(wst.selected, WIFI_FIELD_PASS);
        for c in "pass123".chars() {
            wst.handle_key(Key::Char(c));
        }
        wst.handle_key(Key::Enter);
        assert_eq!(wst.cfg.wifi_ssid, "HomeWiFi");
        assert_eq!(wst.cfg.wifi_pass, "pass123");

        wst.set_scanned_aps(alloc::vec![
            WifiAp { ssid: "Weak".into(), rssi: -80 },
            WifiAp { ssid: "Strong".into(), rssi: -42 },
            WifiAp { ssid: "Strong".into(), rssi: -55 },
        ]);
        assert_eq!(wst.scanned_aps.len(), 2);
        assert_eq!(wst.scanned_aps[0].ssid, "Strong");
        wst.selected = WIFI_AP_LIST_START;
        wst.editing = false;
        assert_eq!(wst.handle_key(Key::Enter), WifiConfigAction::Redraw);
        assert_eq!(wst.cfg.wifi_ssid, "Strong");
        assert_eq!(wst.selected, WIFI_FIELD_PASS);
        assert!(wst.editing);

        // 2. Server page alias + multi-server upsert + JSON roundtrip
        let mut sst = ServerConfigState::new(wst.cfg.clone(), "Init", false);
        for c in "MacBook".chars() {
            sst.handle_key(Key::Char(c));
        }
        sst.handle_key(Key::Enter); // moves to Host
        for c in "192.168.1.50".chars() {
            sst.handle_key(Key::Char(c));
        }
        sst.handle_key(Key::Enter); // moves to User
        for c in "user".chars() {
            sst.handle_key(Key::Char(c));
        }
        sst.handle_key(Key::Enter); // moves to Pass
        sst.handle_key(Key::Down); // moves to Server
        assert_eq!(sst.field_value(SRV_FIELD_KIND), "Rex");
        let rex_id = sst.draft.server_id();
        assert_eq!(sst.handle_key(Key::Char('x')), ServerConfigAction::None);
        assert_eq!(sst.handle_key(Key::Enter), ServerConfigAction::Redraw);
        assert_eq!(sst.field_value(SRV_FIELD_KIND), "herdr-core");
        assert_ne!(sst.draft.server_id(), rex_id);
        for id in [&rex_id, &sst.draft.server_id()] {
            assert_eq!(ServerKind::of_server_id(id) == ServerKind::Rex, *id == rex_id);
        }
        sst.handle_key(Key::Down); // moves to Save & Connect
        assert_eq!(sst.selected, SRV_ACTION_SAVE_CONNECT);
        assert_eq!(sst.handle_key(Key::Enter), ServerConfigAction::SaveAndConnect);

        let idx = sst.cfg.upsert_server(sst.editing_server_idx, sst.draft.clone());
        assert_eq!(idx, 0);
        assert_eq!(
            sst.cfg.active_profile().unwrap().tree_label(),
            "MacBook · user@192.168.1.50 [hc]"
        );

        sst.cfg.theme = ThemeMode::Light;
        sst.cfg.font = FontSize::Px10;
        let json = sst.cfg.to_json_bytes();
        let parsed = PicoConfig::from_json_bytes(&json);
        assert_eq!(parsed, sst.cfg);
        assert_eq!(parsed.servers[0].kind, ServerKind::HerdrCore);
        assert_eq!(parsed.theme, ThemeMode::Light);

        // 3. Legacy single-server JSON migrates cleanly into `servers[0]` (default Dark theme)
        let legacy = br#"{"wifi_ssid":"Net","ssh_host":"10.0.0.5","ssh_user":"bob"}"#;
        let migrated = PicoConfig::from_json_bytes(legacy);
        assert_eq!(migrated.servers.len(), 1);
        assert_eq!(migrated.servers[0].host, "10.0.0.5");
        assert_eq!(migrated.servers[0].user, "bob");
        // Servers saved before there was a choice are Rex servers.
        let old = PicoConfig::from_json_bytes(br#"{"servers":[{"host":"10.0.0.5"}]}"#);
        assert_eq!(old.servers[0].kind, ServerKind::Rex);
        assert_eq!((migrated.theme, migrated.font), (ThemeMode::Dark, FontSize::Px8));
    }
}
