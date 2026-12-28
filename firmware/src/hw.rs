//! What the Wi-Fi page without a network and the app with its servers both use: the screen, the
//! memory, the SD card, and above all the Wi-Fi chip.

use core::cell::RefCell;
use core::pin::pin;

use embassy_net::Stack;
use embassy_net::tcp::FarMemory;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use heapless::Vec;
use pico_term_core::app::{MAX_SCANNED, PicoTermApp};
use pico_term_core::config::{PicoConfig, Typed, WifiAp};
use pico_term_core::fixed::{Line, cut, whole};
use pico_term_core::ime::{PsramCachedDict, UserDb};
use pico_term_core::key::Key;
use pico_term_core::pages::About;
use pico_term_core::psram::PsramStore;
use pico_term_core::text;

use crate::display::PicoCalcDisplay;
use crate::psram::PioPsram;
use crate::screens::{now_ms, while_waving};
use crate::sdcard::{SdCardStorage, SdRimeSource};
use crate::tailscale::Tailscale;
use crate::update::InstalledFlash;
use crate::{keyboard, update};

/// Shared handle to PicoCalc's 8 MB PIO PSRAM (see `pico_term_core::psram` for its layout).
#[derive(Clone, Copy)]
pub(crate) struct SharedPsram(pub(crate) &'static RefCell<PioPsram<'static>>);

impl PsramStore for SharedPsram {
    fn capacity(&self) -> usize {
        self.0.borrow().capacity()
    }

    fn read(&mut self, addr: usize, dst: &mut [u8]) -> bool {
        self.0.borrow_mut().read(addr, dst)
    }

    fn write(&mut self, addr: usize, src: &[u8]) -> bool {
        self.0.borrow_mut().write(addr, src)
    }
}

impl FarMemory for SharedPsram {
    fn write(&self, at: usize, from: &[u8]) -> bool {
        self.0.borrow_mut().write(at, from)
    }

    fn read(&self, at: usize, to: &mut [u8]) {
        // Only what was written is read.
        self.0.borrow_mut().read(at, to);
    }
}

/// `RIME.BIN` on the SD card, with a cache in the PSRAM.
pub(crate) type FirmwareDictSource = PsramCachedDict<SdRimeSource, SharedPsram>;

async fn scan_cyw43_aps(control: &mut cyw43::Control<'_>) -> Vec<WifiAp, MAX_SCANNED> {
    let mut aps = Vec::new();
    let mut scanner = control.scan(cyw43::ScanOptions::default()).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !aps.is_full() {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match with_timeout(deadline - now, scanner.next()).await {
            Ok(Some(bss)) => {
                let len = (bss.ssid_len as usize).min(bss.ssid.len());
                if let Ok(ssid) = core::str::from_utf8(&bss.ssid[..len]) {
                    let s = ssid.trim();
                    if let Some(ssid) = whole(s).filter(|_| !s.is_empty()) {
                        let _ = aps.push(WifiAp { ssid, rssi: bss.rssi });
                    }
                }
            }
            _ => break,
        }
    }
    aps
}

/// Idle duration on the Picker before switching CYW43439 Wi-Fi from `Performance`
/// to `PowerSave` (wakes back to `Performance` immediately on any key, data, or RPC).
const WIFI_IDLE_POWERSAVE_SECS: u64 = 45;

/// How often the strength of the Wi-Fi signal is read.
const RSSI_EVERY: Duration = Duration::from_secs(10);

/// What the Wi-Fi page without a network and the app with its servers both use.
pub(crate) struct HwCtx {
    pub(crate) display: PicoCalcDisplay,
    pub(crate) psram: SharedPsram,
    pub(crate) flash: InstalledFlash,
    pub(crate) sd: Option<&'static RefCell<SdCardStorage>>,
    pub(crate) wifi_ctrl: cyw43::Control<'static>,
    pub(crate) cfg: &'static mut PicoConfig,
    /// Empty while there is none.
    pub(crate) joined_ssid: Typed,
    /// The strength of its signal in dBm, and when that was read.
    pub(crate) rssi: (Option<i16>, Option<Instant>),
    pub(crate) tailscale: &'static Tailscale,
    pub(crate) last_activity: Instant,
    pub(crate) wifi_power_save: bool,
    /// What [`keyboard::is_standby`] was when the app asked for a key last.
    pub(crate) standby: bool,
    /// Whether to look for a new firmware.
    pub(crate) update: bool,
}

