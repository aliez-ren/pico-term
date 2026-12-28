//! The input methods: Chinese by Pinyin (Simplified or Traditional) or Zhuyin, and Japanese by Latin
//! letters.
//!
//! - Dictionaries in the firmware ([`table`]) for all of them. The full Chinese one of Rime `rime-ice`,
//!   a `PRDB` file of the SD card in a cache in the PSRAM, takes the place of the one for Chinese
//! - Chinese by syllables, their beginning, or initials (简拼), and sentences of several words. All
//!   methods for it share the Simplified dictionary, see [`hant`] and [`zhuyin`]
//! - Japanese sentences ([`kana`])
//! - Words that were chosen before come first (`PRUD` file)
//! - Punctuation (`，。？！：；（）“”‘’《》、……——`)
//! - Pages of candidates that fit into the status bar

pub mod hant;
pub mod kana;
pub mod table;
pub mod zhuyin;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;
use pico_term_vt::num::{to_u8, to_u16};

use serde::{Deserialize, Serialize};

use crate::font::FontSize;
use crate::i18n::{Language, Text};
use crate::key::Key;
use crate::psram::PsramStore;

const PRDB_MAGIC: &[u8; 4] = b"PRDB";
const PRDB_HEADER_LEN: usize = 48;
const KEY_RECORD_LEN: usize = 12;
const DIR_BUCKETS: usize = 26 * 27;

const PRUD_MAGIC: &[u8; 4] = b"PRUD";
const PRUD_VERSION: u16 = 1;
/// Bytes of the longest keys in it: 16 Hiragana.
const MAX_USER_KEY: usize = 48;

/// Random-access read-only byte source for a `PRDB` v1 dictionary.
pub trait DictSource {
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool;
}

/// A dictionary in memory.
#[derive(Clone, Copy)]
pub struct SliceDictSource(pub &'static [u8]);

impl DictSource for SliceDictSource {
    fn len(&self) -> usize {
        self.0.len()
    }

    fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
        let Some(end) = offset.checked_add(out.len()) else {
            return false;
        };
        if end > self.0.len() {
            return false;
        }
        out.copy_from_slice(&self.0[offset..end]);
        true
    }
}

/// Two-way set-associative 4 KiB page cache over a `PsramStore` (upper 4 MB of PicoCalc's
/// 8 MB PIO PSRAM) accelerating random lookups into a large SD-card `RIME.BIN`.
pub struct PsramCachedDict<B, P> {
    backing: B,
    psram: P,
    base_addr: usize,
    /// File page held by each slot. A page goes to one of two neighbouring slots, and the first
    /// one's [`NEWER_WAY`] bit tells which was used last. With one slot per page, a word whose
    /// lookup needs two pages of the same slot would read the card every time.
    tags: Vec<u16>,
    page_buf: Box<[u8; 4096]>,
}

const NEWER_WAY: u16 = 1 << 15;
const INVALID_PAGE_TAG: u16 = NEWER_WAY - 1;
const CACHE_PAGE_SIZE: usize = 4096;

impl<B: DictSource, P: PsramStore> PsramCachedDict<B, P> {
    pub fn new(backing: B, psram: P, base_addr: usize, num_pages: usize) -> Self {
        let slots = (num_pages & !1).max(2);
        Self {
            backing,
            psram,
            base_addr,
            tags: vec![INVALID_PAGE_TAG; slots],
            page_buf: Box::new([0u8; CACHE_PAGE_SIZE]),
        }
    }

    pub fn into_parts(self) -> (B, P) {
        (self.backing, self.psram)
    }

    pub fn psram_mut(&mut self) -> &mut P {
        &mut self.psram
    }
}

impl<B: DictSource, P: PsramStore> DictSource for PsramCachedDict<B, P> {
    fn len(&self) -> usize {
        self.backing.len()
    }

    fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
        let total_len = self.backing.len();
        let Some(end) = offset.checked_add(out.len()) else {
            return false;
        };
        if end > total_len {
            return false;
        }
        if self.psram.capacity() < self.base_addr + self.tags.len() * CACHE_PAGE_SIZE
            || total_len > INVALID_PAGE_TAG as usize * CACHE_PAGE_SIZE
        {
            return self.backing.read_at(offset, out);
        }

        let mut pos = offset;
        let mut written = 0usize;
        while written < out.len() {
            let page_idx = to_u16(pos / CACHE_PAGE_SIZE);
            let in_page = pos % CACHE_PAGE_SIZE;
            let chunk = (CACHE_PAGE_SIZE - in_page).min(out.len() - written);
            let first = (page_idx as usize) % (self.tags.len() / 2) * 2;
            let hit = (0..2).find(|way| self.tags[first + way] & !NEWER_WAY == page_idx);
            let way = hit.unwrap_or(usize::from(self.tags[first] & NEWER_WAY == 0));
            let slot = first + way;
            let psram_page_addr = self.base_addr + slot * CACHE_PAGE_SIZE;

            if hit.is_none() {
                let page_off = (page_idx as usize) * CACHE_PAGE_SIZE;
                let avail = (total_len - page_off).min(CACHE_PAGE_SIZE);
                if !self.backing.read_at(page_off, &mut self.page_buf[..avail]) {
                    return false;
                }
                if avail < CACHE_PAGE_SIZE {
                    self.page_buf[avail..].fill(0);
                }
                self.psram.write(psram_page_addr, &self.page_buf[..]);
                self.tags[slot] = page_idx;
            }
            self.tags[first] = self.tags[first] & !NEWER_WAY | (to_u16(way) * NEWER_WAY);

            self.psram.read(psram_page_addr + in_page, &mut out[written..written + chunk]);
            pos += chunk;
            written += chunk;
        }
        true
    }
}

/// Parsed `PRDB` v1 header + 2-letter prefix jump tables.
struct PrdbHeader {
    full_count: u32,
    full_index_off: u32,
    full_dir_off: u32,
    abbr_count: u32,
    abbr_index_off: u32,
    abbr_dir_off: u32,
    key_strings_off: u32,
    blob_off: u32,
    total_words: u32,
}

#[derive(Clone, Copy)]
struct KeyRecord {
    key_str_off: u32,
    blob_off: u32,
    key_len: u8,
    cand_count: u8,
    blob_len: u16,
}

/// Read-only `PRDB` v1 dictionary handle over any `DictSource`.
pub struct PrdbDict<S: DictSource> {
    source: S,
    hdr: PrdbHeader,
}

impl<S: DictSource> PrdbDict<S> {
    pub fn open(mut source: S) -> Option<Self> {
        if source.len() < PRDB_HEADER_LEN {
            return None;
        }
        let mut raw = [0u8; PRDB_HEADER_LEN];
        if !source.read_at(0, &mut raw) {
            return None;
        }
        if &raw[0..4] != PRDB_MAGIC {
            return None;
        }
        let version = u16::from_le_bytes([raw[4], raw[5]]);
        if version != 1 {
            return None;
        }
        let u32_at = |o: usize| u32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
        let hdr = PrdbHeader {
            full_count: u32_at(8),
            full_index_off: u32_at(12),
            full_dir_off: u32_at(16),
            abbr_count: u32_at(20),
            abbr_index_off: u32_at(24),
            abbr_dir_off: u32_at(28),
            key_strings_off: u32_at(32),
            blob_off: u32_at(36),
            total_words: u32_at(40),
        };
        Some(Self { source, hdr })
    }

    pub fn total_words(&self) -> u32 {
        self.hdr.total_words
    }

    pub fn source_mut(&mut self) -> &mut S {
        &mut self.source
    }

    fn read_dir_range(&mut self, dir_off: u32, b_start: usize, b_end: usize) -> Option<(u32, u32)> {
        if b_start > DIR_BUCKETS || b_end > DIR_BUCKETS || b_start >= b_end {
            return None;
        }
        let mut s_buf = [0u8; 4];
        let mut e_buf = [0u8; 4];
        if !self.source.read_at(dir_off as usize + b_start * 4, &mut s_buf)
            || !self.source.read_at(dir_off as usize + b_end * 4, &mut e_buf)
        {
            return None;
        }
        Some((u32::from_le_bytes(s_buf), u32::from_le_bytes(e_buf)))
    }

