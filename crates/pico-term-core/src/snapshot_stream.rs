//! Streaming `GHOSTSNP\x01\x00` snapshot boundary detector for `rex.data.terminal.v1`.
//!
//! When `max_history_pages == Some(0)` (viewport-only mode, used on
//! RP2350), decodes `pico_term_vt::Terminal` as soon as the `READY` record (`tag == 5`)
//! arrives, immediately frees the prefix buffer, and streams/skips all subsequent
//! scrollback history records until `FINISH` (`tag == 6`) with zero heap allocation—
//! allowing arbitrarily large server scrollback histories to open cleanly on 520 KiB SRAM.
//! Large PAGE records before `READY` go through PSRAM (see [`crate::page_trim`]). The rest follows
//! them there, so that the terminal can be decoded again ([`SnapshotAssembler::decode_again`]).

use alloc::vec::Vec;
use pico_term_vt::{Terminal, VtError};

use crate::page_trim::PageSpill;
use crate::psram::{PARKED_PSRAM_AREA, PsramStore};

pub(crate) const ENVELOPE: &[u8; 10] = b"GHOSTSNP\x01\x00";
pub(crate) const RECORD_HEADER_LEN: usize = 10;
const TAG_TERMINAL: u16 = 1;
pub(crate) const TAG_PAGE: u16 = 3;
pub(crate) const TAG_READY: u16 = 5;
pub(crate) const TAG_FINISH: u16 = 6;

/// PAGE payloads up to this size are decoded from SRAM as they are.
const SPILL_MIN_BYTES: usize = 16 * 1024;

/// The most cells that a screen or the kept part of a page may have. With 8 bytes each, more are
/// larger than the whole heap.
const MAX_CELLS: usize = 64 * 1024;