impl HwCtx {
    /// Puts the configuration into effect, and saves it.
    pub(crate) fn save_config(&self) -> bool {
        let cfg = &*self.cfg;
        keyboard::set_lights(cfg.screen_light, cfg.key_light);
        self.tailscale.configure(cfg);
        self.sd.is_some_and(|sd| sd.borrow_mut().save_config(cfg))
    }

    pub(crate) fn save_userdb(&self, userdb: &UserDb) -> bool {
        self.sd.is_some_and(|sd| sd.borrow_mut().save_userdb(userdb))
    }

    /// Reads it into `key`, which is empty if there is none.
    pub(crate) fn load_ssh_key<const N: usize>(&self, key: &mut Vec<u8, N>) {
        key.clear();
        if let Some(sd) = self.sd {
            sd.borrow_mut().load_ssh_key(key);
        }
    }

    pub(crate) fn joined_wifi(&self) -> Option<Typed> {
        (!self.joined_ssid.is_empty()).then(|| self.joined_ssid.clone())
    }

    pub(crate) fn about(&self) -> About {
        let psram_mib = self.psram.capacity() / (1024 * 1024);
        // With one bit per clock or four.
        let psram_bus = if self.psram.0.borrow().is_quad() { "QSPI" } else { "SPI" };
        let sd_card = self.sd.map_or_else(
            || text::SD_CARD_NONE.into(),
            |sd| {
                let mib = sd.borrow().capacity() / (1024 * 1024);
                if mib < 1024 {
                    cut(format_args!("{mib} MiB"))
                } else {
                    cut(format_args!("{}.{} GiB", mib / 1024, mib % 1024 * 10 / 1024))
                }
            },
        );
        let has_unknown_rime = self.sd.is_some_and(|sd| {
            let sd = sd.borrow();
            sd.has_rime_dict() && !sd.is_rime_known
        });
        let mut about = About::new();
        // There is room for one more.
        let _ = about.push((text::VERSION, cut(update::VERSION)));
        let _ = about.push((text::SD_CARD, sd_card));
        let _ = about.push((text::PSRAM, cut(format_args!("{psram_mib} MiB {psram_bus}"))));
        if has_unknown_rime {
            let _ = about.push((text::RIME_BIN, text::RIME_BIN_UNKNOWN.into()));
        }
        about
    }

    /// Only the radio is asked, nothing is sent. In standby nobody sees the answer.
    pub(crate) async fn wifi_rssi(&mut self) -> Option<i16> {
        let is_old = self.rssi.1.is_none_or(|read| read.elapsed() >= RSSI_EVERY);
        if is_old && !self.standby {
            let read = with_timeout(Duration::from_millis(100), self.wifi_ctrl.get_rssi()).await;
            if let Ok(rssi) = read {
                // It is 0 outside of a network.
                let rssi = rssi.filter(|&rssi| rssi < 0);
                self.rssi.0 = rssi.and_then(|rssi| i16::try_from(rssi).ok());
            }
            self.rssi.1 = Some(Instant::now());
        }
        self.rssi.0
    }

    pub(crate) async fn scan_wifi(&mut self) -> Vec<WifiAp, MAX_SCANNED> {
        self.mark_active().await;
        scan_cyw43_aps(&mut self.wifi_ctrl).await
    }