    fn read_record(&mut self, index_off: u32, idx: u32) -> Option<KeyRecord> {
        let mut raw = [0u8; KEY_RECORD_LEN];
        let off = (index_off as usize) + (idx as usize) * KEY_RECORD_LEN;
        if !self.source.read_at(off, &mut raw) {
            return None;
        }
        Some(KeyRecord {
            key_str_off: u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
            blob_off: u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]),
            key_len: raw[8],
            cand_count: raw[9],
            blob_len: u16::from_le_bytes([raw[10], raw[11]]),
        })
    }

    fn read_key_bytes(&mut self, rec: KeyRecord, buf: &mut [u8; 32]) -> Option<usize> {
        let len = (rec.key_len as usize).min(32);
        let off = (self.hdr.key_strings_off as usize) + (rec.key_str_off as usize);
        if !self.source.read_at(off, &mut buf[..len]) {
            return None;
        }
        Some(len)
    }

    fn bucket_for_prefix(prefix: &[u8]) -> Option<(usize, usize)> {
        if prefix.is_empty() {
            return None;
        }
        let b0 = prefix[0];
        if !b0.is_ascii_lowercase() {
            return None;
        }
        let c0 = (b0 - b'a') as usize;
        if prefix.len() == 1 {
            Some((c0 * 27, (c0 + 1) * 27))
        } else {
            let b1 = prefix[1];
            if !b1.is_ascii_lowercase() {
                return None;
            }
            let c1 = (b1 - b'a') as usize + 1;
            let b = c0 * 27 + c1;
            Some((b, b + 1))
        }
    }

    fn bucket_for_exact(key: &[u8]) -> Option<(usize, usize)> {
        if key.is_empty() {
            return None;
        }
        let b0 = key[0];
        if !b0.is_ascii_lowercase() {
            return None;
        }
        let c0 = (b0 - b'a') as usize;
        let c1 = if key.len() >= 2 {
            let b1 = key[1];
            if !b1.is_ascii_lowercase() {
                return None;
            }
            (b1 - b'a') as usize + 1
        } else {
            0
        };
        let b = c0 * 27 + c1;
        Some((b, b + 1))
    }

    fn lookup_exact_table(
        &mut self,
        index_off: u32,
        dir_off: u32,
        count: u32,
        key: &[u8],
    ) -> Option<KeyRecord> {
        if count == 0 || key.is_empty() || key.len() > 32 {
            return None;
        }
        let (b_start, b_end) = Self::bucket_for_exact(key)?;
        let (mut lo, mut hi) = self.read_dir_range(dir_off, b_start, b_end)?;
        hi = hi.min(count);
        if key.len() <= 2 {
            // The bucket holds the keys that start with `key`, so `key` itself comes first.
            hi = hi.min(lo + 1);
        }
        let mut kbuf = [0u8; 32];
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let rec = self.read_record(index_off, mid)?;
            let klen = self.read_key_bytes(rec, &mut kbuf)?;
            match kbuf[..klen].cmp(key) {
                core::cmp::Ordering::Equal => return Some(rec),
                core::cmp::Ordering::Less => lo = mid + 1,
                core::cmp::Ordering::Greater => hi = mid,
            }
        }
        None
    }

    fn decode_candidates(&mut self, rec: KeyRecord, max_out: usize, out: &mut Vec<(String, u16)>) {
        if rec.blob_len == 0 || max_out == 0 {
            return;
        }
        let mut blob = vec![0u8; rec.blob_len as usize];
        let off = (self.hdr.blob_off as usize) + (rec.blob_off as usize);
        if !self.source.read_at(off, &mut blob) {
            return;
        }
        let mut pos = 0usize;
        let mut count = 0usize;
        while pos + 3 <= blob.len() && count < (rec.cand_count as usize).min(max_out) {
            let wlen = blob[pos] as usize;
            let weight = u16::from_le_bytes([blob[pos + 1], blob[pos + 2]]);
            pos += 3;
            if pos + wlen > blob.len() {
                break;
            }
            if let Ok(s) = core::str::from_utf8(&blob[pos..pos + wlen]) {
                out.push((s.to_string(), weight));
                count += 1;
            }
            pos += wlen;
        }
    }

    pub fn lookup_full(&mut self, key: &str, max_out: usize) -> Vec<(String, u16)> {
        let mut out = Vec::new();
        if let Some(rec) = self.lookup_exact_table(
            self.hdr.full_index_off,
            self.hdr.full_dir_off,
            self.hdr.full_count,
            key.as_bytes(),
        ) {
            self.decode_candidates(rec, max_out, &mut out);
        }
        out
    }

    pub fn lookup_abbr(&mut self, key: &str, max_out: usize) -> Vec<(String, u16)> {
        let mut out = Vec::new();
        if let Some(rec) = self.lookup_exact_table(
            self.hdr.abbr_index_off,
            self.hdr.abbr_dir_off,
            self.hdr.abbr_count,
            key.as_bytes(),
        ) {
            self.decode_candidates(rec, max_out, &mut out);
        }
        out
    }

    /// Finds top candidates whose full pinyin key starts with `prefix` (strictly longer).
    pub fn lookup_prefix(
        &mut self,
        prefix: &str,
        max_keys: usize,
        max_per_key: usize,
    ) -> Vec<(String, u16)> {
        let pbytes = prefix.as_bytes();
        if pbytes.is_empty() || pbytes.len() >= 32 || self.hdr.full_count == 0 {
            return Vec::new();
        }
        let Some((b_start, b_end)) = Self::bucket_for_prefix(pbytes) else {
            return Vec::new();
        };
        let Some((mut lo, mut hi)) = self.read_dir_range(self.hdr.full_dir_off, b_start, b_end)
        else {
            return Vec::new();
        };
        hi = hi.min(self.hdr.full_count);
        let range_end = hi;

        // Lower bound for `pbytes`: the start of the bucket if that is all it selects.
        if pbytes.len() <= 2 {
            hi = lo;
        }
        let mut kbuf = [0u8; 32];
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let Some(rec) = self.read_record(self.hdr.full_index_off, mid) else {
                return Vec::new();
            };
            let Some(klen) = self.read_key_bytes(rec, &mut kbuf) else {
                return Vec::new();
            };
            if &kbuf[..klen] < pbytes {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }

        let mut out = Vec::new();
        let mut visited = 0usize;
        let mut idx = lo;
        while idx < range_end && visited < max_keys {
            let Some(rec) = self.read_record(self.hdr.full_index_off, idx) else {
                break;
            };
            let Some(klen) = self.read_key_bytes(rec, &mut kbuf) else {
                break;
            };
            if !kbuf[..klen].starts_with(pbytes) {
                break;
            }
            if klen > pbytes.len() {
                self.decode_candidates(rec, max_per_key, &mut out);
                visited += 1;
            }
            idx += 1;
        }
        sort_by_weight(&mut out);
        out
    }
}

/// Puts the heaviest first, and those of the same weight in the order of the dictionary.
fn sort_by_weight(words: &mut [(String, u16)]) {
    words.sort_by_key(|&(_, weight)| core::cmp::Reverse(weight));
}

/// Persistent user frequency & learned-phrase database (`PRUD` v1).
#[derive(Debug, Clone)]
pub struct UserDbEntry {
    pub key: String,
    pub word: String,
    pub count: u32,
    pub last_seq: u32,
}

