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
//! - `/PICOTERM/PINYIN.DIC` and the like (dictionaries, one of which is open, cached in the PSRAM)
//! - `/PICOTERM/USERDB.BIN` (persistent user frequency & learned phrases, PRUD v1)

use core::fmt::{self, Write};

use embassy_rp::Peri;
use embassy_rp::gpio::{Level, Output};
use embassy_rp::peripherals::{PIN_16, PIN_17, PIN_18, PIN_19, PIN_22, SPI0};
use embassy_rp::spi::{Config as SpiConfig, Spi};
use embassy_time::{Duration, Instant};
use embedded_sdmmc::{
    Mode, RawDirectory, RawFile, RawVolume, TimeSource, Timestamp, VolumeIdx, VolumeManager,
};
use heapless::Vec;
use pico_term_core::config::PicoConfig;
use pico_term_core::ime::{DictFile, DictSource, UserDb};
use pico_term_vt::num::to_u32;

use crate::card::Card;
use crate::room;
use crate::shared::Shared;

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

type Manager = VolumeManager<Card, DummyClock, 4, 4, 1>;

/// How many learned words the IME keeps.
pub const USERDB_ENTRIES: usize = 256;

/// For the app and the tasks.
pub type SharedCard = &'static Shared<SdCardStorage>;

pub struct SdCardStorage {
    mgr: Manager,
    _vol: RawVolume,
    root_dir: RawDirectory,
    app_dir: RawDirectory,
    /// The dictionary that is open, and its length.
    dictionary: Option<(RawFile, usize)>,
    capacity: u64,
    /// How long the last download of a dictionary waited for the card.
    waited: Duration,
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
        let mut cfg = SpiConfig::default();
        cfg.frequency = 400_000;
        let spi = Spi::new_blocking(spi0, pin_sck, pin_mosi, pin_miso, cfg);
        let (card, capacity) = Card::start(spi, Output::new(pin_cs, Level::High))?;

        let mgr = VolumeManager::new_with_limits(card, DummyClock, 0);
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

        Some(Self {
            mgr,
            _vol: vol,
            root_dir,
            app_dir,
            dictionary: None,
            capacity,
            waited: Duration::MIN,
        })
    }

    /// The size of the whole card in bytes.
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    fn close_dictionary(&mut self) {
        if let Some((file, _)) = self.dictionary.take() {
            let _ = self.mgr.close_file(file);
        }
    }

    /// Goes on with this one, from `/PICOTERM/` or else from the root. Returns whether it is there.
    fn open_dictionary(&mut self, which: DictFile) -> bool {
        self.close_dictionary();
        let open = |dir| self.mgr.open_file_in_dir(dir, which.name(), Mode::ReadOnly);
        let file = open(self.app_dir).or_else(|_| open(self.root_dir));
        self.dictionary =
            file.ok().and_then(|file| Some((file, self.mgr.file_length(file).ok()? as usize)));
        self.dictionary.is_some()
    }

    fn read_dictionary_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
        let Some((file, len)) = self.dictionary else {
            return false;
        };
        offset.checked_add(out.len()).is_some_and(|end| end <= len)
            && self.mgr.file_seek_from_start(file, to_u32(offset)).is_ok()
            && self.read(file, out) == out.len()
    }

    /// Makes an empty one, to write to with [`Self::write_dictionary_at`]. Returns whether that worked. Nothing
    /// else may be written until [`Self::end_dictionary`].
    pub fn start_dictionary(&mut self, which: DictFile) -> bool {
        self.close_dictionary();
        self.waited = Duration::MIN;
        self.time(|this| {
            if this.mgr.device(|card| card.start_long_write()).is_err() {
                return false;
            }
            let mode = Mode::ReadWriteCreateOrTruncate;
            let file = this.mgr.open_file_in_dir(this.app_dir, which.name(), mode);
            this.dictionary = file.ok().map(|file| (file, 0));
            if this.dictionary.is_none() {
                let _ = this.mgr.device(|card| card.end_long_write());
            }
            this.dictionary.is_some()
        })
    }

    pub fn write_dictionary_at(&mut self, offset: usize, bytes: &[u8]) -> bool {
        self.time(|this| {
            this.dictionary.is_some_and(|(file, _)| {
                this.mgr.file_seek_from_start(file, to_u32(offset)).is_ok()
                    && this.mgr.write(file, bytes).is_ok()
            })
        })
    }

    /// Ends what [`Self::start_dictionary`] began, and removes the file unless it is complete. Returns
    /// whether it is there.
    pub fn end_dictionary(&mut self, which: DictFile, is_complete: bool) -> bool {
        self.time(|this| {
            // All of it has to be on the card before the file has a length.
            let is_written = is_complete && this.mgr.device(|card| card.settle()).is_ok();
            let closed = this.dictionary.take().map(|(file, _)| this.mgr.close_file(file));
            let is_there = is_written && matches!(closed, Some(Ok(())));
            if !is_there {
                let _ = this.mgr.delete_entry_in_dir(this.app_dir, which.name());
            }
            this.mgr.device(|card| card.end_long_write()).is_ok() && is_there
        })
    }

    /// Adds how long it takes to [`Self::waited`].
    fn time(&mut self, work: impl FnOnce(&mut Self) -> bool) -> bool {
        let start = Instant::now();
        let done = work(self);
        self.waited += start.elapsed();
        done
    }

    /// How long the last download of a dictionary waited for the card.
    pub fn waited(&self) -> Duration {
        self.waited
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

/// Replaces a file of `/PICOTERM/` with `data`, for a task. The card takes long, so the app may go on, and
/// use the card, between any two parts of this.
pub fn save_file(card: SharedCard, name: &str, data: &[u8]) -> bool {
    let open = || {
        let card = card.borrow();
        card.mgr.open_file_in_dir(card.app_dir, name, Mode::ReadWriteCreateOrTruncate)
    };
    let Ok(file) = open() else {
        return false;
    };
    let mut blocks = data.chunks(512);
    let ok = blocks.all(|block| card.borrow().mgr.write(file, block).is_ok())
        && card.borrow().mgr.flush_file(file).is_ok();
    let _ = card.borrow().mgr.close_file(file);
    ok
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

/// The dictionaries on the card, if there is one.
pub struct SdDictSource(pub Option<SharedCard>);

impl DictSource for SdDictSource {
    fn open(&mut self, file: DictFile) -> bool {
        self.0.is_some_and(|sd| sd.borrow_mut().open_dictionary(file))
    }

    fn len(&self) -> usize {
        self.0.and_then(|sd| sd.borrow().dictionary).map_or(0, |(_, len)| len)
    }

    fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
        self.0.is_some_and(|sd| sd.borrow_mut().read_dictionary_at(offset, out))
    }
}
