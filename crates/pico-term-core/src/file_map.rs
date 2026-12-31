//! Where the parts of a file are on a card.
//!
//! The file system only says for each cluster which one follows. So to read in the middle of a file, all
//! before it have to be looked up, which takes far longer than to read. Mostly they follow each other on the
//! card, too, and a few numbers tell where all of them are.

use heapless::Vec;

/// What is known of a file so far.
pub struct FileMap {
    /// For each piece that is in one place: its first cluster, counted in the file and on the card.
    pieces: Vec<(u32, u32), 8>,
    /// Clusters in all pieces.
    len: u32,
    /// The one behind them that was looked up last, in the same way, or the first one of the file.
    last: (u32, u32),
}

impl FileMap {
    /// `first` is the first cluster.
    #[must_use]
    pub fn new(first: u32) -> Self {
        let mut pieces = Vec::new();
        let _ = pieces.push((0, first));
        Self { pieces, len: 1, last: (0, first) }
    }

    /// Where the `nth` cluster of the file is. `next` tells which one follows, if there is one.
    ///
    /// The rest of a file in more pieces than there is room for is looked up again to go back in it.
    pub fn cluster(&mut self, nth: u32, mut next: impl FnMut(u32) -> Option<u32>) -> Option<u32> {
        let mut at = nth.min(self.len - 1);
        let piece = self.pieces.iter().rev().find(|(start, _)| *start <= at);
        let mut cluster = piece.map(|(start, cluster)| cluster + (at - start))?;
        if (at..=nth).contains(&self.last.0) {
            (at, cluster) = self.last;
        }
        while at < nth {
            let following = next(cluster)?;
            at += 1;
            let is_known = self.len == at
                && (following == cluster + 1 || self.pieces.push((at, following)).is_ok());
            self.len += u32::from(is_known);
            cluster = following;
            self.last = (at, cluster);
        }
        Some(cluster)
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::vec::Vec;

    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![clusters_are_looked_up_once];

    fn clusters_are_looked_up_once() {
        // In as many pieces, of 50 clusters each, the later ones first.
        for count in [1, 2, 8, 9, 20] {
            let file: Vec<u32> = (0..count)
                .rev()
                .flat_map(|piece| (0..50).map(move |n| 2 + piece * 60 + n))
                .collect();
            let len = u32::try_from(file.len()).unwrap();
            let mut map = FileMap::new(file[0]);
            let mut looked_up = 0;
            let mut find = |nth: u32| {
                let before = looked_up;
                let found = map.cluster(nth, |cluster| {
                    looked_up += 1;
                    let at = file.iter().position(|other| *other == cluster).unwrap();
                    file.get(at + 1).copied()
                });
                assert_eq!(found, file.get(nth as usize).copied(), "{nth} of {count} pieces");
                looked_up - before
            };
            assert_eq!(find(0), 0);
            assert_eq!(find(20), 20);
            assert_eq!(find(len - 1), len - 21);
            // The first eight pieces are known. Behind them, it is as in the file system.
            let known = len.min(8 * 50);
            for nth in (0..len).rev().skip(1) {
                assert_eq!(find(nth), (nth + 1).saturating_sub(known), "{nth} of {count} pieces");
            }
            for nth in 0..len {
                assert_eq!(find(nth), u32::from(nth > known), "{nth} of {count} pieces");
            }
            // Behind the end.
            find(len);
            assert_eq!(find(len - 1), 0);
        }
    }
}