pub struct UserDb {
    entries: Vec<UserDbEntry>,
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

/// Sorted table of standard Mandarin Pinyin syllables (including `nv`/`lv`/`nve`/`lve`).
const VALID_SYLLABLES: &[&str] = &[
    "a", "ai", "an", "ang", "ao", "ba", "bai", "ban", "bang", "bao", "bei", "ben", "beng", "bi",
    "bian", "biao", "bie", "bin", "bing", "bo", "bu", "ca", "cai", "can", "cang", "cao", "ce",
    "cei", "cen", "ceng", "cha", "chai", "chan", "chang", "chao", "che", "chen", "cheng", "chi",
    "chong", "chou", "chu", "chua", "chuai", "chuan", "chuang", "chui", "chun", "chuo", "ci",
    "cong", "cou", "cu", "cuan", "cui", "cun", "cuo", "da", "dai", "dan", "dang", "dao", "de",
    "dei", "den", "deng", "di", "dia", "dian", "diao", "die", "ding", "diu", "dong", "dou", "du",
    "duan", "dui", "dun", "duo", "e", "ei", "en", "eng", "er", "fa", "fan", "fang", "fei", "fen",
    "feng", "fiao", "fo", "fou", "fu", "ga", "gai", "gan", "gang", "gao", "ge", "gei", "gen",
    "geng", "gong", "gou", "gu", "gua", "guai", "guan", "guang", "gui", "gun", "guo", "ha", "hai",
    "han", "hang", "hao", "he", "hei", "hen", "heng", "hm", "hng", "hong", "hou", "hu", "hua",
    "huai", "huan", "huang", "hui", "hun", "huo", "ji", "jia", "jian", "jiang", "jiao", "jie",
    "jin", "jing", "jiong", "jiu", "ju", "juan", "jue", "jun", "ka", "kai", "kan", "kang", "kao",
    "ke", "kei", "ken", "keng", "kong", "kou", "ku", "kua", "kuai", "kuan", "kuang", "kui", "kun",
    "kuo", "la", "lai", "lan", "lang", "lao", "le", "lei", "leng", "li", "lia", "lian", "liang",
    "liao", "lie", "lin", "ling", "liu", "lo", "long", "lou", "lu", "luan", "lue", "lun", "luo",
    "lv", "lve", "m", "ma", "mai", "man", "mang", "mao", "me", "mei", "men", "meng", "mi", "mian",
    "miao", "mie", "min", "ming", "miu", "mo", "mou", "mu", "n", "na", "nai", "nan", "nang", "nao",
    "ne", "nei", "nen", "neng", "ng", "ni", "nian", "niang", "niao", "nie", "nin", "ning", "niu",
    "nong", "nou", "nu", "nuan", "nue", "nun", "nuo", "nv", "nve", "o", "ou", "pa", "pai", "pan",
    "pang", "pao", "pei", "pen", "peng", "pi", "pian", "piao", "pie", "pin", "ping", "po", "pou",
    "pu", "qi", "qia", "qian", "qiang", "qiao", "qie", "qin", "qing", "qiong", "qiu", "qu", "quan",
    "que", "qun", "ran", "rang", "rao", "re", "ren", "reng", "ri", "rong", "rou", "ru", "rua",
    "ruan", "rui", "run", "ruo", "sa", "sai", "san", "sang", "sao", "se", "sen", "seng", "sha",
    "shai", "shan", "shang", "shao", "she", "shei", "shen", "sheng", "shi", "shou", "shu", "shua",
    "shuai", "shuan", "shuang", "shui", "shun", "shuo", "si", "song", "sou", "su", "suan", "sui",
    "sun", "suo", "ta", "tai", "tan", "tang", "tao", "te", "tei", "teng", "ti", "tian", "tiao",
    "tie", "ting", "tong", "tou", "tu", "tuan", "tui", "tun", "tuo", "wa", "wai", "wan", "wang",
    "wei", "wen", "weng", "wo", "wu", "xi", "xia", "xian", "xiang", "xiao", "xie", "xin", "xing",
    "xiong", "xiu", "xu", "xuan", "xue", "xun", "ya", "yan", "yang", "yao", "ye", "yi", "yin",
    "ying", "yo", "yong", "you", "yu", "yuan", "yue", "yun", "za", "zai", "zan", "zang", "zao",
    "ze", "zei", "zen", "zeng", "zha", "zhai", "zhan", "zhang", "zhao", "zhe", "zhei", "zhen",
    "zheng", "zhi", "zhong", "zhou", "zhu", "zhua", "zhuai", "zhuan", "zhuang", "zhui", "zhun",
    "zhuo", "zi", "zong", "zou", "zu", "zuan", "zui", "zun", "zuo",
];

fn is_valid_syllable(s: &str) -> bool {
    VALID_SYLLABLES.binary_search(&s).is_ok()
}

/// Splits raw pinyin input (e.g. `"zhongwen"` or `"xi'an"`) into syllable byte ranges
/// using DP minimizing syllable count (tie-breaking on longer first syllable).
#[must_use]
pub fn segment_pinyin(input: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut seg_start = 0usize;

    while seg_start < bytes.len() {
        if bytes[seg_start] == b'\'' {
            seg_start += 1;
            continue;
        }
        let mut seg_end = seg_start;
        while seg_end < bytes.len() && bytes[seg_end] != b'\'' {
            seg_end += 1;
        }
        let chunk = &input[seg_start..seg_end];
        let n = chunk.len();
        if n == 0 {
            continue;
        }

        // DP over chunk[0..n]: cost = (num_invalid_chars, num_syllables)
        let mut dp = vec![(u16::MAX, u16::MAX); n + 1];
        let mut prev = vec![0usize; n + 1];
        dp[0] = (0, 0);

        for i in 0..n {
            if dp[i].0 == u16::MAX {
                continue;
            }
            let max_len = (n - i).min(6);
            let mut matched_any = false;
            for len in (1..=max_len).rev() {
                if is_valid_syllable(&chunk[i..i + len]) {
                    let cand = (dp[i].0, dp[i].1.saturating_add(1));
                    if cand < dp[i + len] {
                        dp[i + len] = cand;
                        prev[i + len] = i;
                    }
                    matched_any = true;
                }
            }
            if !matched_any {
                // Allow partial / initial consonant (e.g. "zh", "z", "sh") as a 1-char token
                let cand = (dp[i].0.saturating_add(1), dp[i].1.saturating_add(1));
                if cand < dp[i + 1] {
                    dp[i + 1] = cand;
                    prev[i + 1] = i;
                }
            }
        }

        let mut rev = Vec::new();
        let mut cur = n;
        while cur > 0 {
            let p = prev[cur];
            rev.push((seg_start + p, seg_start + cur));
            cur = p;
        }
        rev.reverse();
        out.extend(rev);
        seg_start = seg_end;
    }

    out
}

/// One candidate item shown in the 8px status bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImeCandidate {
    pub text: String,
    /// Number of leading bytes of `preedit` consumed if this candidate is picked.
    pub consumed_bytes: usize,
    /// What it is recorded under in the `UserDb`: Pinyin or Hiragana.
    pub key: String,
    /// What the next word has to go with, in Japanese.
    class: u8,
}

/// View snapshot rendered inside the shared 320x8 bottom status bar when composing.
pub struct ImeBarView<'a> {
    pub preedit_display: String,
    pub candidates: &'a [ImeCandidate],
    /// `None` if `Enter` takes what was typed.
    pub highlighted: Option<usize>,
    /// Whether the digits choose a candidate.
    pub numbered: bool,
    pub has_prev_page: bool,
    pub has_next_page: bool,
}

/// Result of passing a `Key` into `Ime::handle_key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImeAction {
    PassThrough,
    Consumed,
    Commit(String),
}

/// What the letters stand for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InputMethod {
    /// Simplified Chinese.
    #[default]
    Pinyin,
    /// Traditional Chinese.
    PinyinHant,
    /// Traditional Chinese.
    Zhuyin,
    Japanese,
}

impl InputMethod {
    pub const ALL: [Self; 4] = [Self::Pinyin, Self::PinyinHant, Self::Zhuyin, Self::Japanese];

    /// The one for users of the app in this language, until they choose others.
    #[must_use]
    pub const fn of_language(language: Language) -> Self {
        match language {
            Language::En | Language::ZhHans => Self::Pinyin,
            Language::ZhHant => Self::PinyinHant,
            Language::Ja => Self::Japanese,
        }
    }

    /// What those who use it call it.
    #[must_use]
    pub const fn label(self) -> Text {
        Text::name(match self {
            Self::Pinyin => "拼音（简体）",
            Self::PinyinHant => "拼音（繁體）",
            Self::Zhuyin => "注音",
            Self::Japanese => "日本語（ローマ字）",
        })
    }

    /// For the status bar.
    #[must_use]
    pub const fn mark(self) -> &'static str {
        match self {
            Self::Pinyin => "简",
            Self::PinyinHant => "繁",
            Self::Zhuyin => "注",
            Self::Japanese => "あ",
        }
    }

    const fn is_traditional(self) -> bool {
        matches!(self, Self::PinyinHant | Self::Zhuyin)
    }
}

/// Characters that can be typed before something is chosen.
const MAX_PREEDIT: usize = 32;

