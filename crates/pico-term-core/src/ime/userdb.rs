//! The words that were chosen before, a `PRUD` file.

use core::cmp::Reverse;

use heapless::Vec;
use pico_term_vt::num::{to_u8, to_u16};

use crate::room::{Held, Room};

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

/// Room for more than 256 usual words.
const MEMORY: usize = 8 * 1024;
type Entries = Vec<u8, MEMORY>;
/// There is one, but the tests make the next one before the last one is gone.
const PARTS: usize = if cfg!(feature = "selftest") { 2 } else { 1 };
static ROOM: Room<{ size_of::<Entries>().next_multiple_of(16) }, PARTS> = Room::new();

/// A word that was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserDbEntry<'a> {
    pub key: &'a str,
    pub word: &'a str,
    pub count: u32,
    pub last_seq: u32,
}

/// Persistent user frequency & learned-phrase database (`PRUD` v1).
pub struct UserDb {
    /// As they are in the file.
    entries: Held<'static, (), Entries>,
    len: usize,
    max_entries: usize,
    seq: u32,
    dirty: bool,
}

fn number_at(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

impl UserDb {
    /// # Panics
    /// If there are more of them than apps.
    #[must_use]
    pub fn new(max_entries: usize) -> Self {
        let entries = ROOM.any().map(|space| space.hold(|| (), Entries::new));
        Self {
            entries: entries.expect("there is only one app"),
            len: 0,
            max_entries: max_entries.max(16),
            seq: 1,
            dirty: false,
        }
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
        self.len
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Another number after each change.
    #[must_use]
    pub const fn version(&self) -> u32 {
        self.seq
    }

    /// Where each entry is, and the entry.
    fn places(&self) -> impl Iterator<Item = (usize, UserDbEntry<'_>)> {
        let data = self.entries.second();
        let mut next = 0;
        core::iter::from_fn(move || {
            let at = next;
            let key = at + ENTRY;
            let word = key + usize::from(*data.get(at)?);
            next = word + usize::from(data[at + 1]);
            let text = |bytes| core::str::from_utf8(bytes).unwrap_or_default();
            let entry = UserDbEntry {
                key: text(&data[key..word]),
                word: text(&data[word..next]),
                count: number_at(data, at + 2),
                last_seq: number_at(data, at + 6),
            };
            Some((at, entry))
        })
    }

    pub fn entries(&self) -> impl Iterator<Item = UserDbEntry<'_>> {
        self.places().map(|(_, entry)| entry)
    }

    /// Adds an entry that is not there yet. Those that were chosen rarely and long ago make room for it.
    fn add(&mut self, new: UserDbEntry<'_>) {
        if new.key.len() > MAX_USER_KEY || new.word.len() > MAX_USER_WORD {
            return;
        }
        let size = ENTRY + new.key.len() + new.word.len();
        while self.len >= self.max_entries || self.entries.second().len() + size > MEMORY {
            let oldest = self.places().min_by_key(|(_, e)| (e.count.min(4), e.last_seq));
            let Some((at, old)) = oldest else {
                return;
            };
            let end = at + ENTRY + old.key.len() + old.word.len();
            self.entries.both().1.drain(at..end);
            self.len -= 1;
        }
        let ((), data) = self.entries.both();
        for part in [
            &[to_u8(new.key.len()), to_u8(new.word.len())],
            &new.count.to_le_bytes()[..],
            &new.last_seq.to_le_bytes(),
            new.key.as_bytes(),
            new.word.as_bytes(),
        ] {
            let is_added = data.extend_from_slice(part).is_ok();
            debug_assert!(is_added);
        }
        self.len += 1;
    }

    /// Records a committed `(key, word)` selection to boost its rank next time.
    pub fn record(&mut self, key: &str, word: &str) {
        if key.is_empty()
            || key.len() > MAX_USER_KEY
            || word.is_empty()
            || word.len() > MAX_USER_WORD
        {
            return;
        }
        self.seq = self.seq.wrapping_add(1).max(1);
        self.dirty = true;
        let last_seq = self.seq;
        let known = self.places().find(|(_, e)| e.key == key && e.word == word);
        if let Some((at, count)) = known.map(|(at, e)| (at, e.count.saturating_add(1))) {
            let ((), data) = self.entries.both();
            data[at + 2..at + 6].copy_from_slice(&count.to_le_bytes());
            data[at + 6..at + ENTRY].copy_from_slice(&last_seq.to_le_bytes());
            return;
        }
        self.add(UserDbEntry { key, word, count: 1, last_seq });
    }

    /// Returns user-boosted words for `key`, sorted by `(count desc, recency desc)`.
    #[must_use]
    pub fn lookup(&self, key: &str) -> Vec<UserDbEntry<'_>, MAX_FOUND> {
        let rank = |entry: &UserDbEntry<'_>| Reverse((entry.count, entry.last_seq));
        let mut hits: Vec<UserDbEntry<'_>, MAX_FOUND> = Vec::new();
        for entry in self.entries().filter(|entry| entry.key == key) {
            let at = hits.partition_point(|hit| rank(hit) <= rank(&entry));
            if hits.is_full() && at < hits.len() {
                hits.pop();
            }
            let _ = hits.insert(at, entry);
        }
        hits
    }

    /// The compact `PRUD` v1 file for the SD card, in two parts.
    #[must_use]
    pub fn file(&self) -> ([u8; HEADER], &[u8]) {
        let mut header = [0; HEADER];
        header[..4].copy_from_slice(PRUD_MAGIC);
        header[4..6].copy_from_slice(&PRUD_VERSION.to_le_bytes());
        header[6..8].copy_from_slice(&to_u16(self.len).to_le_bytes());
        header[8..].copy_from_slice(&self.seq.to_le_bytes());
        (header, self.entries.second())
    }

    /// Loads a `PRUD` v1 file. `read` fills what it gets with the next bytes, or returns `false` if there
    /// are not as many. A damaged file is empty, or ends where the damage is.
    pub fn load(read: &mut dyn FnMut(&mut [u8]) -> bool, max_entries: usize) -> Self {
        let mut db = Self::new(max_entries);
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
                db.add(UserDbEntry { key, word, count, last_seq });
            }
        }
        db
    }
}
