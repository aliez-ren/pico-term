//! The full Chinese dictionary, a `PRDB` file of the SD card, and its cache in the PSRAM.

use heapless::{String, Vec};
use pico_term_vt::num::to_u8;

use crate::fixed::whole;
use crate::psram::{DICTIONARY_PSRAM_AREA, PsramStore};
use crate::work::WORK;

use super::table::{Key, next_key};

/// The magic and the version.
const START: [u8; 6] = *b"PRDB\x02\0";
const HEADER_LEN: usize = 32;
/// Of a tree in the file. One needs just one page of the cache then.
const PAGE: usize = CACHE_PAGE_SIZE;

/// Random-access read-only byte source for a `PRDB` dictionary.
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

/// Two-way set-associative cache of 1 KiB pages in a `PsramStore` ([`DICTIONARY_PSRAM_AREA`] of the PIO
/// PSRAM) for the large `RIME.BIN` of the SD card.
pub struct PsramCachedDict<B, P, const SLOTS: usize = CACHE_SLOTS> {
    backing: B,
    psram: P,
    base_addr: usize,
    /// Which page of the file each slot has. A page goes to one of two neighbouring slots, so its number
    /// divided by that of those pairs says which it is. The first one's [`NEWER_WAY`] bit tells which was
    /// used last. With one slot per page, a word whose
    /// lookup needs two pages of the same slot would read the card every time.
    tags: [u8; SLOTS],
}

const NEWER_WAY: u8 = 1 << 7;
const NO_PAGE: u8 = NEWER_WAY - 1;
/// Larger ones take longer to read, and fewer fit. `scripts/build-ime-dicts.py` knows it, too.
pub(super) const CACHE_PAGE_SIZE: usize = 1024;
const CACHE_SLOTS: usize =
    (DICTIONARY_PSRAM_AREA.end - DICTIONARY_PSRAM_AREA.start) / CACHE_PAGE_SIZE;

impl<B: DictSource, P: PsramStore, const SLOTS: usize> PsramCachedDict<B, P, SLOTS> {
    pub fn new(backing: B, psram: P, base_addr: usize) -> Self {
        const { assert!(SLOTS >= 2 && SLOTS.is_multiple_of(2)) };
        Self { backing, psram, base_addr, tags: [NO_PAGE; SLOTS] }
    }

    pub fn psram_mut(&mut self) -> &mut P {
        &mut self.psram
    }
}

impl<B: DictSource, P: PsramStore, const SLOTS: usize> DictSource for PsramCachedDict<B, P, SLOTS> {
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
            || total_len > NO_PAGE as usize * (SLOTS / 2) * CACHE_PAGE_SIZE
        {
            return self.backing.read_at(offset, out);
        }

        let mut pos = offset;
        let mut written = 0usize;
        while written < out.len() {
            let page = pos / CACHE_PAGE_SIZE;
            let in_page = pos % CACHE_PAGE_SIZE;
            let chunk = (CACHE_PAGE_SIZE - in_page).min(out.len() - written);
            let first = page % (SLOTS / 2) * 2;
            let tag = to_u8(page / (SLOTS / 2));
            let hit = (0..2).find(|way| self.tags[first + way] & !NEWER_WAY == tag);
            let way = hit.unwrap_or(usize::from(self.tags[first] & NEWER_WAY == 0));
            let slot = first + way;
            let psram_page_addr = self.base_addr + slot * CACHE_PAGE_SIZE;

            if hit.is_none() {
                let page_off = page * CACHE_PAGE_SIZE;
                let avail = (total_len - page_off).min(CACHE_PAGE_SIZE);
                let Some(mut space) = WORK.any() else {
                    return false;
                };
                let (mut bytes, _) = space.place(|| [0; CACHE_PAGE_SIZE]);
                if !self.backing.read_at(page_off, &mut bytes[..avail]) {
                    return false;
                }
                self.psram.write(psram_page_addr, &bytes[..]);
                self.tags[slot] = tag;
            }
            self.tags[first] = self.tags[first] & !NEWER_WAY | (to_u8(way) * NEWER_WAY);

            self.psram.read(psram_page_addr + in_page, &mut out[written..written + chunk]);
            pos += chunk;
            written += chunk;
        }
        true
    }
}