/// Stateful `#![no_std]` IME engine.
pub struct Ime<S: DictSource> {
    /// The full Chinese dictionary, if there is one on the SD card.
    dict: Option<PrdbDict<S>>,
    userdb: UserDb,
    /// Those that `Ctrl+Space` goes through.
    methods: Vec<InputMethod>,
    enabled: bool,
    method: InputMethod,
    /// Text already chosen for earlier segments of a multi-segment sentence.
    committed_prefix: String,
    /// The keys of that text.
    committed_key: String,
    /// What the next word has to go with, in Japanese.
    committed_class: u8,
    /// What is being typed: Pinyin (`a-z` and `'`), Zhuyin, or Hiragana with letters at the end.
    preedit: String,
    /// All ranked candidates for current `preedit`.
    candidates: Vec<ImeCandidate>,
    /// Whether the user went on from typing to the candidates. In Zhuyin and Japanese, some keys do
    /// something else then.
    choosing: bool,
    /// Start index of each pixel-fitted page in `candidates`.
    page_starts: Vec<usize>,
    current_page: usize,
    /// Highlight index within the current page (`0..page_len`).
    page_cursor: usize,
    /// Whether the last `"` and the last `'` opened a quotation.
    open_quotes: [bool; 2],
    /// Of the status bar.
    font: FontSize,
}

/// Chinese syllables that were typed.
struct Syllables {
    /// Where each one ends in the `preedit`, and its Pinyin.
    all: Vec<(usize, String)>,
    /// If these may be the initials of a word.
    initials: Option<String>,
    /// How the Pinyin of a longer word would start.
    prefix: String,
}

impl Syllables {
    /// The Pinyin of the syllables in the range.
    fn key(&self, range: Range<usize>) -> String {
        self.all[range].iter().map(|(_, pinyin)| pinyin.as_str()).collect()
    }
}

/// Adds it, unless the same is there already.
fn push_unique(out: &mut Vec<ImeCandidate>, candidate: ImeCandidate) {
    if !out.iter().any(|c| c.text == candidate.text && c.consumed_bytes == candidate.consumed_bytes)
    {
        out.push(candidate);
    }
}

/// Words with their weight, as `PrdbDict` has them.
fn weighed(words: table::Words, max_out: usize) -> impl Iterator<Item = (String, u16)> {
    words.take(max_out).map(|word| (table::decoded(word.text), u16::from(u8::MAX - word.cost)))
}

impl<S: DictSource> Ime<S> {
    /// Without `dict`, Chinese words come from the firmware.
    #[must_use]
    pub fn new(dict: Option<PrdbDict<S>>, userdb: UserDb) -> Self {
        Self {
            dict,
            userdb,
            methods: vec![InputMethod::default()],
            enabled: false,
            method: InputMethod::default(),
            committed_prefix: String::new(),
            committed_key: String::new(),
            committed_class: kana::EDGE,
            preedit: String::new(),
            candidates: Vec::new(),
            choosing: false,
            page_starts: vec![0],
            current_page: 0,
            page_cursor: 0,
            open_quotes: [false; 2],
            font: FontSize::default(),
        }
    }

    /// Call this only between words.
    pub fn set_font(&mut self, font: FontSize) {
        self.font = font;
    }

    /// Those that `Ctrl+Space` goes through. Without any, programs get that key. If the one that is on
    /// is not there any more, it is turned off, and what is being typed is dropped.
    pub fn set_methods(&mut self, methods: Vec<InputMethod>) {
        if !methods.contains(&self.method) {
            self.clear();
            self.enabled = false;
        }
        self.methods = methods;
    }

    /// The one that is on.
    pub fn method(&self) -> Option<InputMethod> {
        self.enabled.then_some(self.method)
    }

    /// Turns on the first one, then each of the others, and then none.
    fn next_method(&mut self) {
        let next = if self.enabled {
            self.methods.iter().skip_while(|&&method| method != self.method).nth(1)
        } else {
            self.methods.first()
        };
        self.enabled = next.is_some();
        self.method = next.copied().unwrap_or(self.method);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn is_composing(&self) -> bool {
        !self.preedit.is_empty() || !self.committed_prefix.is_empty()
    }

    pub fn userdb(&self) -> &UserDb {
        &self.userdb
    }

    pub fn userdb_mut(&mut self) -> &mut UserDb {
        &mut self.userdb
    }

    pub fn clear(&mut self) {
        self.committed_prefix.clear();
        self.committed_key.clear();
        self.committed_class = kana::EDGE;
        self.preedit.clear();
        self.candidates.clear();
        self.choosing = false;
        self.page_starts.clear();
        self.page_starts.push(0);
        self.current_page = 0;
        self.page_cursor = 0;
    }

    fn lookup_full(&mut self, key: &str, max_out: usize) -> Vec<(String, u16)> {
        match &mut self.dict {
            Some(dict) => dict.lookup_full(key, max_out),
            None => weighed(table::ZH.find(key.as_bytes()), max_out).collect(),
        }
    }

    fn lookup_abbr(&mut self, key: &str, max_out: usize) -> Vec<(String, u16)> {
        match &mut self.dict {
            Some(dict) => dict.lookup_abbr(key, max_out),
            None => weighed(table::ZH_ABBR.find(key.as_bytes()), max_out).collect(),
        }
    }

    fn lookup_prefix(
        &mut self,
        prefix: &str,
        max_keys: usize,
        max_per_key: usize,
    ) -> Vec<(String, u16)> {
        if let Some(dict) = &mut self.dict {
            return dict.lookup_prefix(prefix, max_keys, max_per_key);
        }
        let mut out: Vec<_> = table::ZH
            .starting_with(prefix.as_bytes())
            .filter(|(key, _)| key.len() > prefix.len())
            .take(max_keys)
            .flat_map(|(_, words)| weighed(words, max_per_key))
            .collect();
        sort_by_weight(&mut out);
        out
    }

    /// Splits the `preedit`, if it is Chinese.
    fn syllables(&self) -> Syllables {
        if self.method == InputMethod::Zhuyin {
            let typed = zhuyin::syllables(&self.preedit);
            let is_initials = typed.len() >= 2 && typed.iter().all(zhuyin::Syllable::is_initial);
            let initials =
                || typed.iter().filter_map(|syllable| syllable.initial().chars().next()).collect();
            let mut prefix: String = typed.iter().map(zhuyin::Syllable::pinyin).collect();
            if let Some(last) = typed.last().filter(|last| last.is_initial()) {
                prefix.truncate(prefix.len() - last.pinyin().len() + last.initial().len());
            }
            return Syllables {
                all: typed.iter().map(|syllable| (syllable.end, syllable.pinyin())).collect(),
                initials: is_initials.then(initials),
                prefix,
            };
        }
        let letters: String = self.preedit.chars().filter(char::is_ascii_lowercase).collect();
        Syllables {
            all: segment_pinyin(&self.preedit)
                .into_iter()
                .map(|(start, end)| (end, self.preedit[start..end].to_string()))
                .collect(),
            initials: Some(letters.clone()).filter(|letters| letters.len() >= 2),
            prefix: letters,
        }
    }

    /// Formats `committed_prefix + segmented preedit` (e.g. `"zhong'wen"`),
    /// trimmed from the left so that the candidates keep most of the status bar.
    fn format_preedit_display(&self) -> String {
        let max_cells = usize::from(self.font.cols()) * 3 / 10;
        let mut out = self.committed_prefix.clone();
        match self.method {
            InputMethod::Pinyin | InputMethod::PinyinHant => {
                for (i, (s, e)) in segment_pinyin(&self.preedit).into_iter().enumerate() {
                    if i > 0 {
                        out.push('\'');
                    }
                    out.push_str(&self.preedit[s..e]);
                }
            }
            InputMethod::Japanese if self.preedit.ends_with("nn") => {
                out += &kana::finished(&self.preedit);
            }
            InputMethod::Zhuyin | InputMethod::Japanese => out += &self.preedit,
        }
        if self.font.text_cells(&out) <= max_cells {
            return out;
        }
        let chars: Vec<char> = out.chars().collect();
        let mut start = 0usize;
        while start + 1 < chars.len() {
            let tail: String = chars[start..].iter().collect();
            if self.font.text_cells(&tail) <= max_cells - 2 {
                return format!("..{tail}");
            }
            start += 1;
        }
        out
    }

    /// Computes the pages of up to 5 candidates that fit in the status bar.
    fn compute_pages(&mut self) {
        self.page_starts.clear();
        self.page_starts.push(0);
        if self.candidates.is_empty() {
            return;
        }

        // Around the candidates are a margin, the preedit, a bar between two blanks, two arrows and
        // a margin. `StripRenderer::draw_ime_status_bar` draws it like that.
        let around = self.font.text_cells(&self.format_preedit_display()) + 7;
        let room = usize::from(self.font.cols()).saturating_sub(around);

        let mut idx = 0usize;
        while idx < self.candidates.len() {
            let mut used = 0usize;
            let mut on_page = 0usize;
            while idx + on_page < self.candidates.len() && on_page < 5 {
                let label = format!("{}{}", on_page + 1, self.candidates[idx + on_page].text);
                let cells = self.font.text_cells(&label) + 1; // with the blank after it
                if on_page > 0 && used + cells > room {
                    break;
                }
                used += cells;
                on_page += 1;
            }
            let step = on_page.max(1);
            idx += step;
            if idx < self.candidates.len() {
                self.page_starts.push(idx);
            }
        }
    }

    fn current_page_slice(&self) -> &[ImeCandidate] {
        let start = *self.page_starts.get(self.current_page).unwrap_or(&0);
        let end = *self.page_starts.get(self.current_page + 1).unwrap_or(&self.candidates.len());
        &self.candidates[start.min(self.candidates.len())..end.min(self.candidates.len())]
    }

    /// Returns the live status-bar view when composing (`None` when idle).
    pub fn bar_view(&self) -> Option<ImeBarView<'_>> {
        if !self.is_composing() {
            return None;
        }
        let slice = self.current_page_slice();
        let highlighted = self.page_cursor.min(slice.len().saturating_sub(1));
        Some(ImeBarView {
            preedit_display: self.format_preedit_display(),
            candidates: slice,
            highlighted: (self.method != InputMethod::Japanese || self.choosing)
                .then_some(highlighted),
            numbered: self.method != InputMethod::Zhuyin || self.choosing,
            has_prev_page: self.current_page > 0,
            has_next_page: self.current_page + 1 < self.page_starts.len(),
        })
    }

