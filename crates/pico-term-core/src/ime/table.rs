//! The dictionaries in the firmware. `scripts/build-ime-dicts.py` makes them and describes their format.

use pico_term_vt::num::{to_u8, to_u16};

use crate::fixed::Line;

/// Keys with their words, the best one first.
#[derive(Clone, Copy)]
pub struct Table {
    data: &'static [u8],
    /// Whether words have classes.
    has_classes: bool,
}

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
pub(super) use asset;

/// Simplified Chinese by full Pinyin.
pub static ZH: Table = Table { data: asset!("ime_zh.bin"), has_classes: false };
/// Simplified Chinese by the initials of the Pinyin.
pub static ZH_ABBR: Table = Table { data: asset!("ime_zh_abbr.bin"), has_classes: false };
/// Traditional Chinese by Simplified Chinese.
pub static HANT: Table = Table { data: asset!("ime_hant.bin"), has_classes: false };
/// Japanese by Hiragana.
pub static JA: Table = Table { data: asset!("ime_ja.bin"), has_classes: true };

/// More than any key has.
const MAX_KEY: usize = 40;
pub type Key = heapless::Vec<u8, MAX_KEY>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Word {
    /// Higher for rare words.
    pub cost: u8,
    /// The class that counts for the word after it, and the one for the word before.
    pub right: u8,
    pub left: u8,
    /// See [`decode`].
    pub text: &'static [u8],
}

impl Table {
    fn u32_at(self, at: usize) -> usize {
        u32::from_le_bytes([self.data[at], self.data[at + 1], self.data[at + 2], self.data[at + 3]])
            as usize
    }

    fn block(self, i: usize) -> usize {
        self.u32_at(8 + 4 * i)
    }

    #[must_use]
    pub fn find(self, key: &[u8]) -> Words {
        match self.seek(key) {
            Some(keys) if keys.key() == key => keys.words(),
            _ => Words { table: self, at: None },
        }
    }

    /// The keys that start with `prefix`, in order.
    pub fn starting_with(self, prefix: &[u8]) -> impl Iterator<Item = (Key, Words)> {
        let mut keys = self.seek(prefix);
        core::iter::from_fn(move || {
            let here = keys.as_mut().filter(|keys| keys.key().starts_with(prefix))?;
            let found = (here.key.clone(), here.words());
            if !here.next() {
                keys = None;
            }
            Some(found)
        })
    }

    /// The first key that is not before `key`.
    fn seek(self, key: &[u8]) -> Option<Keys> {
        // The last block that does not start after it.
        let (mut from, mut to) = (0, self.u32_at(0));
        while to - from > 1 {
            let middle = from.midpoint(to);
            if Keys::at_block(self, middle)?.key() <= key {
                from = middle;
            } else {
                to = middle;
            }
        }
        let mut keys = Keys::at_block(self, from)?;
        while keys.key() < key {
            if !keys.next() {
                return None;
            }
        }
        Some(keys)
    }
}

