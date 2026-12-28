//! PicoCalc SPI0 microSD card FAT32 driver using `embedded-sdmmc 0.10`.
//!
//! Hardware pinout (ClockworkPi PicoCalc v2.0):
//! - MISO (DAT0): GP16 (SPI0 RX)
//! - CS         : GP17
//! - SCK        : GP18 (SPI0 SCK)
//! - MOSI (CMD) : GP19 (SPI0 TX)
//! - CD (Detect): GP22 (active low with pull-up)
//!
//! Stores (strict FAT32 8.3 short filenames required by `embedded-sdmmc`):
//! - `/PICOTERM/CONFIG.JSN` (Wi-Fi & Rex server profiles JSON)
//! - `/PICOTERM/SSH.KEY`    (optional OpenSSH Ed25519 private key)
//! - `/PICOTERM/RIME.BIN`   (optional full Rime `rime-ice` PRDB v1 dictionary, cached in upper 4 MB PSRAM)
//! - `/PICOTERM/USERDB.BIN` (persistent user frequency & learned phrases, PRUD v1)

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use embassy_rp::Peri;
use embassy_rp::gpio::{Level, Output};
use embassy_rp::peripherals::{PIN_16, PIN_17, PIN_18, PIN_19, PIN_22, SPI0};
use embassy_rp::spi::{Blocking, Config as SpiConfig, Spi};
use embassy_time::Delay;
use embedded_hal_bus::spi::ExclusiveDevice;
use embedded_sdmmc::{
    Mode, RawDirectory, RawFile, RawVolume, SdCard, TimeSource, Timestamp, VolumeIdx,
    VolumeManager,
};
use pico_term_core::config::PicoConfig;
use pico_term_core::ime::DictSource;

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
    root_dir: RawDirectory,
    app_dir: RawDirectory,
    rime_file: Option<RawFile>,
    rime_len: usize,
    capacity: u64,
}

impl SdCardStorage {
    /// Attempts to mount FAT32 Partition 0 on PicoCalc's SPI0 SD card slot.
    /// Returns `None` cleanly if no card is inserted or mounting fails.
    pub fn try_mount(
        spi0: Peri<'static, SPI0>,
        pin_miso: Peri<'static, PIN_16>,
        pin_cs: Peri<'static, PIN_17>,
        pin_sck: Peri<'static, PIN_18>,
        pin_mosi: Peri<'static, PIN_19>,
        _pin_cd: Peri<'static, PIN_22>,
    ) -> Option<Self> {
        // Probe SPI directly instead of gating on GP22 card-detect switch polarity.
        // Start at 400 kHz for SD SPI initialization, then switch to 12 MHz after init.
        let mut cfg = SpiConfig::default();
        cfg.frequency = 400_000;
        let spi = Spi::new_blocking(spi0, pin_sck, pin_mosi, pin_miso, cfg);
        let cs = Output::new(pin_cs, Level::High);
        let spi_dev = ExclusiveDevice::new(spi, cs, Delay).ok()?;

        let sdcard = SdCard::new(spi_dev, Delay);
        // Probe card size (performs CMD0/CMD8/ACMD41/CMD9 initialization).
        let capacity = sdcard.num_bytes().ok()?;
        // Bump SPI0 clock to 12 MHz for fast 4 KiB page fills into PSRAM.
        sdcard.spi(|dev| {
            dev.bus_mut().set_frequency(12_000_000);
        });

        let mgr = VolumeManager::new_with_limits(sdcard, DummyClock, 0);
        let vol = mgr.open_raw_volume(VolumeIdx(0)).ok()?;
        let root_dir = mgr.open_root_dir(vol).ok()?;

        // `/PICO-REX` is on cards from before the project was renamed. Without either, make
        // `/PICOTERM`, and fall back to the root if that fails.
        let app_dir = mgr
            .open_dir(root_dir, "PICOTERM")
            .or_else(|_| mgr.open_dir(root_dir, "PICO-REX"))
            .or_else(|_| {
                mgr.make_dir_in_dir(root_dir, "PICOTERM")?;
                mgr.open_dir(root_dir, "PICOTERM")
            })
            .unwrap_or(root_dir);

        // Look for `/PICOTERM/RIME.BIN` first, then `/RIME.BIN`.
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
            root_dir,
            app_dir,
            rime_file,
            rime_len,
            capacity,
        })
    }

    /// The size of the whole card in bytes.
    pub fn capacity(&self) -> u64 {
        self.capacity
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
                Ok(0) | Err(_) => return false,
                Ok(n) => done += n,
            }
        }
        true
    }

    /// Loads `/PICOTERM/USERDB.BIN` if present (capped at 32 KiB).
    pub fn load_userdb(&mut self) -> Vec<u8> {
        self.load_file("USERDB.BIN", 32 * 1024)
    }

    /// Persists `UserDb` binary bytes to `/PICOTERM/USERDB.BIN`.
    pub fn save_userdb(&mut self, data: &[u8]) -> bool {
        self.write_small_file("USERDB.BIN", data)
    }

    /// Loads a file of `/PICOTERM/`; empty when there is none.
    pub fn load_file(&mut self, name: &str, max_bytes: usize) -> Vec<u8> {
        self.read_small_file(self.app_dir, name, max_bytes)
    }

    pub fn save_file(&mut self, name: &str, data: &[u8]) -> bool {
        self.write_small_file(name, data)
    }

    /// Loads `/PICOTERM/CONFIG.JSN`.
    pub fn load_config(&mut self) -> PicoConfig {
        let bytes = self.load_file("CONFIG.JSN", 8 * 1024);
        PicoConfig::from_json_bytes(&bytes)
    }

    /// Saves `/PICOTERM/CONFIG.JSN`.
    pub fn save_config(&mut self, cfg: &PicoConfig) -> bool {
        let bytes = cfg.to_json_bytes();
        self.write_small_file("CONFIG.JSN", &bytes)
    }

    /// Loads the optional OpenSSH Ed25519 private key `/PICOTERM/SSH.KEY` (or `/SSH.KEY`).
    pub fn load_ssh_key(&mut self) -> String {
        let mut bytes = self.load_file("SSH.KEY", 4 * 1024);
        if bytes.is_empty() {
            bytes = self.read_small_file(self.root_dir, "SSH.KEY", 4 * 1024);
        }
        let s = String::from_utf8(bytes).unwrap_or_default();
        String::from(s.trim_start_matches('\u{feff}'))
    }

    fn read_small_file(&mut self, dir: RawDirectory, name: &str, max_bytes: usize) -> Vec<u8> {
        let Ok(file) = self.mgr.open_file_in_dir(dir, name, Mode::ReadOnly) else {
            return Vec::new();
        };
        let len = (self.mgr.file_length(file).unwrap_or(0) as usize).min(max_bytes);
        let mut buf = alloc::vec![0u8; len];
        let mut done = 0usize;
        while done < len {
            match self.mgr.read(file, &mut buf[done..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => done += n,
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