    /// Chosen words are Traditional or Simplified, and only come back as such.
    fn user_key(&self, key: &str) -> String {
        if self.method.is_traditional() { format!("+{key}") } else { key.to_string() }
    }

    fn user_words(&self, key: &str, max_out: usize) -> Vec<String> {
        self.userdb
            .lookup(&self.user_key(key))
            .into_iter()
            .take(max_out)
            .map(|e| e.word.clone())
            .collect()
    }

    /// The word from the dictionary as the input method writes it, maybe in several ways.
    fn forms(&self, word: String) -> Vec<String> {
        if self.method.is_traditional() { hant::forms(&word) } else { vec![word] }
    }

    fn best_word_for_key(&mut self, key: &str) -> Option<String> {
        if let Some(word) = self.user_words(key, 1).pop() {
            return Some(word);
        }
        let (word, _) = self.lookup_full(key, 1).pop()?;
        self.forms(word).into_iter().next()
    }

    /// Rebuilds the ranked candidate list for the current `preedit`.
    fn refresh_candidates(&mut self) {
        self.current_page = 0;
        self.page_cursor = 0;
        self.candidates = match self.method {
            _ if self.preedit.is_empty() => Vec::new(),
            InputMethod::Japanese => self.japanese_candidates(),
            _ => self.chinese_candidates(),
        };
        self.compute_pages();
    }

    fn chinese_candidates(&mut self) -> Vec<ImeCandidate> {
        let typed = self.syllables();
        let count = typed.all.len();
        let norm = typed.key(0..count);
        if norm.is_empty() {
            return Vec::new();
        }
        let total_len = self.preedit.len();
        let mut cands = Vec::new();
        let candidate = |text: String, consumed_bytes: usize, key: &str| ImeCandidate {
            text,
            consumed_bytes,
            key: key.to_string(),
            class: kana::EDGE,
        };

        // 1. User-learned exact matches (highest priority!)
        for w in self.user_words(&norm, usize::MAX) {
            push_unique(&mut cands, candidate(w, total_len, &norm));
        }

        // 2. Exact full-pinyin dictionary matches
        for (w, _) in self.lookup_full(&norm, 48) {
            for w in self.forms(w) {
                push_unique(&mut cands, candidate(w, total_len, &norm));
            }
        }

        // 3. Greedy multi-syllable sentence composition (for multi-word input not in dict)
        if count >= 2 && cands.is_empty() {
            let mut sentence = String::new();
            let mut i = 0usize;
            while i < count {
                let found = (1..=(count - i).min(6)).rev().find_map(|span| {
                    self.best_word_for_key(&typed.key(i..i + span)).map(|word| (span, word))
                });
                let Some((span, word)) = found else {
                    sentence.clear();
                    break;
                };
                sentence.push_str(&word);
                i += span;
            }
            if !sentence.is_empty() {
                push_unique(&mut cands, candidate(sentence, total_len, &norm));
            }
        }

        // 4. Initial abbreviation (简拼) exact matches (e.g. "zw" -> "中文", "nh" -> "你好")
        if let Some(initials) = typed.initials.as_ref().filter(|initials| initials.len() <= 5) {
            for (w, _) in self.lookup_abbr(initials, 12) {
                for w in self.forms(w) {
                    push_unique(&mut cands, candidate(w, total_len, &norm));
                }
            }
        }

        // 5. Prefix-phrase candidates for partial selection (e.g. pick "我是" from "woshizhongguoren")
        for span in (1..count.min(6)).rev() {
            let end_byte = typed.all[span - 1].0;
            let k = typed.key(0..span);
            for w in self.user_words(&k, 2) {
                push_unique(&mut cands, candidate(w, end_byte, &k));
            }
            let limit = if span == 1 { 12 } else { 4 };
            for (w, _) in self.lookup_full(&k, limit) {
                for w in self.forms(w) {
                    push_unique(&mut cands, candidate(w, end_byte, &k));
                }
            }
        }

        // 6. Prefix completion in full table (e.g. "zhongg" -> "中国", "中共")
        if cands.len() < 10 {
            for (w, _) in self.lookup_prefix(&typed.prefix, 8, 3) {
                for w in self.forms(w) {
                    push_unique(&mut cands, candidate(w, total_len, &norm));
                }
                if cands.len() >= 25 {
                    break;
                }
            }
        }
        cands
    }

    fn japanese_candidates(&self) -> Vec<ImeCandidate> {
        let reading = kana::Reading::new(&self.preedit);
        let kana = reading.kana.as_slice();
        if kana.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut push = |(text, class): (String, u8), len: usize| {
            let key = kana[..len].iter().collect();
            push_unique(
                &mut out,
                ImeCandidate { text, consumed_bytes: reading.ends[len - 1], key, class },
            );
        };

        // 1. All of it: what was chosen before, the best sentence, words, and as it is
        let all = kana.len();
        let sentence = kana::convert(kana, self.committed_class, &self.userdb);
        for word in self.user_words(&kana.iter().collect::<String>(), usize::MAX) {
            push((word, sentence.class), all);
        }
        push((sentence.text, sentence.class), all);
        for word in kana::words(kana) {
            push(word, all);
        }
        push((kana.iter().collect(), sentence.class), all);
        push((kana::katakana(kana), sentence.class), all);

        // 2. Longer words that start like that
        if all >= 2 {
            for word in kana::completions(kana, 4) {
                push(word, all);
            }
        }

        // 3. The start of it, first the first word of the sentence
        let first = sentence.first;
        for len in core::iter::once(first).chain((1..all.min(12)).rev().filter(|&len| len != first))
        {
            if len >= all {
                continue;
            }
            for word in self.user_words(&kana[..len].iter().collect::<String>(), 2) {
                push((word, sentence.class), len);
            }
            let limit = if len == first { 16 } else { 4 };
            for word in kana::words(&kana[..len]).into_iter().take(limit) {
                push(word, len);
            }
        }
        out
    }

    /// Everything as it was typed.
    fn commit_typed(&mut self) -> ImeAction {
        let mut typed = core::mem::take(&mut self.committed_prefix);
        if self.method == InputMethod::Japanese {
            typed += &kana::finished(&self.preedit);
        } else {
            typed += &self.preedit;
        }
        self.clear();
        ImeAction::Commit(typed)
    }

    /// The highlighted candidate, or what was typed if there is none.
    fn commit_highlighted(&mut self) -> ImeAction {
        if self.candidates.is_empty() {
            self.commit_typed()
        } else {
            self.commit_candidate_at_page_slot(self.page_cursor)
        }
    }

