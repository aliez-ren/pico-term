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
//! - `/PICOTERM/RIME.BIN`   (optional full Rime `rime-ice` PRDB dictionary, cached in the PSRAM)
//! - `/PICOTERM/USERDB.BIN` (persistent user frequency & learned phrases, PRUD v1)

use core::cell::RefCell;
use core::fmt::{self, Write};

use embassy_rp::Peri;
use embassy_rp::gpio::{Level, Output};
use embassy_rp::peripherals::{PIN_16, PIN_17, PIN_18, PIN_19, PIN_22, SPI0};
use embassy_rp::spi::{Blocking, Config as SpiConfig, Spi};
use embassy_time::Delay;
use embedded_hal_bus::spi::ExclusiveDevice;
use embedded_sdmmc::{
    Mode, RawDirectory, RawFile, RawVolume, SdCard, TimeSource, Timestamp, VolumeIdx, VolumeManager,
};
use heapless::Vec;
use pico_term_core::config::PicoConfig;
use pico_term_core::ime::{DictSource, UserDb};
use pico_term_vt::num::to_u32;

use crate::room;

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

type Manager = VolumeManager<SdBlockDev, DummyClock, 4, 4, 1>;

/// How many learned words the IME keeps.
pub const USERDB_ENTRIES: usize = 256;

pub struct SdCardStorage {
    mgr: Manager,
    _vol: RawVolume,
    root_dir: RawDirectory,
    app_dir: RawDirectory,
    rime_file: Option<RawFile>,
    rime_len: usize,
    /// Whether the input method can use that file.
    pub is_rime_known: bool,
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
        // Bump SPI0 clock to 12 MHz to fill pages in the PSRAM fast.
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
        let rime_len = rime_file.and_then(|f| mgr.file_length(f).ok()).unwrap_or(0) as usize;

        Some(Self {
            mgr,
            _vol: vol,
            root_dir,
            app_dir,
            rime_file,
            rime_len,
            is_rime_known: false,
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
        if self.mgr.file_seek_from_start(file, to_u32(offset)).is_err() {
            return false;
        }
        self.read(file, out) == out.len()
    }

    /// Reads as much as there is. Returns how much that was.
    fn read(&self, file: RawFile, out: &mut [u8]) -> usize {
        let mut done = 0;
        while done < out.len() {
            match self.mgr.read(file, &mut out[done..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => done += n,
            }
        }
        done
    }

    /// Loads `/PICOTERM/USERDB.BIN` if present.
    pub fn load_userdb(&mut self) -> UserDb {
        let Ok(file) = self.mgr.open_file_in_dir(self.app_dir, "USERDB.BIN", Mode::ReadOnly) else {
            return UserDb::new(USERDB_ENTRIES);
        };
        let mut read = |out: &mut [u8]| self.read(file, out) == out.len();
        let userdb = UserDb::load(&mut read, USERDB_ENTRIES);
        let _ = self.mgr.close_file(file);
        userdb
    }

    /// Saves `/PICOTERM/USERDB.BIN`.
    pub fn save_userdb(&mut self, userdb: &UserDb) -> bool {
        let (header, entries) = userdb.file();
        self.write_file("USERDB.BIN", |mgr, file| {
            mgr.write(file, &header).is_ok() && mgr.write(file, entries).is_ok()
        })
    }

    /// Reads a file of `/PICOTERM/` into `out`, as much as fits. Returns how much that was, which is
    /// nothing if there is none.
    pub fn load_file(&mut self, name: &str, out: &mut [u8]) -> usize {
        self.read_file(self.app_dir, name, out)
    }

    pub fn save_file(&mut self, name: &str, data: &[u8]) -> bool {
        self.write_file(name, |mgr, file| mgr.write(file, data).is_ok())
    }

    /// Loads `/PICOTERM/CONFIG.JSN`.
    pub fn load_config(&mut self) -> PicoConfig {
        let Some(mut file) = room::config_file() else {
            return PicoConfig::default();
        };
        let ((), file) = file.both();
        let len = self.load_file("CONFIG.JSN", file);
        PicoConfig::from_json_bytes(&file[..len])
    }

    /// Saves `/PICOTERM/CONFIG.JSN`.
    pub fn save_config(&mut self, cfg: &PicoConfig) -> bool {
        let mut len = Length(0);
        // A longer one could not be read again.
        if cfg.write_json(&mut len).is_err() || len.0 > PicoConfig::MAX_FILE {
            return false;
        }
        self.write_file("CONFIG.JSN", |mgr, file| {
            let mut out = FileWriter { mgr, file, waiting: Vec::new() };
            cfg.write_json(&mut out).is_ok() && out.finish().is_ok()
        })
    }

    /// Loads the optional OpenSSH Ed25519 private key `/PICOTERM/SSH.KEY` (or `/SSH.KEY`).
    pub fn load_ssh_key<const N: usize>(&mut self, key: &mut Vec<u8, N>) {
        let _ = key.resize_default(N);
        let mut len = self.load_file("SSH.KEY", key);
        if len == 0 {
            len = self.read_file(self.root_dir, "SSH.KEY", key);
        }
        key.truncate(len);
    }

    fn read_file(&mut self, dir: RawDirectory, name: &str, out: &mut [u8]) -> usize {
        let Ok(file) = self.mgr.open_file_in_dir(dir, name, Mode::ReadOnly) else {
            return 0;
        };
        let len = self.read(file, out);
        let _ = self.mgr.close_file(file);
        len
    }

    /// Replaces a file of `/PICOTERM/` with what `write` writes, which returns whether that worked.
    fn write_file(&mut self, name: &str, write: impl FnOnce(&Manager, RawFile) -> bool) -> bool {
        let Ok(file) =
            self.mgr.open_file_in_dir(self.app_dir, name, Mode::ReadWriteCreateOrTruncate)
        else {
            return false;
        };
        let ok = write(&self.mgr, file) && self.mgr.flush_file(file).is_ok();
        let _ = self.mgr.close_file(file);
        ok
    }
}

/// Counts what is written.
struct Length(usize);

impl Write for Length {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.0 += text.len();
        Ok(())
    }
}

/// Writes text to a file, a block of the card at a time.
struct FileWriter<'a> {
    mgr: &'a Manager,
    file: RawFile,
    waiting: Vec<u8, 512>,
}

impl FileWriter<'_> {
    fn finish(&mut self) -> fmt::Result {
        self.mgr.write(self.file, &self.waiting).map_err(|_| fmt::Error)?;
        self.waiting.clear();
        Ok(())
    }
}

impl Write for FileWriter<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let mut rest = text.as_bytes();
        while !rest.is_empty() {
            let room = self.waiting.capacity() - self.waiting.len();
            let (now, later) = rest.split_at(rest.len().min(room));
            let _ = self.waiting.extend_from_slice(now);
            rest = later;
            if self.waiting.is_full() {
                self.finish()?;
            }
        }
        Ok(())
    }
}

/// The dictionary on the card.
pub struct SdRimeSource {
    sd: &'static RefCell<SdCardStorage>,
    len: usize,
}

impl SdRimeSource {
    pub fn new(sd: &'static RefCell<SdCardStorage>) -> Option<Self> {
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
