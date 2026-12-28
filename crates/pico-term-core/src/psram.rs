//! Abstraction over PicoCalc's 8 MB PIO/SPI PSRAM (APS6404L) for caching
//! large `GHOSTSNP` records, scrollback text, and dictionary pages outside the
//! RP2350's 520 KB on-chip SRAM.

use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

pub const PICOCALC_PSRAM_BYTES: usize = 8 * 1024 * 1024;

const KIB: usize = 1024;
/// Layout of the PSRAM: live output that arrives while an RPC is pending, for the
/// [`crate::app::PlatformHal`]'s queue.
pub const LIVE_DATA_PSRAM_AREA: Range<usize> = 0..512 * KIB;
/// Messages from the servers, see [`crate::inbox`].
pub const MESSAGES_PSRAM_AREA: Range<usize> = 512 * KIB..1024 * KIB;
/// The screen of the terminal that is not visible.
pub const PARKED_PSRAM_AREA: Range<usize> = 1024 * KIB..1280 * KIB;
/// The snapshot of a Rex pane's screen while the pane opens. While no pane is open, the terminals that
/// herdr-core lists, until they are in their places.
pub const SNAPSHOT_PSRAM_AREA: Range<usize> = 1280 * KIB..3072 * KIB;
/// The history of a Rex pane, as text: see [`crate::scrollback::PsramScrollback`].
pub const SCROLLBACK_PSRAM_AREA: Range<usize> = 3072 * KIB..4096 * KIB;
/// What scrolled out of a herdr-core pane, which needs neither of the two before.
pub const HISTORY_PSRAM_AREA: Range<usize> = SNAPSHOT_PSRAM_AREA.start..SCROLLBACK_PSRAM_AREA.end;
// The other 4 MiB are for `crate::ime::PsramCachedDict`, the Rime dictionary from the SD card.

pub use pico_term_vt::PsramStore;

/// Byte queue in a range of PSRAM.
pub struct PsramQueue {
    area: Range<usize>,
    head: usize,
    len: usize,
}

impl PsramQueue {
    #[must_use]
    pub fn new(area: Range<usize>) -> Self {
        Self { area, head: 0, len: 0 }
    }

    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    /// Bytes that still fit (none if `psram` does not reach that far).
    pub fn free<P: PsramStore>(&self, psram: &P) -> usize {
        if self.area.end > psram.capacity() {
            return 0;
        }
        self.area.len() - self.len
    }

    /// Appends all of `bytes`, or nothing if they do not fit.
    pub fn push<P: PsramStore>(&mut self, psram: &mut P, bytes: &[u8]) -> bool {
        if bytes.len() > self.free(psram) {
            return false;
        }
        let at = (self.head + self.len) % self.area.len();
        let (first, wrapped) = bytes.split_at(bytes.len().min(self.area.len() - at));
        self.len += bytes.len();
        psram.write(self.area.start + at, first) && psram.write(self.area.start, wrapped)
    }

    /// Takes up to `max` of the oldest bytes. Returns `None` if the queue is empty.
    pub fn pop<P: PsramStore>(&mut self, psram: &mut P, max: usize) -> Option<Vec<u8>> {
        let n = max.min(self.len).min(self.area.len() - self.head);
        if n == 0 {
            return None;
        }
        let mut out = vec![0u8; n];
        psram.read(self.area.start + self.head, &mut out);
        self.head = (self.head + n) % self.area.len();
        self.len -= n;
        Some(out)
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::selftest::Board;
    use pico_term_vt::num::to_u8;
    use pico_term_vt::{Test, test_list};

    pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
        queue_returns_bytes_in_order_across_the_end_of_its_area,
        queue_without_psram_accepts_nothing,
        bytes_of_any_length_come_back,
    ];

    fn queue_returns_bytes_in_order_across_the_end_of_its_area(board: &Board) {
        let mut psram = board.psram(300);
        psram.write(0, &[0xEE; 300]);
        let mut queue = PsramQueue::new(100..200);
        let (mut next_in, mut next_out) = (0u8, 0u8);
        for round in 0..200 {
            let bytes: Vec<u8> = (0..round % 41).map(|i| next_in.wrapping_add(i)).collect();
            if queue.push(&mut psram, &bytes) {
                next_in = next_in.wrapping_add(to_u8(bytes.len()));
            } else {
                assert!(bytes.len() > queue.free(&psram));
            }
            for b in queue.pop(&mut psram, 17).into_iter().flatten() {
                assert_eq!(b, next_out);
                next_out = next_out.wrapping_add(1);
            }
        }
        while let Some(rest) = queue.pop(&mut psram, 17) {
            for b in rest {
                assert_eq!(b, next_out);
                next_out = next_out.wrapping_add(1);
            }
        }
        assert_eq!(next_in, next_out);
        let mut outside = [0u8; 200];
        psram.read(0, &mut outside[..100]);
        psram.read(200, &mut outside[100..]);
        assert_eq!(outside, [0xEE; 200]);
    }

    /// The driver splits them into transfers in more than one way.
    fn bytes_of_any_length_come_back(board: &Board) {
        const ROOM: usize = 90;
        let mut psram = board.psram(ROOM);
        let bytes: Vec<u8> = (0..70u8).map(|i| i.wrapping_mul(167) ^ 0x5A).collect();
        for len in 0..=bytes.len() {
            for at in 4..9 {
                assert!(psram.write(0, &[0xEE; ROOM]));
                assert!(psram.write(at, &bytes[..len]));
                let mut expected = [0xEE; ROOM];
                expected[at..at + len].copy_from_slice(&bytes[..len]);
                let mut all = [0; ROOM];
                assert!(psram.read(0, &mut all));
                assert_eq!(all, expected, "{len} bytes at {at}");
                let mut part = vec![0; len];
                assert!(psram.read(at, &mut part));
                assert_eq!(part, &bytes[..len], "{len} bytes at {at}");
            }
        }
    }

    fn queue_without_psram_accepts_nothing(board: &Board) {
        let mut psram = board.psram(0);
        let mut queue = PsramQueue::new(100..200);
        assert_eq!(queue.free(&psram), 0);
        assert!(!queue.push(&mut psram, b"x"));
        assert!(queue.pop(&mut psram, 10).is_none());
    }
}
