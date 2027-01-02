//! PicoCalc SPI0 microSD card FAT32 driver using `embedded-sdmmc 0.10`.
//!
//! Hardware pinout (ClockworkPi PicoCalc v2.0):
//! - MISO (DAT0): GP16 (SPI0 RX)
//! - CS         : GP17
//! - SCK        : GP18 (SPI0 SCK)
//! - MOSI (CMD) : GP19 (SPI0 TX)
//! - CD (Detect): GP22 (not used: a card is there if it answers)
//!
//! Stores (strict FAT32 8.3 short filenames required by `embedded-sdmmc`):
//! - `/PICOTERM/CONFIG.JSN` (Wi-Fi & Rex server profiles JSON)
//! - `/PICOTERM/SSH.KEY`    (optional OpenSSH Ed25519 private key)
//! - `/PICOTERM/PINYIN.DIC` and the like (dictionaries, one of which is open, cached in the PSRAM)
//! - `/PICOTERM/THEMES/` (themes for Ghostty, the only files with long names)
//! - `/PICOTERM/USERDB.BIN` (persistent user frequency & learned phrases, PRUD v1)

use core::fmt::{self, Write};
use core::ops::ControlFlow;

use embassy_time::{Duration, Instant};
use embedded_sdmmc::{
    LfnBuffer, Mode, RawDirectory, RawFile, RawVolume, TimeSource, Timestamp, VolumeIdx,
    VolumeManager,
};
use heapless::Vec;
use pico_term_core::config::PicoConfig;
use pico_term_core::file_map::FileMap;
use pico_term_core::fixed::cut;
use pico_term_core::ime::{DictFile, DictSource, UserDb, WordMemory};
use pico_term_core::theme::{CardThemes, Colors};
use pico_term_vt::num::to_u32;

use crate::card::{Card, CardSlot};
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

/// Files that are open at the same time: a dictionary, that of a task, and that of the app.
const MAX_FILES: usize = 3;
type Manager = VolumeManager<Card, DummyClock, 4, MAX_FILES, 1>;

/// A dictionary that is open.
struct Dictionary {
    file: RawFile,
    len: usize,
    /// Where it is, if it is there to read, and the card says it in the usual way.
    map: Option<FileMap>,
}

/// How many learned words the IME keeps.
pub const USERDB_ENTRIES: usize = 256;

/// For the app and the tasks.
pub type SharedCard = &'static Shared<SdCardStorage>;

pub struct SdCardStorage {
    mgr: Manager,
    _vol: RawVolume,
    root_dir: RawDirectory,
    app_dir: RawDirectory,
    dictionary: Option<Dictionary>,
    capacity: u64,
    /// How long the last download of a dictionary waited for the card.
    waited: Duration,
}

impl SdCardStorage {
    /// Attempts to mount FAT32 Partition 0 on PicoCalc's SPI0 SD card slot.
    /// Returns `None` cleanly if no card is inserted or mounting fails.
    pub fn try_mount(slot: CardSlot) -> Option<Self> {
        let (card, capacity) = Card::start(slot)?;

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
        if let Some(open) = self.dictionary.take() {
            let _ = self.mgr.close_file(open.file);
        }
    }

    /// Goes on with this one, from `/PICOTERM/` or else from the root. Returns whether it is there.
    fn open_dictionary(&mut self, which: DictFile) -> bool {
        self.close_dictionary();
        let open = |dir| {
            let file = self.mgr.open_file_in_dir(dir, which.name(), Mode::ReadOnly).ok()?;
            let len = self.mgr.file_length(file).map_or(0, |len| len as usize);
            Some(Dictionary { file, len, map: self.map_of(dir, which.name()) })
        };
        self.dictionary = open(self.app_dir).or_else(|| open(self.root_dir));
        self.dictionary.is_some()
    }