/// Refuses what the server says is larger than anything we could show, before `libghostty-vt`
/// reckons with it.
pub(crate) fn check_size(columns: u16, rows: u16) -> Result<(), SnapshotError> {
    let is_too_large = usize::from(columns) * usize::from(rows) > MAX_CELLS;
    if is_too_large { Err(SnapshotError::TooLarge) } else { Ok(()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotError {
    InvalidEnvelope,
    TooLarge,
    Vt(VtError),
}

/// Incremental events produced by [`SnapshotAssembler::push`].
pub enum SnapshotEvent {
    /// Active viewport is decoded and ready to render immediately (`TAG_READY` arrived).
    ///
    /// When `history_pending` is `true`, trailing scrollback history records are still
    /// being streamed and discarded in-place with zero heap allocation; keep feeding
    /// `/api/data` chunks to [`SnapshotAssembler::push`] until [`SnapshotEvent::Finished`]
    /// arrives before forwarding live VT bytes to `terminal.vt_write`.
    Ready {
        terminal: Terminal,
        tail_vt: Vec<u8>,
        /// Bytes processed from `GHOSTSNP\x01\x00` up to this point.
        total_bytes: usize,
        /// `true` if `TAG_FINISH` has not arrived yet (still skipping scrollback history).
        history_pending: bool,
    },
    /// `TAG_FINISH` has now arrived; `tail_vt` holds any live VT bytes that followed
    /// immediately after `TAG_FINISH`.
    Finished { tail_vt: Vec<u8>, total_bytes: usize },
}

fn try_clone_slice(src: &[u8]) -> Result<Vec<u8>, SnapshotError> {
    if src.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    out.try_reserve_exact(src.len()).map_err(|_| SnapshotError::TooLarge)?;
    out.extend_from_slice(src);
    Ok(out)
}

/// Moves bytes from `chunk` to `buf` until `buf` holds `target` bytes. Returns whether it does.
fn fill(buf: &mut Vec<u8>, target: usize, chunk: &mut &[u8]) -> Result<bool, SnapshotError> {
    let n = target.saturating_sub(buf.len()).min(chunk.len());
    if buf.capacity() - buf.len() < n {
        // Grow in 4 KiB steps, but never past the end of the record.
        let step = n.max(4096).min(target - buf.len());
        if buf.try_reserve_exact(step).is_err() {
            buf.try_reserve_exact(n).map_err(|_| SnapshotError::Vt(VtError::OutOfMemory))?;
        }
    }
    let (now, rest) = chunk.split_at(n);
    buf.extend_from_slice(now);
    *chunk = rest;
    Ok(buf.len() >= target)
}

/// A trimmed PAGE record in PSRAM.
struct StoredPage {
    /// Where the snapshot has the record: before the byte at this offset in `buf`.
    before: usize,
    addr: usize,
    len: usize,
}

/// The records of a snapshot that are not a [`StoredPage`].
enum Rest {
    Sram(Vec<u8>),
    Psram { addr: usize, len: usize },
}

/// A snapshot up to `TAG_READY`.
struct Viewport {
    rest: Rest,
    pages: Vec<StoredPage>,
}

/// Decodes the snapshot.
fn decode_viewport<P: PsramStore>(psram: &mut P, viewport: &Viewport) -> Result<Terminal, VtError> {
    let rest_len = match &viewport.rest {
        Rest::Sram(buf) => buf.len(),
        Rest::Psram { len, .. } => *len,
    };
    let mut pages = viewport.pages.iter().peekable();
    let (mut at, mut page_at) = (0, 0);
    Terminal::from_snapshot_reader(psram, PARKED_PSRAM_AREA, |psram, dst| {
        if pages.next_if(|page| page_at == page.len).is_some() {
            page_at = 0;
        }
        match pages.peek() {
            Some(page) if at == page.before => {
                let n = dst.len().min(page.len - page_at);
                if !psram.read(page.addr + page_at, &mut dst[..n]) {
                    return None;
                }
                page_at += n;
                Some(n)
            }
            page => {
                let end = page.map_or(rest_len, |page| page.before);
                let n = dst.len().min(end - at);
                match &viewport.rest {
                    Rest::Sram(buf) => dst[..n].copy_from_slice(&buf[at..at + n]),
                    Rest::Psram { addr, .. } => {
                        if !psram.read(addr + at, &mut dst[..n]) {
                            return None;
                        }
                    }
                }
                at += n;
                Some(n)
            }
        }
    })
}

enum Phase {
    /// Accumulating records up to `TAG_READY` (if `max_history_pages == Some(0)`)
    /// or `TAG_FINISH` (otherwise).
    Buffering {
        buf: Vec<u8>,
        /// Offset in `buf` of the record being received.
        scan: usize,
        /// Set while that record goes to PSRAM instead of `buf`.
        spill: Option<PageSpill>,
        /// Records that are in PSRAM.
        pages: Vec<StoredPage>,
        /// Rows of the active area, from the TERMINAL record.
        rows: u16,
    },
    /// Viewport already decoded and handed to the caller at `TAG_READY`; skipping
    /// history records in-place with zero heap allocation until `TAG_FINISH` completes.
    SkippingToFinish {
        hdr: [u8; RECORD_HEADER_LEN],
        hdr_len: usize,
        skip_body: usize,
        finish_seen: bool,
        total_bytes: usize,
        /// What was decoded, if it is in PSRAM.
        viewport: Option<Viewport>,
    },
}

pub struct SnapshotAssembler {
    phase: Phase,
    max_bytes: usize,
    max_history_pages: Option<usize>,
    /// PSRAM address range for large PAGE records in viewport-only mode.
    spill_area: core::ops::Range<usize>,
}

impl SnapshotAssembler {
    #[must_use]
    pub fn new(
        max_bytes: usize,
        max_history_pages: Option<usize>,
        spill_area: core::ops::Range<usize>,
    ) -> Self {
        Self {
            phase: Phase::Buffering {
                buf: Vec::new(),
                scan: 0,
                spill: None,
                pages: Vec::new(),
                rows: 0,
            },
            max_bytes,
            max_history_pages,
            spill_area,
        }
    }

    /// Total snapshot bytes seen so far (useful for progress indication while skipping history).
    pub fn total_bytes(&self) -> usize {
        match &self.phase {
            Phase::Buffering { buf, spill, pages, .. } => {
                buf.len()
                    + pages.iter().map(|page| page.len).sum::<usize>()
                    + spill.as_ref().map_or(0, PageSpill::written)
            }
            Phase::SkippingToFinish { total_bytes, .. } => *total_bytes,
        }
    }

    /// Whether [`Self::decode_again`] has what it needs.
    #[must_use]
    pub fn can_decode_again(&self) -> bool {
        matches!(self.phase, Phase::SkippingToFinish { viewport: Some(_), .. })
    }

    /// The terminal as it was in [`SnapshotEvent::Ready`], for a caller that did not keep it. Works
    /// after [`SnapshotEvent::Finished`] too.
    ///
    /// # Errors
    /// If [`Self::can_decode_again`] is false, or there is not enough memory.
    pub fn decode_again<P: PsramStore>(&self, psram: &mut P) -> Result<Terminal, SnapshotError> {
        match &self.phase {
            Phase::SkippingToFinish { viewport: Some(viewport), .. } => {
                decode_viewport(psram, viewport).map_err(SnapshotError::Vt)
            }
            _ => Err(SnapshotError::InvalidEnvelope),
        }
    }

    /// Feeds the next binary chunk from `/api/data`.
    ///
    /// In viewport-only mode (`max_history_pages == Some(0)`), emits [`SnapshotEvent::Ready`]
    /// as soon as `TAG_READY` arrives (so the terminal renders in ~200ms even for multi-MB
    /// scrollback panes), followed by [`SnapshotEvent::Finished`] once `TAG_FINISH` passes.
    ///
    /// # Errors
    /// If the snapshot is damaged or too large, or there is not enough memory.
    #[expect(
        clippy::too_many_lines,
        reason = "one record after another, with what they have in common"
    )]
    pub fn push<P: PsramStore>(
        &mut self,
        psram: &mut P,
        mut chunk: &[u8],
    ) -> Result<Option<SnapshotEvent>, SnapshotError> {
        let viewport_only = self.max_history_pages == Some(0);
        let Phase::Buffering { buf, scan, spill, pages, rows } = &mut self.phase else {
            return self.skip_to_finish(chunk);
        };

        loop {
            let spill_start =
                pages.last().map_or(self.spill_area.start, |page| page.addr + page.len);
            if let Some(page) = spill {
                let n = page.push(psram, chunk)?;
                chunk = &chunk[n..];
                if !page.is_complete() {
                    return Ok(None);
                }
                if let Some(page) = spill.take() {
                    pages
                        .try_reserve_exact(1)
                        .map_err(|_| SnapshotError::Vt(VtError::OutOfMemory))?;
                    pages.push(StoredPage {
                        before: *scan,
                        addr: spill_start,
                        len: page.finish(psram, *rows)?,
                    });
                }
                continue;
            }

            if *scan == 0 {
                if !fill(buf, ENVELOPE.len(), &mut chunk)? {
                    return Ok(None);
                }
                if buf != ENVELOPE {
                    return Err(SnapshotError::InvalidEnvelope);
                }
                *scan = ENVELOPE.len();
            }

            let body = *scan + RECORD_HEADER_LEN;
            if !fill(buf, body, &mut chunk)? {
                return Ok(None);
            }
            let mut hdr = [0u8; RECORD_HEADER_LEN];
            hdr.copy_from_slice(&buf[*scan..body]);
            let tag = u16::from_le_bytes([hdr[0], hdr[1]]);
            let len = u32::from_le_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]) as usize;

            if viewport_only
                && tag == TAG_PAGE
                && len > SPILL_MIN_BYTES
                && len <= self.spill_area.end.saturating_sub(spill_start + RECORD_HEADER_LEN)
                && self.spill_area.end <= psram.capacity()
                && *rows > 0
            {
                buf.truncate(*scan);
                *spill = Some(PageSpill::new(&hdr, spill_start));
                continue;
            }

            if len > self.max_bytes.saturating_sub(body) {
                return Err(SnapshotError::TooLarge);
            }
            let end = body + len;
            if !fill(buf, end, &mut chunk)? {
                return Ok(None);
            }
            *scan = end;
            // Both begin with their columns and rows.
            if matches!(tag, TAG_TERMINAL | TAG_PAGE) && len >= 4 {
                let columns = u16::from_le_bytes([buf[body], buf[body + 1]]);
                let its_rows = u16::from_le_bytes([buf[body + 2], buf[body + 3]]);
                if tag == TAG_TERMINAL {
                    *rows = its_rows;
                }
                // Only the rows of a page that are on the screen are kept.
                check_size(columns, its_rows.min(*rows))?;
            }

            if viewport_only && tag == TAG_READY {
                let total_bytes = end + pages.iter().map(|page| page.len).sum::<usize>();
                let buf = core::mem::take(buf);
                let fits = spill_start + buf.len() <= self.spill_area.end.min(psram.capacity());
                let rest = if fits && psram.write(spill_start, &buf) {
                    // Not in the way of the terminal.
                    Rest::Psram { addr: spill_start, len: buf.len() }
                } else {
                    Rest::Sram(buf)
                };
                let viewport = Viewport { rest, pages: core::mem::take(pages) };
                let terminal = decode_viewport(psram, &viewport).map_err(SnapshotError::Vt)?;
                self.phase = Phase::SkippingToFinish {
                    viewport: Some(viewport).filter(|it| matches!(it.rest, Rest::Psram { .. })),
                    hdr: [0u8; RECORD_HEADER_LEN],
                    hdr_len: 0,
                    skip_body: 0,
                    finish_seen: false,
                    total_bytes,
                };
                let (tail_vt, history_pending) = match self.skip_to_finish(chunk)? {
                    Some(SnapshotEvent::Finished { tail_vt, .. }) => (tail_vt, false),
                    _ => (Vec::new(), true),
                };
                return Ok(Some(SnapshotEvent::Ready {
                    terminal,
                    tail_vt,
                    total_bytes: self.total_bytes(),
                    history_pending,
                }));
            }

            if tag == TAG_FINISH {
                let (terminal, _consumed) = Terminal::from_snapshot(buf, self.max_history_pages)
                    .map_err(SnapshotError::Vt)?;
                *buf = Vec::new();
                *scan = 0;
                return Ok(Some(SnapshotEvent::Ready {
                    terminal,
                    tail_vt: try_clone_slice(chunk)?,
                    total_bytes: end,
                    history_pending: false,
                }));
            }
        }
    }

    fn skip_to_finish(&mut self, mut slice: &[u8]) -> Result<Option<SnapshotEvent>, SnapshotError> {
        let Phase::SkippingToFinish { hdr, hdr_len, skip_body, finish_seen, total_bytes, .. } =
            &mut self.phase
        else {
            return Ok(None);
        };

        loop {
            if *skip_body > 0 {
                let take = slice.len().min(*skip_body);
                *skip_body -= take;
                *total_bytes += take;
                slice = &slice[take..];
                if *skip_body > 0 {
                    return Ok(None);
                }
                if *finish_seen {
                    return Ok(Some(SnapshotEvent::Finished {
                        tail_vt: try_clone_slice(slice)?,
                        total_bytes: *total_bytes,
                    }));
                }
            }

            if slice.is_empty() {
                return Ok(None);
            }

            let need = RECORD_HEADER_LEN - *hdr_len;
            let take = slice.len().min(need);
            hdr[*hdr_len..*hdr_len + take].copy_from_slice(&slice[..take]);
            *hdr_len += take;
            *total_bytes += take;
            slice = &slice[take..];

            if *hdr_len == RECORD_HEADER_LEN {
                let tag = u16::from_le_bytes([hdr[0], hdr[1]]);
                let len = u32::from_le_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]) as usize;
                *hdr_len = 0;
                *skip_body = len;
                *finish_seen = tag == TAG_FINISH;
                if *finish_seen && *skip_body == 0 {
                    return Ok(Some(SnapshotEvent::Finished {
                        tail_vt: try_clone_slice(slice)?,
                        total_bytes: *total_bytes,
                    }));
                }
            }
        }
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::psram::PICOCALC_PSRAM_BYTES;
    use crate::rex_output::Inflater;
    use crate::selftest::{Board, BoardPsram};
    use alloc::format;
    use alloc::string::String;
    use core::fmt::Write;
    use pico_term_vt::{Test, test_list};

    pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
        oversized_active_page_restores_the_same_screen,
        damaged_oversized_page_is_rejected,
        impossible_sizes_are_refused,
        skip_to_finish_handles_huge_history_with_zero_buffering,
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
            let mut inflater = Inflater::new().unwrap();
            while !inflater.is_done() {
                let (read, made) = inflater.inflate(packed).unwrap();
                packed = &packed[read..];
                sample.push(inflater.output(made));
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
        // The heap has no room for 400 rows.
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

    fn oversized_active_page_restores_the_same_screen(board: &Board) {
        for (rows, unique_styles, spills) in
            [(20, true, false), (60, false, true), (400, true, true)]
        {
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
                let mut asm = SnapshotAssembler::new(160 * 1024, Some(0), 0..4 * 1024 * 1024);
                let (mut term, mut tail, mut end) = (None, None, 0);
                let mut chunks = snapshot.chunks(chunk_len).peekable();
                while let Some(mut chunk) = chunks.next() {
                    if chunks.peek().is_none() {
                        chunk.extend_from_slice(b"live");
                    }
                    match asm.push(&mut psram, &chunk).unwrap() {
                        Some(SnapshotEvent::Ready {
                            terminal, tail_vt, history_pending, ..
                        }) => {
                            term = Some(terminal);
                            if !history_pending {
                                tail = Some(tail_vt);
                            }
                        }
                        Some(SnapshotEvent::Finished { tail_vt, total_bytes }) => {
                            tail = Some(tail_vt);
                            end = total_bytes;
                        }
                        None => {}
                    }
                }
                let term = term.unwrap();
                let case = format!("{rows} rows in chunks of {chunk_len}");
                assert_same_screen(&term, &expected, &case);
                assert!(asm.can_decode_again());
                drop(term);
                let term = asm.decode_again(&mut psram).unwrap();
                assert_same_screen(&term, &expected, &case);
                // Restored pages have room for 64 graphemes, two for each line.
                assert_eq!(accents(&term), [48].repeat(rows.min(32)), "{rows} rows");
                assert!(b"live".starts_with(&tail.unwrap()));
                assert!(end <= snapshot.len);
                let mut start = [0u8; ENVELOPE.len()];
                psram.read(0, &mut start);
                assert_eq!(start != *ENVELOPE, spills, "{rows} rows, a page in PSRAM");
            }
        }
    }

    fn damaged_oversized_page_is_rejected(board: &Board) {
        let mut psram = board.psram(4 * 1024 * 1024);
        let mut asm = SnapshotAssembler::new(160 * 1024, Some(0), 0..4 * 1024 * 1024);
        let snapshot = Sample::unpack(board, PAGE_400_ROWS);
        let middle = snapshot.len / 2 / 4096;
        let result = snapshot.chunks(4096).enumerate().find_map(|(i, mut chunk)| {
            chunk[0] ^= u8::from(i == middle);
            asm.push(&mut psram, &chunk).transpose()
        });
        assert!(matches!(result, Some(Err(SnapshotError::InvalidEnvelope))));
    }

    /// The sizes are not what the checksums are for: whoever sends a snapshot makes those, too.
    fn impossible_sizes_are_refused(board: &Board) {
        let small = write_lines(20, false).encode_snapshot(64 * 1024).unwrap();
        let page_60_rows = Sample::unpack(board, PAGE_60_ROWS).chunks(usize::MAX).next().unwrap();
        for (tag, snapshot) in
            [(TAG_TERMINAL, &small[..]), (TAG_PAGE, &small[..]), (TAG_PAGE, &page_60_rows[..])]
        {
            let mut snapshot = snapshot.to_vec();
            let mut at = ENVELOPE.len();
            while u16::from_le_bytes([snapshot[at], snapshot[at + 1]]) != tag {
                let len = snapshot[at + 2..at + 6].try_into().unwrap();
                at += RECORD_HEADER_LEN + u32::from_le_bytes(len) as usize;
            }
            let body = at + RECORD_HEADER_LEN;
            snapshot[body..body + 4].fill(0xFF);
            let mut psram = board.psram(4 * 1024 * 1024);
            let mut asm = SnapshotAssembler::new(160 * 1024, Some(0), 0..4 * 1024 * 1024);
            let result =
                snapshot.chunks(4096).find_map(|chunk| asm.push(&mut psram, chunk).transpose());
            let error = result.unwrap().err();
            // A page that goes through the PSRAM has its checksum looked at first.
            let expected = if snapshot.len() == small.len() {
                SnapshotError::TooLarge
            } else {
                SnapshotError::InvalidEnvelope
            };
            assert_eq!(error, Some(expected), "record {tag}");
        }
        assert_eq!(check_size(640, 100), Ok(()));
        assert_eq!(check_size(u16::MAX, u16::MAX), Err(SnapshotError::TooLarge));
    }

    fn skip_to_finish_handles_huge_history_with_zero_buffering(board: &Board) {
        let mut asm = SnapshotAssembler {
            phase: Phase::SkippingToFinish {
                hdr: [0u8; RECORD_HEADER_LEN],
                hdr_len: 0,
                skip_body: 0,
                finish_seen: false,
                total_bytes: 1000,
                viewport: None,
            },
            max_bytes: 32 * 1024,
            max_history_pages: Some(0),
            spill_area: 0..0,
        };

        // Feed a 256 KiB history record (tag=3) + FINISH (tag=6) + live tail_vt in 137-byte chunks
        let record =
            |tag: u16, len: u32| [&tag.to_le_bytes()[..], &len.to_le_bytes(), &[0; 4]].concat();
        let start = record(3, 256 * 1024);
        let end = [&record(TAG_FINISH, 0)[..], b"LIVE_VT_TAIL"].concat();
        let mut stream = start.into_iter().chain(core::iter::repeat_n(0xAA, 256 * 1024)).chain(end);

        let mut psram = board.psram(0);
        let mut finished = None;
        while finished.is_none() {
            let chunk: Vec<u8> = stream.by_ref().take(137).collect();
            assert!(!chunk.is_empty(), "must finish after 256 KiB history");
            finished = asm.push(&mut psram, &chunk).unwrap();
        }
        match finished.unwrap() {
            SnapshotEvent::Finished { tail_vt, total_bytes } => {
                assert_eq!(tail_vt, b"LIVE_VT_TAIL");
                assert_eq!(total_bytes, 1000 + 10 + 256 * 1024 + 10);
            }
            SnapshotEvent::Ready { .. } => panic!("expected Finished event"),
        }
    }
}