/// Keys with their words, in order, in pages of the file. The leaves have them, and the branches above
/// tell which leaf has a key.
#[derive(Clone, Copy)]
struct Tree {
    root: usize,
    /// Of branches.
    levels: usize,
    /// The page after the last leaf.
    end: usize,
}

/// A place in the leaves of a tree.
struct Place<'a, S> {
    source: &'a mut S,
    end: usize,
    page: usize,
    bytes: [u8; PAGE],
    at: usize,
    key: Key,
}

impl<'a, S: DictSource> Place<'a, S> {
    /// The start of the only leaf that may have the key. All leaves after it have later ones.
    fn seek(source: &'a mut S, tree: Tree, key: &[u8]) -> Option<Self> {
        let Tree { root, levels, end } = tree;
        let mut place = Self { source, end, page: root, bytes: [0; PAGE], at: 0, key: Key::new() };
        place.load(root)?;
        for _ in 0..levels {
            let (first, mut at) = (u32_at(&place.bytes, 0), 4);
            let mut child = first;
            while let Some(next) = next_key(&place.bytes, at, &mut place.key)
                && place.key.as_slice() <= key
            {
                (child, at) = (child + 1, next);
            }
            place.load(child)?;
        }
        Some(place)
    }

    fn load(&mut self, page: usize) -> Option<()> {
        (self.page, self.at) = (page, 0);
        self.key.clear();
        self.source.read_at(page.checked_mul(PAGE)?, &mut self.bytes).then_some(())
    }

    /// Reads the next key of this leaf, if there is one, once the words of the one before are read.
    fn next(&mut self) -> Option<()> {
        self.at = next_key(&self.bytes, self.at, &mut self.key)?;
        Some(())
    }

    /// The same, and goes on in the next leaf.
    fn next_anywhere(&mut self) -> Option<()> {
        if self.next().is_none() {
            if self.page + 1 >= self.end {
                return None;
            }
            self.load(self.page + 1)?;
            self.next()?;
        }
        Some(())
    }

    /// Reads the words of the key, and calls `found` with up to `max_out` of them and their weights.
    fn words(&mut self, max_out: usize, found: &mut dyn FnMut(&str, u16)) -> Option<()> {
        for nth in 0.. {
            let &[len, low, high] = self.bytes.get(self.at..)?.first_chunk()?;
            let start = self.at + 3;
            self.at = start + usize::from(len & 0x7F);
            let word = self.bytes.get(start..self.at)?;
            if nth < max_out
                && let Ok(word) = core::str::from_utf8(word)
            {
                found(word, u16::from_le_bytes([low, high]));
            }
            if len & 0x80 != 0 {
                break;
            }
        }
        Some(())
    }
}

fn u32_at(bytes: &[u8], at: usize) -> usize {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize
}

/// Read-only `PRDB` dictionary over any `DictSource`. `scripts/build-ime-dicts.py` makes it and describes
/// its format.
pub struct PrdbDict<S: DictSource> {
    source: S,
    /// By the full Pinyin.
    full: Tree,
    /// By its initials.
    abbr: Tree,
}

impl<S: DictSource> PrdbDict<S> {
    /// `None` if it is something else, or from before the format changed.
    pub fn open(mut source: S) -> Option<Self> {
        let mut raw = [0; HEADER_LEN];
        if source.len() < PAGE || !source.read_at(0, &mut raw) || !raw.starts_with(&START) {
            return None;
        }
        let tree = |at| Tree {
            root: u32_at(&raw, at),
            levels: u32_at(&raw, at + 4),
            end: u32_at(&raw, at + 8),
        };
        Some(Self { source, full: tree(8), abbr: tree(20) })
    }

    pub fn lookup_full(&mut self, key: &str, max_out: usize, found: &mut dyn FnMut(&str, u16)) {
        let _ = self.lookup(self.full, key.as_bytes(), max_out, found);
    }

    pub fn lookup_abbr(&mut self, key: &str, max_out: usize, found: &mut dyn FnMut(&str, u16)) {
        let _ = self.lookup(self.abbr, key.as_bytes(), max_out, found);
    }

