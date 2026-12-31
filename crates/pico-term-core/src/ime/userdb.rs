//! The words that were chosen before, a `PRUD` file. While the app runs, they are in the PSRAM.

use core::cmp::Reverse;

use heapless::Vec;
use pico_term_vt::num::{to_u8, to_u16};

use crate::psram::WORDS_PSRAM_AREA;
use crate::scrollback::MAX_LINE;
use crate::work::WORK;

const PRUD_MAGIC: &[u8; 4] = b"PRUD";
const PRUD_VERSION: u16 = 1;
const HEADER: usize = 12;
/// What each entry starts with: two lengths, how often it was chosen, and when that was the last time.
const ENTRY: usize = 10;

/// Bytes of the longest keys in it: 16 Hiragana.
const MAX_USER_KEY: usize = 48;
const MAX_USER_WORD: usize = 63;
/// The most words for one key that it tells.
pub(super) const MAX_FOUND: usize = 16;

/// Each entry has as much of the PSRAM.
const SLOT: usize = 128;
const _: () = assert!(ENTRY + MAX_USER_KEY + MAX_USER_WORD <= SLOT);
const SLOTS: usize = (WORDS_PSRAM_AREA.end - WORDS_PSRAM_AREA.start) / SLOT;
const _: () = assert!(SLOTS <= 1 << u8::BITS, "a slot has a number of one byte");

/// The PSRAM, for whoever only has a reference to it.
pub trait WordMemory {
    fn read(&self, at: usize, to: &mut [u8]) -> bool;
    fn write(&self, at: usize, from: &[u8]) -> bool;
}

/// A word that was chosen, as it is in the file.
#[derive(Clone)]
pub struct UserDbEntry([u8; SLOT]);

impl UserDbEntry {
    fn new(key: &str, word: &str, count: u32, last_seq: u32) -> Option<Self> {
        let fits = (1..=MAX_USER_KEY).contains(&key.len()) && word.len() <= MAX_USER_WORD;
        fits.then(|| {
            let mut entry = Self([0; SLOT]);
            entry.0[..2].copy_from_slice(&[to_u8(key.len()), to_u8(word.len())]);
            entry.set_use(count, last_seq);
            let text = &mut entry.0[ENTRY..][..key.len() + word.len()];
            let (to_key, to_word) = text.split_at_mut(key.len());
            to_key.copy_from_slice(key.as_bytes());
            to_word.copy_from_slice(word.as_bytes());
            entry
        })
    }

    fn set_use(&mut self, count: u32, last_seq: u32) {
        self.0[2..6].copy_from_slice(&count.to_le_bytes());
        self.0[6..ENTRY].copy_from_slice(&last_seq.to_le_bytes());
    }

    /// Key and word.
    fn texts(&self) -> (&str, &str) {
        let (key, word) = (usize::from(self.0[0]), usize::from(self.0[1]));
        let text = self.0.get(ENTRY..ENTRY + key + word).unwrap_or_default();
        let (key, word) = text.split_at_checked(key).unwrap_or_default();
        let text = |bytes| core::str::from_utf8(bytes).unwrap_or_default();
        (text(key), text(word))
    }

    #[must_use]
    pub fn key(&self) -> &str {
        self.texts().0
    }

    #[must_use]
    pub fn word(&self) -> &str {
        self.texts().1
    }

    #[must_use]
    pub fn count(&self) -> u32 {
        number_at(&self.0, 2)
    }

    /// Of all words that were chosen, which one this was the last time.
    #[must_use]
    pub fn last_seq(&self) -> u32 {
        number_at(&self.0, 6)
    }

    fn bytes(&self) -> &[u8] {
        let (key, word) = self.texts();
        &self.0[..ENTRY + key.len() + word.len()]
    }
}

/// Persistent user frequency & learned-phrase database (`PRUD` v1).
pub struct UserDb {
    memory: &'static dyn WordMemory,
    /// A [`hash`] of the key in each slot that is in use, so that few of them have to be read.
    hashes: Vec<u16, SLOTS>,
    max_entries: usize,
    seq: u32,
    dirty: bool,
}

