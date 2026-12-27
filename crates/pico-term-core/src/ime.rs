//! `#![no_std]` Full-Pinyin (全拼) Chinese IME powered by Rime `rime-ice`
//! compiled `PRDB` v1 binary dictionaries.
//!
//! Supports:
//! - Tier A (zero-hardware built-in Flash dict: `BUILTIN_DICT_BYTES`, ~967 KiB)
//! - Tier B (32 GB SD-card full `rime.bin` + 4 MB PIO PSRAM 4 KiB page cache)
//! - Full pinyin exact match, prefix completion, initial abbreviation (简拼),
//!   and greedy multi-syllable sentence composition with partial-commit support
//! - Persistent user frequency / self-learned phrase DB (`PRUD` v1)
//! - Smart Chinese punctuation (`，。？！：；（）“”‘’《》、……——`)
//! - Exact pixel-fitted pagination for the 320×8 px shared status bar

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::font::FontSize;
use crate::key::Key;
use crate::psram::PsramStore;

/// Built-in Tier A RP2350 Flash dictionary compiled from Rime `rime-ice`
/// (`8105.dict.yaml` + top 24,000 words from `base.dict.yaml`).
pub static BUILTIN_DICT_BYTES: &[u8] = &BUILTIN_DICT;
// See `ASSETS` in the firmware's memory.x.
#[unsafe(link_section = ".assets")]
static BUILTIN_DICT: [u8; include_bytes!("../assets/ime_builtin.bin").len()] =
    *include_bytes!("../assets/ime_builtin.bin");

const PRDB_MAGIC: &[u8; 4] = b"PRDB";
const PRDB_HEADER_LEN: usize = 48;
const KEY_RECORD_LEN: usize = 12;
const DIR_BUCKETS: usize = 26 * 27;

const PRUD_MAGIC: &[u8; 4] = b"PRUD";
const PRUD_VERSION: u16 = 1;

/// Random-access read-only byte source for a `PRDB` v1 dictionary.
pub trait DictSource {
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool;
}