/// Reads the key there, after the one that comes before it. Returns where it ends, or `None` if there is
/// no key.
pub(super) fn next_key(data: &[u8], mut at: usize, key: &mut Key) -> Option<usize> {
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

/// A place in a table.
struct Keys {
    table: Table,
    key: Key,
    /// Its words.
    at: usize,
}

impl Keys {
    fn at_block(table: Table, block: usize) -> Option<Self> {
        let mut keys = Self { table, key: Key::new(), at: 0 };
        keys.read(table.block(block)).then_some(keys)
    }

    fn key(&self) -> &[u8] {
        &self.key
    }

    /// Reads the key there. Returns whether there is one.
    fn read(&mut self, at: usize) -> bool {
        let end = next_key(self.table.data, at, &mut self.key);
        self.at = end.unwrap_or(at);
        end.is_some()
    }

    fn words(&self) -> Words {
        Words { table: self.table, at: Some(self.at) }
    }

    fn next(&mut self) -> bool {
        let mut at = self.at;
        loop {
            let (_, len, is_last) = word_at(self.table, at);
            at += len;
            if is_last {
                return self.read(at);
            }
        }
    }
}

/// The word there, the bytes it takes, and whether it is the last one of its key.
fn word_at(table: Table, at: usize) -> (Word, usize, bool) {
    let data = &table.data[at..];
    let len = usize::from(data[0] & 0x7F);
    let (right, left, start) = if table.has_classes { (data[2], data[3], 4) } else { (0, 0, 2) };
    let word = Word { cost: data[1], right, left, text: &data[start..start + len] };
    (word, start + len, data[0] & 0x80 != 0)
}

pub struct Words {
    table: Table,
    at: Option<usize>,
}

impl Iterator for Words {
    type Item = Word;

    fn next(&mut self) -> Option<Word> {
        let at = self.at?;
        let (word, len, is_last) = word_at(self.table, at);
        self.at = (!is_last).then_some(at + len);
        Some(word)
    }
}

/// Adds the character to a key. Returns whether tables can have that.
#[must_use]
pub fn encode(ch: char, out: &mut Key) -> bool {
    match ch as u32 {
        cp @ 0x3040..0x30A0 => out.push(to_u8((cp - 0x3040) as usize)).is_ok(),
        cp @ 0x3000..0xA000 => {
            let bytes = to_u16((0x8000 | (cp - 0x3000)) as usize).to_be_bytes();
            out.extend_from_slice(&bytes).is_ok()
        }
        _ => false,
    }
}

/// The key, unless tables do not have such a one.
#[must_use]
pub fn encoded(text: impl IntoIterator<Item = char>) -> Option<Key> {
    let mut out = Key::new();
    text.into_iter().all(|ch| encode(ch, &mut out)).then_some(out)
}

pub fn decode(text: &[u8]) -> impl Iterator<Item = char> {
    let mut bytes = text.iter();
    core::iter::from_fn(move || {
        let first = u32::from(*bytes.next()?);
        let cp = if first < 0x80 {
            0x3040 + first
        } else {
            0x3000 + ((first & 0x7F) << 8 | u32::from(*bytes.next()?))
        };
        char::from_u32(cp)
    })
}

#[must_use]
pub fn decoded(text: &[u8]) -> Line {
    decode(text).collect()
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::vec::Vec;

    use super::*;
    use pico_term_vt::{Test, test_list};

    const KEYS_PER_BLOCK: usize = 16;

    pub const TESTS: &[Test] = &test_list![every_key_is_found, keys_are_found_by_how_they_start];

    fn every_key_is_found() {
        for table in [ZH, ZH_ABBR, HANT, JA] {
            let mut keys = Keys::at_block(table, 0).unwrap();
            let (mut i, mut words) = (0, 0);
            loop {
                if i % KEYS_PER_BLOCK == 0 {
                    let start = Keys::at_block(table, i / KEYS_PER_BLOCK).unwrap();
                    assert_eq!((start.key(), start.at), (keys.key(), keys.at));
                }
                // Not all of them, which takes long.
                if i % 7 == 0 {
                    assert_eq!(table.seek(keys.key()).map(|found| found.at), Some(keys.at));
                }
                words += keys.words().count();
                let before = keys.key().to_vec();
                if !keys.next() {
                    break;
                }
                assert!(keys.key() > before.as_slice());
                i += 1;
            }
            assert_eq!((i / KEYS_PER_BLOCK + 1, words), (table.u32_at(0), table.u32_at(4)));
        }
        for key in ["", "a\0", "nihaoa", "zzz"] {
            assert_eq!(ZH.find(key.as_bytes()).next(), None);
        }
    }

    fn keys_are_found_by_how_they_start() {
        let found: Vec<_> = ZH.starting_with(b"zhuang").map(|(key, _)| key).collect();
        assert_eq!(found[0], b"zhuang");
        assert!(found.len() > 5 && found.iter().all(|key| key.starts_with(b"zhuang")));
        assert_eq!(ZH.starting_with(b"zz").count(), 0);
        assert_eq!(ZH.starting_with(b"").count(), 21583);
        let word = HANT.find(&encoded("头发".chars()).unwrap()).next().unwrap();
        assert_eq!(decoded(word.text), "頭髮");
        assert_eq!(encoded("ok".chars()), None);
    }
}