fn number_at(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

/// Goes on with the byte before those that came so far. So all that `text` ends with is hashed at once.
const fn hash_before(hash: u32, byte: u8) -> u32 {
    (hash ^ byte as u32).wrapping_mul(0x0100_0193)
}

const HASH_START: u32 = 0x811C_9DC5;

/// The upper bits depend on all bytes.
const fn finish(hash: u32) -> u16 {
    (hash >> 16) as u16
}

fn hash(key: &str) -> u16 {
    finish(key.bytes().rev().fold(HASH_START, hash_before))
}

impl UserDb {
    /// An empty one in the [`WORDS_PSRAM_AREA`] of `memory`.
    #[must_use]
    pub fn new(memory: &'static dyn WordMemory, max_entries: usize) -> Self {
        let max_entries = max_entries.clamp(16, SLOTS);
        Self { memory, hashes: Vec::new(), max_entries, seq: 1, dirty: false }
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.hashes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.hashes.is_empty()
    }

    /// Another number after each change.
    #[must_use]
    pub const fn version(&self) -> u32 {
        self.seq
    }

    const fn place(slot: usize) -> usize {
        WORDS_PSRAM_AREA.start + slot * SLOT
    }

    fn entry(&self, slot: usize) -> Option<UserDbEntry> {
        let mut entry = UserDbEntry([0; SLOT]);
        self.memory.read(Self::place(slot), &mut entry.0).then_some(entry)
    }

    /// Those whose key has one of the `hashes`, and their slots.
    fn with_hashes(&self, hashes: &[u16]) -> impl Iterator<Item = (usize, UserDbEntry)> {
        let slots = self.hashes.iter().enumerate().filter(|(_, hash)| hashes.contains(hash));
        slots.filter_map(|(slot, _)| Some((slot, self.entry(slot)?)))
    }

    /// Those with this key, and their slots, in the order of the slots.
    pub(super) fn with_key(&self, key: &str) -> impl Iterator<Item = (usize, UserDbEntry)> {
        let hash = hash(key);
        let slots = self.hashes.iter().enumerate().filter(move |(_, other)| **other == hash);
        slots
            .filter_map(|(slot, _)| Some((slot, self.entry(slot)?)))
            .filter(move |(_, entry)| entry.key() == key)
    }

    /// Calls `found` with those whose key `text` ends with, in the order of the slots.
    pub(super) fn that_end(&self, text: &str, found: &mut dyn FnMut(usize, &UserDbEntry)) {
        let mut hashes: Vec<u16, MAX_USER_KEY> = Vec::new();
        let mut hash = HASH_START;
        for byte in text.bytes().rev().take(MAX_USER_KEY) {
            hash = hash_before(hash, byte);
            // Where a character starts.
            if byte & 0xC0 != 0x80 {
                let _ = hashes.push(finish(hash));
            }
        }
        for (slot, entry) in self.with_hashes(&hashes) {
            if text.ends_with(entry.key()) {
                found(slot, &entry);
            }
        }
    }

    /// The word in a slot that `with_key` or `that_end` told of.
    pub(super) fn has_word(&self, slot: usize, word: &str) -> bool {
        self.entry(slot).is_some_and(|entry| entry.word() == word)
    }

    /// Adds an entry that is not there yet, in place of one that was chosen rarely and long ago if there are
    /// too many.
    fn add(&mut self, new: &UserDbEntry) {
        let mut slot = self.len();
        if slot >= self.max_entries {
            let rank = |slot: &usize| {
                let mut start = [0; ENTRY];
                self.memory.read(Self::place(*slot), &mut start);
                (number_at(&start, 2).min(4), number_at(&start, 6))
            };
            slot = (0..slot).min_by_key(rank).unwrap_or_default();
        }
        // Without PSRAM, there are none.
        if !self.memory.write(Self::place(slot), &new.0) {
            return;
        }
        let hash = hash(new.key());
        match self.hashes.get_mut(slot) {
            Some(old) => *old = hash,
            None => {
                let _ = self.hashes.push(hash);
            }
        }
    }

    /// Records a committed `(key, word)` selection to boost its rank next time.
    pub fn record(&mut self, key: &str, word: &str) {
        let seq = self.seq.wrapping_add(1).max(1);
        let Some(new) = UserDbEntry::new(key, word, 1, seq).filter(|_| !word.is_empty()) else {
            return;
        };
        self.seq = seq;
        self.dirty = true;
        let known = self.with_key(key).find(|(_, entry)| entry.word() == word);
        if let Some((slot, mut entry)) = known {
            entry.set_use(entry.count().saturating_add(1), seq);
            self.memory.write(Self::place(slot), &entry.0);
        } else {
            self.add(&new);
        }
    }

    /// The words for `key` that were chosen most, and of those the last ones first.
    pub fn lookup<'a>(&'a self, key: &str) -> impl Iterator<Item = UserDbEntry> + use<'a> {
        type Rank = Reverse<(u32, u32)>;
        let mut hits: Vec<(Rank, usize), MAX_FOUND> = Vec::new();
        for (slot, entry) in self.with_key(key) {
            let rank = Reverse((entry.count(), entry.last_seq()));
            let at = hits.partition_point(|(other, _)| *other <= rank);
            if hits.is_full() && at < hits.len() {
                hits.pop();
            }
            let _ = hits.insert(at, (rank, slot));
        }
        hits.into_iter().filter_map(|(_, slot)| self.entry(slot))
    }

    /// Has `write` write the compact `PRUD` v1 file for the SD card, many entries at a time. Returns whether
    /// it could.
    pub fn save(&self, write: &mut dyn FnMut(&[u8]) -> bool) -> bool {
        let Some(space) = WORK.any() else {
            return false;
        };
        let mut work = space.hold(|| (), || [0; MAX_LINE]);
        let ((), part) = work.both();
        part[..4].copy_from_slice(PRUD_MAGIC);
        part[4..6].copy_from_slice(&PRUD_VERSION.to_le_bytes());
        part[6..8].copy_from_slice(&to_u16(self.len()).to_le_bytes());
        part[8..HEADER].copy_from_slice(&self.seq.to_le_bytes());
        let mut len = HEADER;
        for slot in 0..self.len() {
            let Some(entry) = self.entry(slot) else {
                return false;
            };
            let mut rest = entry.bytes();
            // Whole blocks of the card, as far as there are any.
            while !rest.is_empty() {
                let (now, later) = rest.split_at(rest.len().min(part.len() - len));
                part[len..len + now.len()].copy_from_slice(now);
                len += now.len();
                rest = later;
                if len == part.len() {
                    if !write(part) {
                        return false;
                    }
                    len = 0;
                }
            }
        }
        len == 0 || write(&part[..len])
    }

    /// Loads a `PRUD` v1 file. `read` fills what it gets with the next bytes, or returns `false` if there
    /// are not as many. A damaged file is empty, or ends where the damage is.
    pub fn load(
        read: &mut dyn FnMut(&mut [u8]) -> bool,
        memory: &'static dyn WordMemory,
        max_entries: usize,
    ) -> Self {
        let mut db = Self::new(memory, max_entries);
        let mut header = [0; HEADER];
        if !read(&mut header)
            || !header.starts_with(PRUD_MAGIC)
            || header[4..6] != PRUD_VERSION.to_le_bytes()
        {
            return db;
        }
        db.seq = number_at(&header, 8).max(1);
        for _ in 0..u16::from_le_bytes([header[6], header[7]]) {
            let mut entry = [0; ENTRY];
            let mut text = [0; 2 * u8::MAX as usize];
            if !read(&mut entry) {
                break;
            }
            let (key, word) = (usize::from(entry[0]), usize::from(entry[1]));
            if !read(&mut text[..key + word]) {
                break;
            }
            let (key, word) = text[..key + word].split_at(key);
            if let (Ok(key), Ok(word)) = (core::str::from_utf8(key), core::str::from_utf8(word)) {
                let (count, last_seq) = (number_at(&entry, 2), number_at(&entry, 6));
                if let Some(entry) = UserDbEntry::new(key, word, count, last_seq) {
                    db.add(&entry);
                }
            }
        }
        db
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::cell::RefCell;
    use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    use critical_section::Mutex;
    use pico_term_vt::{Test, test_list};

    use super::*;

    pub const TESTS: &[Test] =
        &test_list![words_are_kept_in_order, rare_words_make_room, all_words_are_in_the_file];

    /// The most entries that [`userdb`] has room for.
    const MOST: usize = 64;

    /// Stands for the PSRAM.
    struct Ram(Mutex<RefCell<[u8; MOST * SLOT]>>);

    impl WordMemory for Ram {
        fn read(&self, at: usize, to: &mut [u8]) -> bool {
            let at = at - WORDS_PSRAM_AREA.start;
            critical_section::with(|cs| {
                let ram = self.0.borrow_ref(cs);
                ram.get(at..at + to.len()).map(|from| to.copy_from_slice(from)).is_some()
            })
        }

        fn write(&self, at: usize, from: &[u8]) -> bool {
            let at = at - WORDS_PSRAM_AREA.start;
            critical_section::with(|cs| {
                let mut ram = self.0.borrow_ref_mut(cs);
                ram.get_mut(at..at + from.len()).map(|to| to.copy_from_slice(from)).is_some()
            })
        }
    }

    /// There are two at once at most.
    static RAMS: [Ram; 2] = [const { Ram(Mutex::new(RefCell::new([0; MOST * SLOT]))) }; 2];
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    fn ram() -> &'static dyn WordMemory {
        &RAMS[NEXT.fetch_add(1, Relaxed) % RAMS.len()]
    }

    /// An empty one, which overwrites the last but one.
    #[must_use]
    pub(crate) fn userdb(max_entries: usize) -> UserDb {
        assert!(max_entries <= MOST);
        UserDb::new(ram(), max_entries)
    }

    /// Writes it to a file and reads that.
    #[must_use]
    pub(crate) fn reloaded(db: &UserDb, max_entries: usize) -> UserDb {
        let mut file = Vec::new();
        assert!(db.save(&mut |part| {
            file.extend_from_slice(part);
            true
        }));
        let mut file = file.into_iter();
        let mut read = |part: &mut [u8]| {
            part.iter_mut().all(|to| file.next().map(|byte| *to = byte).is_some())
        };
        let db = UserDb::load(&mut read, ram(), max_entries);
        assert_eq!(file.next(), None);
        db
    }

    fn words(db: &UserDb, key: &str) -> Vec<String> {
        db.lookup(key).map(|entry| entry.word().into()).collect()
    }

    fn words_are_kept_in_order() {
        let mut db = userdb(16);
        for word in ["发", "法", "发", "罚", ""] {
            db.record("fa", word);
        }
        db.record(&"a".repeat(MAX_USER_KEY + 1), "长");
        db.record("fan", "饭");
        assert_eq!((words(&db, "fa"), db.len()), (["发", "罚", "法"].map(String::from).into(), 4));
        assert_eq!((words(&db, "f"), words(&db, "")), (Vec::new(), Vec::new()));
        let mut ending = Vec::new();
        db.that_end("chifan", &mut |slot, entry| {
            assert!(db.has_word(slot, entry.word()));
            ending.push(String::from(entry.word()));
        });
        assert_eq!(ending, ["饭"]);
    }

    fn rare_words_make_room() {
        let mut db = userdb(16);
        (0..16).for_each(|i| db.record(&format!("k{i}"), "word"));
        db.record("k0", "word");
        db.record("new", "word");
        let has = |key| !words(&db, key).is_empty();
        assert_eq!(
            (db.len(), has("k0"), has("k1"), has("k2"), has("new")),
            (16, true, false, true, true)
        );
    }

    /// Also if it is longer than what is written at once.
    fn all_words_are_in_the_file() {
        let mut db = userdb(MOST);
        (0..MOST).for_each(|i| db.record(&format!("{i}"), &format!("{i:-<60}")));
        let db = reloaded(&db, MOST);
        assert_eq!(db.len(), MOST);
        for i in [0, 50, MOST - 1] {
            assert_eq!(words(&db, &format!("{i}")), [format!("{i:-<60}")]);
        }
    }
}