    fn record(&mut self, key: &str, word: &str) {
        let key = self.user_key(key);
        self.userdb.record(&key, word);
    }

    fn commit_candidate_at_page_slot(&mut self, slot: usize) -> ImeAction {
        let Some(chosen) = self.current_page_slice().get(slot).cloned() else {
            return ImeAction::Consumed;
        };
        // Japanese sentences that were right at once would fill it in no time.
        let is_news = self.method != InputMethod::Japanese || self.current_page > 0 || slot > 0;
        if is_news || !self.user_words(&chosen.key, 1).is_empty() {
            self.record(&chosen.key, &chosen.text);
        }

        if chosen.consumed_bytes >= self.preedit.len() {
            let mut full_word = core::mem::take(&mut self.committed_prefix);
            full_word.push_str(&chosen.text);
            let mut full_key = core::mem::take(&mut self.committed_key);
            full_key.push_str(&chosen.key);
            // Also learn the complete multi-segment phrase in UserDb!
            if full_key != chosen.key {
                self.record(&full_key, &full_word);
            }
            self.clear();
            ImeAction::Commit(full_word)
        } else {
            self.committed_prefix.push_str(&chosen.text);
            self.committed_key.push_str(&chosen.key);
            self.committed_class = chosen.class;
            self.choosing = true;
            let rest = self.preedit[chosen.consumed_bytes..].trim_start_matches('\'').to_string();
            self.preedit = rest;
            self.refresh_candidates();
            ImeAction::Consumed
        }
    }