    fn map_of(&self, dir: RawDirectory, name: &str) -> Option<FileMap> {
        let entry = self.mgr.find_directory_entry(dir, name).ok()?;
        self.mgr.device(|card| {
            card.cluster_len()?;
            // `entry` has the number of the cluster, but keeps it to itself.
            let at = entry.entry_offset as usize;
            let first = card.with_block(entry.entry_block.0, |block| {
                let [.., a, b, _, _, _, _, c, d] = *block.get(at..)?.first_chunk::<28>()?;
                Some(u32::from_le_bytes([c, d, a, b]))
            });
            first.flatten().filter(|first| *first >= 2).map(FileMap::new)
        })
    }

    fn read_dictionary_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
        let Some(Dictionary { file, len, map }) = &mut self.dictionary else {
            return false;
        };
        if offset.checked_add(out.len()).is_none_or(|end| end > *len) {
            return false;
        }
        let read = |map| self.mgr.device(|card| read_mapped(card, map, offset, out));
        if map.as_mut().and_then(read).is_some() {
            return true;
        }
        // The file system looks up all of the file before that.
        let file = *file;
        self.mgr.file_seek_from_start(file, to_u32(offset)).is_ok()
            && self.read(file, out) == out.len()
    }

    /// Makes an empty one, to write to with [`Self::write_dictionary_at`]. Returns whether that worked. Nothing
    /// else may be written until [`Self::end_dictionary`].
    pub fn start_dictionary(&mut self, which: DictFile) -> bool {
        self.close_dictionary();
        self.waited = Duration::MIN;
        self.time(|this| {
            this.mgr.device(|card| card.start_long_write());
            let mode = Mode::ReadWriteCreateOrTruncate;
            let file = this.mgr.open_file_in_dir(this.app_dir, which.name(), mode);
            this.dictionary = file.ok().map(|file| Dictionary { file, len: 0, map: None });
            if this.dictionary.is_none() {
                let _ = this.mgr.device(|card| card.end_long_write());
            }
            this.dictionary.is_some()
        })
    }

    pub fn write_dictionary_at(&mut self, offset: usize, bytes: &[u8]) -> bool {
        self.time(|this| {
            this.dictionary.as_ref().is_some_and(|open| {
                this.mgr.file_seek_from_start(open.file, to_u32(offset)).is_ok()
                    && this.mgr.write(open.file, bytes).is_ok()
            })
        })
    }

    /// Ends what [`Self::start_dictionary`] began, and removes the file unless it is complete. Returns
    /// whether it is there.
    pub fn end_dictionary(&mut self, which: DictFile, is_complete: bool) -> bool {
        self.time(|this| {
            // All of it has to be on the card before the file has a length.
            let is_written = is_complete && this.mgr.device(|card| card.settle()).is_ok();
            let closed = this.dictionary.take().map(|open| this.mgr.close_file(open.file));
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
    pub fn load_userdb(&mut self, memory: &'static dyn WordMemory) -> UserDb {
        let Ok(file) = self.mgr.open_file_in_dir(self.app_dir, "USERDB.BIN", Mode::ReadOnly) else {
            return UserDb::new(memory, USERDB_ENTRIES);
        };
        let mut read = |out: &mut [u8]| self.read(file, out) == out.len();
        let userdb = UserDb::load(&mut read, memory, USERDB_ENTRIES);
        let _ = self.mgr.close_file(file);
        userdb
    }

    /// Saves `/PICOTERM/USERDB.BIN`.
    pub fn save_userdb(&mut self, userdb: &UserDb) -> bool {
        self.write_file("USERDB.BIN", Mode::ReadWriteCreateOrTruncate, |mgr, file| {
            userdb.save(&mut |part| mgr.write(file, part).is_ok())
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
        let mut cfg = PicoConfig::from_json_bytes(&file[..len]);
        cfg.theme.find(|name| self.load_theme(name));
        cfg
    }

    /// Has `work` work with `/PICOTERM/THEMES/`, if that is there.
    fn in_themes<R>(&self, work: impl FnOnce(&Manager, RawDirectory) -> R) -> Option<R> {
        let dir = self.mgr.open_dir(self.app_dir, "THEMES").ok()?;
        let done = work(&self.mgr, dir);
        let _ = self.mgr.close_dir(dir);
        Some(done)
    }

    /// What is in `/PICOTERM/THEMES/`.
    pub fn themes(&self) -> CardThemes {
        // Enough for every name.
        let mut name = [0; 3 * 255];
        let mut themes = CardThemes::default();
        self.in_themes(|mgr, dir| {
            mgr.iterate_dir_lfn(dir, &mut LfnBuffer::new(&mut name), |entry, name| {
                let kind = entry.attributes;
                if !(kind.is_directory() || kind.is_volume() || kind.is_hidden()) {
                    match name {
                        Some(name) => themes.add(name),
                        // Short ones have no other.
                        None => themes.add(&cut::<48>(&entry.name)),
                    }
                }
                ControlFlow::Continue(())
            })
        });
        themes
    }

    /// The colors of a file in `/PICOTERM/THEMES/`, if it is there and has any.
    pub fn load_theme(&self, name: &str) -> Option<Colors> {
        self.in_themes(|mgr, dir| {
            let file = mgr
                .open_long_name_file_in_dir(dir, name, Mode::ReadOnly)
                .or_else(|_| mgr.open_file_in_dir(dir, name, Mode::ReadOnly))
                .ok()?;
            let colors = Colors::read(|out| self.read(file, out));
            let _ = mgr.close_file(file);
            colors
        })?
    }

    /// Saves `/PICOTERM/CONFIG.JSN`, or only the blocks of it that are not on the card yet.
    pub fn save_config(&mut self, cfg: &PicoConfig) -> bool {
        let mut len = Length(0);
        // A longer one could not be read again.
        if cfg.write_json(&mut len).is_err() || len.0 > PicoConfig::MAX_FILE {
            return false;
        }
        self.write_file("CONFIG.JSN", Mode::ReadWriteCreateOrAppend, |mgr, file| {
            let mut out = FileWriter { mgr, file, at: 0, waiting: Vec::new() };
            // Spaces are where it was longer before, as much of it as would be read.
            let before = mgr.file_length(file).map_or(0, |len| len as usize);
            let more = before.min(PicoConfig::MAX_FILE).saturating_sub(len.0);
            cfg.write_json(&mut out).is_ok()
                && write!(out, "{:more$}", "").is_ok()
                && out.finish().is_ok()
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

    /// Reads from `at` in a file of `/PICOTERM/`. What is not there is as in flash that was erased.
    pub fn load_part(&self, name: &str, at: usize, out: &mut [u8]) {
        out.fill(0xFF);
        if let Ok(file) = self.mgr.open_file_in_dir(self.app_dir, name, Mode::ReadOnly) {
            if u32::try_from(at).is_ok_and(|at| self.mgr.file_seek_from_start(file, at).is_ok()) {
                self.read(file, out);
            }
            let _ = self.mgr.close_file(file);
        }
    }

    fn read_file(&mut self, dir: RawDirectory, name: &str, out: &mut [u8]) -> usize {
        let Ok(file) = self.mgr.open_file_in_dir(dir, name, Mode::ReadOnly) else {
            return 0;
        };
        let len = self.read(file, out);
        let _ = self.mgr.close_file(file);
        len
    }

    /// Has `write` write to a file of `/PICOTERM/`, which returns whether that worked.
    fn write_file(
        &mut self,
        name: &str,
        mode: Mode,
        write: impl FnOnce(&Manager, RawFile) -> bool,
    ) -> bool {
        let Ok(file) = self.mgr.open_file_in_dir(self.app_dir, name, mode) else {
            return false;
        };
        let ok = write(&self.mgr, file) && self.mgr.flush_file(file).is_ok();
        let _ = self.mgr.close_file(file);
        ok
    }
}

/// Reads from `offset` in a file. `None` if that did not work.
fn read_mapped(card: &Card, map: &mut FileMap, offset: usize, mut out: &mut [u8]) -> Option<()> {
    let cluster_len = card.cluster_len()?;
    let mut at = to_u32(offset);
    while !out.is_empty() {
        let cluster = map.cluster(at / cluster_len, |cluster| card.next_cluster(cluster))?;
        let block = card.first_block(cluster)? + at % cluster_len / to_u32(BLOCK);
        let start = at as usize % BLOCK;
        let (now, later) = out.split_at_mut(out.len().min(BLOCK - start));
        card.with_block(block, |block| now.copy_from_slice(&block[start..start + now.len()]))?;
        at += to_u32(now.len());
        out = later;
    }
    Some(())
}

/// Empties a file of `/PICOTERM/`, for a task.
pub fn empty_file(card: SharedCard, name: &str) {
    card.borrow_mut().write_file(name, Mode::ReadWriteCreateOrTruncate, |_, _| true);
}

/// A block of a file that nothing was written to.
pub const EMPTY: &[u8; BLOCK] = &[0xFF; BLOCK];
const BLOCK: usize = 512;

/// Writes `parts` of a file of `/PICOTERM/`, each to where it says, for a task. The file has at least `size`
/// bytes from then on. To replace all of it would take longer, and the most to give back what it had.
///
/// The card takes long, so the app may go on, and use the card, between any two blocks.
pub fn save_parts<'a>(
    card: SharedCard,
    name: &str,
    size: usize,
    parts: impl IntoIterator<Item = (usize, &'a [u8])>,
) -> bool {
    let open = || {
        let card = card.borrow();
        card.mgr.open_file_in_dir(card.app_dir, name, Mode::ReadWriteCreateOrAppend)
    };
    let Ok(file) = open() else {
        return false;
    };
    let write = |mut at: usize, mut data: &[u8]| {
        while !data.is_empty() {
            let (now, later) = data.split_at(data.len().min(BLOCK - at % BLOCK));
            let mgr = &card.borrow().mgr;
            let is_there =
                u32::try_from(at).is_ok_and(|at| mgr.file_seek_from_start(file, at).is_ok());
            if !is_there || mgr.write(file, now).is_err() {
                return false;
            }
            at += now.len();
            data = later;
        }
        true
    };
    let mut len = card.borrow().mgr.file_length(file).map_or(size, |len| len as usize);
    let mut ok = true;
    while ok && len < size {
        let more = (size - len).min(BLOCK - len % BLOCK);
        ok = write(len, &EMPTY[..more]);
        len += more;
    }
    let ok = ok
        && parts.into_iter().all(|(at, data)| write(at, data))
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

/// Writes text over a file, a block of the card at a time, and none that is there already: to write takes
/// three times as long as to read.
struct FileWriter<'a> {
    mgr: &'a Manager,
    file: RawFile,
    at: usize,
    waiting: Vec<u8, BLOCK>,
}

impl FileWriter<'_> {
    fn finish(&mut self) -> fmt::Result {
        let mut there = [0; BLOCK];
        let there = &mut there[..self.waiting.len()];
        let mgr = self.mgr;
        let at = u32::try_from(self.at).map_err(|_| fmt::Error)?;
        let go_there = || mgr.file_seek_from_start(self.file, at).map_err(|_| fmt::Error);
        go_there()?;
        // An error is most likely the end of the file.
        if mgr.read(self.file, there).ok() != Some(there.len()) || *there != *self.waiting {
            go_there()?;
            mgr.write(self.file, &self.waiting).map_err(|_| fmt::Error)?;
        }
        self.at += self.waiting.len();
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
        self.0.map_or(0, |sd| sd.borrow().dictionary.as_ref().map_or(0, |open| open.len))
    }

    fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
        self.0.is_some_and(|sd| sd.borrow_mut().read_dictionary_at(offset, out))
    }
}
