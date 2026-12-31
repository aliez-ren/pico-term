//! The dictionaries of the input methods, which are files on the SD card, and their cache in the PSRAM.
//! `scripts/build-ime-dicts.py` makes them and describes their format.

use heapless::{String, Vec};
use pico_term_vt::num::to_u8;

use crate::fixed::whole;
use crate::psram::{DICTIONARY_PSRAM_AREA, PsramStore};
use crate::update::{SECTOR, Target, UpdateError};
use crate::work::WORK;

/// A dictionary, which several input methods may share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DictFile {
    Pinyin,
    Wubi,
    Cangjie,
    Japanese,
}

impl DictFile {
    pub const ALL: [Self; 4] = [Self::Pinyin, Self::Wubi, Self::Cangjie, Self::Japanese];

    /// Of the file.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Pinyin => "PINYIN.DIC",
            Self::Wubi => "WUBI.DIC",
            Self::Cangjie => "CANGJIE.DIC",
            Self::Japanese => "JAPANESE.DIC",
        }
    }

    /// What its first page says.
    const fn kind(self) -> u8 {
        match self {
            Self::Pinyin => 1,
            Self::Wubi => 2,
            Self::Cangjie => 3,
            Self::Japanese => 4,
        }
    }
}

/// The trees of [`DictFile::Pinyin`]: by the full Pinyin, and by its initials.
pub const FULL: usize = 0;
pub const INITIALS: usize = 1;
/// The only one of [`DictFile::Wubi`] and [`DictFile::Cangjie`].
pub const CODES: usize = 0;
/// The trees of [`DictFile::Japanese`]: by the reading, and by how a longer one starts.
pub const READINGS: usize = 0;
pub const LONGER: usize = 1;
const MAX_TREES: usize = 4;

/// The magic and the version.
const START: [u8; 6] = *b"IDIC\x01\0";
const TREES_AT: usize = 12;
const TREE_LEN: usize = 12;
/// What a file begins with.
const HEADER_LEN: usize = TREES_AT + MAX_TREES * TREE_LEN;
/// Of the trees. One needs just one page of the cache then.
pub const PAGE: usize = CACHE_PAGE_SIZE;

/// The dictionaries, one at a time.
pub trait DictSource {
    /// Goes on with this one. Returns whether it is there.
    fn open(&mut self, file: DictFile) -> bool;

    /// Of the one that is open.
    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool;

    /// The files may be others from now on.
    fn forget(&mut self) {}
}

/// Dictionaries in memory.
#[derive(Clone, Copy)]
pub struct SliceDictSource {
    files: &'static [(DictFile, &'static [u8])],
    open: &'static [u8],
}

impl SliceDictSource {
    #[must_use]
    pub const fn new(files: &'static [(DictFile, &'static [u8])]) -> Self {
        Self { files, open: &[] }
    }
}

impl DictSource for SliceDictSource {
    fn open(&mut self, file: DictFile) -> bool {
        let found = self.files.iter().find(|(other, _)| *other == file);
        self.open = found.map_or(&[], |(_, bytes)| bytes);
        found.is_some()
    }

    fn len(&self) -> usize {
        self.open.len()
    }

    fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
        let end = offset.checked_add(out.len());
        let Some(bytes) = end.and_then(|end| self.open.get(offset..end)) else {
            return false;
        };
        out.copy_from_slice(bytes);
        true
    }
}

/// Two-way set-associative cache of 1 KiB pages in a `PsramStore` ([`DICTIONARY_PSRAM_AREA`] of the PIO
/// PSRAM) for a large dictionary on the SD card.
pub struct PsramCachedDict<B, P, const SLOTS: usize = CACHE_SLOTS> {
    backing: B,
    psram: P,
    base_addr: usize,
    /// The number of the first page of the file that is open, as if the files followed each other. Pages of
    /// the others stay, for when their input method is used again.
    first_page: usize,
    /// Which page of which file each slot has. A page goes to one of two neighbouring slots, so its number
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
        Self { backing, psram, base_addr, first_page: 0, tags: [NO_PAGE; SLOTS] }
    }

    /// Files with more are not cached. As it is no multiple of the pairs of slots, the first pages of all
    /// files, which are used the most, go to different ones.
    const FILE_PAGES: usize = NO_PAGE as usize * (SLOTS / 2) / DictFile::ALL.len();

    pub fn psram_mut(&mut self) -> &mut P {
        &mut self.psram
    }
}

