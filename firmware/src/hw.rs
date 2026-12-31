//! What the Wi-Fi page without a network and the app with its servers both use: the screen, the
//! memory, the SD card, and above all the Wi-Fi chip.

use core::pin::pin;

use embassy_net::tcp::FarMemory;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use heapless::Vec;
use pico_term_core::app::PicoTermApp;
use pico_term_core::config::{PicoConfig, Typed};
use pico_term_core::fixed::{Line, cut};
use pico_term_core::ime::{DictFile, PsramCachedDict, UserDb, WordMemory};
use pico_term_core::key::Key;
use pico_term_core::pages::About;
use pico_term_core::psram::PsramStore;
use pico_term_core::text;

use crate::display::PicoCalcDisplay;
use crate::psram::PioPsram;
use crate::radio::{Chip, Radio};
use crate::screens::{now_ms, while_waving};
use crate::sdcard::{SdDictSource, SharedCard};
use crate::shared::Shared;
use crate::tailscale::Tailscale;
use crate::update::InstalledFlash;
use crate::{keyboard, update};

/// Shared handle to PicoCalc's 8 MB PIO PSRAM (see `pico_term_core::psram` for its layout).
#[derive(Clone, Copy)]
pub(crate) struct SharedPsram(pub(crate) &'static Shared<PioPsram<'static>>);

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

impl WordMemory for SharedPsram {
    fn read(&self, at: usize, to: &mut [u8]) -> bool {
        self.0.borrow_mut().read(at, to)
    }

    fn write(&self, at: usize, from: &[u8]) -> bool {
        self.0.borrow_mut().write(at, from)
    }
}

/// Dictionaries on the SD card, with a cache in the PSRAM.
pub(crate) type FirmwareDictSource = PsramCachedDict<SdDictSource, SharedPsram>;

/// Idle duration on the Picker before switching CYW43439 Wi-Fi from `Performance`
/// to `PowerSave` (wakes back to `Performance` immediately on any key, data, or RPC).
const WIFI_IDLE_POWERSAVE_SECS: u64 = 45;

/// What the Wi-Fi page without a network and the app with its servers both use.
pub(crate) struct HwCtx {
    pub(crate) display: PicoCalcDisplay,
    pub(crate) psram: SharedPsram,
    pub(crate) flash: InstalledFlash,
    pub(crate) sd: Option<SharedCard>,
    pub(crate) radio: &'static Radio,
    pub(crate) cfg: &'static mut PicoConfig,
    /// Empty while there is none.
    pub(crate) joined_ssid: Typed,
    pub(crate) tailscale: &'static Tailscale,
    pub(crate) last_activity: Instant,
    /// What [`keyboard::is_standby`] was when the app asked for a key last.
    pub(crate) standby: bool,
    /// What to get once the app has stopped.
    pub(crate) download: Option<Download>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Download {
    /// A new firmware, if there is one.
    Firmware,
    Dictionary(DictFile),
}

impl HwCtx {
    /// Puts the configuration into effect, and saves it.
    pub(crate) fn save_config(&self) -> bool {
        let cfg = &*self.cfg;
        keyboard::set_lights(cfg.screen_light, cfg.key_light);
        keyboard::set_standby_after(cfg.standby_after);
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
        let mut about = About::new();
        // There is room for one more.
        let _ = about.push((text::VERSION, cut(update::VERSION)));
        let _ = about.push((text::SD_CARD, sd_card));
        let _ = about.push((text::PSRAM, cut(format_args!("{psram_mib} MiB {psram_bus}"))));
        about
    }

    /// Leaves the network that we are in, and joins the one in `cfg`. Otherwise returns why that
    /// failed, and whether it may work later.
    pub(crate) async fn join_wifi(
        &mut self,
        chip: &mut Chip,
        app: &mut PicoTermApp<FirmwareDictSource>,
    ) -> Result<(), (Line, bool)> {
        chip.wake().await;
        if !self.joined_ssid.is_empty() {
            let _ = with_timeout(Duration::from_secs(3), chip.control.leave()).await;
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
            let join = chip.control.join(&ssid, join_opts.clone());
            let join = with_timeout(Duration::from_secs(12), join);
            let joined = while_waving(pin!(join), app.renderer(), &mut self.display).await;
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
            let _ = with_timeout(Duration::from_secs(2), chip.control.leave()).await;
            Timer::after(Duration::from_millis(300)).await;
        }
        if let Some(problem) = problem {
            return Err(problem);
        }

        app.draw_status_bar(&mut self.display, text::GETTING_AN_ADDRESS.get(), "");
        let address = with_timeout(Duration::from_secs(12), chip.stack.wait_config_up());
        if while_waving(pin!(address), app.renderer(), &mut self.display).await.is_err() {
            let _ = with_timeout(Duration::from_secs(2), chip.control.leave()).await;
            return Err((text::no_address(&ssid), true));
        }
        self.joined_ssid = ssid;
        chip.joined();
        // Only a network that works is worth keeping.
        self.cfg.remember_wifi();
        self.save_config();
        Ok(())
    }

    pub(crate) fn poll_key(&mut self) -> Option<Key> {
        let key = keyboard::try_poll_key();
        let standby = keyboard::is_standby();
        if key.is_some() || standby != self.standby {
            self.standby = standby;
            self.mark_active();
        }
        if standby {
            self.display.sleep();
        } else {
            self.display.wake();
        }
        key
    }

    /// Marks user/network activity and wakes CYW43439 back to `Performance` if sleeping, but not in
    /// standby: nobody waits for the screen then.
    pub(crate) fn mark_active(&mut self) {
        self.last_activity = Instant::now();
        self.radio.save_power(self.standby);
    }

    /// Drops CYW43439 into `PowerSave` after `WIFI_IDLE_POWERSAVE_SECS` of inactivity
    /// to cut radio power and heat while keeping TCP keep-alive connections online.
    pub(crate) fn maybe_enter_power_save(&mut self) {
        if self.standby
            || self.last_activity.elapsed() >= Duration::from_secs(WIFI_IDLE_POWERSAVE_SECS)
        {
            self.radio.save_power(true);
        }
    }
}
