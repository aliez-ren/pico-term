//! PicoCalc SPI0 microSD (TF card) FAT32 driver using `embedded-sdmmc 0.10`.
//!
//! Hardware pinout (ClockworkPi PicoCalc v2.0):
//! - MISO (DAT0): GP16 (SPI0 RX)
//! - CS         : GP17
//! - SCK        : GP18 (SPI0 SCK)
//! - MOSI (CMD) : GP19 (SPI0 TX)
//! - CD (Detect): GP22 (active low with pull-up)
//!
//! Stores (strict FAT32 8.3 short filenames required by `embedded-sdmmc`):
//! - `/PICO-REX/CONFIG.JSN` (Wi-Fi & Rex server profiles JSON)
//! - `/PICO-REX/SSH.KEY`    (optional OpenSSH Ed25519 private key)
//! - `/PICO-REX/RIME.BIN`   (optional full Rime `rime-ice` PRDB v1 dictionary, cached in upper 4 MB PSRAM)
//! - `/PICO-REX/USERDB.BIN` (persistent user frequency & learned phrases, PRUD v1)

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use embassy_rp::Peri;
use embassy_rp::gpio::{Input, Level, Output, Pull};
use embassy_rp::peripherals::{PIN_16, PIN_17, PIN_18, PIN_19, PIN_22, SPI0};
use embassy_rp::spi::{Blocking, Config as SpiConfig, Spi};
use embassy_time::Delay;
use embedded_hal_bus::spi::ExclusiveDevice;
use embedded_sdmmc::{
    Mode, RawDirectory, RawFile, RawVolume, SdCard, TimeSource, Timestamp, VolumeIdx, VolumeManager,
};
use pico_rex_core::config::PicoConfig;
use pico_rex_core::ime::DictSource;

type SdSpiDev = ExclusiveDevice<Spi<'static, SPI0, Blocking>, Output<'static>, Delay>;
type SdBlockDev = SdCard<SdSpiDev, Delay>;

struct DummyClock;
impl TimeSource for DummyClock {
    fn get_timestamp(&self) -> Timestamp {
        Timestamp {
            year_since_1970: 56, // 2026
            zero_indexed_month: 0,
            zero_indexed_day: 0,
            hours: 0,
            minutes: 0,
            seconds: 0,
        }
    }
}

pub struct SdCardStorage {
    mgr: VolumeManager<SdBlockDev, DummyClock, 4, 4, 1>,
    _vol: RawVolume,
    _root_dir: RawDirectory,
    app_dir: RawDirectory,
    rime_file: Option<RawFile>,
    rime_len: usize,
}

impl SdCardStorage {
    /// Attempts to mount FAT32 Partition 0 on PicoCalc's SPI0 TF card slot.
    /// Returns `None` cleanly if no card is inserted or mounting fails.
    pub fn try_mount(
        spi0: Peri<'static, SPI0>,
        pin_miso: Peri<'static, PIN_16>,
        pin_cs: Peri<'static, PIN_17>,
        pin_sck: Peri<'static, PIN_18>,
        pin_mosi: Peri<'static, PIN_19>,
        pin_cd: Peri<'static, PIN_22>,
    ) -> Option<Self> {
        // Card Detect (GP22) is active-low when a TF card is inserted.
        let cd = Input::new(pin_cd, Pull::Up);
        if cd.is_high() {
            return None;
        }

        // Start at 400 kHz for SD SPI initialization, then switch to 12 MHz after init.
        let mut cfg = SpiConfig::default();
        cfg.frequency = 400_000;
        let spi = Spi::new_blocking(spi0, pin_sck, pin_mosi, pin_miso, cfg);
        let cs = Output::new(pin_cs, Level::High);
        let spi_dev = ExclusiveDevice::new(spi, cs, Delay).ok()?;

        let sdcard = SdCard::new(spi_dev, Delay);
        // Probe card size (performs CMD0/CMD8/ACMD41/CMD9 initialization).
        if sdcard.num_bytes().is_err() {
            return None;
        }
        // Bump SPI0 clock to 12 MHz for fast 4 KiB page fills into PSRAM.
        sdcard.spi(|dev| {
            dev.bus_mut().set_frequency(12_000_000);
        });

        let mgr = VolumeManager::new_with_limits(sdcard, DummyClock, 0);
        let vol = mgr.open_raw_volume(VolumeIdx(0)).ok()?;
        let root_dir = mgr.open_root_dir(vol).ok()?;

        // Ensure `/PICO-REX` directory exists; fall back to root if creating fails.
        let app_dir = match mgr.open_dir(root_dir, "PICO-REX") {
            Ok(d) => d,
            Err(_) => {
                let _ = mgr.make_dir_in_dir(root_dir, "PICO-REX");
                mgr.open_dir(root_dir, "PICO-REX").unwrap_or(root_dir)
            }
        };

        // Look for `/PICO-REX/RIME.BIN` first, then `/RIME.BIN`.
        let rime_file = mgr
            .open_file_in_dir(app_dir, "RIME.BIN", Mode::ReadOnly)
            .or_else(|_| mgr.open_file_in_dir(root_dir, "RIME.BIN", Mode::ReadOnly))
            .ok();
        let rime_len = rime_file
            .and_then(|f| mgr.file_length(f).ok())
            .unwrap_or(0) as usize;

        Some(Self {
            mgr,
            _vol: vol,
            _root_dir: root_dir,
            app_dir,
            rime_file,
            rime_len,
        })
    }