impl<B: DictSource, P: PsramStore, const SLOTS: usize> DictSource for PsramCachedDict<B, P, SLOTS> {
    fn open(&mut self, file: DictFile) -> bool {
        self.first_page = usize::from(file.kind() - 1) * Self::FILE_PAGES;
        self.backing.open(file)
    }

    fn forget(&mut self) {
        self.tags.fill(NO_PAGE);
        self.backing.forget();
    }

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
            || total_len > Self::FILE_PAGES * CACHE_PAGE_SIZE
        {
            return self.backing.read_at(offset, out);
        }

        let mut pos = offset;
        let mut written = 0usize;
        while written < out.len() {
            let page = pos / CACHE_PAGE_SIZE;
            let in_page = pos % CACHE_PAGE_SIZE;
            let chunk = (CACHE_PAGE_SIZE - in_page).min(out.len() - written);
            let number = self.first_page + page;
            let first = number % (SLOTS / 2) * 2;
            let tag = to_u8(number / (SLOTS / 2));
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

/// More than any key has.
const MAX_KEY: usize = 40;
type Key = Vec<u8, MAX_KEY>;

/// Reads the key there, after the one that comes before it. Returns where it ends, or `None` if there is
/// no key.
fn next_key(data: &[u8], mut at: usize, key: &mut Key) -> Option<usize> {
    let lengths = *data.get(at).filter(|lengths| **lengths != 0)?;
    at += 1;
    let (shared, mut rest) = (usize::from(lengths >> 4), usize::from(lengths & 15));
    if rest == 15 {
        rest += usize::from(*data.get(at)?);
        at += 1;
    }
    key.truncate(shared);
    key.extend_from_slice(data.get(at..at + rest)?).ok()?;
    Some(at + rest)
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
    fn words(
        &mut self,
        script: Script,
        max_out: usize,
        found: &mut dyn FnMut(&str, u16),
    ) -> Option<()> {
        let Self { bytes, at, .. } = self;
        for nth in 0.. {
            let &[len, low, high] = bytes.get(*at..)?.first_chunk()?;
            let start = *at + 3;
            *at = start + usize::from(len & MAX_WORD);
            let word = core::str::from_utf8(bytes.get(start..*at)?).ok()?;
            let weight = u16::from_le_bytes([low, high]);
            let is_wanted = nth < max_out;
            let ways = if len & HAS_WAYS == 0 { 0 } else { next_byte(bytes, at)? };
            if is_wanted && (ways == 0 || script == Script::Simplified) {
                found(word, weight);
            }
            for _ in 0..ways {
                let mut others = u16::from_le_bytes([next_byte(bytes, at)?, next_byte(bytes, at)?]);
                let mut way = String::<{ MAX_WORD as usize * 2 }>::new();
                for ch in word.chars() {
                    let mut ch = ch;
                    if others & 1 != 0 {
                        ch = first_char(bytes.get(*at..)?)?;
                        *at += ch.len_utf8();
                    }
                    others >>= 1;
                    way.push(ch).ok()?;
                }
                if is_wanted && script == Script::Traditional {
                    found(&way, weight);
                }
            }
            if len & IS_LAST != 0 {
                break;
            }
        }
        Some(())
    }
}

fn next_byte(bytes: &[u8; PAGE], at: &mut usize) -> Option<u8> {
    let byte = *bytes.get(*at)?;
    *at += 1;
    Some(byte)
}

/// Of the length of a word: the bits with that, whether it is written in another way in Traditional
/// Chinese, and whether it is the last word of its key.
const MAX_WORD: u8 = 0x3F;
const HAS_WAYS: u8 = 0x40;
const IS_LAST: u8 = 0x80;

/// How words are written. A dictionary has both if it knows a difference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Script {
    Simplified,
    /// As in Taiwan. One character may be several: 发 is 發 or 髮.
    Traditional,
}

fn first_char(bytes: &[u8]) -> Option<char> {
    let len = match bytes.first()? {
        0..0x80 => 1,
        0xC0..0xE0 => 2,
        0xE0..0xF0 => 3,
        _ => 4,
    };
    core::str::from_utf8(bytes.get(..len)?).ok()?.chars().next()
}

fn u32_at(bytes: &[u8], at: usize) -> usize {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize
}

/// Whether a dictionary can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DictState {
    Missing,
    /// It is incomplete, or for another version of the firmware.
    Unusable,
    Ready,
}

