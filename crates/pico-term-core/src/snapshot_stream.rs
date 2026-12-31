//! Takes the `GHOSTSNP` snapshot that comes before the output in `rex.data.terminal.v1`.
//!
//! All that comes before its `READY` record goes to PSRAM, and is made to fit our screen there (see
//! [`crate::snapshot_fit`]). So the terminal is there as soon as that record is, and can be decoded
//! again later ([`SnapshotAssembler::decode_again`]). The history between `READY` and `FINISH` is
//! dropped as it comes.

use core::ops::Range;

use pico_term_vt::{Terminal, VtError};

use crate::psram::{PARKED_PSRAM_AREA, PsramStore};
use crate::snapshot_fit::{FITTED_LEN, TAG_FINISH, TAG_READY, crc32c_update, fit, u16_at, u32_at};

pub(crate) const ENVELOPE: &[u8; RECORD_HEADER_LEN] = b"GHOSTSNP\x01\x00";
pub(crate) const RECORD_HEADER_LEN: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotError {
    Damaged,
    TooLarge,
    Vt(VtError),
}

/// What [`SnapshotAssembler::push`] got to.
pub enum SnapshotEvent<'a> {
    /// The screen can be shown. The output goes on from there with `tail`, but not while the history is
    /// still pending, until [`Self::Finished`].
    Ready { terminal: Terminal, tail: &'a [u8], history_pending: bool },
    /// The history is over, and the output goes on with `tail`.
    Finished { tail: &'a [u8] },
}

enum Phase {
    /// What came is in the PSRAM, up to this address.
    Screen { end: usize },
    /// The snapshot that fits is in the PSRAM, up to this address.
    History { fitted_end: usize },
}

enum Step {
    Ready,
    Finished,
}

pub struct SnapshotAssembler {
    /// Of our screen.
    size: (u16, u16),
    /// For what comes.
    area: Range<usize>,
    /// For what fits.
    fitted: Range<usize>,
    phase: Phase,
    /// The header of the record that is arriving, of which the first one is the envelope.
    header: [u8; RECORD_HEADER_LEN],
    header_len: usize,
    /// What is still to come of its payload.
    left: usize,
    crc: u32,
    total_bytes: usize,
}

impl SnapshotAssembler {
    /// `area` is the part of the PSRAM to use.
    #[must_use]
    pub fn new(size: (u16, u16), area: Range<usize>) -> Self {
        let middle = area.end - FITTED_LEN;
        Self {
            size,
            phase: Phase::Screen { end: area.start },
            fitted: middle..area.end,
            area: area.start..middle,
            header: [0; RECORD_HEADER_LEN],
            header_len: 0,
            left: 0,
            crc: 0,
            total_bytes: 0,
        }
    }

    /// How much of the snapshot came so far.
    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// The terminal as it was in [`SnapshotEvent::Ready`], for a caller that did not keep it. Works
    /// after [`SnapshotEvent::Finished`] too.
    ///
    /// # Errors
    /// If it was not there yet, or the PSRAM fails.
    pub fn decode_again<P: PsramStore>(&self, psram: &mut P) -> Result<Terminal, SnapshotError> {
        let Phase::History { fitted_end } = self.phase else {
            return Err(SnapshotError::Damaged);
        };
        let mut at = self.fitted.start;
        Terminal::from_snapshot_reader(psram, PARKED_PSRAM_AREA, |psram, to| {
            let len = to.len().min(fitted_end - at);
            let is_read = psram.read(at, &mut to[..len]);
            at += len;
            is_read.then_some(len)
        })
        .map_err(SnapshotError::Vt)
    }

    /// Takes the next part of the output.
    ///
    /// # Errors
    /// If the snapshot is damaged or too large, or the PSRAM fails.
    pub fn push<'a, P: PsramStore>(
        &mut self,
        psram: &mut P,
        mut chunk: &'a [u8],
    ) -> Result<Option<SnapshotEvent<'a>>, SnapshotError> {
        Ok(match self.advance(psram, &mut chunk)? {
            Some(Step::Ready) => {
                let terminal = self.decode_again(psram)?;
                let history_pending = self.advance(psram, &mut chunk)?.is_none();
                Some(SnapshotEvent::Ready { terminal, tail: chunk, history_pending })
            }
            Some(Step::Finished) => Some(SnapshotEvent::Finished { tail: chunk }),
            None => None,
        })
    }

    /// Takes from `chunk` what belongs to the snapshot, up to the end of a [`Step`].
    fn advance<P: PsramStore>(
        &mut self,
        psram: &mut P,
        chunk: &mut &[u8],
    ) -> Result<Option<Step>, SnapshotError> {
        loop {
            if self.header_len < RECORD_HEADER_LEN {
                let part = self.take(chunk, RECORD_HEADER_LEN - self.header_len);
                self.header[self.header_len..self.header_len + part.len()].copy_from_slice(part);
                self.header_len += part.len();
                if self.header_len < RECORD_HEADER_LEN {
                    return Ok(None);
                }
                let header = self.header;
                self.store(psram, &header)?;
                let is_first = self.total_bytes == RECORD_HEADER_LEN;
                if is_first {
                    if header != *ENVELOPE {
                        return Err(SnapshotError::Damaged);
                    }
                    self.header_len = 0;
                    continue;
                }
                self.left = u32_at(&header, 2) as usize;
                self.crc = crc32c_update(!0, &header[..6]);
            }

            let part = self.take(chunk, self.left);
            self.left -= part.len();
            self.store(psram, part)?;
            if self.left > 0 {
                return Ok(None);
            }
            self.header_len = 0;
            let tag = u16_at(&self.header, 0);
            if let Phase::Screen { end } = self.phase {
                if !self.crc != u32_at(&self.header, 6) || tag == TAG_FINISH {
                    return Err(SnapshotError::Damaged);
                }
                if tag == TAG_READY {
                    let from = self.area.start..end;
                    let fitted_end = fit(psram, from, self.fitted.clone(), self.size)?;
                    self.phase = Phase::History { fitted_end };
                    return Ok(Some(Step::Ready));
                }
            } else if tag == TAG_FINISH {
                return Ok(Some(Step::Finished));
            }
        }
    }

    /// Takes up to `len` bytes from the start of `chunk`.
    fn take<'a>(&mut self, chunk: &mut &'a [u8], len: usize) -> &'a [u8] {
        let (part, rest) = chunk.split_at(len.min(chunk.len()));
        *chunk = rest;
        self.total_bytes += part.len();
        part
    }

    /// Keeps a part of a record, unless that is of the history.
    fn store<P: PsramStore>(&mut self, psram: &mut P, part: &[u8]) -> Result<(), SnapshotError> {
        if let Phase::Screen { end } = &mut self.phase {
            if part.len() > self.area.end - *end || !psram.write(*end, part) {
                return Err(SnapshotError::TooLarge);
            }
            *end += part.len();
            self.crc = crc32c_update(self.crc, part);
        }
        Ok(())
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::psram::{PICOCALC_PSRAM_BYTES, SNAPSHOT_PSRAM_AREA};
    use crate::rex_output::tests::inflater;
    use crate::selftest::{Board, BoardPsram};
    use crate::snapshot_fit::{TAG_PAGE, TAG_SCREEN, TAG_TERMINAL};
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::fmt::Write;
    use pico_term_vt::{Test, test_list};

    pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
        oversized_active_page_restores_the_same_screen,
        marks_of_a_whole_screen_stay,
        damaged_oversized_page_is_rejected,
        impossible_sizes_are_refused,
        huge_history_is_dropped,
        screens_of_other_sizes_are_cut,
        unfinished_sequences_go_on,
    ];

    /// `write_lines` to a terminal of a computer, whose pages hold more rows than the board's. Packed,
    /// as there is little room for the tests.
    const PAGE_60_ROWS: &[u8] = include_bytes!("../assets/selftest/page-60-rows.snap.deflate");
    const PAGE_400_ROWS: &[u8] = include_bytes!("../assets/selftest/page-400-rows.snap.deflate");

    /// A snapshot in the PSRAM, behind what the tests use of it, as the heap has no room for it.
    struct Sample {
        psram: BoardPsram,
        len: usize,
    }

    impl Sample {
        const BASE: usize = 4 * 1024 * 1024;

        fn new(board: &Board, bytes: &[u8]) -> Self {
            let mut sample = Self { psram: board.psram(PICOCALC_PSRAM_BYTES), len: 0 };
            sample.push(bytes);
            sample
        }

        fn unpack(board: &Board, mut packed: &[u8]) -> Self {
            let mut sample = Self::new(board, b"");
            let mut inflater = inflater();
            while !inflater.is_done() {
                let (read, made) = inflater.inflate(packed).unwrap();
                packed = &packed[read..];
                inflater.with_output(made, |output| sample.push(output));
            }
            sample
        }

        fn push(&mut self, bytes: &[u8]) {
            assert!(self.psram.write(Self::BASE + self.len, bytes));
            self.len += bytes.len();
        }

        fn chunks(&self, len: usize) -> impl Iterator<Item = Vec<u8>> {
            let mut psram = self.psram.clone();
            (0..self.len).step_by(len).map(move |at| {
                let mut chunk = alloc::vec![0; len.min(self.len - at)];
                assert!(psram.read(Self::BASE + at, &mut chunk));
                chunk
            })
        }
    }

    /// What a user sees: text and colors of each cell.
    fn assert_same_screen(a: &Terminal, b: &Terminal, case: &str) {
        let (a, b) = (a.screen(), b.screen());
        assert_eq!(a.dims(), b.dims());
        for y in 0..a.dims().1 {
            let (mut a, mut b) = (a.row(y).unwrap(), b.row(y).unwrap());
            for x in 0.. {
                let cell = a.next_cell();
                assert_eq!(cell, b.next_cell(), "{case}: row {y}, column {x}");
                if cell.is_none() {
                    break;
                }
            }
        }
    }

    /// The columns of the accents of "e\u{301}", which the screen does not show: in the encoded
    /// grapheme entries (row in the page, column, codepoint count, codepoint).
    fn accents(term: &Terminal) -> Vec<u16> {
        term.encode_snapshot(64 * 1024)
            .unwrap()
            .windows(10)
            .filter(|w| w[4..] == [1, 0, 0x01, 0x03, 0, 0])
            .map(|w| u16::from_le_bytes([w[2], w[3]]))
            .collect()
    }

    fn write_lines(rows: usize, unique_styles: bool) -> Terminal {
        let mut term = Terminal::new(80, 39).unwrap();
        term.set_scrollback_limit(0).unwrap();
        for i in 0..rows {
            let mut line = String::new();
            for col in 0..12 {
                let k = if unique_styles { i * 12 + col } else { col };
                write!(line, "\x1b[38;2;{};{};90m测{col:02}", k % 256, k / 256 % 256).unwrap();
            }
            // Graphemes and hyperlinks take the page's other tables.
            line.push_str("\x1b[0me\u{301}👩\u{200d}💻");
            write!(line, "\x1b]8;;http://x/{i}\x1b\\L\x1b]8;id=a{i};http://y\x1b\\M\x1b]8;;\x1b\\")
                .unwrap();
            line.push_str("\r\n");
            term.vt_write(line.as_bytes());
        }
        term.vt_write(b"$ ");
        term
    }

    /// What comes of a snapshot in chunks of this length, with some output behind it: the terminal, and
    /// the output.
    fn restore(
        psram: &mut BoardPsram,
        assembler: &mut SnapshotAssembler,
        chunks: impl Iterator<Item = Vec<u8>>,
    ) -> Result<(Terminal, Vec<u8>), SnapshotError> {
        let mut term = None;
        for chunk in chunks {
            match assembler.push(psram, &chunk)? {
                Some(SnapshotEvent::Ready { terminal, tail, history_pending }) => {
                    if !history_pending {
                        return Ok((terminal, tail.to_vec()));
                    }
                    term = Some(terminal);
                }
                Some(SnapshotEvent::Finished { tail }) => {
                    return Ok((term.unwrap(), tail.to_vec()));
                }
                None => {}
            }
        }
        panic!("the snapshot has no end");
    }

    /// For a screen of 80×39.
    fn small_font() -> SnapshotAssembler {
        SnapshotAssembler::new((80, 39), SNAPSHOT_PSRAM_AREA)
    }

    fn oversized_active_page_restores_the_same_screen(board: &Board) {
        for (rows, unique_styles) in [(20, true), (60, false), (400, true)] {
            let snapshot = match rows {
                20 => {
                    Sample::new(board, &write_lines(20, true).encode_snapshot(64 * 1024).unwrap())
                }
                60 => Sample::unpack(board, PAGE_60_ROWS),
                _ => Sample::unpack(board, PAGE_400_ROWS),
            };
            let expected = write_lines(rows, unique_styles);
            for chunk_len in [137, 1000, 4096] {
                let mut psram = board.psram(4 * 1024 * 1024);
                let mut asm = small_font();
                let chunks = snapshot.chunks(chunk_len).chain([b"live".to_vec()]);
                let (term, tail) = restore(&mut psram, &mut asm, chunks).unwrap();
                let case = format!("{rows} rows in chunks of {chunk_len}");
                assert_same_screen(&term, &expected, &case);
                assert!(b"live".starts_with(&tail), "{tail:?}");
                assert_eq!(asm.total_bytes(), snapshot.len);
                drop(term);
                let term = asm.decode_again(&mut psram).unwrap();
                assert_same_screen(&term, &expected, &case);
                // A page has room for 16 of the two in each line.
                let accents = accents(&term);
                assert!(accents.len() >= rows.min(38) / 2, "{case}: {accents:?}");
                assert!(accents.iter().all(|&x| x == 48), "{case}: {accents:?}");
            }
        }
    }

    /// A server keeps all of them, and a page of ours has room for few.
    fn marks_of_a_whole_screen_stay(board: &Board) {
        const MARKED: u16 = 38;
        let mut server = Terminal::new(80, 39).unwrap();
        server.set_scrollback_limit(0).unwrap();
        server.vt_write(&[&b"\r\n"[..], &[b'e'; MARKED as usize], b"n"].concat().repeat(39));
        let plain = server.encode_snapshot(64 * 1024).unwrap();
        let mut snapshot = ENVELOPE.to_vec();
        let mut at = ENVELOPE.len();
        while at < plain.len() {
            let len = RECORD_HEADER_LEN + u32_at(&plain, at + 2) as usize;
            let mut record = plain[at..at + len].to_vec();
            at += len;
            if u16_at(&record, 0) == TAG_PAGE {
                // The marks are the last part. There were none.
                let rows = u16_at(&record, RECORD_HEADER_LEN + 2);
                assert_eq!(record.split_off(len - 4), [0; 4]);
                record.extend((u32::from(rows) * u32::from(MARKED)).to_le_bytes());
                for (row, col) in (0..rows).flat_map(|row| (0..MARKED).map(move |col| (row, col))) {
                    record.extend([row, col, 1, 0x301, 0].iter().flat_map(|n| n.to_le_bytes()));
                }
                let len = u32::try_from(record.len() - RECORD_HEADER_LEN).unwrap();
                record[2..6].copy_from_slice(&len.to_le_bytes());
                let (header, payload) = record.split_at_mut(RECORD_HEADER_LEN);
                let crc = !crc32c_update(crc32c_update(!0, &header[..6]), payload);
                header[6..].copy_from_slice(&crc.to_le_bytes());
            }
            snapshot.extend(record);
        }
        let mut psram = board.psram(4 * 1024 * 1024);
        let chunks = snapshot.chunks(4096).map(<[u8]>::to_vec);
        let (term, _) = restore(&mut psram, &mut small_font(), chunks).unwrap();
        let screen = term.screen();
        for y in 0..39 {
            let mut row = screen.row(y).unwrap();
            let text: String =
                core::iter::from_fn(|| row.next_cell()).map(|cell| cell.ch).collect();
            assert_eq!(text.trim_end(), format!("{}n", "é".repeat(MARKED.into())), "row {y}");
        }
    }

    /// Another client may give the terminal its own size.
    fn screens_of_other_sizes_are_cut(board: &Board) {
        for (cols, rows, lines) in [(100, 50, 70), (100, 50, 20), (40, 12, 30), (80, 39, 100)] {
            let mut server = Terminal::new(cols, rows).unwrap();
            server.set_scrollback_limit(0).unwrap();
            for i in 0..lines {
                let color = 16 + i % 200;
                let line = format!("\x1b[38;5;{color}mline {i}\x1b[0m\x1b[79G|中\r\n");
                server.vt_write(line.as_bytes());
            }
            server.vt_write(b"\x1b7$ ");
            let snapshot = server.encode_snapshot(128 * 1024).unwrap();
            let mut psram = board.psram(4 * 1024 * 1024);
            let chunks = snapshot.chunks(1000).map(<[u8]>::to_vec);
            let (mut term, _) = restore(&mut psram, &mut small_font(), chunks).unwrap();

            let case = format!("{cols}x{rows} with {lines} lines");
            assert_eq!(term.screen().dims(), (80, 39), "{case}");
            let theirs = server.screen().cursor();
            let top = (theirs.y + 1).saturating_sub(39);
            let cursor = term.screen().cursor();
            assert_eq!((cursor.x, cursor.y), (2, theirs.y - top), "{case}");
            for y in 0..39.min(rows) {
                let (ours, theirs) = (term.screen(), server.screen());
                let (mut a, mut b) = (ours.row(y).unwrap(), theirs.row(y + top).unwrap());
                for x in 0..80.min(cols) {
                    let (a, b) = (a.next_cell().unwrap(), b.next_cell().unwrap());
                    // Half of a wide character is not worth showing.
                    if x < 79 || cols == 80 {
                        assert_eq!(a, b, "{case}: row {y}, column {x}");
                    } else {
                        assert_eq!((a.ch, a.width), (' ', 1), "{case}: row {y}");
                    }
                }
            }
            // The whole screen scrolls.
            term.vt_write(&b"\r\nlive".repeat(39));
            assert_eq!(term.screen().row(0).unwrap().next_cell().unwrap().ch, 'l', "{case}");
        }
    }

    fn damaged_oversized_page_is_rejected(board: &Board) {
        let mut psram = board.psram(4 * 1024 * 1024);
        let snapshot = Sample::unpack(board, PAGE_400_ROWS);
        let middle = snapshot.len / 2 / 4096;
        let chunks = snapshot.chunks(4096).enumerate().map(|(i, mut chunk)| {
            chunk[0] ^= u8::from(i == middle);
            chunk
        });
        let result = restore(&mut psram, &mut small_font(), chunks);
        assert_eq!(result.err(), Some(SnapshotError::Damaged));
    }

    /// Changes the payload of the first record with this tag, and its checksum.
    fn change_record(snapshot: &mut [u8], tag: u16, change: impl FnOnce(&mut [u8])) {
        let mut at = ENVELOPE.len();
        while u16_at(snapshot, at) != tag {
            at += RECORD_HEADER_LEN + u32_at(snapshot, at + 2) as usize;
        }
        let (header, payload) = snapshot[at..].split_at_mut(RECORD_HEADER_LEN);
        let payload = &mut payload[..u32_at(header, 2) as usize];
        change(payload);
        let crc = !crc32c_update(crc32c_update(!0, &header[..6]), payload);
        header[6..].copy_from_slice(&crc.to_le_bytes());
    }

    /// Whoever sends a snapshot makes its checksums, too.
    fn impossible_sizes_are_refused(board: &Board) {
        let small = write_lines(20, false).encode_snapshot(64 * 1024).unwrap();
        for tag in [TAG_TERMINAL, TAG_SCREEN, TAG_PAGE] {
            for value in [0, 0xFF] {
                let mut snapshot = small.clone();
                change_record(&mut snapshot, tag, |payload| payload[..4].fill(value));
                let mut psram = board.psram(4 * 1024 * 1024);
                let chunks = snapshot.chunks(4096).map(<[u8]>::to_vec);
                let result = restore(&mut psram, &mut small_font(), chunks);
                // A page may have no rows.
                let is_empty = value == 0 && tag == TAG_PAGE;
                match result {
                    Ok(_) if is_empty => {}
                    Err(SnapshotError::Damaged) => {}
                    other => panic!("record {tag} of {value}: {:?}", other.err()),
                }
            }
        }
        // No room for it.
        let mut psram = board.psram(SNAPSHOT_PSRAM_AREA.start + 1000);
        let chunks = small.chunks(4096).map(<[u8]>::to_vec);
        let result = restore(&mut psram, &mut small_font(), chunks);
        assert_eq!(result.err(), Some(SnapshotError::TooLarge));
    }

    /// The server may be in the middle of a sequence, and of a long one.
    fn unfinished_sequences_go_on(board: &Board) {
        let snapshot = write_lines(20, false).encode_snapshot(64 * 1024).unwrap();
        let mut at = ENVELOPE.len();
        while u16_at(&snapshot, at) != TAG_READY {
            at += RECORD_HEADER_LEN + u32_at(&snapshot, at + 2) as usize;
        }
        let long = [&b"\x1b]52;c;"[..], &[b'x'; 5000]].concat();
        for (start, end) in [(&b"\x1b[38;2;1"[..], &b";2;3mlive"[..]), (&long, b"xx\x07live")] {
            let mut record = [0; RECORD_HEADER_LEN];
            record[0] = 7;
            record[2..6].copy_from_slice(&u32::try_from(start.len()).unwrap().to_le_bytes());
            let crc = !crc32c_update(crc32c_update(!0, &record[..6]), start);
            record[6..].copy_from_slice(&crc.to_le_bytes());
            // It takes the place of an empty one.
            assert_eq!(u16_at(&snapshot, at - RECORD_HEADER_LEN), 7);
            let before = &snapshot[..at - RECORD_HEADER_LEN];
            let all = [before, &record, start, &snapshot[at..]].concat();
            let mut psram = board.psram(4 * 1024 * 1024);
            let chunks = all.chunks(1000).map(<[u8]>::to_vec);
            let (mut term, _) = restore(&mut psram, &mut small_font(), chunks).unwrap();
            term.vt_write(end);
            let screen = term.screen();
            let mut row = screen.row(20).unwrap();
            let text: String =
                core::iter::from_fn(|| row.next_cell()).map(|cell| cell.ch).collect();
            assert!(text.starts_with("$ live "), "{text:?}");
        }
    }

    fn huge_history_is_dropped(board: &Board) {
        let snapshot = write_lines(20, false).encode_snapshot(64 * 1024).unwrap();
        let (start, finish) = snapshot.split_at(snapshot.len() - RECORD_HEADER_LEN);
        assert_eq!(u16_at(finish, 0), TAG_FINISH);
        let mut record = [0; RECORD_HEADER_LEN];
        record[0] = 3;
        record[2..6].copy_from_slice(&(256 * 1024_u32).to_le_bytes());
        let mut stream = start
            .iter()
            .copied()
            .chain(record)
            .chain(core::iter::repeat_n(0xAA, 256 * 1024))
            .chain(finish.iter().copied())
            .chain(*b"LIVE_VT_TAIL");
        let chunks = core::iter::from_fn(|| {
            let chunk: Vec<u8> = stream.by_ref().take(137).collect();
            (!chunk.is_empty()).then_some(chunk)
        });
        let mut psram = board.psram(4 * 1024 * 1024);
        let mut asm = small_font();
        let (_, tail) = restore(&mut psram, &mut asm, chunks).unwrap();
        assert!(b"LIVE_VT_TAIL".starts_with(&tail), "{tail:?}");
        assert_eq!(asm.total_bytes(), snapshot.len() + RECORD_HEADER_LEN + 256 * 1024);
    }
}
