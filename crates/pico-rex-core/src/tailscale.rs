//! The Tailscale page: turning it on, logging in with a QR code, and picking one of the devices as
//! the host of a server. It is opened from the server page (`C`).

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use alloc::boxed::Box;
use core::net::Ipv4Addr;

use qrcodegen_no_heap::{QrCode, QrCodeEcc, Version};

use crate::config::{SRV_FIELD_USER, RexServerProfile, ServerConfigState};
use crate::key::Key;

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

pub const TS_ACTION_TOGGLE: usize = 0;
pub const TS_ACTION_REFRESH: usize = 1;
pub const TS_ACTION_NEW_LOGIN: usize = 2;
pub const TS_LIST_START: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailscaleAction {
    None,
    Redraw,
    Back,
    /// `back.cfg.tailscale` changed.
    Toggle,
    Request(TailscaleRequest),
}

pub struct TailscalePage {
    /// The page this one returns to.
    pub back: ServerConfigState,
    pub view: TailscaleView,
    /// Of `view`; see `PlatformHal::tailscale_revision`.
    pub revision: Option<u32>,
    pub qr: Option<Qr>,
    pub selected: usize,
    /// A new login has to be confirmed, as the old one is lost.
    pub confirming: bool,
}

impl TailscalePage {
    #[must_use]
    pub fn new(back: ServerConfigState) -> Self {
        Self {
            back,
            view: TailscaleView::default(),
            revision: None,
            qr: None,
            selected: TS_ACTION_TOGGLE,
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
        self.selected = self.selected.min(self.total_items() - 1);
    }

    #[must_use]
    pub fn is_on(&self) -> bool {
        self.back.cfg.tailscale
    }

    #[must_use]
    pub fn total_items(&self) -> usize {
        if self.is_on() {
            TS_LIST_START + self.view.devices.len()
        } else {
            TS_ACTION_TOGGLE + 1
        }
    }

    fn toggle(&mut self) -> TailscaleAction {
        self.back.cfg.tailscale = !self.back.cfg.tailscale;
        self.selected = TS_ACTION_TOGGLE;
        TailscaleAction::Toggle
    }

    pub fn handle_key(&mut self, key: Key) -> TailscaleAction {
        let confirming = core::mem::take(&mut self.confirming);
        if matches!(self.view.state, TailscaleState::Login(_)) && self.is_on() {
            // The QR code has the screen for itself.
            return match key {
                Key::Esc | Key::F(1) => TailscaleAction::Back,
                Key::Char('x' | 'X') => self.toggle(),
                _ => TailscaleAction::None,
            };
        }
        match key {
            Key::Esc | Key::F(1) => TailscaleAction::Back,
            Key::Up if self.selected > 0 => {
                self.selected -= 1;
                TailscaleAction::Redraw
            }
            Key::Down | Key::Tab if self.selected + 1 < self.total_items() => {
                self.selected += 1;
                TailscaleAction::Redraw
            }
            Key::Enter => match self.selected {
                TS_ACTION_TOGGLE => self.toggle(),
                TS_ACTION_REFRESH => TailscaleAction::Request(TailscaleRequest::Refresh),
                TS_ACTION_NEW_LOGIN if confirming => {
                    TailscaleAction::Request(TailscaleRequest::NewLogin)
                }
                TS_ACTION_NEW_LOGIN => {
                    self.confirming = true;
                    TailscaleAction::Redraw
                }
                row => match self.view.devices.get(row - TS_LIST_START) {
                    Some(device) => {
                        self.back.use_tailscale_device(device);
                        TailscaleAction::Back
                    }
                    None => TailscaleAction::None,
                },
            },
            _ if confirming => TailscaleAction::Redraw,
            _ => TailscaleAction::None,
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

impl ServerConfigState {
    /// Edits the server saved for `device`, or begins one.
    pub fn use_tailscale_device(&mut self, device: &TailscaleDevice) {
        let saved = self
            .cfg
            .servers
            .iter()
            .position(|server| server.tailscale_address() == Some(device.address));
        if let Some(idx) = saved {
            self.load_server_into_form(idx);
            return;
        }
        self.draft = RexServerProfile {
            alias: device.name.clone(),
            host: device.address.to_string(),
            ..Default::default()
        };
        self.editing_server_idx = None;
        self.selected = SRV_FIELD_USER;
        self.editing = true;
        self.status_msg = String::from("Enter the SSH user, then Save & Connect");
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
        let side = code.size();
        let size = usize::try_from(side).ok()?;
        let mut bits = vec![0; (size * size).div_ceil(8)].into_boxed_slice();
        let modules = (0..side).flat_map(|row| (0..side).map(move |col| (col, row)));
        for (at, (col, row)) in modules.enumerate() {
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
    use crate::config::PicoConfig;
    use pico_rex_vt::{Test, test_list};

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
        let back = ServerConfigState::new(PicoConfig::default(), "", true);
        let mut page = TailscalePage::new(back);
        assert_eq!(page.total_items(), 1);
        assert_eq!(page.handle_key(Key::Down), TailscaleAction::None);
        assert_eq!(page.handle_key(Key::Enter), TailscaleAction::Toggle);
        assert!(PicoConfig::from_json_bytes(&page.back.cfg.to_json_bytes()).tailscale);

        let state = TailscaleState::Login("https://login.tailscale.com/a/0123456789ab".into());
        page.update(TailscaleView { state, ..Default::default() }, 1);
        assert!(page.qr.is_some());
        assert_eq!(page.handle_key(Key::Enter), TailscaleAction::None);

        let view = TailscaleView {
            state: TailscaleState::Ready("100.100.1.1".into()),
            devices: vec![device("laptop", 2), device("desktop", 3)],
            note: String::new(),
        };
        page.update(view.clone(), 2);
        assert!(page.qr.is_none());
        page.selected = TS_ACTION_NEW_LOGIN;
        assert_eq!(page.handle_key(Key::Enter), TailscaleAction::Redraw);
        assert_eq!(page.handle_key(Key::Down), TailscaleAction::Redraw);
        page.selected = TS_ACTION_NEW_LOGIN;
        assert_eq!(page.handle_key(Key::Enter), TailscaleAction::Redraw);
        assert_eq!(
            page.handle_key(Key::Enter),
            TailscaleAction::Request(TailscaleRequest::NewLogin)
        );

        page.selected = TS_LIST_START + 1;
        assert_eq!(page.handle_key(Key::Enter), TailscaleAction::Back);
        assert_eq!(page.back.draft.host, "100.100.1.3");
        assert_eq!(page.back.draft.alias, "desktop");
        assert_eq!(page.back.selected, SRV_FIELD_USER);
        page.back.draft.host.push_str(":2222");
        let draft = page.back.draft.clone();
        page.back.cfg.upsert_server(None, draft);

        // The server saved for it, instead of another one.
        let mut page = TailscalePage::new(ServerConfigState::new(page.back.cfg, "", false));
        page.update(view, 1);
        page.selected = TS_LIST_START + 1;
        assert_eq!(page.handle_key(Key::Enter), TailscaleAction::Back);
        assert_eq!(page.back.editing_server_idx, Some(0));

        page.selected = TS_LIST_START + 1;
        page.update(TailscaleView::default(), 2);
        assert_eq!(page.selected, TS_LIST_START - 1);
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
