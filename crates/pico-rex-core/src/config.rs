//! `#![no_std]` runtime Wi-Fi & Rex connection configuration (`PicoConfig`)
//! and interactive 8px-aligned configuration screen state (`WifiConfigState`).
//!
//! Persisted as JSON at `/PICO-REX/CONFIG.JSON` on PicoCalc's TF card (and
//! `~/.config/pico-rex/config.json` in the macOS simulator), eliminating all
//! compile-time credential environment variables.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::key::Key;

/// Persisted Wi-Fi and Rex host configuration (JSON on TF card / host disk).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PicoConfig {
    #[serde(default)]
    pub wifi_ssid: String,
    #[serde(default)]
    pub wifi_pass: String,
    /// Rex SSH host (`"192.168.1.50"` or `"192.168.1.50:22"`).
    #[serde(default)]
    pub ssh_host: String,
    #[serde(default)]
    pub ssh_user: String,
    #[serde(default)]
    pub ssh_pass: String,
    /// Optional plain LAN WebSocket fallback (`"192.168.1.50:7297"`), used only when `ssh_host` is empty.
    #[serde(default)]
    pub ws_server: String,
}

impl PicoConfig {
    pub fn from_json_bytes(bytes: &[u8]) -> Self {
        serde_json::from_slice(bytes).unwrap_or_default()
    }

    pub fn to_json_bytes(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(self).unwrap_or_default()
    }

    pub fn has_wifi(&self) -> bool {
        !self.wifi_ssid.trim().is_empty()
    }

    pub fn has_rex_target(&self) -> bool {
        !self.ssh_host.trim().is_empty() || !self.ws_server.trim().is_empty()
    }
}

/// One discovered Wi-Fi access point from a hardware/host scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiAp {
    pub ssid: String,
    pub rssi: i16,
}

/// Index mapping of rows inside `WifiConfigState`.
pub const FIELD_WIFI_SSID: usize = 0;
pub const FIELD_WIFI_PASS: usize = 1;
pub const FIELD_SSH_HOST: usize = 2;
pub const FIELD_SSH_USER: usize = 3;
pub const FIELD_SSH_PASS: usize = 4;
pub const ACTION_SAVE_CONNECT: usize = 5;
pub const ACTION_SCAN_WIFI: usize = 6;
pub const AP_LIST_START: usize = 7;