/// Looks words up in the dictionaries, one of which is open at a time.
pub struct Dict<S> {
    source: S,
    open: Option<(DictFile, Vec<Tree, MAX_TREES>)>,
}

impl<S: DictSource> Dict<S> {
    #[cfg(feature = "selftest")]
    pub const fn source(&self) -> &S {
        &self.source
    }

    pub const fn new(source: S) -> Self {
        Self { source, open: None }
    }

    /// Goes on with this one.
    pub fn open(&mut self, file: DictFile) -> DictState {
        if self.open.as_ref().is_some_and(|(open, _)| *open == file) {
            return DictState::Ready;
        }
        self.open = None;
        if !self.source.open(file) {
            return DictState::Missing;
        }
        let mut raw = [0; HEADER_LEN];
        if self.source.len() < PAGE || !self.source.read_at(0, &mut raw) {
            return DictState::Unusable;
        }
        let Some(trees) = trees_of(&raw, file, self.source.len()) else {
            return DictState::Unusable;
        };
        self.open = Some((file, trees));
        DictState::Ready
    }

    /// Has the next one read again, also if it was open.
    pub fn close(&mut self) {
        self.open = None;
        self.source.forget();
    }

    fn tree(&self, which: usize) -> Option<Tree> {
        self.open.as_ref()?.1.get(which).copied()
    }

    /// Calls `found` with up to `max_out` words of the key and their weights. Returns whether there may be
    /// longer keys that start like that.
    pub fn lookup(
        &mut self,
        tree: usize,
        key: &str,
        script: Script,
        max_out: usize,
        found: &mut dyn FnMut(&str, u16),
    ) -> bool {
        self.try_lookup(tree, key.as_bytes(), script, max_out, found).unwrap_or(false)
    }

    /// `None` if it cannot be read.
    fn try_lookup(
        &mut self,
        tree: usize,
        key: &[u8],
        script: Script,
        max_out: usize,
        found: &mut dyn FnMut(&str, u16),
    ) -> Option<bool> {
        let tree = self.tree(tree)?;
        let mut place = Place::seek(&mut self.source, tree, key)?;
        while place.next().is_some() {
            if place.key.as_slice() > key {
                return Some(place.key.starts_with(key));
            }
            let max_out = if place.key == key { max_out } else { 0 };
            place.words(script, max_out, found)?;
        }
        // The next one is on another page.
        Some(true)
    }

    /// Reads what the file has after its trees. Returns whether it is there.
    pub fn read_after_trees(&mut self, offset: usize, out: &mut [u8]) -> bool {
        // The root is the last page of a tree.
        let last = self.open.as_ref().and_then(|(_, trees)| trees.last());
        let start = last.and_then(|tree| tree.root.checked_add(1)?.checked_mul(PAGE));
        let at = start.and_then(|start| start.checked_add(offset));
        at.is_some_and(|at| self.source.read_at(at, out))
    }

    /// Calls `found` with words whose key starts with `prefix` (strictly longer), in the order of the
    /// keys: up to `most.1` of each of `most.0` keys.
    pub fn lookup_prefix(
        &mut self,
        tree: usize,
        prefix: &str,
        script: Script,
        most: (usize, usize),
        found: &mut dyn FnMut(&str, u16),
    ) {
        let _ = self.try_lookup_prefix(tree, prefix.as_bytes(), script, most, found);
    }

