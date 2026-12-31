//! What the app asks of the Wi-Fi chip and hears of the network. Their drivers belong to the tasks below the
//! app, so that nobody waits for them, see [`crate::front`].

use core::net::Ipv4Addr;

use cyw43::{Control, PowerManagementMode};
use embassy_futures::select::select;
use embassy_net::Stack;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer, with_deadline, with_timeout};
use heapless::Vec;
use pico_term_core::app::MAX_SCANNED;
use pico_term_core::config::WifiAp;
use pico_term_core::fixed::whole;

use crate::keyboard;
use crate::shared::{SharedCell, SharedRawMutex};

/// How often the strength of the Wi-Fi signal is read.
const RSSI_EVERY: Duration = Duration::from_secs(10);
/// How often to see if the network is still there.
const LOOK_EVERY: Duration = Duration::from_millis(250);
const SCAN_FOR: Duration = Duration::from_secs(5);

pub struct Radio {
    /// The app wants the chip to save power, or not.
    saves_power: SharedCell<bool>,
    /// Somebody looks for networks.
    scans: SharedCell<bool>,
    /// One of the above changed.
    changed: Signal<SharedRawMutex, ()>,
    /// The networks that were found, and `None` after the last one.
    found: Channel<SharedRawMutex, Option<WifiAp>, 1>,
    /// The strength of the signal in dBm.
    rssi: SharedCell<Option<i16>>,
    /// Our address, as long as there is a network.
    address: SharedCell<Option<Ipv4Addr>>,
}

/// For the app.
impl Radio {
    pub const fn new() -> Self {
        Self {
            saves_power: SharedCell::new(false),
            scans: SharedCell::new(false),
            changed: Signal::new(),
            found: Channel::new(),
            rssi: SharedCell::new(None),
            address: SharedCell::new(None),
        }
    }

    pub fn save_power(&self, on: bool) {
        if self.saves_power.replace(on) != on {
            self.changed.signal(());
        }
    }

    pub fn saves_power(&self) -> bool {
        self.saves_power.get()
    }

    pub fn rssi(&self) -> Option<i16> {
        self.rssi.get()
    }

    pub fn address(&self) -> Option<Ipv4Addr> {
        self.address.get()
    }

    pub async fn scan(&self) -> Vec<WifiAp, MAX_SCANNED> {
        self.found.clear();
        self.scans.set(true);
        self.changed.signal(());
        let mut found = Vec::new();
        while let Some(network) = self.found.receive().await {
            let _ = found.push(network);
        }
        found
    }
}

/// The chip, for the tasks.
pub struct Chip {
    pub control: Control<'static>,
    pub stack: Stack<'static>,
    pub radio: &'static Radio,
    /// Whether it saves power now, if that is certain.
    saves_power: Option<bool>,
    read_rssi: Option<Instant>,
}

impl Chip {
    pub fn new(control: Control<'static>, stack: Stack<'static>, radio: &'static Radio) -> Self {
        Self { control, stack, radio, saves_power: None, read_rssi: None }
    }

    /// Has it answer as fast as it can.
    pub async fn wake(&mut self) {
        self.radio.saves_power.set(false);
        self.saves_power = None;
        self.set_power().await;
    }

    /// A network was joined.
    pub fn joined(&mut self) {
        self.radio.rssi.set(None);
        self.read_rssi = None;
        self.look();
    }

    fn look(&self) {
        let config = self.stack.config_v4().filter(|_| self.stack.is_link_up());
        self.radio.address.set(config.map(|config| config.address.address()));
    }

    /// Does what the app asks for, while that runs.
    pub async fn serve(&mut self) -> ! {
        self.look();
        loop {
            self.set_power().await;
            if self.radio.scans.replace(false) {
                self.scan().await;
            }
            // Only the chip is asked, nothing is sent. In standby nobody sees the answer.
            if self.read_rssi.is_none_or(|read| read.elapsed() >= RSSI_EVERY)
                && !keyboard::is_standby()
            {
                self.read_rssi().await;
            }
            select(self.radio.changed.wait(), Timer::after(LOOK_EVERY)).await;
            self.look();
        }
    }

    /// Has the chip save power, or not, as the app said last.
    async fn set_power(&mut self) {
        let wanted = self.radio.saves_power.get();
        if Some(wanted) != self.saves_power {
            let mode = if wanted {
                PowerManagementMode::PowerSave
            } else {
                PowerManagementMode::Performance
            };
            self.saves_power = None;
            self.control.set_power_management(mode).await;
            self.saves_power = Some(wanted);
        }
    }

    async fn read_rssi(&mut self) {
        let read = with_timeout(Duration::from_millis(100), self.control.get_rssi()).await;
        if let Ok(rssi) = read {
            // It is 0 outside of a network.
            let rssi = rssi.filter(|&rssi| rssi < 0);
            self.radio.rssi.set(rssi.and_then(|rssi| i16::try_from(rssi).ok()));
        }
        self.read_rssi = Some(Instant::now());
    }

    async fn scan(&mut self) {
        let found = &self.radio.found;
        let mut scanner = self.control.scan(cyw43::ScanOptions::default()).await;
        let end = Instant::now() + SCAN_FOR;
        let mut left = MAX_SCANNED;
        while left > 0
            && let Ok(Some(bss)) = with_deadline(end, scanner.next()).await
        {
            let len = usize::from(bss.ssid_len).min(bss.ssid.len());
            let ssid = core::str::from_utf8(&bss.ssid[..len]).unwrap_or_default().trim();
            if let Some(ssid) = whole(ssid).filter(|_| !ssid.is_empty()) {
                found.send(Some(WifiAp { ssid, rssi: bss.rssi })).await;
                left -= 1;
            }
        }
        found.send(None).await;
    }
}