    pub fn has_rime_dict(&self) -> bool {
        self.rime_file.is_some() && self.rime_len >= 48
    }

    pub fn rime_len(&self) -> usize {
        self.rime_len
    }

    pub fn read_rime_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
        let Some(file) = self.rime_file else {
            return false;
        };
        let Some(end) = offset.checked_add(out.len()) else {
            return false;
        };
        if end > self.rime_len {
            return false;
        }
        if self.mgr.file_seek_from_start(file, offset as u32).is_err() {
            return false;
        }
        let mut done = 0usize;
        while done < out.len() {
            match self.mgr.read(file, &mut out[done..]) {
                Ok(0) => return false,
                Ok(n) => done += n,
                Err(_) => return false,
            }
        }
        true
    }

    /// Loads `/PICO-REX/USERDB.BIN` if present (capped at 32 KiB).
    pub fn load_userdb(&mut self) -> Vec<u8> {
        let Ok(file) = self
            .mgr
            .open_file_in_dir(self.app_dir, "USERDB.BIN", Mode::ReadOnly)
        else {
            return Vec::new();
        };
        let len = (self.mgr.file_length(file).unwrap_or(0) as usize).min(32 * 1024);
        let mut buf = alloc::vec![0u8; len];
        let mut done = 0usize;
        while done < len {
            match self.mgr.read(file, &mut buf[done..]) {
                Ok(0) => break,
                Ok(n) => done += n,
                Err(_) => break,
            }
        }
        buf.truncate(done);
        let _ = self.mgr.close_file(file);
        buf
    }

    /// Persists `UserDb` binary bytes to `/PICO-REX/USERDB.BIN`.
    pub fn save_userdb(&mut self, data: &[u8]) -> bool {
        self.write_small_file("USERDB.BIN", data)
    }

    /// Loads `/PICO-REX/CONFIG.JSN` (strict FAT 8.3 short name; falls back to macOS LFN alias `CONFIG~1.JSO`).
    pub fn load_config(&mut self) -> PicoConfig {
        let mut bytes = self.read_small_file("CONFIG.JSN", 8 * 1024);
        if bytes.is_empty() {
            bytes = self.read_small_file("CONFIG~1.JSO", 8 * 1024);
        }
        PicoConfig::from_json_bytes(&bytes)
    }

    /// Saves `/PICO-REX/CONFIG.JSN` (strict FAT 8.3 short filename).
    pub fn save_config(&mut self, cfg: &PicoConfig) -> bool {
        let bytes = cfg.to_json_bytes();
        self.write_small_file("CONFIG.JSN", &bytes)
    }

    /// Loads optional OpenSSH Ed25519 private key from `/PICO-REX/SSH.KEY`
    /// (also checks macOS FAT32 8.3 alias `ID_ED2~1` if user copied `ID_ED25519`).
    pub fn load_ssh_key(&mut self) -> String {
        let mut bytes = self.read_small_file("SSH.KEY", 4 * 1024);
        if bytes.is_empty() {
            bytes = self.read_small_file("ID_ED2~1", 4 * 1024);
        }
        String::from_utf8(bytes).unwrap_or_default()
    }

    fn read_small_file(&mut self, name: &str, max_bytes: usize) -> Vec<u8> {
        let Ok(file) = self.mgr.open_file_in_dir(self.app_dir, name, Mode::ReadOnly) else {
            return Vec::new();
        };
        let len = (self.mgr.file_length(file).unwrap_or(0) as usize).min(max_bytes);
        let mut buf = alloc::vec![0u8; len];
        let mut done = 0usize;
        while done < len {
            match self.mgr.read(file, &mut buf[done..]) {
                Ok(0) => break,
                Ok(n) => done += n,
                Err(_) => break,
            }
        }
        buf.truncate(done);
        let _ = self.mgr.close_file(file);
        buf
    }

    fn write_small_file(&mut self, name: &str, data: &[u8]) -> bool {
        let Ok(file) = self.mgr.open_file_in_dir(
            self.app_dir,
            name,
            Mode::ReadWriteCreateOrTruncate,
        ) else {
            return false;
        };
        let ok = self.mgr.write(file, data).is_ok() && self.mgr.flush_file(file).is_ok();
        let _ = self.mgr.close_file(file);
        ok
    }
}

/// `DictSource` adapter backed by `Rc<RefCell<SdCardStorage>>`.
pub struct SdRimeSource {
    sd: Rc<RefCell<SdCardStorage>>,
    len: usize,
}

impl SdRimeSource {
    pub fn new(sd: Rc<RefCell<SdCardStorage>>) -> Option<Self> {
        let len = {
            let guard = sd.borrow();
            if !guard.has_rime_dict() {
                return None;
            }
            guard.rime_len()
        };
        Some(Self { sd, len })
    }
}

impl DictSource for SdRimeSource {
    fn len(&self) -> usize {
        self.len
    }

    fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
        self.sd.borrow_mut().read_rime_at(offset, out)
    }
}