    fn map_punctuation(&mut self, c: char) -> Option<&'static str> {
        if self.method == InputMethod::Japanese {
            return Some(match c {
                ',' => "、",
                '.' => "。",
                '?' => "？",
                '!' => "！",
                ':' => "：",
                '(' => "（",
                ')' => "）",
                '[' => "「",
                ']' => "」",
                '{' => "『",
                '}' => "』",
                '/' => "・",
                '~' => "〜",
                '-' => "ー",
                _ => return None,
            });
        }
        let is_traditional = self.method.is_traditional();
        let mapped = match c {
            // The keys without `Shift` are symbols.
            '<' if self.method == InputMethod::Zhuyin => "，",
            '>' if self.method == InputMethod::Zhuyin => "。",
            '[' if is_traditional => "「",
            ']' if is_traditional => "」",
            '{' if is_traditional => "『",
            '}' if is_traditional => "』",
            ',' => "，",
            '.' => "。",
            '?' => "？",
            '!' => "！",
            ':' => "：",
            ';' => "；",
            '(' => "（",
            ')' => "）",
            '[' => "【",
            ']' => "】",
            '<' => "《",
            '>' => "》",
            '\\' => "、",
            '^' => "……",
            '_' => "——",
            '"' => {
                self.open_quotes[0] = !self.open_quotes[0];
                match (is_traditional, self.open_quotes[0]) {
                    (false, true) => "“",
                    (false, false) => "”",
                    (true, true) => "「",
                    (true, false) => "」",
                }
            }
            '\'' => {
                self.open_quotes[1] = !self.open_quotes[1];
                match (is_traditional, self.open_quotes[1]) {
                    (false, true) => "‘",
                    (false, false) => "’",
                    (true, true) => "『",
                    (true, false) => "』",
                }
            }
            _ => return None,
        };
        Some(mapped)
    }

    /// Handles a key event in Terminal mode.
    pub fn handle_key(&mut self, key: Key) -> ImeAction {
        // macOS keeps `Ctrl+Space` from the emulator. Programs get nothing for the other one anyway.
        if matches!(key, Key::Ctrl(' ' | '`')) && !self.methods.is_empty() {
            let action =
                if self.is_composing() { self.commit_typed() } else { ImeAction::Consumed };
            self.next_method();
            return action;
        }
        if !self.enabled {
            return ImeAction::PassThrough;
        }
        let is_composing = self.is_composing();
        if let Key::Char(c) = key
            && let Some(action) = self.type_char(c)
        {
            return action;
        }
        if is_composing {
            return self.handle_composing_key(key);
        }
        if let Key::Char(c) = key
            && let Some(mark) = self.map_punctuation(c)
        {
            return ImeAction::Commit(mark.to_string());
        }
        ImeAction::PassThrough
    }

    /// Takes the character if it is part of what is written, and does not choose from it.
    fn type_char(&mut self, c: char) -> Option<ImeAction> {
        let is_composing = self.is_composing();
        let is_full = self.preedit.chars().count() >= MAX_PREEDIT;
        match self.method {
            InputMethod::Pinyin | InputMethod::PinyinHant => {
                if !(c.is_ascii_lowercase() || c == '\'' && is_composing) {
                    return None;
                }
                if !is_full {
                    self.preedit.push(c);
                }
            }
            InputMethod::Zhuyin => {
                if self.choosing && matches!(c, '1'..='5') {
                    return None;
                }
                let last = zhuyin::syllables(&self.preedit).pop();
                let symbol = if c == ' ' {
                    // It ends a syllable, and only chooses after that.
                    let is_open = last.is_some_and(|last| !last.has_tone && last.is_whole());
                    let is_initials = self.syllables().initials.is_some();
                    (is_open && !is_initials && !self.choosing).then_some(zhuyin::FIRST_TONE)?
                } else {
                    zhuyin::symbol(c)?
                };
                if zhuyin::is_tone(symbol) {
                    let last = last.filter(|_| is_composing)?;
                    if !last.has_tone {
                        self.preedit.push(symbol);
                    }
                } else if !is_full {
                    self.preedit.push(symbol);
                }
            }
            InputMethod::Japanese => {
                let is_letter = c.is_ascii_lowercase() || c == '\'' && is_composing;
                let mark = if is_letter || !is_composing { None } else { self.map_punctuation(c) };
                if !is_letter && mark.is_none() {
                    return None;
                }
                if self.choosing {
                    // What was chosen is done.
                    let mut text = String::new();
                    while self.is_composing() {
                        if let ImeAction::Commit(done) = self.commit_highlighted() {
                            text = done;
                        }
                    }
                    if let Some(mark) = mark {
                        text += mark;
                    } else if c != '\'' {
                        self.type_char(c);
                    }
                    return Some(ImeAction::Commit(text));
                }
                if is_full {
                    // A letter could only make it longer, or a syllable of the letters before it.
                } else if let Some(mark) = mark {
                    self.preedit = kana::finished(&self.preedit) + mark;
                } else {
                    kana::type_letter(&mut self.preedit, c);
                }
            }
        }
        self.choosing = false;
        self.refresh_candidates();
        Some(ImeAction::Consumed)
    }

    fn handle_composing_key(&mut self, key: Key) -> ImeAction {
        let is_japanese = self.method == InputMethod::Japanese;
        match key {
            // Back from the candidates.
            Key::Backspace | Key::Esc if is_japanese && self.choosing => {
                self.choosing = false;
                self.current_page = 0;
                self.page_cursor = 0;
            }
            Key::Backspace => {
                self.choosing = false;
                self.preedit.pop();
                if self.preedit.is_empty() {
                    self.clear();
                }
                self.refresh_candidates();
            }
            Key::Esc => self.clear(),
            Key::Enter if self.method == InputMethod::Zhuyin || self.choosing && is_japanese => {
                return self.commit_highlighted();
            }
            Key::Enter => return self.commit_typed(),
            Key::Char(' ') if is_japanese && !self.candidates.is_empty() => {
                if core::mem::replace(&mut self.choosing, true) && !self.step_right() {
                    self.current_page = 0;
                    self.page_cursor = 0;
                }
            }
            Key::Char(' ') => return self.commit_highlighted(),
            Key::Char(d @ '1'..='5') => {
                return self.commit_candidate_at_page_slot((d as u8 - b'1') as usize);
            }
            // The first one only goes to the candidates, where the first is the one to start with.
            Key::Down | Key::PageDown | Key::Up | Key::PageUp | Key::Left | Key::Right
                if is_japanese && !self.choosing =>
            {
                self.choosing = !self.candidates.is_empty();
            }
            Key::Char('=' | '.') | Key::Down | Key::PageDown => {
                self.choosing = true;
                if self.current_page + 1 < self.page_starts.len() {
                    self.current_page += 1;
                    self.page_cursor = 0;
                }
            }
            Key::Char('-' | ',') | Key::Up | Key::PageUp => {
                self.choosing = true;
                if self.current_page > 0 {
                    self.current_page -= 1;
                    self.page_cursor = 0;
                }
            }
            Key::Right => {
                self.choosing = true;
                self.step_right();
            }
            Key::Left => {
                self.choosing = true;
                if self.page_cursor > 0 {
                    self.page_cursor -= 1;
                } else if self.current_page > 0 {
                    self.current_page -= 1;
                    let page_len = self.current_page_slice().len();
                    self.page_cursor = page_len.saturating_sub(1);
                }
            }
            _ => {}
        }
        ImeAction::Consumed
    }

    /// Returns whether there was another candidate.
    fn step_right(&mut self) -> bool {
        if self.page_cursor + 1 < self.current_page_slice().len() {
            self.page_cursor += 1;
        } else if self.current_page + 1 < self.page_starts.len() {
            self.current_page += 1;
            self.page_cursor = 0;
        } else {
            return false;
        }
        true
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::selftest::Board;
    use crate::selftest::BoardPsram;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        segment_pinyin_handles_common_phrases_and_apostrophe,
        pinyin_finds_words_abbr_sentence_and_userdb,
        traditional_chinese_is_chosen_and_learned_on_its_own,
        zhuyin_types_with_and_without_tones,
        japanese_is_converted_and_chosen,
        japanese_takes_what_was_typed_and_marks,
        methods_take_turns,
        exact_lookup_finds_every_key,
    ];

    pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
        psram_cached_dict_matches_slice_dict,
        two_pages_of_the_same_slot_stay_cached_together,
    ];

    fn segment_pinyin_handles_common_phrases_and_apostrophe() {
        let segs: Vec<&str> =
            segment_pinyin("zhongwen").into_iter().map(|(s, e)| &"zhongwen"[s..e]).collect();
        assert_eq!(segs, vec!["zhong", "wen"]);

        let xian: Vec<&str> =
            segment_pinyin("xi'an").into_iter().map(|(s, e)| &"xi'an"[s..e]).collect();
        assert_eq!(xian, vec!["xi", "an"]);
    }

    type TestIme = Ime<SliceDictSource>;

    fn ime(method: InputMethod) -> TestIme {
        let mut ime = Ime::new(None, UserDb::new(64));
        ime.set_methods(vec![method]);
        ime.handle_key(Key::Ctrl(' '));
        ime
    }

    /// Returns what all of the keys commit.
    fn type_keys(ime: &mut TestIme, keys: &str) -> String {
        let mut out = String::new();
        for key in keys.chars() {
            let key = match key {
                '\n' => Key::Enter,
                '\x08' => Key::Backspace,
                '\x1b' => Key::Esc,
                '→' => Key::Right,
                '↓' => Key::Down,
                key => Key::Char(key),
            };
            match ime.handle_key(key) {
                ImeAction::Commit(text) => out += &text,
                ImeAction::Consumed => {}
                ImeAction::PassThrough => out += &key.to_vt_string(false).unwrap(),
            }
        }
        out
    }

    /// The candidates of the page.
    fn page(ime: &TestIme) -> Vec<&str> {
        ime.current_page_slice().iter().map(|candidate| candidate.text.as_str()).collect()
    }

    fn pinyin_finds_words_abbr_sentence_and_userdb() {
        let mut ime = TestIme::new(None, UserDb::new(64));
        // F2 must pass through to terminal; Ctrl+Space toggles IME
        assert_eq!(ime.handle_key(Key::F(2)), ImeAction::PassThrough);
        assert!(!ime.is_enabled());
        for is_enabled in [true, false, true] {
            assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::Consumed);
            assert_eq!(ime.is_enabled(), is_enabled);
        }

        // Full pinyin: "zhongwen" -> "中文"
        assert_eq!(type_keys(&mut ime, "zhongwen"), "");
        let view = ime.bar_view().expect("bar_view active");
        assert_eq!(
            (view.preedit_display.as_str(), view.highlighted, view.numbered),
            ("zhong'wen", Some(0), true)
        );
        assert!(page(&ime).contains(&"中文"), "expected 中文 in {:?}", page(&ime));
        assert_eq!(type_keys(&mut ime, " ,"), "中文，");
        assert!(!ime.is_composing());

        // Initial abbreviation: "zw" -> includes "中文"
        type_keys(&mut ime, "zw");
        assert!(ime.candidates.iter().any(|c| c.text == "中文"));
        // `Enter` takes the letters.
        assert_eq!(type_keys(&mut ime, "\x1bzhongg\n"), "zhongg");

        // Sentence composition: "woshizhongguoren" -> "我是中国人"
        assert_eq!(type_keys(&mut ime, "woshizhongguoren1"), "我是中国人");
        // Commit & verify UserDb persistence roundtrip
        let reloaded = UserDb::from_bytes(&ime.userdb().to_bytes(), 64);
        assert!(reloaded.lookup("woshizhongguoren").iter().any(|e| e.word == "我是中国人"));
    }

    fn traditional_chinese_is_chosen_and_learned_on_its_own() {
        let mut ime = ime(InputMethod::PinyinHant);
        assert_eq!(type_keys(&mut ime, "toufa faxian [ganjing ]"), "頭髮發現「乾淨」");
        assert_eq!(type_keys(&mut ime, "womenshizhongguoren "), "我們是中國人");
        // Both ways to write 发 are there.
        type_keys(&mut ime, "fa");
        assert_eq!(page(&ime)[..2], ["發", "髮"]);
        assert_eq!(type_keys(&mut ime, "2"), "髮");
        type_keys(&mut ime, "fa");
        assert_eq!(page(&ime)[..2], ["髮", "發"]);
        // Simplified Chinese does not get them.
        ime.set_methods(vec![InputMethod::Pinyin]);
        assert!(!ime.is_composing() && !ime.is_enabled());
        ime.handle_key(Key::Ctrl(' '));
        assert_eq!(type_keys(&mut ime, "fa "), "发");
    }

    fn zhuyin_types_with_and_without_tones() {
        let mut ime = ime(InputMethod::Zhuyin);
        type_keys(&mut ime, "su3cl3");
        let view = ime.bar_view().unwrap();
        assert_eq!(
            (view.preedit_display.as_str(), view.highlighted, view.numbered),
            ("ㄋㄧˇㄏㄠˇ", Some(0), false)
        );
        assert_eq!(type_keys(&mut ime, " <"), "你好，");
        assert_eq!(type_keys(&mut ime, "sucl\n"), "你好");
        // `Space` is the first tone first, and then chooses.
        assert_eq!(type_keys(&mut ime, "5j/ "), "");
        assert_eq!(ime.preedit, "ㄓㄨㄥˉ");
        assert_eq!(type_keys(&mut ime, "jp6 >"), "中文。");
        // Initials alone are those of a word.
        type_keys(&mut ime, "sc");
        assert!(ime.candidates.iter().any(|c| c.text == "你好"));
        assert_ne!(type_keys(&mut ime, " "), "");
        // Digits are symbols until an arrow goes to the candidates.
        type_keys(&mut ime, "z8");
        assert_eq!(page(&ime)[..2], ["發", "髮"]);
        type_keys(&mut ime, "→");
        assert!(ime.bar_view().unwrap().numbered);
        assert_eq!(type_keys(&mut ime, "2"), "髮");
        assert_eq!(type_keys(&mut ime, "3 A"), "3 A");
        // A second tone does nothing.
        type_keys(&mut ime, "su34\x08");
        assert_eq!(ime.preedit, "ㄋㄧ");
    }

    fn japanese_is_converted_and_chosen() {
        let mut ime = ime(InputMethod::Japanese);
        type_keys(&mut ime, "nihongowonyuuryokushimasu");
        let view = ime.bar_view().unwrap();
        assert_eq!(
            (view.highlighted, view.numbered, view.candidates[0].text.as_str()),
            (None, true, "日本語を入力します")
        );
        // The first `Space` goes to the candidates, the next ones go on.
        type_keys(&mut ime, " ");
        assert_eq!(ime.bar_view().unwrap().highlighted, Some(0));
        assert_eq!(type_keys(&mut ime, "\n"), "日本語を入力します");
        assert!(ime.userdb.is_empty());

        type_keys(&mut ime, "hashi");
        let words: Vec<_> = ime.candidates.iter().map(|c| c.text.clone()).collect();
        for word in ["橋", "箸", "端", "はし", "ハシ"] {
            assert!(words.iter().any(|other| other == word), "{word} in {words:?}");
        }
        let at = words.iter().position(|word| word == "箸").unwrap();
        assert_eq!(type_keys(&mut ime, &(" ".repeat(at + 1) + "\n")), "箸");
        // It is remembered, also in a sentence.
        assert_eq!(type_keys(&mut ime, "hashi \n"), "箸");
        assert_eq!(type_keys(&mut ime, "hashidetaberu \n"), "箸で食べる");

        // After all candidates comes the first one again.
        type_keys(&mut ime, "neko");
        let count = ime.candidates.len();
        assert_eq!(type_keys(&mut ime, &(" ".repeat(count + 1) + "\n")), "猫");

        // A part, and then the rest.
        type_keys(&mut ime, "watashihagakuseidesu");
        let at = ime.candidates.iter().position(|c| c.text == "私").unwrap();
        type_keys(&mut ime, &" ".repeat(at + 1));
        assert_eq!(type_keys(&mut ime, "\n"), "");
        assert_eq!(ime.committed_prefix, "私");
        assert_eq!(type_keys(&mut ime, "\n"), "私は学生です");
    }

    fn japanese_takes_what_was_typed_and_marks() {
        let mut ime = ime(InputMethod::Japanese);
        assert_eq!(type_keys(&mut ime, "arigatou\n"), "ありがとう");
        assert_eq!(type_keys(&mut ime, "hon\nhonn\n"), "ほんほん");
        type_keys(&mut ime, "honn");
        assert_eq!(ime.bar_view().unwrap().preedit_display, "ほん");
        assert_eq!(type_keys(&mut ime, " \n"), "本");
        assert_eq!(type_keys(&mut ime, "de-ta \n"), "データ");
        // Marks are part of the sentence, and after a choice they end it.
        assert_eq!(type_keys(&mut ime, "hai,wakarimasu.\n"), "はい、わかります。");
        assert_eq!(type_keys(&mut ime, "neko ."), "猫。");
        assert_eq!(type_keys(&mut ime, "neko inu \n"), "猫犬");
        assert_eq!(type_keys(&mut ime, "[-]?10A"), "「ー」？10A");
        // `Esc` and `Backspace` go back from the candidates first.
        for back in ["\x1b", "\x08"] {
            type_keys(&mut ime, &format!("neko →{back}"));
            assert_eq!((ime.preedit.as_str(), ime.choosing, ime.page_cursor), ("ねこ", false, 0));
            type_keys(&mut ime, "\x1b");
            assert!(!ime.is_composing());
        }
        // Letters without a vowel stay.
        assert_eq!(type_keys(&mut ime, "nek\n"), "ねk");
        // Too long, but still the best that there is.
        type_keys(&mut ime, &"a".repeat(50));
        assert_eq!(ime.preedit.chars().count(), MAX_PREEDIT);
        assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::Commit("あ".repeat(MAX_PREEDIT)));
    }

    fn methods_take_turns() {
        let mut ime = TestIme::new(None, UserDb::new(64));
        ime.set_methods(vec![InputMethod::Pinyin, InputMethod::Zhuyin, InputMethod::Japanese]);
        for method in [
            Some(InputMethod::Pinyin),
            Some(InputMethod::Zhuyin),
            Some(InputMethod::Japanese),
            None,
        ] {
            assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::Consumed);
            assert_eq!(ime.method(), method);
        }
        // What was typed stays as it is, and is not for the next one.
        type_keys(&mut ime, "x");
        ime.handle_key(Key::Ctrl('`'));
        type_keys(&mut ime, "ni");
        assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::Commit(String::from("ni")));
        assert_eq!((ime.method(), ime.is_composing()), (Some(InputMethod::Zhuyin), false));
        // The one that is on stays on if it is still there.
        ime.set_methods(vec![InputMethod::Zhuyin]);
        assert_eq!(ime.method(), Some(InputMethod::Zhuyin));
        ime.set_methods(Vec::new());
        assert_eq!(ime.method(), None);
        assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::PassThrough);
        // Which is why that one is free to take.
        assert_eq!(Key::Ctrl('`').to_vt_string(false), None);
        assert_eq!(serde_json::to_string(&InputMethod::PinyinHant).unwrap(), "\"pinyin-hant\"");
        assert_eq!(InputMethod::of_language(Language::Ja), InputMethod::Japanese);
    }

    /// A small dictionary in the format of the one for the SD card.
    static PRDB: &[u8] = include_bytes!("../assets/selftest/rime.bin");

    /// Counts reads from the backing store (the SD card).
    struct CountingSource(SliceDictSource, usize);
    impl DictSource for CountingSource {
        fn len(&self) -> usize {
            self.0.len()
        }
        fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
            self.1 += 1;
            self.0.read_at(offset, out)
        }
    }

    fn cached_dict(
        board: &Board,
        pages: usize,
    ) -> PrdbDict<PsramCachedDict<CountingSource, BoardPsram>> {
        let backing = CountingSource(SliceDictSource(PRDB), 0);
        let psram = board.psram(8 * 1024 * 1024);
        PrdbDict::open(PsramCachedDict::new(backing, psram, 4 * 1024 * 1024, pages)).unwrap()
    }

    fn psram_cached_dict_matches_slice_dict(board: &Board) {
        let mut plain = PrdbDict::open(SliceDictSource(PRDB)).unwrap();
        // The dictionary has ~55 pages: small caches keep evicting them.
        for pages in [2, 6, 16, 1024] {
            let mut cached = cached_dict(board, pages);
            for word in ["n", "ni", "nihao", "zhongg", "w", "wo", "women", "sh", "shurufa", "nihao"]
            {
                assert_eq!(cached.lookup_full(word, 48), plain.lookup_full(word, 48), "{word}");
                assert_eq!(cached.lookup_abbr(word, 12), plain.lookup_abbr(word, 12), "{word}");
                assert_eq!(
                    cached.lookup_prefix(word, 8, 3),
                    plain.lookup_prefix(word, 8, 3),
                    "{word}"
                );
            }
        }
    }

    fn two_pages_of_the_same_slot_stay_cached_together(board: &Board) {
        let backing = CountingSource(SliceDictSource(PRDB), 0);
        let mut cache = PsramCachedDict::new(backing, board.psram(64 * 1024), 0, 8);
        let read = |page: usize| {
            let before = cache.backing.1;
            let mut out = [0u8; 16];
            assert!(cache.read_at(page * CACHE_PAGE_SIZE + 100, &mut out));
            assert_eq!(out, PRDB[page * CACHE_PAGE_SIZE + 100..][..16]);
            cache.backing.1 > before
        };
        // Pages 1, 5 and 9 share a slot pair. The one used longest ago makes room.
        let loads = [1, 5, 1, 5, 1, 9, 1, 9, 5, 9, 1].map(read);
        assert_eq!(loads, [true, true, false, false, false, true, false, false, true, false, true]);
    }

    fn exact_lookup_finds_every_key() {
        let mut dict = PrdbDict::open(SliceDictSource(PRDB)).unwrap();
        for (index_off, dir_off, count) in [
            (dict.hdr.full_index_off, dict.hdr.full_dir_off, dict.hdr.full_count),
            (dict.hdr.abbr_index_off, dict.hdr.abbr_dir_off, dict.hdr.abbr_count),
        ] {
            for i in 0..count {
                let rec = dict.read_record(index_off, i).unwrap();
                let mut key = [0u8; 32];
                let len = dict.read_key_bytes(rec, &mut key).unwrap();
                let found = dict.lookup_exact_table(index_off, dir_off, count, &key[..len]);
                assert_eq!(found.map(|r| r.blob_off), Some(rec.blob_off), "{i}");
            }
        }
        // Prefixes of one or two letters skip the search, longer ones do not.
        for prefix in ["n", "ni", "nih", "zh", "zho"] {
            let hits = dict.lookup_prefix(prefix, usize::MAX, 1);
            let mut keys = 0;
            for i in 0..dict.hdr.full_count {
                let rec = dict.read_record(dict.hdr.full_index_off, i).unwrap();
                let mut key = [0u8; 32];
                let len = dict.read_key_bytes(rec, &mut key).unwrap();
                keys +=
                    usize::from(len > prefix.len() && key[..len].starts_with(prefix.as_bytes()));
            }
            assert_eq!(hits.len(), keys, "{prefix}");
        }
    }
}