    /// Leaves the network that we are in, and joins the one in `cfg`. Otherwise returns why that
    /// failed, and whether it may work later.
    pub(crate) async fn join_wifi(
        &mut self,
        stack: Stack<'static>,
        app: &mut PicoTermApp<FirmwareDictSource>,
    ) -> Result<(), (Line, bool)> {
        self.wifi_ctrl.set_power_management(cyw43::PowerManagementMode::Performance).await;
        self.wifi_power_save = false;
        if !self.joined_ssid.is_empty() {
            let _ = with_timeout(Duration::from_secs(3), self.wifi_ctrl.leave()).await;
            self.joined_ssid.clear();
        }
        let ssid = self.cfg.wifi_ssid.clone();
        app.draw_splash(&mut self.display, &text::joining(&ssid), now_ms());
        app.draw_status_bar(&mut self.display, "", "");

        let mut join_opts = if self.cfg.wifi_pass.is_empty() {
            cyw43::JoinOptions::new_open()
        } else {
            cyw43::JoinOptions::new(self.cfg.wifi_pass.as_bytes())
        };
        let mut problem = None;
        for attempt in 0..2 {
            if attempt > 0 {
                app.draw_status_bar(&mut self.display, text::TRYING_ONCE_MORE.get(), "");
            }
            let join = self.wifi_ctrl.join(&ssid, join_opts.clone());
            let wave = |ms| app.draw_splash_name(&mut self.display, ms);
            let joined =
                while_waving(pin!(with_timeout(Duration::from_secs(12), join)), wave).await;
            problem = match joined {
                Ok(Ok(())) => None,
                Ok(Err(cyw43::JoinError::NetworkNotFound)) => {
                    Some((text::not_in_reach(&ssid), true))
                }
                Ok(Err(cyw43::JoinError::AuthenticationFailure)) => {
                    if join_opts.auth == cyw43::JoinAuth::Wpa2Wpa3 {
                        join_opts.auth = cyw43::JoinAuth::Wpa2;
                    }
                    Some((text::password_refused(&ssid), false))
                }
                Ok(Err(cyw43::JoinError::JoinFailure(_))) => {
                    Some((text::join_refused(&ssid), true))
                }
                Err(_) => Some((text::join_timeout(&ssid), true)),
            };
            if problem.is_none() {
                break;
            }
            // The chip may still be in the network, and then takes the next attempt badly: it refuses
            // some settings, and TCP is slow and stalls.
            let _ = with_timeout(Duration::from_secs(2), self.wifi_ctrl.leave()).await;
            Timer::after(Duration::from_millis(300)).await;
        }
        if let Some(problem) = problem {
            return Err(problem);
        }

        app.draw_status_bar(&mut self.display, text::GETTING_AN_ADDRESS.get(), "");
        let wave = |ms| app.draw_splash_name(&mut self.display, ms);
        let address = with_timeout(Duration::from_secs(12), stack.wait_config_up());
        if while_waving(pin!(address), wave).await.is_err() {
            let _ = with_timeout(Duration::from_secs(2), self.wifi_ctrl.leave()).await;
            return Err((text::no_address(&ssid), true));
        }
        self.joined_ssid = ssid;
        self.rssi = (None, None);
        // Only a network that works is worth keeping.
        self.cfg.remember_wifi();
        self.save_config();
        Ok(())
    }

    pub(crate) async fn poll_key(&mut self) -> Option<Key> {
        let key = keyboard::try_poll_key();
        let standby = keyboard::is_standby();
        if key.is_some() || standby != self.standby {
            self.standby = standby;
            self.mark_active().await;
        }
        key
    }

    /// Marks user/network activity and wakes CYW43439 back to `Performance` if sleeping, but not in
    /// standby: nobody waits for the screen then.
    pub(crate) async fn mark_active(&mut self) {
        self.last_activity = Instant::now();
        self.set_wifi_power_save(self.standby).await;
    }

    /// Drops CYW43439 into `PowerSave` after `WIFI_IDLE_POWERSAVE_SECS` of inactivity
    /// to cut radio power and heat while keeping TCP keep-alive connections online.
    pub(crate) async fn maybe_enter_power_save(&mut self) {
        if self.standby
            || self.last_activity.elapsed() >= Duration::from_secs(WIFI_IDLE_POWERSAVE_SECS)
        {
            self.set_wifi_power_save(true).await;
        }
    }

    async fn set_wifi_power_save(&mut self, on: bool) {
        if on != self.wifi_power_save {
            let mode = if on {
                cyw43::PowerManagementMode::PowerSave
            } else {
                cyw43::PowerManagementMode::Performance
            };
            self.wifi_ctrl.set_power_management(mode).await;
            self.wifi_power_save = on;
        }
    }
}