    /// `None` if there are fewer keys, or they cannot be read.
    fn try_lookup_prefix(
        &mut self,
        tree: usize,
        prefix: &[u8],
        script: Script,
        (max_keys, max_per_key): (usize, usize),
        found: &mut dyn FnMut(&str, u16),
    ) -> Option<()> {
        if prefix.is_empty() {
            return None;
        }
        let tree = self.tree(tree)?;
        let mut place = Place::seek(&mut self.source, tree, prefix)?;
        let mut keys = 0;
        while keys < max_keys {
            place.next_anywhere()?;
            if place.key.as_slice() <= prefix {
                place.words(script, 0, found)?;
            } else if place.key.starts_with(prefix) {
                place.words(script, max_per_key, found)?;
                keys += 1;
            } else {
                return None;
            }
        }
        Some(())
    }
}

/// Writes a dictionary as it arrives, and the first page last: without that it is none. So nothing is
/// wrong if it ends in the middle.
pub struct DictWriter<'a, W> {
    file: DictFile,
    /// Writes to the place in the file. Returns whether that worked.
    write: W,
    first: [u8; PAGE],
    /// What was not written yet. Cards are fast with whole sectors.
    waiting: &'a mut [u8; SECTOR],
    len: usize,
}

impl<'a, W: FnMut(usize, &[u8]) -> bool> DictWriter<'a, W> {
    pub const fn new(file: DictFile, waiting: &'a mut [u8; SECTOR], write: W) -> Self {
        Self { file, write, first: [0; PAGE], waiting, len: 0 }
    }

    fn write(&mut self, at: usize, len: usize) -> Result<(), UpdateError> {
        let is_written = (self.write)(at, &self.waiting[..len]);
        if is_written { Ok(()) } else { Err(UpdateError::Card) }
    }
}

impl<W: FnMut(usize, &[u8]) -> bool> Target for DictWriter<'_, W> {
    fn push(&mut self, mut bytes: &[u8]) -> Result<(), UpdateError> {
        while !bytes.is_empty() {
            let at = self.len % SECTOR;
            let (now, later) = bytes.split_at(bytes.len().min(SECTOR - at));
            self.waiting[at..at + now.len()].copy_from_slice(now);
            self.len += now.len();
            bytes = later;
            if self.len.is_multiple_of(SECTOR) {
                if self.len == SECTOR {
                    self.first.copy_from_slice(&self.waiting[..PAGE]);
                    self.waiting[..PAGE].fill(0);
                }
                self.write(self.len - SECTOR, SECTOR)?;
            }
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), UpdateError> {
        let rest = self.len % SECTOR;
        if self.len < SECTOR {
            // None is so short.
            return Err(UpdateError::OtherDictionary);
        }
        self.write(self.len - rest, rest)?;
        let start =
            self.first.first_chunk().filter(|start| trees_of(start, self.file, self.len).is_some());
        if start.is_none() {
            return Err(UpdateError::OtherDictionary);
        }
        if (self.write)(0, &self.first) { Ok(()) } else { Err(UpdateError::Card) }
    }
}