/// Zero-copy in-memory / Flash XIP dictionary source (Tier A).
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
            let page_idx = (pos / CACHE_PAGE_SIZE) as u16;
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
            self.tags[first] = self.tags[first] & !NEWER_WAY | (way as u16 * NEWER_WAY);

            self.psram.read(
                psram_page_addr + in_page,
                &mut out[written..written + chunk],
            );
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
        if !self
            .source
            .read_at(dir_off as usize + b_start * 4, &mut s_buf)
            || !self
                .source
                .read_at(dir_off as usize + b_end * 4, &mut e_buf)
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

    fn decode_candidates(
        &mut self,
        rec: KeyRecord,
        max_out: usize,
        out: &mut Vec<(String, u16)>,
    ) {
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
    pub fn lookup_prefix(&mut self, prefix: &str, max_keys: usize, max_per_key: usize) -> Vec<(String, u16)> {
        let pbytes = prefix.as_bytes();
        if pbytes.is_empty() || pbytes.len() >= 32 || self.hdr.full_count == 0 {
            return Vec::new();
        }
        let Some((b_start, b_end)) = Self::bucket_for_prefix(pbytes) else {
            return Vec::new();
        };
        let Some((mut lo, mut hi)) = self.read_dir_range(self.hdr.full_dir_off, b_start, b_end) else {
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
        out.sort_by_key(|&(_, weight)| core::cmp::Reverse(weight));
        out
    }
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
        Self {
            entries: Vec::new(),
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
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Records a committed `(pinyin_key, word)` selection to boost its rank next time.
    pub fn record(&mut self, key: &str, word: &str) {
        if key.is_empty() || key.len() > 32 || word.is_empty() || word.len() > 63 {
            return;
        }
        self.seq = self.seq.wrapping_add(1).max(1);
        if let Some(e) = self
            .entries
            .iter_mut()
            .find(|e| e.key == key && e.word == word)
        {
            e.count = e.count.saturating_add(1);
            e.last_seq = self.seq;
            self.dirty = true;
            return;
        }
        if self.entries.len() >= self.max_entries {
            // Evict least-recently-used low-count entry
            if let Some((evict_idx, _)) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| (e.count.min(4), e.last_seq))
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
        out.extend_from_slice(&(self.entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.seq.to_le_bytes());
        for e in &self.entries {
            let kb = e.key.as_bytes();
            let wb = e.word.as_bytes();
            if kb.len() > 32 || wb.len() > 63 {
                continue;
            }
            out.push(kb.len() as u8);
            out.push(wb.len() as u8);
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
            let cnt = u32::from_le_bytes([data[pos + 2], data[pos + 3], data[pos + 4], data[pos + 5]]);
            let lseq = u32::from_le_bytes([data[pos + 6], data[pos + 7], data[pos + 8], data[pos + 9]]);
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
    "a", "ai", "an", "ang", "ao",
    "ba", "bai", "ban", "bang", "bao", "bei", "ben", "beng", "bi", "bian", "biao", "bie", "bin", "bing", "bo", "bu",
    "ca", "cai", "can", "cang", "cao", "ce", "cei", "cen", "ceng", "cha", "chai", "chan", "chang", "chao", "che", "chen", "cheng", "chi", "chong", "chou", "chu", "chua", "chuai", "chuan", "chuang", "chui", "chun", "chuo", "ci", "cong", "cou", "cu", "cuan", "cui", "cun", "cuo",
    "da", "dai", "dan", "dang", "dao", "de", "dei", "den", "deng", "di", "dia", "dian", "diao", "die", "ding", "diu", "dong", "dou", "du", "duan", "dui", "dun", "duo",
    "e", "ei", "en", "eng", "er",
    "fa", "fan", "fang", "fei", "fen", "feng", "fiao", "fo", "fou", "fu",
    "ga", "gai", "gan", "gang", "gao", "ge", "gei", "gen", "geng", "gong", "gou", "gu", "gua", "guai", "guan", "guang", "gui", "gun", "guo",
    "ha", "hai", "han", "hang", "hao", "he", "hei", "hen", "heng", "hm", "hng", "hong", "hou", "hu", "hua", "huai", "huan", "huang", "hui", "hun", "huo",
    "ji", "jia", "jian", "jiang", "jiao", "jie", "jin", "jing", "jiong", "jiu", "ju", "juan", "jue", "jun",
    "ka", "kai", "kan", "kang", "kao", "ke", "kei", "ken", "keng", "kong", "kou", "ku", "kua", "kuai", "kuan", "kuang", "kui", "kun", "kuo",
    "la", "lai", "lan", "lang", "lao", "le", "lei", "leng", "li", "lia", "lian", "liang", "liao", "lie", "lin", "ling", "liu", "lo", "long", "lou", "lu", "luan", "lue", "lun", "luo", "lv", "lve",
    "m", "ma", "mai", "man", "mang", "mao", "me", "mei", "men", "meng", "mi", "mian", "miao", "mie", "min", "ming", "miu", "mo", "mou", "mu",
    "n", "na", "nai", "nan", "nang", "nao", "ne", "nei", "nen", "neng", "ng", "ni", "nian", "niang", "niao", "nie", "nin", "ning", "niu", "nong", "nou", "nu", "nuan", "nue", "nun", "nuo", "nv", "nve",
    "o", "ou",
    "pa", "pai", "pan", "pang", "pao", "pei", "pen", "peng", "pi", "pian", "piao", "pie", "pin", "ping", "po", "pou", "pu",
    "qi", "qia", "qian", "qiang", "qiao", "qie", "qin", "qing", "qiong", "qiu", "qu", "quan", "que", "qun",
    "ran", "rang", "rao", "re", "ren", "reng", "ri", "rong", "rou", "ru", "rua", "ruan", "rui", "run", "ruo",
    "sa", "sai", "san", "sang", "sao", "se", "sen", "seng", "sha", "shai", "shan", "shang", "shao", "she", "shei", "shen", "sheng", "shi", "shou", "shu", "shua", "shuai", "shuan", "shuang", "shui", "shun", "shuo", "si", "song", "sou", "su", "suan", "sui", "sun", "suo",
    "ta", "tai", "tan", "tang", "tao", "te", "tei", "teng", "ti", "tian", "tiao", "tie", "ting", "tong", "tou", "tu", "tuan", "tui", "tun", "tuo",
    "wa", "wai", "wan", "wang", "wei", "wen", "weng", "wo", "wu",
    "xi", "xia", "xian", "xiang", "xiao", "xie", "xin", "xing", "xiong", "xiu", "xu", "xuan", "xue", "xun",
    "ya", "yan", "yang", "yao", "ye", "yi", "yin", "ying", "yo", "yong", "you", "yu", "yuan", "yue", "yun",
    "za", "zai", "zan", "zang", "zao", "ze", "zei", "zen", "zeng", "zha", "zhai", "zhan", "zhang", "zhao", "zhe", "zhei", "zhen", "zheng", "zhi", "zhong", "zhou", "zhu", "zhua", "zhuai", "zhuan", "zhuang", "zhui", "zhun", "zhuo", "zi", "zong", "zou", "zu", "zuan", "zui", "zun", "zuo",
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
    /// Normalized pinyin key corresponding to this candidate (for `UserDb` recording).
    pub pinyin_key: String,
}

/// View snapshot rendered inside the shared 320x8 bottom status bar when composing.
pub struct ImeBarView<'a> {
    pub preedit_display: String,
    pub candidates: &'a [ImeCandidate],
    pub highlighted: usize,
    pub has_prev_page: bool,
    pub has_next_page: bool,
}

/// Result of passing a `Key` into `PinyinIme::handle_key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImeAction {
    PassThrough,
    Consumed,
    Commit(String),
}

/// Stateful `#![no_std]` Full-Pinyin IME engine.
pub struct PinyinIme<S: DictSource> {
    dict: PrdbDict<S>,
    userdb: UserDb,
    enabled: bool,
    /// Text already chosen for earlier segments of a multi-segment sentence.
    committed_prefix: String,
    committed_pinyin: String,
    /// Remaining ASCII pinyin being typed (`a-z` and `'`).
    preedit: String,
    /// All ranked candidates for current `preedit`.
    candidates: Vec<ImeCandidate>,
    /// Start index of each pixel-fitted page in `candidates`.
    page_starts: Vec<usize>,
    current_page: usize,
    /// Highlight index within the current page (`0..page_len`).
    page_cursor: usize,
    /// Paired smart-quote toggle state.
    open_dquote: bool,
    open_squote: bool,
    /// Label indicating active dictionary tier (`"SD"` or `"ROM"`).
    dict_tag: &'static str,
    /// Of the status bar.
    font: FontSize,
}

impl PinyinIme<SliceDictSource> {
    /// Creates an IME backed by the built-in RP2350 Flash dictionary (Tier A).
    ///
    /// # Panics
    /// If the firmware was built with a damaged dictionary.
    #[must_use]
    pub fn new_builtin(userdb: UserDb) -> Self {
        let dict = PrdbDict::open(SliceDictSource(BUILTIN_DICT_BYTES))
            .expect("built-in PRDB dictionary header must be valid");
        Self::new(dict, userdb, "ROM")
    }
}

impl<S: DictSource> PinyinIme<S> {
    pub fn new(dict: PrdbDict<S>, userdb: UserDb, dict_tag: &'static str) -> Self {
        Self {
            dict,
            userdb,
            enabled: false,
            committed_prefix: String::new(),
            committed_pinyin: String::new(),
            preedit: String::new(),
            candidates: Vec::new(),
            page_starts: vec![0],
            current_page: 0,
            page_cursor: 0,
            open_dquote: false,
            open_squote: false,
            dict_tag,
            font: FontSize::default(),
        }
    }

    /// Call this only between words.
    pub fn set_font(&mut self, font: FontSize) {
        self.font = font;
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn is_composing(&self) -> bool {
        !self.preedit.is_empty() || !self.committed_prefix.is_empty()
    }

    pub fn dict_tag(&self) -> &'static str {
        self.dict_tag
    }

    pub fn dict_words(&self) -> u32 {
        self.dict.total_words()
    }

    pub fn userdb(&self) -> &UserDb {
        &self.userdb
    }

    pub fn userdb_mut(&mut self) -> &mut UserDb {
        &mut self.userdb
    }

    pub fn dict_mut(&mut self) -> &mut PrdbDict<S> {
        &mut self.dict
    }

    pub fn clear(&mut self) {
        self.committed_prefix.clear();
        self.committed_pinyin.clear();
        self.preedit.clear();
        self.candidates.clear();
        self.page_starts.clear();
        self.page_starts.push(0);
        self.current_page = 0;
        self.page_cursor = 0;
    }

    fn normalized_key(raw: &str) -> String {
        raw.chars().filter(char::is_ascii_lowercase).collect()
    }

    /// Formats `committed_prefix + segmented preedit` (e.g. `"zhong'wen"`),
    /// trimmed from the left to fit cleanly in the 320px status bar.
    fn format_preedit_display(&self) -> String {
        // Keep preedit compact so candidates always get >= 210 px of the 320 px bar.
        const MAX_PREEDIT_PX: usize = 92;
        let segs = segment_pinyin(&self.preedit);
        let mut out = String::new();
        if !self.committed_prefix.is_empty() {
            out.push_str(&self.committed_prefix);
        }
        for (i, &(s, e)) in segs.iter().enumerate() {
            if i > 0 {
                out.push('\'');
            }
            out.push_str(&self.preedit[s..e]);
        }
        if self.font.text_w(&out) <= MAX_PREEDIT_PX {
            return out;
        }
        let chars: Vec<char> = out.chars().collect();
        let mut start = 0usize;
        while start + 1 < chars.len() {
            let tail: String = chars[start..].iter().collect();
            if self.font.text_w(&tail) <= MAX_PREEDIT_PX - 6 {
                return format!("..{tail}");
            }
            start += 1;
        }
        out
    }

    /// Computes pixel-fitted pages (up to 5 candidates/page) for the 320px status bar.
    fn compute_pages(&mut self) {
        self.page_starts.clear();
        self.page_starts.push(0);
        if self.candidates.is_empty() {
            return;
        }

        let pre_w = self.font.text_w(&self.format_preedit_display());
        let cell_w = self.font.cell_w();
        // Around the candidates are a margin, the preedit, a bar between two blanks, two arrows and
        // a margin. `StripRenderer::draw_ime_status_bar` draws it like that.
        let avail_px = 320usize.saturating_sub(pre_w + 7 * cell_w).max(80);

        let mut idx = 0usize;
        while idx < self.candidates.len() {
            let mut used = 0usize;
            let mut on_page = 0usize;
            while idx + on_page < self.candidates.len() && on_page < 5 {
                let label = format!("{}{}", on_page + 1, self.candidates[idx + on_page].text);
                let item_w = self.font.text_w(&label) + cell_w; // with the blank after it
                if on_page > 0 && used + item_w > avail_px {
                    break;
                }
                used += item_w;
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
        if self.candidates.is_empty() {
            return &[];
        }
        let start = *self.page_starts.get(self.current_page).unwrap_or(&0);
        let end = *self
            .page_starts
            .get(self.current_page + 1)
            .unwrap_or(&self.candidates.len());
        &self.candidates[start.min(self.candidates.len())..end.min(self.candidates.len())]
    }

    /// Returns the live status-bar view when composing (`None` when idle).
    pub fn bar_view(&self) -> Option<ImeBarView<'_>> {
        if !self.is_composing() {
            return None;
        }
        let slice = self.current_page_slice();
        let highlighted = if slice.is_empty() {
            0
        } else {
            self.page_cursor.min(slice.len() - 1)
        };
        Some(ImeBarView {
            preedit_display: self.format_preedit_display(),
            candidates: slice,
            highlighted,
            has_prev_page: self.current_page > 0,
            has_next_page: self.current_page + 1 < self.page_starts.len(),
        })
    }

    fn best_word_for_key(&mut self, norm_key: &str) -> Option<String> {
        if let Some(u) = self.userdb.lookup(norm_key).first() {
            return Some(u.word.clone());
        }
        self.dict
            .lookup_full(norm_key, 1)
            .into_iter()
            .next()
            .map(|(w, _)| w)
    }

    /// Rebuilds the ranked candidate list for the current `preedit`.
    fn refresh_candidates(&mut self) {
        self.candidates.clear();
        self.current_page = 0;
        self.page_cursor = 0;

        if self.preedit.is_empty() {
            self.compute_pages();
            return;
        }

        let norm = Self::normalized_key(&self.preedit);
        if norm.is_empty() {
            self.compute_pages();
            return;
        }
        let total_len = self.preedit.len();
        let segs = segment_pinyin(&self.preedit);

        let push_unique = |text: String, consumed_bytes: usize, pinyin_key: String, out: &mut Vec<ImeCandidate>| {
            if !out.iter().any(|c| c.text == text && c.consumed_bytes == consumed_bytes) {
                out.push(ImeCandidate {
                    text,
                    consumed_bytes,
                    pinyin_key,
                });
            }
        };

        let mut cands = Vec::new();

        // 1. User-learned exact matches (highest priority!)
        let user_hits: Vec<String> = self
            .userdb
            .lookup(&norm)
            .into_iter()
            .map(|e| e.word.clone())
            .collect();
        for w in user_hits {
            push_unique(w, total_len, norm.clone(), &mut cands);
        }

        // 2. Exact full-pinyin dictionary matches
        let exact_hits = self.dict.lookup_full(&norm, 48);
        let had_exact = !exact_hits.is_empty() || !cands.is_empty();
        for (w, _) in exact_hits {
            push_unique(w, total_len, norm.clone(), &mut cands);
        }

        // 3. Greedy multi-syllable sentence composition (for multi-word input not in dict)
        if segs.len() >= 2 && !had_exact {
            let mut sentence = String::new();
            let mut i = 0usize;
            let mut all_matched = true;
            while i < segs.len() {
                let mut found = None;
                let max_span = (segs.len() - i).min(6);
                for span in (1..=max_span).rev() {
                    let slice = &self.preedit[segs[i].0..segs[i + span - 1].1];
                    let k = Self::normalized_key(slice);
                    if let Some(w) = self.best_word_for_key(&k) {
                        found = Some((span, w));
                        break;
                    }
                }
                if let Some((span, w)) = found {
                    sentence.push_str(&w);
                    i += span;
                } else {
                    all_matched = false;
                    break;
                }
            }
            if all_matched && !sentence.is_empty() {
                push_unique(sentence, total_len, norm.clone(), &mut cands);
            }
        }

        // 4. Initial abbreviation (简拼) exact matches (e.g. "zw" -> "中文", "nh" -> "你好")
        if norm.len() >= 2 && norm.len() <= 5 {
            let abbr_hits = self.dict.lookup_abbr(&norm, 12);
            for (w, _) in abbr_hits {
                push_unique(w, total_len, norm.clone(), &mut cands);
            }
        }

        // 5. Prefix-phrase candidates for partial selection (e.g. pick "我是" from "woshizhongguoren")
        if segs.len() >= 2 {
            let max_prefix = (segs.len() - 1).min(5);
            for span in (1..=max_prefix).rev() {
                let end_byte = segs[span - 1].1;
                let k = Self::normalized_key(&self.preedit[..end_byte]);
                if k.is_empty() {
                    continue;
                }
                let uhits: Vec<String> = self
                    .userdb
                    .lookup(&k)
                    .into_iter()
                    .take(2)
                    .map(|e| e.word.clone())
                    .collect();
                for w in uhits {
                    push_unique(w, end_byte, k.clone(), &mut cands);
                }
                let limit = if span == 1 { 12 } else { 4 };
                for (w, _) in self.dict.lookup_full(&k, limit) {
                    push_unique(w, end_byte, k.clone(), &mut cands);
                }
            }
        }

        // 6. Prefix completion in full table (e.g. "zhongg" -> "中国", "中共")
        if cands.len() < 10 && !norm.is_empty() {
            let pref_hits = self.dict.lookup_prefix(&norm, 8, 3);
            for (w, _) in pref_hits {
                push_unique(w, total_len, norm.clone(), &mut cands);
                if cands.len() >= 25 {
                    break;
                }
            }
        }

        self.candidates = cands;
        self.compute_pages();
    }

    fn commit_candidate_at_page_slot(&mut self, slot: usize) -> ImeAction {
        let start = *self.page_starts.get(self.current_page).unwrap_or(&0);
        let end = *self
            .page_starts
            .get(self.current_page + 1)
            .unwrap_or(&self.candidates.len());
        let abs_idx = start + slot;
        if abs_idx >= end || abs_idx >= self.candidates.len() {
            return ImeAction::Consumed;
        }
        let chosen = self.candidates[abs_idx].clone();
        self.userdb.record(&chosen.pinyin_key, &chosen.text);

        if chosen.consumed_bytes >= self.preedit.len() {
            let mut full_word = core::mem::take(&mut self.committed_prefix);
            full_word.push_str(&chosen.text);
            let mut full_py = core::mem::take(&mut self.committed_pinyin);
            full_py.push_str(&chosen.pinyin_key);
            // Also learn the complete multi-segment phrase in UserDb!
            if full_py != chosen.pinyin_key && full_py.len() <= 32 {
                self.userdb.record(&full_py, &full_word);
            }
            self.clear();
            ImeAction::Commit(full_word)
        } else {
            self.committed_prefix.push_str(&chosen.text);
            self.committed_pinyin.push_str(&chosen.pinyin_key);
            let rest = self.preedit[chosen.consumed_bytes..]
                .trim_start_matches('\'')
                .to_string();
            self.preedit = rest;
            self.refresh_candidates();
            ImeAction::Consumed
        }
    }

    fn map_punctuation(&mut self, c: char) -> Option<&'static str> {
        let mapped = match c {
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
                self.open_dquote = !self.open_dquote;
                if self.open_dquote { "“" } else { "”" }
            }
            '\'' => {
                self.open_squote = !self.open_squote;
                if self.open_squote { "‘" } else { "’" }
            }
            _ => return None,
        };
        Some(mapped)
    }

    /// Handles a key event in Terminal mode.
    pub fn handle_key(&mut self, key: Key) -> ImeAction {
        // Ctrl+Space toggles Chinese / English mode
        if key == Key::Ctrl(' ') {
            if self.enabled {
                self.enabled = false;
                if self.is_composing() {
                    let mut raw = core::mem::take(&mut self.committed_prefix);
                    raw.push_str(&self.preedit);
                    self.clear();
                    return ImeAction::Commit(raw);
                }
                return ImeAction::Consumed;
            }
            self.enabled = true;
            return ImeAction::Consumed;
        }

        if !self.enabled {
            return ImeAction::PassThrough;
        }

        if self.is_composing() {
            match key {
                Key::Char(c @ ('a'..='z' | '\'')) => {
                    if self.preedit.len() < 32 {
                        self.preedit.push(c);
                        self.refresh_candidates();
                    }
                    ImeAction::Consumed
                }
                Key::Backspace => {
                    if self.preedit.is_empty() {
                        self.clear();
                    } else {
                        self.preedit.pop();
                        if self.preedit.is_empty() && !self.committed_prefix.is_empty() {
                            self.committed_prefix.clear();
                            self.committed_pinyin.clear();
                        }
                        self.refresh_candidates();
                    }
                    ImeAction::Consumed
                }
                Key::Esc => {
                    self.clear();
                    ImeAction::Consumed
                }
                Key::Enter => {
                    let mut raw = core::mem::take(&mut self.committed_prefix);
                    raw.push_str(&self.preedit);
                    self.clear();
                    ImeAction::Commit(raw)
                }
                Key::Char(' ') => {
                    if self.candidates.is_empty() {
                        let mut raw = core::mem::take(&mut self.committed_prefix);
                        raw.push_str(&self.preedit);
                        self.clear();
                        ImeAction::Commit(raw)
                    } else {
                        self.commit_candidate_at_page_slot(self.page_cursor)
                    }
                }
                Key::Char(d @ '1'..='5') => {
                    let slot = (d as u8 - b'1') as usize;
                    self.commit_candidate_at_page_slot(slot)
                }
                Key::Char('=' | '.') | Key::Down | Key::PageDown => {
                    if self.current_page + 1 < self.page_starts.len() {
                        self.current_page += 1;
                        self.page_cursor = 0;
                    }
                    ImeAction::Consumed
                }
                Key::Char('-' | ',') | Key::Up | Key::PageUp => {
                    if self.current_page > 0 {
                        self.current_page -= 1;
                        self.page_cursor = 0;
                    }
                    ImeAction::Consumed
                }
                Key::Right => {
                    let page_len = self.current_page_slice().len();
                    if self.page_cursor + 1 < page_len {
                        self.page_cursor += 1;
                    } else if self.current_page + 1 < self.page_starts.len() {
                        self.current_page += 1;
                        self.page_cursor = 0;
                    }
                    ImeAction::Consumed
                }
                Key::Left => {
                    if self.page_cursor > 0 {
                        self.page_cursor -= 1;
                    } else if self.current_page > 0 {
                        self.current_page -= 1;
                        let page_len = self.current_page_slice().len();
                        self.page_cursor = page_len.saturating_sub(1);
                    }
                    ImeAction::Consumed
                }
                _ => ImeAction::Consumed,
            }
        } else {
            match key {
                Key::Char(c @ 'a'..='z') => {
                    self.preedit.push(c);
                    self.refresh_candidates();
                    ImeAction::Consumed
                }
                Key::Char(c) => {
                    if let Some(p) = self.map_punctuation(c) {
                        ImeAction::Commit(p.to_string())
                    } else {
                        ImeAction::PassThrough
                    }
                }
                _ => ImeAction::PassThrough,
            }
        }
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::selftest::BoardPsram;
    use pico_term_vt::{Test, test_list};
    use crate::selftest::Board;

    pub const TESTS: &[Test] = &test_list![
        segment_pinyin_handles_common_phrases_and_apostrophe,
        builtin_dict_queries_words_abbr_sentence_and_userdb,
        exact_lookup_finds_every_key,
    ];

    pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
        psram_cached_dict_matches_slice_dict,
        two_pages_of_the_same_slot_stay_cached_together,
    ];

    fn segment_pinyin_handles_common_phrases_and_apostrophe() {
        let segs: Vec<&str> = segment_pinyin("zhongwen")
            .into_iter()
            .map(|(s, e)| &"zhongwen"[s..e])
            .collect();
        assert_eq!(segs, vec!["zhong", "wen"]);

        let xian: Vec<&str> = segment_pinyin("xi'an")
            .into_iter()
            .map(|(s, e)| &"xi'an"[s..e])
            .collect();
        assert_eq!(xian, vec!["xi", "an"]);
    }

    fn builtin_dict_queries_words_abbr_sentence_and_userdb() {
        let mut ime = PinyinIme::new_builtin(UserDb::new(64));
        // F2 must pass through to terminal; Ctrl+Space toggles IME
        assert_eq!(ime.handle_key(Key::F(2)), ImeAction::PassThrough);
        assert!(!ime.is_enabled());

        assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::Consumed);
        assert!(ime.is_enabled());
        assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::Consumed);
        assert!(!ime.is_enabled());
        assert_eq!(ime.handle_key(Key::Ctrl(' ')), ImeAction::Consumed);
        assert!(ime.is_enabled());

        // Full pinyin: "zhongwen" -> "中文"
        for ch in "zhongwen".chars() {
            assert_eq!(ime.handle_key(Key::Char(ch)), ImeAction::Consumed);
        }
        let view = ime.bar_view().expect("bar_view active");
        assert_eq!(view.preedit_display, "zhong'wen");
        assert!(
            view.candidates.iter().any(|c| c.text == "中文"),
            "expected 中文 in {:?}",
            view.candidates
        );
        // Commit candidate 1 with Space
        let committed = ime.handle_key(Key::Char(' '));
        assert!(matches!(committed, ImeAction::Commit(ref s) if !s.is_empty()));
        assert!(!ime.is_composing());

        // Initial abbreviation: "zw" -> includes "中文"
        for ch in "zw".chars() {
            ime.handle_key(Key::Char(ch));
        }
        assert!(ime.candidates.iter().any(|c| c.text == "中文"));
        ime.handle_key(Key::Esc);

        // Sentence composition: "woshizhongguoren" -> "我是中国人"
        for ch in "woshizhongguoren".chars() {
            ime.handle_key(Key::Char(ch));
        }
        assert!(
            ime.candidates.iter().any(|c| c.text == "我是中国人"),
            "expected 我是中国人 in {:?}",
            ime.candidates.iter().take(5).collect::<Vec<_>>()
        );
        // Commit & verify UserDb persistence roundtrip
        let _ = ime.handle_key(Key::Char('1'));
        let bytes = ime.userdb().to_bytes();
        let reloaded = UserDb::from_bytes(&bytes, 64);
        assert!(!reloaded.is_empty());
        assert!(reloaded.lookup("woshizhongguoren").iter().any(|e| e.word == "我是中国人"));
    }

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
        let backing = CountingSource(SliceDictSource(BUILTIN_DICT_BYTES), 0);
        let psram = board.psram(8 * 1024 * 1024);
        PrdbDict::open(PsramCachedDict::new(backing, psram, 4 * 1024 * 1024, pages)).unwrap()
    }

    fn psram_cached_dict_matches_slice_dict(board: &Board) {
        let mut plain = PrdbDict::open(SliceDictSource(BUILTIN_DICT_BYTES)).unwrap();
        // The dictionary has ~240 pages: small caches keep evicting them.
        for pages in [2, 6, 64, 1024] {
            let mut cached = cached_dict(board, pages);
            for word in ["n", "ni", "nihao", "zhongg", "w", "wo", "women", "sh", "shurufa", "nihao"] {
                assert_eq!(cached.lookup_full(word, 48), plain.lookup_full(word, 48), "{word}");
                assert_eq!(cached.lookup_abbr(word, 12), plain.lookup_abbr(word, 12), "{word}");
                assert_eq!(cached.lookup_prefix(word, 8, 3), plain.lookup_prefix(word, 8, 3), "{word}");
            }
        }
    }

    fn two_pages_of_the_same_slot_stay_cached_together(board: &Board) {
        let backing = CountingSource(SliceDictSource(BUILTIN_DICT_BYTES), 0);
        let mut cache = PsramCachedDict::new(backing, board.psram(64 * 1024), 0, 8);
        let read = |page: usize| {
            let before = cache.backing.1;
            let mut out = [0u8; 16];
            assert!(cache.read_at(page * CACHE_PAGE_SIZE + 100, &mut out));
            assert_eq!(out, BUILTIN_DICT_BYTES[page * CACHE_PAGE_SIZE + 100..][..16]);
            cache.backing.1 > before
        };
        // Pages 1, 5 and 9 share a slot pair. The one used longest ago makes room.
        let loads = [1, 5, 1, 5, 1, 9, 1, 9, 5, 9, 1].map(read);
        assert_eq!(
            loads,
            [true, true, false, false, false, true, false, false, true, false, true]
        );
    }

    fn exact_lookup_finds_every_key() {
        let mut dict = PrdbDict::open(SliceDictSource(BUILTIN_DICT_BYTES)).unwrap();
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
