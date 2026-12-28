//! The Tailscale page: turning it on, logging in with a QR code, and picking one of the devices as
//! the host of a server.

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::net::Ipv4Addr;

use qrcodegen_no_heap::{QrCode, QrCodeEcc, Version};

use crate::config::RexServerProfile;
use crate::key::Key;
use crate::pages::Selection;
use crate::text;
use crate::ui::{Hint, Row, Tone, View};

/// Whether Tailscale gives out this address (100.64.0.0/10).
#[must_use]
pub fn is_tailscale_address(address: Ipv4Addr) -> bool {
    let [a, b, ..] = address.octets();
    a == 100 && b & 0xC0 == 64
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum TailscaleState {
    #[default]
    Off,
    /// What it is doing.
    Starting(String),
    /// Someone has to open this link, and approve this device.
    Login(String),
    /// Logged in, but an administrator has to approve this device, too.
    Approval,
    /// Connected, with this address.
    Ready(String),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailscaleDevice {
    pub name: String,
    pub address: Ipv4Addr,
    pub online: bool,
}

/// What the page shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TailscaleView {
    pub state: TailscaleState,
    pub devices: Vec<TailscaleDevice>,
    /// What went wrong last, though Tailscale goes on.
    pub note: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailscaleRequest {
    /// Read the devices again, or try again after a failure.
    Refresh,
    /// Forget who this device is, and log in as a new one.
    NewLogin,
}

const TS_ACTION_TOGGLE: usize = 0;
const TS_ACTION_REFRESH: usize = 1;
const TS_ACTION_NEW_LOGIN: usize = 2;
const TS_LIST_START: usize = 3;

const BACK: Hint<'_> = ("Esc", text::BACK);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TailscaleAction {
    None,
    Redraw,
    Back,
    /// `on` changed.
    Toggle,
    Request(TailscaleRequest),
    /// Make a server of this device, or edit the one that it is.
    UseDevice(TailscaleDevice),
}

pub struct TailscalePage {
    pub on: bool,
    pub view: TailscaleView,
    /// Of `view`; see `PlatformHal::tailscale_revision`.
    pub revision: Option<u32>,
    pub qr: Option<Qr>,
    pub selection: Selection,
    /// A new login has to be confirmed, as the old one is lost.
    confirming: bool,
}

impl TailscalePage {
    #[must_use]
    pub fn new(on: bool) -> Self {
        Self {
            on,
            view: TailscaleView::default(),
            revision: None,
            qr: None,
            selection: Selection::default(),
            confirming: false,
        }
    }

    pub fn update(&mut self, view: TailscaleView, revision: u32) {
        self.revision = Some(revision);
        if view.state != self.view.state {
            self.qr = match &view.state {
                TailscaleState::Login(url) => Qr::new(url),
                _ => None,
            };
        }
        self.view = view;
        self.selection.at = self.selection.at.min(self.total_items() - 1);
    }

    fn total_items(&self) -> usize {
        if self.on { TS_LIST_START + self.view.devices.len() } else { TS_ACTION_TOGGLE + 1 }
    }

    fn toggle(&mut self) -> TailscaleAction {
        self.on = !self.on;
        self.selection.at = TS_ACTION_TOGGLE;
        TailscaleAction::Toggle
    }

    /// The QR code to log in with and its link. It has the screen for itself.
    #[must_use]
    pub fn login(&self) -> Option<(&Qr, &str)> {
        match (&self.view.state, &self.qr) {
            (TailscaleState::Login(url), Some(qr)) if self.on => Some((qr, url)),
            _ => None,
        }
    }

    pub fn handle_key(&mut self, key: Key) -> TailscaleAction {
        let confirming = core::mem::take(&mut self.confirming);
        if self.login().is_some() {
            return match key {
                Key::Esc | Key::F(1) => TailscaleAction::Back,
                Key::Char('x' | 'X') => self.toggle(),
                _ => TailscaleAction::None,
            };
        }
        let at = self.selection.at;
        if confirming {
            return match key {
                Key::Enter | Key::Char('y' | 'Y') => {
                    TailscaleAction::Request(TailscaleRequest::NewLogin)
                }
                _ => TailscaleAction::Redraw,
            };
        }
        if let Some(moved) = self.selection.handle_key(key, self.total_items()) {
            return if moved { TailscaleAction::Redraw } else { TailscaleAction::None };
        }
        match key {
            Key::Esc | Key::F(1) => TailscaleAction::Back,
            Key::Enter | Key::Left | Key::Right if at == TS_ACTION_TOGGLE => self.toggle(),
            Key::Char('r' | 'R') if self.on => TailscaleAction::Request(TailscaleRequest::Refresh),
            Key::Enter if at == TS_ACTION_REFRESH => {
                TailscaleAction::Request(TailscaleRequest::Refresh)
            }
            Key::Enter if at == TS_ACTION_NEW_LOGIN => {
                self.confirming = true;
                TailscaleAction::Redraw
            }
            Key::Enter => match self.view.devices.get(at - TS_LIST_START) {
                Some(device) => TailscaleAction::UseDevice(device.clone()),
                None => TailscaleAction::None,
            },
            _ => TailscaleAction::None,
        }
    }

    #[must_use]
    pub fn view(&self) -> View<'_> {
        let failed = matches!(self.view.state, TailscaleState::Failed(_));
        let (status, status_tone) = match &self.view.state {
            _ if !self.on => (text::OFF.get(), Tone::Dim),
            TailscaleState::Off | TailscaleState::Starting(_) => {
                (text::CONNECTING.get(), Tone::Session)
            }
            TailscaleState::Login(_) => (text::TS_LOG_IN.get(), Tone::Warn),
            TailscaleState::Approval => (text::TS_WAITING_FOR_APPROVAL.get(), Tone::Warn),
            TailscaleState::Ready(address) => (address.as_str(), Tone::Good),
            TailscaleState::Failed(_) => (text::FAILED.get(), Tone::Warn),
        };
        let mut rows =
            vec![Row::new(text::TAILSCALE).value(if self.on { text::ON } else { text::OFF })];
        if self.on {
            rows.push(
                Row::new(if failed { text::TS_TRY_AGAIN } else { text::TS_REFRESH_DEVICES })
                    .tone(Tone::Session),
            );
            rows.push(Row::new(text::TS_NEW_LOGIN).tone(Tone::Session));
            rows.push(Row::default());
            rows.push(Row::heading(text::TS_DEVICES));
            for device in &self.view.devices {
                let (icon, tone, text) = if device.online {
                    ('◆', Tone::Good, Tone::Text)
                } else {
                    ('◇', Tone::Dim, Tone::Dim)
                };
                let row = Row::new(device.name.as_str()).icon(icon, tone).tone(text);
                rows.push(row.badge(device.address.to_string(), Tone::Dim));
            }
            if self.view.devices.is_empty() {
                rows.push(Row::new(text::TS_NONE_YET).tone(Tone::Dim));
            }
        }
        let at = self.selection.at;
        let (info, info_tone) = match &self.view.state {
            _ if self.confirming => (text::TS_FORGET.get(), Tone::Warn),
            _ if !self.on => (text::TS_INFO.get(), Tone::Dim),
            TailscaleState::Failed(error) => (error.as_str(), Tone::Warn),
            TailscaleState::Starting(doing) => (doing.as_str(), Tone::Dim),
            TailscaleState::Approval => (text::TS_ADMIN.get(), Tone::Warn),
            _ if !self.view.note.is_empty() => (self.view.note.as_str(), Tone::Warn),
            _ if at >= TS_LIST_START => (text::TS_DEVICE_INFO.get(), Tone::Dim),
            _ => ("", Tone::Dim),
        };
        View {
            title: text::TAILSCALE.into(),
            status: Cow::Borrowed(status),
            status_tone,
            battery: None,
            rows,
            selected: Some(if at >= TS_LIST_START { at + 2 } else { at }),
            info: Cow::Borrowed(info),
            info_tone,
            hints: match at {
                _ if self.confirming => &[("↲", text::LOG_IN_AGAIN), ("Esc", text::KEEP)],
                TS_ACTION_TOGGLE if self.on => &[("↲", text::TURN_OFF), ("↑↓", text::MOVE), BACK],
                TS_ACTION_TOGGLE => &[("↲", text::TURN_ON), BACK],
                TS_ACTION_REFRESH | TS_ACTION_NEW_LOGIN => {
                    &[("↲", text::DO_IT), ("↑↓", text::MOVE), BACK]
                }
                _ => &[("↲", text::NEW_SERVER), ("R", text::REFRESH), ("↑↓", text::MOVE), BACK],
            },
        }
    }
}

