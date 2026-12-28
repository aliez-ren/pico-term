//! The full Chinese dictionary, a `PRDB` file of the SD card, and its cache in the PSRAM.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use pico_term_vt::num::to_u16;

use crate::psram::PsramStore;

const PRDB_MAGIC: &[u8; 4] = b"PRDB";
const PRDB_HEADER_LEN: usize = 48;
const KEY_RECORD_LEN: usize = 12;
const DIR_BUCKETS: usize = 26 * 27;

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
pub(super) const CACHE_PAGE_SIZE: usize = 4096;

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
        };
        Some(Self { source, hdr })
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
pub(super) fn sort_by_weight(words: &mut [(String, u16)]) {
    words.sort_by_key(|&(_, weight)| core::cmp::Reverse(weight));
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::selftest::{Board, BoardPsram};
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![exact_lookup_finds_every_key];

    pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
        psram_cached_dict_matches_slice_dict,
        two_pages_of_the_same_slot_stay_cached_together,
    ];

    /// A small dictionary in the format of the one for the SD card.
    static PRDB: &[u8] = include_bytes!("../../assets/selftest/rime.bin");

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
