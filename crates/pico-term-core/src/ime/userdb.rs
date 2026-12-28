//! The words that were chosen before, a `PRUD` file.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use pico_term_vt::num::{to_u8, to_u16};

const PRUD_MAGIC: &[u8; 4] = b"PRUD";
const PRUD_VERSION: u16 = 1;

/// Bytes of the longest keys in it: 16 Hiragana.
const MAX_USER_KEY: usize = 48;

/// Persistent user frequency & learned-phrase database (`PRUD` v1).
#[derive(Debug, Clone)]
pub struct UserDbEntry {
    pub key: String,
    pub word: String,
    pub count: u32,
    pub last_seq: u32,
}

pub struct UserDb {
    pub(super) entries: Vec<UserDbEntry>,
    max_entries: usize,
    seq: u32,
    dirty: bool,
}

impl UserDb {
    #[must_use]
    pub fn new(max_entries: usize) -> Self {
        Self { entries: Vec::new(), max_entries: max_entries.max(16), seq: 1, dirty: false }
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
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Records a committed `(key, word)` selection to boost its rank next time.
    pub fn record(&mut self, key: &str, word: &str) {
        if key.is_empty() || key.len() > MAX_USER_KEY || word.is_empty() || word.len() > 63 {
            return;
        }
        self.seq = self.seq.wrapping_add(1).max(1);
        if let Some(e) = self.entries.iter_mut().find(|e| e.key == key && e.word == word) {
            e.count = e.count.saturating_add(1);
            e.last_seq = self.seq;
            self.dirty = true;
            return;
        }
        if self.entries.len() >= self.max_entries {
            // Evict least-recently-used low-count entry
            if let Some((evict_idx, _)) =
                self.entries.iter().enumerate().min_by_key(|(_, e)| (e.count.min(4), e.last_seq))
            {
                self.entries.swap_remove(evict_idx);
            }
        }
        self.entries.push(UserDbEntry {
            key: key.to_string(),
            word: word.to_string(),
            count: 1,
            last_seq: self.seq,
        });
        self.dirty = true;
    }

    /// Returns user-boosted words for `key`, sorted by `(count desc, recency desc)`.
    #[must_use]
    pub fn lookup(&self, key: &str) -> Vec<&UserDbEntry> {
        let mut hits: Vec<&UserDbEntry> = self.entries.iter().filter(|e| e.key == key).collect();
        hits.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| b.last_seq.cmp(&a.last_seq)));
        hits
    }

    /// Serializes `UserDb` into compact `PRUD` v1 binary bytes for SD card / host disk.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + self.entries.len() * 24);
        out.extend_from_slice(PRUD_MAGIC);
        out.extend_from_slice(&PRUD_VERSION.to_le_bytes());
        out.extend_from_slice(&to_u16(self.entries.len()).to_le_bytes());
        out.extend_from_slice(&self.seq.to_le_bytes());
        for e in &self.entries {
            let kb = e.key.as_bytes();
            let wb = e.word.as_bytes();
            if kb.len() > MAX_USER_KEY || wb.len() > 63 {
                continue;
            }
            out.push(to_u8(kb.len()));
            out.push(to_u8(wb.len()));
            out.extend_from_slice(&e.count.to_le_bytes());
            out.extend_from_slice(&e.last_seq.to_le_bytes());
            out.extend_from_slice(kb);
            out.extend_from_slice(wb);
        }
        out
    }

    /// Loads `UserDb` from `PRUD` v1 binary bytes (corrupt/empty input returns empty DB).
    #[must_use]
    pub fn from_bytes(data: &[u8], max_entries: usize) -> Self {
        let mut db = Self::new(max_entries);
        if data.len() < 12 || &data[0..4] != PRUD_MAGIC {
            return db;
        }
        let ver = u16::from_le_bytes([data[4], data[5]]);
        if ver != PRUD_VERSION {
            return db;
        }
        let count = u16::from_le_bytes([data[6], data[7]]) as usize;
        db.seq = u32::from_le_bytes([data[8], data[9], data[10], data[11]]).max(1);
        let mut pos = 12usize;
        for _ in 0..count.min(max_entries) {
            if pos + 10 > data.len() {
                break;
            }
            let klen = data[pos] as usize;
            let wlen = data[pos + 1] as usize;
            let cnt =
                u32::from_le_bytes([data[pos + 2], data[pos + 3], data[pos + 4], data[pos + 5]]);
            let lseq =
                u32::from_le_bytes([data[pos + 6], data[pos + 7], data[pos + 8], data[pos + 9]]);
            pos += 10;
            if pos + klen + wlen > data.len() {
                break;
            }
            if let (Ok(k), Ok(w)) = (
                core::str::from_utf8(&data[pos..pos + klen]),
                core::str::from_utf8(&data[pos + klen..pos + klen + wlen]),
            ) {
                db.entries.push(UserDbEntry {
                    key: k.to_string(),
                    word: w.to_string(),
                    count: cnt,
                    last_seq: lseq,
                });
            }
            pos += klen + wlen;
        }
        db
    }
}
