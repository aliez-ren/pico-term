//! The Tailscale page: turning it on, logging in with a QR code, and picking one of the devices as
//! the host of a server.

use core::net::Ipv4Addr;

use heapless::{String, Vec};
use qrcodegen_no_heap::{QrCode, QrCodeEcc, Version};

use crate::config::{RexServerProfile, Typed};
use crate::fixed::{Line, Words};
use crate::i18n::Text;
use crate::key::Key;
use crate::pages::Selection;
use crate::ui::{Hint, Row, Rows, Tone, View};
use crate::{text, words};

/// More are not shown.
pub const MAX_DEVICES: usize = 32;
/// To log in with. Longer ones make no QR code.
pub type Link = String<256>;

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
    Starting(Text),
    /// Someone has to open this link, and approve this device.
    Login(Link),
    /// Logged in, but an administrator has to approve this device, too.
    Approval,
    /// Connected, with this address.
    Ready(Ipv4Addr),
    Failed(Line),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailscaleDevice {
    pub name: Typed,
    pub address: Ipv4Addr,
    pub online: bool,
}

/// What the page shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TailscaleView {
    pub state: TailscaleState,
    pub devices: Vec<TailscaleDevice, MAX_DEVICES>,
    /// What went wrong last, though Tailscale goes on.
    pub note: Line,
}

impl TailscaleView {
    pub const EMPTY: Self =
        Self { state: TailscaleState::Off, devices: Vec::new(), note: Line::new() };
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
    /// Of the [`TailscaleView`] that is shown; see `PlatformHal::tailscale_revision`.
    pub revision: Option<u32>,
    pub qr: Option<Qr>,
    pub selection: Selection,
    /// A new login has to be confirmed, as the old one is lost.
    confirming: bool,
}

impl TailscalePage {
    #[must_use]
    pub const fn new(on: bool) -> Self {
        Self {
            on,
            revision: None,
            qr: None,
            selection: Selection { at: 0, top: 0 },
            confirming: false,
        }
    }

    /// To be called when the [`TailscaleView`] is another one.
    pub fn update(&mut self, view: &TailscaleView, revision: u32) {
        self.revision = Some(revision);
        self.qr = match &view.state {
            TailscaleState::Login(url) => Qr::new(url),
            _ => None,
        };
        self.selection.at = self.selection.at.min(self.total_items(view) - 1);
    }

    fn total_items(&self, view: &TailscaleView) -> usize {
        if self.on { TS_LIST_START + view.devices.len() } else { TS_ACTION_TOGGLE + 1 }
    }

    fn toggle(&mut self) -> TailscaleAction {
        self.on = !self.on;
        self.selection.at = TS_ACTION_TOGGLE;
        TailscaleAction::Toggle
    }