    /// `None` if the key is not there, or cannot be read.
    fn lookup(
        &mut self,
        tree: Tree,
        key: &[u8],
        max_out: usize,
        found: &mut dyn FnMut(&str, u16),
    ) -> Option<()> {
        let mut place = Place::seek(&mut self.source, tree, key)?;
        place.next()?;
        while place.key.as_slice() < key {
            place.words(0, found)?;
            place.next()?;
        }
        if place.key == key { place.words(max_out, found) } else { None }
    }

    /// Calls `found` with words whose full pinyin key starts with `prefix` (strictly longer), in the order
    /// of the keys.
    pub fn lookup_prefix(
        &mut self,
        prefix: &str,
        max_keys: usize,
        max_per_key: usize,
        found: &mut dyn FnMut(&str, u16),
    ) {
        let _ = self.try_lookup_prefix(prefix.as_bytes(), max_keys, max_per_key, found);
    }

    /// `None` if there are fewer keys, or they cannot be read.
    fn try_lookup_prefix(
        &mut self,
        prefix: &[u8],
        max_keys: usize,
        max_per_key: usize,
        found: &mut dyn FnMut(&str, u16),
    ) -> Option<()> {
        if prefix.is_empty() {
            return None;
        }
        let mut place = Place::seek(&mut self.source, self.full, prefix)?;
        let mut keys = 0;
        while keys < max_keys {
            place.next_anywhere()?;
            if place.key.as_slice() <= prefix {
                place.words(0, found)?;
            } else if place.key.starts_with(prefix) {
                place.words(max_per_key, found)?;
                keys += 1;
            } else {
                return None;
            }
        }
        Some(())
    }
}

/// Words, the heaviest first, and those of the same weight in the order of the dictionary.
#[derive(Default)]
pub(super) struct Heaviest(Vec<(String<64>, u16), 24>);

impl Heaviest {
    pub(super) fn add(&mut self, word: &str, weight: u16) {
        let at = self.0.partition_point(|(_, other)| *other >= weight);
        if self.0.is_full() && at < self.0.len() {
            self.0.pop();
        }
        if let Some(word) = whole(word) {
            let _ = self.0.insert(at, (word, weight));
        }
    }

    pub(super) fn words(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(word, _)| word.as_str())
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::string::String;
    use alloc::vec::Vec;