pub const FIELD_LABELS: [&str; 5] = [
    "Wi-Fi SSID",
    "Wi-Fi Pass",
    "SSH Host",
    "SSH User",
    "SSH Pass",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiConfigAction {
    None,
    Redraw,
    Back,
    ScanWifi,
    SaveAndConnect,
}

/// Stateful controller for the 8px-aligned Wi-Fi & Connection configuration page.
pub struct WifiConfigState {
    pub cfg: PicoConfig,
    pub selected: usize,
    pub editing: bool,
    pub scanned_aps: Vec<WifiAp>,
    pub status_msg: String,
    /// When true, `Esc`/`F1` is disabled because no connection exists yet.
    pub mandatory: bool,
}

impl WifiConfigState {
    pub fn new(cfg: PicoConfig, status_msg: impl Into<String>, mandatory: bool) -> Self {
        Self {
            cfg,
            selected: FIELD_WIFI_SSID,
            editing: false,
            scanned_aps: Vec::new(),
            status_msg: status_msg.into(),
            mandatory,
        }
    }

    pub fn total_items(&self) -> usize {
        AP_LIST_START + self.scanned_aps.len()
    }

    pub fn field_value(&self, idx: usize) -> &str {
        match idx {
            FIELD_WIFI_SSID => &self.cfg.wifi_ssid,
            FIELD_WIFI_PASS => &self.cfg.wifi_pass,
            FIELD_SSH_HOST => &self.cfg.ssh_host,
            FIELD_SSH_USER => &self.cfg.ssh_user,
            FIELD_SSH_PASS => &self.cfg.ssh_pass,
            _ => "",
        }
    }

    fn field_value_mut(&mut self, idx: usize) -> Option<&mut String> {
        match idx {
            FIELD_WIFI_SSID => Some(&mut self.cfg.wifi_ssid),
            FIELD_WIFI_PASS => Some(&mut self.cfg.wifi_pass),
            FIELD_SSH_HOST => Some(&mut self.cfg.ssh_host),
            FIELD_SSH_USER => Some(&mut self.cfg.ssh_user),
            FIELD_SSH_PASS => Some(&mut self.cfg.ssh_pass),
            _ => None,
        }
    }

    pub fn is_secret_field(idx: usize) -> bool {
        matches!(idx, FIELD_WIFI_PASS | FIELD_SSH_PASS)
    }

    pub fn set_scanned_aps(&mut self, mut aps: Vec<WifiAp>) {
        // Deduplicate by SSID keeping strongest RSSI, then sort strongest-first.
        aps.sort_by(|a, b| b.rssi.cmp(&a.rssi).then_with(|| a.ssid.cmp(&b.ssid)));
        let mut dedup: Vec<WifiAp> = Vec::new();
        for ap in aps {
            if ap.ssid.is_empty() {
                continue;
            }
            if !dedup.iter().any(|x| x.ssid == ap.ssid) {
                dedup.push(ap);
                if dedup.len() >= 20 {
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
                    if self.selected < ACTION_SAVE_CONNECT {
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
                    if let Some(s) = self.field_value_mut(self.selected) {
                        if s.len() < 64 {
                            s.push(c);
                        }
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
                FIELD_WIFI_SSID..=FIELD_SSH_PASS => {
                    self.editing = true;
                    WifiConfigAction::Redraw
                }
                ACTION_SAVE_CONNECT => WifiConfigAction::SaveAndConnect,
                ACTION_SCAN_WIFI => WifiConfigAction::ScanWifi,
                idx if idx >= AP_LIST_START => {
                    let ap_idx = idx - AP_LIST_START;
                    if let Some(ap) = self.scanned_aps.get(ap_idx) {
                        self.cfg.wifi_ssid = ap.ssid.clone();
                        self.status_msg = format!("Selected SSID: {}", ap.ssid);
                        self.selected = FIELD_WIFI_PASS;
                        self.editing = true;
                        WifiConfigAction::Redraw
                    } else {
                        WifiConfigAction::None
                    }
                }
                _ => WifiConfigAction::None,
            },
            // Typing directly while a text field is focused enters edit mode seamlessly!
            Key::Backspace if self.selected <= FIELD_SSH_PASS => {
                self.editing = true;
                if let Some(s) = self.field_value_mut(self.selected) {
                    s.pop();
                }
                WifiConfigAction::Redraw
            }
            Key::Char(c) if !c.is_control() && self.selected <= FIELD_SSH_PASS => {
                self.editing = true;
                if let Some(s) = self.field_value_mut(self.selected) {
                    if s.len() < 64 {
                        s.push(c);
                    }
                }
                WifiConfigAction::Redraw
            }
            _ => WifiConfigAction::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_json_roundtrip_and_inline_editing() {
        let mut st = WifiConfigState::new(PicoConfig::default(), "Init", false);
        for c in "HomeWiFi".chars() {
            assert_eq!(st.handle_key(Key::Char(c)), WifiConfigAction::Redraw);
        }
        assert!(st.editing);
        assert_eq!(st.handle_key(Key::Enter), WifiConfigAction::Redraw);
        assert!(!st.editing);
        assert_eq!(st.selected, FIELD_WIFI_PASS);

        for c in "pass123".chars() {
            st.handle_key(Key::Char(c));
        }
        st.handle_key(Key::Enter);
        assert_eq!(st.cfg.wifi_ssid, "HomeWiFi");
        assert_eq!(st.cfg.wifi_pass, "pass123");

        let json = st.cfg.to_json_bytes();
        let parsed = PicoConfig::from_json_bytes(&json);
        assert_eq!(parsed, st.cfg);

        // Selecting a scanned AP populates SSID and jumps to password edit
        st.set_scanned_aps(alloc::vec![
            WifiAp { ssid: "Weak".into(), rssi: -80 },
            WifiAp { ssid: "Strong".into(), rssi: -42 },
            WifiAp { ssid: "Strong".into(), rssi: -55 },
        ]);
        assert_eq!(st.scanned_aps.len(), 2);
        assert_eq!(st.scanned_aps[0].ssid, "Strong");
        st.selected = AP_LIST_START;
        st.editing = false;
        assert_eq!(st.handle_key(Key::Enter), WifiConfigAction::Redraw);
        assert_eq!(st.cfg.wifi_ssid, "Strong");
        assert_eq!(st.selected, FIELD_WIFI_PASS);
        assert!(st.editing);
    }
}