    /// The QR code to log in with and its link. It has the screen for itself.
    #[must_use]
    pub fn login<'a>(&'a self, view: &'a TailscaleView) -> Option<(&'a Qr, &'a str)> {
        match (&view.state, &self.qr) {
            (TailscaleState::Login(url), Some(qr)) if self.on => Some((qr, url)),
            _ => None,
        }
    }

    pub fn handle_key(&mut self, key: Key, view: &TailscaleView) -> TailscaleAction {
        let confirming = core::mem::take(&mut self.confirming);
        if self.login(view).is_some() {
            return match key {
                Key::Esc | Key::F(1 | 2) => TailscaleAction::Back,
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
        if let Some(moved) = self.selection.handle_key(key, self.total_items(view)) {
            return if moved { TailscaleAction::Redraw } else { TailscaleAction::None };
        }
        match key {
            Key::Esc | Key::F(1 | 2) => TailscaleAction::Back,
            Key::Enter | Key::Left | Key::Right if at == TS_ACTION_TOGGLE => self.toggle(),
            Key::Char('r' | 'R') if self.on => TailscaleAction::Request(TailscaleRequest::Refresh),
            Key::Enter if at == TS_ACTION_REFRESH => {
                TailscaleAction::Request(TailscaleRequest::Refresh)
            }
            Key::Enter if at == TS_ACTION_NEW_LOGIN => {
                self.confirming = true;
                TailscaleAction::Redraw
            }
            Key::Enter => match view.devices.get(at - TS_LIST_START) {
                Some(device) => TailscaleAction::UseDevice(device.clone()),
                None => TailscaleAction::None,
            },
            _ => TailscaleAction::None,
        }
    }

    pub fn view<'a>(&self, view: &'a TailscaleView, rows: Rows<'_, 'a>) -> View<'a> {
        let failed = matches!(view.state, TailscaleState::Failed(_));
        let (status, status_tone): (Words<'_>, _) = match &view.state {
            _ if !self.on => (text::OFF.into(), Tone::Dim),
            TailscaleState::Off | TailscaleState::Starting(_) => {
                (text::CONNECTING.into(), Tone::Session)
            }
            TailscaleState::Login(_) => (text::TS_LOG_IN.into(), Tone::Warn),
            TailscaleState::Approval => (text::TS_WAITING_FOR_APPROVAL.into(), Tone::Warn),
            TailscaleState::Ready(address) => (words!("{address}").into(), Tone::Good),
            TailscaleState::Failed(_) => (text::FAILED.into(), Tone::Warn),
        };
        rows(Row::new(text::TAILSCALE).value(if self.on { text::ON } else { text::OFF }));
        if self.on {
            rows(
                Row::new(if failed { text::TS_TRY_AGAIN } else { text::TS_REFRESH_DEVICES })
                    .tone(Tone::Session),
            );
            rows(Row::new(text::TS_NEW_LOGIN).tone(Tone::Session));
            rows(Row::default());
            rows(Row::heading(text::TS_DEVICES));
            for device in &view.devices {
                let (icon, tone, text) = if device.online {
                    ('◆', Tone::Good, Tone::Text)
                } else {
                    ('◇', Tone::Dim, Tone::Dim)
                };
                let row = Row::new(&device.name).icon(icon, tone).tone(text);
                rows(row.badge(words!("{}", device.address), Tone::Dim));
            }
            if view.devices.is_empty() {
                rows(Row::new(text::TS_NONE_YET).tone(Tone::Dim));
            }
        }
        let at = self.selection.at;
        let (info, info_tone): (&str, _) = match &view.state {
            _ if self.confirming => (text::TS_FORGET.get(), Tone::Warn),
            _ if !self.on => (text::TS_INFO.get(), Tone::Dim),
            TailscaleState::Failed(error) => (error.as_str(), Tone::Warn),
            TailscaleState::Starting(doing) => (doing.get(), Tone::Dim),
            TailscaleState::Approval => (text::TS_ADMIN.get(), Tone::Warn),
            _ if !view.note.is_empty() => (view.note.as_str(), Tone::Warn),
            _ if at >= TS_LIST_START => (text::TS_DEVICE_INFO.get(), Tone::Dim),
            _ => ("", Tone::Dim),
        };
        View {
            title: text::TAILSCALE.into(),
            status,
            status_tone,
            battery: None,
            selected: Some(if at >= TS_LIST_START { at + 2 } else { at }),
            info: info.into(),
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
    bits: [u8; Self::BYTES],
}

impl Qr {
    /// Enough for 271 bytes.
    const MAX: Version = Version::new(10);
    const BYTES: usize = Self::MAX.buffer_len();

    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        let mut work = [0; Self::BYTES];
        let mut out = [0; Self::BYTES];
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
        let mut bits = [0; Self::BYTES];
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
    use crate::fixed::cut;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        tailscale_page_logs_in_and_picks_a_device,
        only_tailscale_addresses_go_through_tailscale,
        qr_code_has_its_finder_patterns,
    ];

    fn device(name: &str, last: u8) -> TailscaleDevice {
        TailscaleDevice { name: cut(name), address: Ipv4Addr::new(100, 100, 1, last), online: true }
    }

    fn tailscale_page_logs_in_and_picks_a_device() {
        let mut page = TailscalePage::new(false);
        let mut view = TailscaleView::EMPTY;
        let mut count = 0;
        page.view(&view, &mut |_| count += 1);
        assert_eq!(count, 1);
        assert_eq!(page.handle_key(Key::Down, &view), TailscaleAction::None);
        assert_eq!(page.handle_key(Key::Enter, &view), TailscaleAction::Toggle);
        assert!(page.on);

        view.state = TailscaleState::Login(cut("https://login.tailscale.com/a/0123456789ab"));
        page.update(&view, 1);
        assert!(page.login(&view).is_some());
        assert_eq!(page.handle_key(Key::Enter, &view), TailscaleAction::None);

        view = TailscaleView {
            state: TailscaleState::Ready(Ipv4Addr::new(100, 100, 1, 1)),
            devices: [device("laptop", 2), device("desktop", 3)].into_iter().collect(),
            note: Line::new(),
        };
        page.update(&view, 2);
        assert!(page.login(&view).is_none() && page.qr.is_none());
        for (answer, action) in [
            (Key::Esc, TailscaleAction::Redraw),
            (Key::Enter, TailscaleAction::Request(TailscaleRequest::NewLogin)),
        ] {
            page.selection.at = TS_ACTION_NEW_LOGIN;
            assert_eq!(page.handle_key(Key::Enter, &view), TailscaleAction::Redraw);
            assert_eq!(page.handle_key(answer, &view), action);
        }

        page.selection.at = TS_LIST_START + 1;
        assert_eq!(
            page.handle_key(Key::Enter, &view),
            TailscaleAction::UseDevice(device("desktop", 3))
        );
        let mut at = 0;
        let mut selected = None;
        let shown = page.view(&view, &mut |row| {
            if row.label == "desktop" {
                selected = Some(at);
            }
            at += 1;
        });
        assert!(selected.is_some() && shown.selected == selected);
        page.update(&TailscaleView::EMPTY, 3);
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
            let profile = RexServerProfile { host: cut(host), ..Default::default() };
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
        assert!(Qr::new(core::str::from_utf8(&[b'x'; 300]).unwrap()).is_none());
    }
}