    use super::*;
    use crate::selftest::{Board, BoardPsram};
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        exact_lookup_finds_every_key,
        prefixes_find_all_longer_keys_in_order,
        a_damaged_dictionary_does_no_harm
    ];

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

    /// What `look` finds.
    fn all(look: impl FnOnce(&mut dyn FnMut(&str, u16))) -> Vec<(String, u16)> {
        let mut out = Vec::new();
        look(&mut |word, weight| out.push((String::from(word), weight)));
        out
    }

    fn cached_dict<const SLOTS: usize>(
        board: &Board,
    ) -> PrdbDict<PsramCachedDict<CountingSource, BoardPsram, SLOTS>> {
        let backing = CountingSource(SliceDictSource(PRDB), 0);
        let psram = board.psram(8 * 1024 * 1024);
        PrdbDict::open(PsramCachedDict::new(backing, psram, DICTIONARY_PSRAM_AREA.start)).unwrap()
    }

    fn psram_cached_dict_matches_slice_dict(board: &Board) {
        // The dictionary has 121 pages: small caches keep evicting them.
        matches_slice_dict(&mut cached_dict::<4>(board));
        matches_slice_dict(&mut cached_dict::<6>(board));
        matches_slice_dict(&mut cached_dict::<16>(board));
        matches_slice_dict(&mut cached_dict::<1024>(board));
    }

    fn matches_slice_dict(cached: &mut PrdbDict<impl DictSource>) {
        let mut plain = PrdbDict::open(SliceDictSource(PRDB)).unwrap();
        for word in ["n", "ni", "nihao", "zhongg", "w", "wo", "women", "sh", "shurufa", "nihao"] {
            assert_eq!(
                all(|found| cached.lookup_full(word, 48, found)),
                all(|found| plain.lookup_full(word, 48, found)),
                "{word}"
            );
            assert_eq!(
                all(|found| cached.lookup_abbr(word, 12, found)),
                all(|found| plain.lookup_abbr(word, 12, found)),
                "{word}"
            );
            assert_eq!(
                all(|found| cached.lookup_prefix(word, 8, 3, found)),
                all(|found| plain.lookup_prefix(word, 8, 3, found)),
                "{word}"
            );
        }
    }

    fn two_pages_of_the_same_slot_stay_cached_together(board: &Board) {
        let backing = CountingSource(SliceDictSource(PRDB), 0);
        let mut cache = PsramCachedDict::<_, _, 8>::new(backing, board.psram(64 * 1024), 0);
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

    /// Calls `each` with the keys of a tree and their words, leaf by leaf.
    fn walk(tree: Tree, mut each: impl FnMut(&Key, Vec<(String, u16)>)) {
        let mut source = SliceDictSource(PRDB);
        let mut place = Place::seek(&mut source, tree, b"").unwrap();
        while place.next_anywhere().is_some() {
            let key = place.key.clone();
            each(&key, all(|found| place.words(usize::MAX, found).unwrap()));
        }
        assert_eq!(place.page + 1, tree.end);
    }

    fn exact_lookup_finds_every_key() {
        let mut dict = PrdbDict::open(SliceDictSource(PRDB)).unwrap();
        for (tree, count) in [(dict.full, 4711), (dict.abbr, 1771)] {
            let (mut before, mut keys) = (Key::new(), 0);
            walk(tree, |key, words| {
                assert!(*key > before && !words.is_empty());
                let found = all(|found| _ = dict.lookup(tree, key, usize::MAX, found));
                assert_eq!(found, words, "{key:?}");
                before.clone_from(key);
                keys += 1;
                let mut missing = key.clone();
                missing.push(b'\0').unwrap();
                assert_eq!(dict.lookup(tree, &missing, 1, &mut |_, _| ()), None);
            });
            assert_eq!(keys, count);
        }
        for key in ["", "a", "zzz"] {
            assert_eq!(dict.lookup(dict.full, key.as_bytes(), 1, &mut |_, _| ()), None);
        }
    }

    fn prefixes_find_all_longer_keys_in_order() {
        let mut dict = PrdbDict::open(SliceDictSource(PRDB)).unwrap();
        for prefix in ["n", "ni", "nih", "zh", "zho", "zhonggu", "zhuozhuo", "x"] {
            let mut words = Vec::new();
            walk(dict.full, |key, mut found| {
                if key.len() > prefix.len() && key.starts_with(prefix.as_bytes()) {
                    words.push(found.swap_remove(0));
                }
            });
            for most in [8, usize::MAX] {
                let mut left = words.iter().take(most);
                dict.lookup_prefix(prefix, most, 1, &mut |word, weight| {
                    assert_eq!(left.next(), Some(&(String::from(word), weight)), "{prefix}");
                });
                assert_eq!(left.next(), None, "{prefix}");
            }
        }
    }

    /// The first page of one from before the format changed.
    static OLD: [u8; PAGE] = {
        let mut old = [0; PAGE];
        old.split_at_mut(6).0.copy_from_slice(b"PRDB\x01\0");
        old
    };

    /// Cards lose bytes. The input method may miss words then, but goes on.
    fn a_damaged_dictionary_does_no_harm() {
        struct Damaged(u32);

        impl DictSource for Damaged {
            fn len(&self) -> usize {
                PRDB.len()
            }
            fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
                let is_read = SliceDictSource(PRDB).read_at(offset, out);
                for byte in out {
                    self.0 = self.0.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F);
                    if self.0 >> 24 == 0 {
                        *byte = self.0.to_be_bytes()[1];
                    }
                }
                is_read
            }
        }

        let PrdbDict { full, abbr, .. } = PrdbDict::open(SliceDictSource(PRDB)).unwrap();
        for seed in 0..200 {
            let mut dict = PrdbDict { source: Damaged(seed), full, abbr };
            for word in ["n", "nihao", "zhongg", "shurufa"] {
                dict.lookup_full(word, 48, &mut |_, _| ());
                dict.lookup_abbr(word, 12, &mut |_, _| ());
                dict.lookup_prefix(word, 8, 3, &mut |_, _| ());
            }
        }
        assert!(PrdbDict::open(SliceDictSource(&OLD)).is_none());
    }
}
