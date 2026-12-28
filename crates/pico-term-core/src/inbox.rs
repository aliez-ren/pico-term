//! Messages from servers, which are put together in the PSRAM: some are longer than what is free of
//! the memory. [`Reader`] reads them there.

use core::cell::Cell;
use core::ops::Range;

use crate::json::Reader;
use crate::psram::{MESSAGES_PSRAM_AREA, PsramStore};

/// The longest message.
pub const MAX_MESSAGE: usize = 96 * 1024;
/// The longest line of the events of herdr-core. If one is longer, the list is read again.
pub const MAX_LINE: usize = 8 * 1024;

/// Servers that can be connected at once.
pub const SERVERS: usize = 8;

/// One for each server, and the one that the app reads.
const MESSAGES: usize = SERVERS + 1;
const SIZE: usize = MESSAGES * MAX_MESSAGE + SERVERS * MAX_LINE;
const _: () = assert!(MESSAGES_PSRAM_AREA.start + SIZE <= MESSAGES_PSRAM_AREA.end);

/// Where the next message of a server goes.
pub struct Inbox<P> {
    psram: P,
    start: usize,
    size: usize,
    /// How much of the message there is.
    len: usize,
    is_lost: bool,
}

impl<P: PsramStore> Inbox<P> {
    /// For the messages of a server.
    pub fn new(psram: P, server: usize) -> Self {
        let start = MESSAGES_PSRAM_AREA.start + server * MAX_MESSAGE;
        Self { psram, start, size: MAX_MESSAGE, len: 0, is_lost: false }
    }

    /// For the lines of its events.
    pub fn for_lines(psram: P, server: usize) -> Self {
        let start = MESSAGES_PSRAM_AREA.start + MESSAGES * MAX_MESSAGE + server * MAX_LINE;
        Self { psram, start, size: MAX_LINE, len: 0, is_lost: false }
    }

    /// Whether there is a PSRAM for it.
    pub fn is_there(&self) -> bool {
        self.psram.capacity() >= MESSAGES_PSRAM_AREA.end
    }

    /// Drops what there is of a message.
    pub const fn clear(&mut self) {
        (self.len, self.is_lost) = (0, false);
    }

    /// Adds the next bytes of the message.
    pub fn push(&mut self, bytes: &[u8]) {
        self.is_lost |=
            bytes.len() > self.size - self.len || !self.psram.write(self.start + self.len, bytes);
        if !self.is_lost {
            self.len += bytes.len();
        }
    }

    /// Ends the message. Returns where it is until the next one begins, or `None` if it was too long.
    pub fn finish(&mut self) -> Option<Range<usize>> {
        let message = (!self.is_lost).then_some(self.start..self.start + self.len);
        self.clear();
        message
    }

    pub fn read(&mut self, message: Range<usize>) -> Reader<'_> {
        Reader::new(&mut self.psram, message)
    }

    /// Leaves the last message to the app, and goes on where the one is that the app had before.
    pub const fn hand_over(&mut self, spare: &Spare) {
        self.start = spare.0.replace(self.start);
    }
}

/// Where the message is that the app reads, or read last.
pub struct Spare(Cell<usize>);

impl Spare {
    #[must_use]
    pub const fn new() -> Self {
        Self(Cell::new(MESSAGES_PSRAM_AREA.start + SERVERS * MAX_MESSAGE))
    }
}

impl Default for Spare {
    fn default() -> Self {
        Self::new()
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::format;
    use alloc::string::ToString;

    use super::*;
    use crate::json::Json;
    use crate::selftest::Board;
    use pico_term_vt::{Test, test_list};

    pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
        the_app_keeps_its_message_while_others_arrive,
        messages_too_long_to_keep_are_skipped,
        without_a_psram_nothing_is_kept,
    ];

    fn the_app_keeps_its_message_while_others_arrive(board: &Board) {
        let psram = board.psram(MESSAGES_PSRAM_AREA.end);
        let spare = Spare::new();
        let mut inboxes = [0, 1, 2, 3].map(|server| Inbox::new(psram.clone(), server));
        let mut lines = [0, 1, 2, 3].map(|server| Inbox::for_lines(psram.clone(), server));
        let long = "x".repeat(MAX_LINE - 2);
        let mut app: Option<(Range<usize>, usize)> = None;
        for round in 0..40 {
            // All get something, in parts, and the app one of those.
            for part in ["\"", &long, "\""] {
                inboxes.iter_mut().chain(&mut lines).for_each(|inbox| inbox.push(part.as_bytes()));
            }
            for inbox in inboxes.iter_mut().chain(&mut lines) {
                let line = inbox.finish().unwrap();
                assert!(inbox.read(line).json().as_str().unwrap() == *long);
            }
            if let Some((message, round)) = &app {
                let mut psram = psram.clone();
                let reader = Reader::new(&mut psram, message.clone());
                assert_eq!(reader.json().as_u64(), Some(*round as u64));
            }
            let server = round * 7 % 3;
            inboxes[server].push(round.to_string().as_bytes());
            app = inboxes[server].finish().map(|message| (message, round));
            inboxes[server].hand_over(&spare);
        }
    }

    fn messages_too_long_to_keep_are_skipped(board: &Board) {
        let mut inbox = Inbox::for_lines(board.psram(MESSAGES_PSRAM_AREA.end), 0);
        for (len, fits) in [(MAX_LINE, true), (MAX_LINE + 1, false), (0, true)] {
            for piece in alloc::vec![b' '; len].chunks(1000) {
                inbox.push(piece);
            }
            let message = inbox.finish();
            assert_eq!(message.map(|message| message.len()), fits.then_some(len), "{len}");
        }
        inbox.push(b"{\"half");
        inbox.clear();
        inbox.push(format!("{:>300}", "[1]").as_bytes());
        let message = inbox.finish().unwrap();
        assert_eq!(inbox.read(message).json(), Json::parse(b"[1]").unwrap());
    }

    fn without_a_psram_nothing_is_kept(board: &Board) {
        let mut inbox = Inbox::new(board.psram(0), 0);
        assert!(!inbox.is_there());
        inbox.push(b"1");
        assert_eq!(inbox.finish(), None);
    }
}