impl RexServerProfile {
    /// The address of a host that is reached through Tailscale.
    #[must_use]
    pub fn tailscale_address(&self) -> Option<Ipv4Addr> {
        let host = self.ws_addr().unwrap_or(self.host.trim());
        let host = host.split(':').next().unwrap_or(host);
        host.parse().ok().filter(|&address| is_tailscale_address(address))
    }
}

/// A QR code's modules, one bit each.
pub struct Qr {
    pub size: usize,
    bits: Box<[u8]>,
}

impl Qr {
    /// Enough for 271 bytes.
    const MAX: Version = Version::new(10);

    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        let mut work = vec![0; Self::MAX.buffer_len()];
        let mut out = vec![0; Self::MAX.buffer_len()];
        let code = QrCode::encode_text(
            text,
            &mut work,
            &mut out,
            QrCodeEcc::Low,
            Version::MIN,
            Self::MAX,
            None,
            true,
        )
        .ok()?;
        let modules = code.size();
        let size = usize::try_from(modules).ok()?;
        let mut bits = vec![0; (size * size).div_ceil(8)].into_boxed_slice();
        let places = (0..modules).flat_map(|row| (0..modules).map(move |col| (col, row)));
        for (at, (col, row)) in places.enumerate() {
            if code.get_module(col, row) {
                bits[at / 8] |= 1 << (at % 8);
            }
        }
        Some(Self { size, bits })
    }

    /// Whether a module is dark; those around the code are not.
    #[must_use]
    pub fn dark(&self, col: usize, row: usize) -> bool {
        let at = row.wrapping_mul(self.size).wrapping_add(col);
        col < self.size && row < self.size && self.bits[at / 8] >> (at % 8) & 1 != 0
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        tailscale_page_logs_in_and_picks_a_device,
        only_tailscale_addresses_go_through_tailscale,
        qr_code_has_its_finder_patterns,
    ];

    fn device(name: &str, last: u8) -> TailscaleDevice {
        TailscaleDevice {
            name: name.into(),
            address: Ipv4Addr::new(100, 100, 1, last),
            online: true,
        }
    }

    fn tailscale_page_logs_in_and_picks_a_device() {
        let mut page = TailscalePage::new(false);
        assert_eq!(page.view().rows.len(), 1);
        assert_eq!(page.handle_key(Key::Down), TailscaleAction::None);
        assert_eq!(page.handle_key(Key::Enter), TailscaleAction::Toggle);
        assert!(page.on);

        let state = TailscaleState::Login("https://login.tailscale.com/a/0123456789ab".into());
        page.update(TailscaleView { state, ..Default::default() }, 1);
        assert!(page.login().is_some());
        assert_eq!(page.handle_key(Key::Enter), TailscaleAction::None);

        let view = TailscaleView {
            state: TailscaleState::Ready("100.100.1.1".into()),
            devices: vec![device("laptop", 2), device("desktop", 3)],
            note: String::new(),
        };
        page.update(view, 2);
        assert!(page.login().is_none() && page.qr.is_none());
        for (answer, action) in [
            (Key::Esc, TailscaleAction::Redraw),
            (Key::Enter, TailscaleAction::Request(TailscaleRequest::NewLogin)),
        ] {
            page.selection.at = TS_ACTION_NEW_LOGIN;
            assert_eq!(page.handle_key(Key::Enter), TailscaleAction::Redraw);
            assert_eq!(page.handle_key(answer), action);
        }

        page.selection.at = TS_LIST_START + 1;
        assert_eq!(page.handle_key(Key::Enter), TailscaleAction::UseDevice(device("desktop", 3)));
        let shown = page.view();
        assert_eq!(shown.rows[shown.selected.unwrap()].label, "desktop");
        page.update(TailscaleView::default(), 3);
        assert_eq!(page.selection.at, TS_LIST_START - 1);
    }

    fn only_tailscale_addresses_go_through_tailscale() {
        for (host, expected) in [
            ("100.64.0.1", true),
            ("100.127.255.254:2222", true),
            ("ws://100.100.1.2:7297", true),
            ("100.63.0.1", false),
            ("100.128.0.1", false),
            ("192.168.1.50", false),
            ("desktop", false),
        ] {
            let profile = RexServerProfile { host: host.into(), ..Default::default() };
            assert_eq!(profile.tailscale_address().is_some(), expected, "{host}");
        }
    }

    fn qr_code_has_its_finder_patterns() {
        let qr = Qr::new("https://login.tailscale.com/a/0123456789ab").unwrap();
        assert!((21..=57).contains(&qr.size));
        for (left, top) in [(0, 0), (qr.size - 7, 0), (0, qr.size - 7)] {
            for at in 0..49usize {
                let (col, row) = (at % 7, at / 7);
                let ring = col.abs_diff(3).max(row.abs_diff(3));
                assert_eq!(qr.dark(left + col, top + row), ring != 2);
            }
        }
        assert!(!qr.dark(qr.size, 0) && !qr.dark(usize::MAX, 0));
        assert!(Qr::new(&"x".repeat(300)).is_none());
    }
}