/// The trees of the file with `len` bytes that begins like that, if it is this one.
fn trees_of(start: &[u8; HEADER_LEN], file: DictFile, len: usize) -> Option<Vec<Tree, MAX_TREES>> {
    let is_it = start.starts_with(&START) && start[6] == file.kind();
    let count = usize::from(start[7]);
    if !is_it || count > MAX_TREES || u32_at(start, 8).checked_mul(PAGE) != Some(len) {
        return None;
    }
    let tree = |nth| {
        let at = TREES_AT + nth * TREE_LEN;
        Tree { root: u32_at(start, at), levels: u32_at(start, at + 4), end: u32_at(start, at + 8) }
    };
    Some((0..count).map(tree).collect())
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
        words_know_their_ways_in_traditional_chinese,
        a_damaged_dictionary_does_no_harm,
        only_whole_files_of_this_version_are_used,
        files_are_written_with_the_first_page_last,
    ];

    pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
        psram_cached_dict_matches_slice_dict,
        two_pages_of_the_same_slot_stay_cached_together,
        pages_of_other_dictionaries_stay_cached,
    ];

    /// A small dictionary.
    /// See `ASSETS` in the firmware's memory.x.
    macro_rules! asset {
        ($name:literal) => {{
            #[expect(unsafe_code, reason = "the linker has to put it there")]
            #[unsafe(link_section = ".assets")]
            static ASSET: [u8; include_bytes!(concat!("../../assets/", $name)).len()] =
                *include_bytes!(concat!("../../assets/", $name));
            &ASSET
        }};
    }

    pub static PINYIN: &[u8] = asset!("selftest/PINYIN.DIC");
    pub static FILES: &[(DictFile, &[u8])] = &[
        (DictFile::Pinyin, PINYIN),
        (DictFile::Wubi, asset!("selftest/WUBI.DIC")),
        (DictFile::Cangjie, asset!("selftest/CANGJIE.DIC")),
        (DictFile::Japanese, asset!("selftest/JAPANESE.DIC")),
    ];

    fn plain_dict() -> Dict<SliceDictSource> {
        let mut dict = Dict::new(SliceDictSource::new(FILES));
        assert_eq!(dict.open(DictFile::Pinyin), DictState::Ready);
        dict
    }

    /// Counts reads from the backing store (the SD card).
    pub struct CountingSource(pub SliceDictSource, pub usize);

    impl DictSource for CountingSource {
        fn open(&mut self, file: DictFile) -> bool {
            self.0.open(file)
        }
        fn len(&self) -> usize {
            self.0.len()
        }
        fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
            self.1 += 1;
            self.0.read_at(offset, out)
        }
    }

    /// What `look` finds.
    fn all<R>(look: impl FnOnce(&mut dyn FnMut(&str, u16)) -> R) -> Vec<(String, u16)> {
        let mut out = Vec::new();
        look(&mut |word, weight| out.push((String::from(word), weight)));
        out
    }

    fn cached_dict<const SLOTS: usize>(
        board: &Board,
    ) -> Dict<PsramCachedDict<CountingSource, BoardPsram, SLOTS>> {
        let backing = CountingSource(SliceDictSource::new(FILES), 0);
        let psram = board.psram(8 * 1024 * 1024);
        let mut dict = Dict::new(PsramCachedDict::new(backing, psram, DICTIONARY_PSRAM_AREA.start));
        assert_eq!(dict.open(DictFile::Pinyin), DictState::Ready);
        dict
    }

    fn psram_cached_dict_matches_slice_dict(board: &Board) {
        // The dictionary has some hundred pages: small caches keep evicting them.
        matches_slice_dict(&mut cached_dict::<32>(board));
        matches_slice_dict(&mut cached_dict::<64>(board));
        matches_slice_dict(&mut cached_dict::<1024>(board));
    }

    fn matches_slice_dict(cached: &mut Dict<impl DictSource>) {
        let mut plain = plain_dict();
        for word in ["n", "ni", "nihao", "zhongg", "w", "wo", "women", "sh", "shurufa", "nihao"] {
            for (tree, script) in [(FULL, Script::Simplified), (INITIALS, Script::Traditional)] {
                assert_eq!(
                    all(|found| cached.lookup(tree, word, script, 48, found)),
                    all(|found| plain.lookup(tree, word, script, 48, found)),
                    "{word}"
                );
                assert_eq!(
                    all(|found| cached.lookup_prefix(tree, word, script, (8, 3), found)),
                    all(|found| plain.lookup_prefix(tree, word, script, (8, 3), found)),
                    "{word}"
                );
            }
        }
    }

    fn two_pages_of_the_same_slot_stay_cached_together(board: &Board) {
        let backing = CountingSource(SliceDictSource::new(FILES), 0);
        let mut cache = PsramCachedDict::<_, _, 32>::new(backing, board.psram(64 * 1024), 0);
        assert!(cache.open(DictFile::Pinyin));
        let read = |page: usize| {
            let before = cache.backing.1;
            let mut out = [0u8; 16];
            assert!(cache.read_at(page * CACHE_PAGE_SIZE + 100, &mut out));
            assert_eq!(out, PINYIN[page * CACHE_PAGE_SIZE + 100..][..16]);
            cache.backing.1 > before
        };
        // Pages 1, 17 and 33 share a slot pair. The one used longest ago makes room.
        let loads = [1, 17, 1, 17, 1, 33, 1, 33, 17, 33, 1].map(read);
        assert_eq!(loads, [true, true, false, false, false, true, false, false, true, false, true]);
    }

    fn pages_of_other_dictionaries_stay_cached(board: &Board) {
        let mut dict = cached_dict::<1024>(board);
        let mut look = |file: DictFile, key: &str| {
            let before = dict.source.backing.1;
            assert_eq!(dict.open(file), DictState::Ready);
            let found = all(|found| dict.lookup(0, key, Script::Simplified, 48, found));
            let mut plain = Dict::new(SliceDictSource::new(FILES));
            plain.open(file);
            assert_eq!(found, all(|found| plain.lookup(0, key, Script::Simplified, 48, found)));
            assert!(!found.is_empty(), "{key}");
            dict.source.backing.1 > before
        };
        let keys = [(DictFile::Pinyin, "women"), (DictFile::Wubi, "a"), (DictFile::Cangjie, "a")];
        assert_eq!(keys.map(|(file, key)| look(file, key)), [true; 3]);
        assert_eq!(keys.map(|(file, key)| look(file, key)), [false; 3]);
        // There may be new ones now.
        dict.close();
        let before = dict.source.backing.1;
        assert_eq!(dict.open(DictFile::Pinyin), DictState::Ready);
        assert!(dict.source.backing.1 > before);
    }

    /// Calls `each` with the keys of a tree and their words, leaf by leaf.
    fn walk(which: usize, mut each: impl FnMut(&str, Vec<(String, u16)>)) {
        let mut dict = plain_dict();
        let tree = dict.tree(which).unwrap();
        let mut place = Place::seek(&mut dict.source, tree, b"").unwrap();
        while place.next_anywhere().is_some() {
            let key = place.key.clone();
            let words = all(|found| place.words(Script::Simplified, usize::MAX, found).unwrap());
            each(core::str::from_utf8(&key).unwrap(), words);
        }
        assert_eq!(place.page + 1, tree.end);
    }

    fn exact_lookup_finds_every_key() {
        let mut dict = plain_dict();
        for tree in [FULL, INITIALS] {
            let (mut before, mut keys) = (String::new(), 0);
            walk(tree, |key, words| {
                assert!(key > before.as_str() && !words.is_empty());
                keys += 1;
                before = key.into();
                // Not all of them, which takes long.
                if keys % 5 != 0 {
                    return;
                }
                let look = |found: &mut dyn FnMut(&str, u16)| {
                    dict.lookup(tree, key, Script::Simplified, usize::MAX, found);
                };
                assert_eq!(all(look), words, "{key:?}");
                before.push('\0');
                dict.lookup(tree, &before, Script::Simplified, 1, &mut |_, _| panic!("{key}"));
                before.pop();
            });
            assert!(keys > 2000);
        }
        for key in ["", "0", "zzz"] {
            dict.lookup(FULL, key, Script::Simplified, 1, &mut |_, _| panic!("{key}"));
        }
        dict.lookup(MAX_TREES, "ni", Script::Simplified, 1, &mut |_, _| panic!("no such tree"));
    }

    fn prefixes_find_all_longer_keys_in_order() {
        let mut dict = plain_dict();
        for prefix in ["ni", "nih", "zho", "zhonggu", "zhuozhuo", "x"] {
            let mut words = Vec::new();
            walk(FULL, |key, mut found| {
                if key.len() > prefix.len() && key.starts_with(prefix) {
                    words.push(found.swap_remove(0));
                }
            });
            for most in [8, usize::MAX] {
                let mut left = words.iter().take(most);
                let found = &mut |word: &str, weight| {
                    assert_eq!(left.next(), Some(&(String::from(word), weight)), "{prefix}");
                };
                dict.lookup_prefix(FULL, prefix, Script::Simplified, (most, 1), found);
                assert_eq!(left.next(), None, "{prefix}");
            }
        }
    }

    fn words_know_their_ways_in_traditional_chinese() {
        let mut dict = plain_dict();
        let mut first = |key: &str, count: usize| {
            let found = all(|found| dict.lookup(FULL, key, Script::Traditional, count, found));
            found.into_iter().map(|(word, _)| word).collect::<Vec<_>>()
        };
        assert_eq!(first("toufa", 1), ["頭髮"]);
        assert_eq!(first("faxian", 1), ["發現"]);
        assert_eq!(first("zhongwen", 1), ["中文"]);
        // One character that is two.
        assert_eq!(first("fa", 1), ["發", "髮"]);
    }

    /// Cards lose bytes. The input method may miss words then, but goes on.
    fn a_damaged_dictionary_does_no_harm() {
        struct Damaged(SliceDictSource, u32);

        impl DictSource for Damaged {
            fn open(&mut self, file: DictFile) -> bool {
                self.0.open(file)
            }
            fn len(&self) -> usize {
                self.0.len()
            }
            fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
                let is_read = self.0.read_at(offset, out);
                for byte in out {
                    self.1 = self.1.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F);
                    if self.1 >> 24 == 0 {
                        *byte = self.1.to_be_bytes()[1];
                    }
                }
                is_read
            }
        }

        let good = plain_dict();
        for seed in 0..200 {
            let mut dict = Dict { source: Damaged(good.source, seed), open: good.open.clone() };
            for word in ["n", "nihao", "zhongg", "shurufa"] {
                for tree in [FULL, INITIALS] {
                    dict.lookup(tree, word, Script::Traditional, 48, &mut |_, _| ());
                    dict.lookup_prefix(tree, word, Script::Simplified, (8, 3), &mut |_, _| ());
                }
            }
        }
    }

    fn only_whole_files_of_this_version_are_used() {
        /// Of the file in the tests above, the first page.
        static SHORT: &[(DictFile, &[u8])] = &[(DictFile::Pinyin, PINYIN.split_at(PAGE).0)];
        static OLD: &[(DictFile, &[u8])] = &[(DictFile::Pinyin, &[0; PAGE])];
        for (files, state) in [
            (FILES, DictState::Ready),
            (SHORT, DictState::Unusable),
            (OLD, DictState::Unusable),
            (&[], DictState::Missing),
        ] {
            assert_eq!(Dict::new(SliceDictSource::new(files)).open(DictFile::Pinyin), state);
        }
    }

    fn files_are_written_with_the_first_page_last() {
        // Not the whole one, for which there is no memory.
        let write = |bytes: &[u8], step: usize| {
            let (mut file, mut waiting, mut is_first) = (Vec::new(), [0xFF; SECTOR], None);
            let mut writer = DictWriter::new(DictFile::Pinyin, &mut waiting, |at, part: &[u8]| {
                assert!(at.is_multiple_of(SECTOR) && at <= file.len());
                file.resize(file.len().max(at + part.len()), 0);
                file[at..at + part.len()].copy_from_slice(part);
                is_first = Some(at == 0 && part.len() == PAGE);
                true
            });
            let pushed = bytes.chunks(step).try_for_each(|part| writer.push(part));
            let result = pushed.and_then(|()| writer.finish());
            (file, is_first, result)
        };
        let mut good = PINYIN[..5 * PAGE].to_vec();
        good[8..12].copy_from_slice(&5_u32.to_le_bytes());
        for step in [1, 1000, 4096, 5000] {
            let (file, is_first, result) = write(&good, step);
            assert_eq!((result, is_first), (Ok(()), Some(true)));
            assert_eq!(file, good);
        }
        // A part of it, and something else.
        for bad in [&good[..4 * PAGE], &good[..100], &[1; 5 * PAGE]] {
            let (file, _, result) = write(bad, 1000);
            assert_eq!(result, Err(UpdateError::OtherDictionary));
            assert!(file.iter().take(PAGE).all(|byte| *byte == 0));
        }
        let mut waiting = [0; SECTOR];
        let mut full_card = DictWriter::new(DictFile::Pinyin, &mut waiting, |_, _: &[u8]| false);
        assert_eq!(full_card.push(&good), Err(UpdateError::Card));
    }
}
