//! Streaming `GHOSTSNP\x01\x00` snapshot boundary detector for `rex.data.terminal.v1`.
//!
//! When `max_history_pages == Some(0)` (viewport-only mode, used on
//! RP2350), decodes `pico_term_vt::Terminal` as soon as the `READY` record (`tag == 5`)
//! arrives, immediately frees the prefix buffer, and streams/skips all subsequent
//! scrollback history records until `FINISH` (`tag == 6`) with zero heap allocation—
//! allowing arbitrarily large server scrollback histories to open cleanly on 520 KiB SRAM.
//! Large PAGE records before `READY` go through PSRAM (see [`crate::page_trim`]).
//! Images are listed before `READY` and have their pixels after it. Both go to [`Images`].

use alloc::vec::Vec;
use pico_term_vt::{Terminal, VtError};

use crate::images::Images;
use crate::page_trim::PageSpill;
use crate::psram::PsramStore;

pub(crate) const ENVELOPE: &[u8; 10] = b"GHOSTSNP\x01\x00";
pub(crate) const RECORD_HEADER_LEN: usize = 10;
const TAG_TERMINAL: u16 = 1;
const TAG_SCREEN: u16 = 2;
pub(crate) const TAG_PAGE: u16 = 3;
pub(crate) const TAG_READY: u16 = 5;
pub(crate) const TAG_FINISH: u16 = 6;
const TAG_IMAGE_LIST: u16 = 8;
pub(crate) const TAG_IMAGE_PIXELS: u16 = 9;

/// PAGE payloads up to this size are decoded from SRAM as they are.
const SPILL_MIN_BYTES: usize = 16 * 1024;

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
    Finished {
        tail_vt: Vec<u8>,
        total_bytes: usize,
    },
}

fn try_clone_slice(src: &[u8]) -> Result<Vec<u8>, SnapshotError> {
    if src.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    out.try_reserve_exact(src.len())
        .map_err(|_| SnapshotError::TooLarge)?;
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
            buf.try_reserve_exact(n)
                .map_err(|_| SnapshotError::Vt(VtError::OutOfMemory))?;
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

/// Decodes the snapshot that consists of `buf` and `pages`.
fn decode_viewport<P: PsramStore>(
    psram: &mut P,
    buf: &[u8],
    pages: &[StoredPage],
) -> Result<Terminal, VtError> {
    let mut pages = pages.iter().peekable();
    let (mut at, mut page_at) = (0, 0);
    Terminal::from_snapshot_reader(|dst| {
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
                let end = page.map_or(buf.len(), |page| page.before);
                let n = dst.len().min(end - at);
                dst[..n].copy_from_slice(&buf[at..at + n]);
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
        /// Rows of each page of the last screen, before any were left out.
        page_rows: Vec<u16>,
        /// Bytes of a list of images that have not arrived.
        list_left: usize,
    },
    /// Viewport already decoded and handed to the caller at `TAG_READY`; skipping
    /// history records in-place with zero heap allocation until `TAG_FINISH` completes.
    SkippingToFinish {
        hdr: [u8; RECORD_HEADER_LEN],
        hdr_len: usize,
        skip_body: usize,
        finish_seen: bool,
        /// The record has the pixels of an image.
        is_image: bool,
        total_bytes: usize,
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
                page_rows: Vec::new(),
                list_left: 0,
            },
            max_bytes,
            max_history_pages,
            spill_area,
        }
    }

    /// Total snapshot bytes seen so far (useful for progress indication while skipping history).
    pub fn total_bytes(&self) -> usize {
        match &self.phase {
            Phase::Buffering {
                buf, spill, pages, ..
            } => {
                buf.len()
                    + pages.iter().map(|page| page.len).sum::<usize>()
                    + spill.as_ref().map_or(0, PageSpill::written)
            }
            Phase::SkippingToFinish { total_bytes, .. } => *total_bytes,
        }
    }

    /// Feeds the next binary chunk from `/api/data`.
    ///
    /// In viewport-only mode (`max_history_pages == Some(0)`), emits [`SnapshotEvent::Ready`]
    /// as soon as `TAG_READY` arrives (so the terminal renders in ~200ms even for multi-MB
    /// scrollback panes), followed by [`SnapshotEvent::Finished`] once `TAG_FINISH` passes.
    pub fn push<P: PsramStore>(
        &mut self,
        psram: &mut P,
        images: &mut Images,
        mut chunk: &[u8],
    ) -> Result<Option<SnapshotEvent>, SnapshotError> {
        let viewport_only = self.max_history_pages == Some(0);
        let Phase::Buffering {
            buf,
            scan,
            spill,
            pages,
            rows,
            page_rows,
            list_left,
        } = &mut self.phase
        else {
            return self.skip_to_finish(psram, images, chunk);
        };

        loop {
            let spill_start = pages
                .last()
                .map_or(self.spill_area.start, |page| page.addr + page.len);
            if let Some(page) = spill {
                let n = page.push(psram, chunk)?;
                chunk = &chunk[n..];
                if !page.is_complete() {
                    return Ok(None);
                }
                let mut page_header = [0; 4];
                psram.read(spill_start + RECORD_HEADER_LEN, &mut page_header);
                page_rows.push(u16::from_le_bytes([page_header[2], page_header[3]]));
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

            if *list_left > 0 {
                let (now, rest) = chunk.split_at(chunk.len().min(*list_left));
                images.push_list(now, page_rows, *rows);
                *list_left -= now.len();
                chunk = rest;
                if chunk.is_empty() {
                    return Ok(None);
                }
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

            // The terminal does without it, and it can have a large image that is not complete.
            if viewport_only && tag == TAG_IMAGE_LIST {
                buf.truncate(*scan);
                images.start_list();
                *list_left = len;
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
            match tag {
                TAG_TERMINAL if len >= 4 => *rows = u16::from_le_bytes([buf[body + 2], buf[body + 3]]),
                TAG_SCREEN => page_rows.clear(),
                TAG_PAGE if len >= 4 => page_rows.push(u16::from_le_bytes([buf[body + 2], buf[body + 3]])),
                _ => {}
            }

            if viewport_only && tag == TAG_READY {
                let terminal = decode_viewport(psram, buf, pages).map_err(SnapshotError::Vt)?;
                images.background = terminal.default_colors().1;
                let total_bytes = end + pages.iter().map(|page| page.len).sum::<usize>();
                // Drops `buf` before skipping history records!
                self.phase = Phase::SkippingToFinish {
                    hdr: [0u8; RECORD_HEADER_LEN],
                    hdr_len: 0,
                    skip_body: 0,
                    finish_seen: false,
                    is_image: false,
                    total_bytes,
                };
                let (tail_vt, history_pending) = match self.skip_to_finish(psram, images, chunk)? {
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

    fn skip_to_finish<P: PsramStore>(
        &mut self,
        psram: &mut P,
        images: &mut Images,
        mut slice: &[u8],
    ) -> Result<Option<SnapshotEvent>, SnapshotError> {
        let Phase::SkippingToFinish {
            hdr,
            hdr_len,
            skip_body,
            finish_seen,
            is_image,
            total_bytes,
        } = &mut self.phase
        else {
            return Ok(None);
        };

        loop {
            if *skip_body > 0 {
                let take = slice.len().min(*skip_body);
                *skip_body -= take;
                *total_bytes += take;
                if *is_image {
                    images.push_payload(psram, &slice[..take]);
                }
                slice = &slice[take..];
                if *skip_body > 0 {
                    return Ok(None);
                }
                if core::mem::take(is_image) {
                    images.finish_payload();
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
                *is_image = tag == TAG_IMAGE_PIXELS;
                if *is_image {
                    images.start_payload();
                }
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
    use crate::selftest::Board;
    use alloc::format;
    use alloc::string::String;
    use core::fmt::Write;
    use pico_term_vt::{Test, test_list};

    pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
        oversized_active_page_restores_the_same_screen,
        damaged_oversized_page_is_rejected,
        skip_to_finish_handles_huge_history_with_zero_buffering,
    ];

    /// `write_lines` to a terminal of a computer, whose pages hold more rows than the board's.
    const PAGE_60_ROWS: &[u8] = include_bytes!("../assets/selftest/page-60-rows.snap");
    const PAGE_400_ROWS: &[u8] = include_bytes!("../assets/selftest/page-400-rows.snap");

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

    /// The rows and columns of the accents of "e\u{301}", which the screen does not show: the
    /// start of the encoded grapheme entries (row, column, codepoint count, codepoint).
    fn accents(term: &Terminal) -> Vec<(u16, u16)> {
        term.encode_snapshot(64 * 1024)
            .unwrap()
            .windows(10)
            .filter(|w| w[4..] == [1, 0, 0x01, 0x03, 0, 0])
            .map(|w| (u16::from_le_bytes([w[0], w[1]]), u16::from_le_bytes([w[2], w[3]])))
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
                write!(
                    line,
                    "\x1b[38;2;{};{};90m测{col:02}",
                    k % 256,
                    k / 256 % 256
                )
                .unwrap();
            }
            // Graphemes and hyperlinks take the page's other tables.
            line.push_str("\x1b[0me\u{301}👩\u{200d}💻");
            write!(
                line,
                "\x1b]8;;http://x/{i}\x1b\\L\x1b]8;id=a{i};http://y\x1b\\M\x1b]8;;\x1b\\"
            )
            .unwrap();
            line.push_str("\r\n");
            term.vt_write(line.as_bytes());
        }
        term.vt_write(b"$ ");
        term
    }

    fn oversized_active_page_restores_the_same_screen(board: &Board) {
        let small = write_lines(20, true).encode_snapshot(64 * 1024).unwrap();
        for (rows, unique_styles, snapshot, spills) in [
            (20, true, &small[..], false),
            (60, false, PAGE_60_ROWS, true),
            (400, true, PAGE_400_ROWS, true),
        ] {
            let expected = write_lines(rows, unique_styles);
            for chunk_len in [137, 1000, 4096] {
                let mut psram = board.psram(4 * 1024 * 1024);
                assert!(psram.write(0, &[0; 2]));
                let mut asm = SnapshotAssembler::new(160 * 1024, Some(0), 0..4 * 1024 * 1024);
                let (mut term, mut tail, mut end) = (None, None, 0);
                let mut chunks = snapshot.chunks(chunk_len).peekable();
                while let Some(chunk) = chunks.next() {
                    let mut chunk = chunk.to_vec();
                    if chunks.peek().is_none() {
                        chunk.extend_from_slice(b"live");
                    }
                    match asm.push(&mut psram, &mut Images::new(), &chunk).unwrap() {
                        Some(SnapshotEvent::Ready {
                            terminal,
                            tail_vt,
                            history_pending,
                            ..
                        }) => {
                            term = Some(terminal);
                            if !history_pending {
                                tail = Some(tail_vt);
                            }
                        }
                        Some(SnapshotEvent::Finished {
                            tail_vt,
                            total_bytes,
                        }) => {
                            tail = Some(tail_vt);
                            end = total_bytes;
                        }
                        None => {}
                    }
                }
                let term = term.unwrap();
                assert_same_screen(&term, &expected, &format!("{rows} rows in chunks of {chunk_len}"));
                // Restored pages have room for 64 graphemes, two for each line.
                let kept = rows.min(32) as u16;
                assert!(accents(&term).into_iter().eq((0..kept).map(|y| (y, 48))), "{rows} rows");
                assert!(b"live".starts_with(&tail.unwrap()));
                assert!(end <= snapshot.len());
                let mut start = [0u8; 2];
                psram.read(0, &mut start);
                assert_eq!(start != [0, 0], spills, "{rows} rows, PSRAM use");
            }
        }
    }

    fn damaged_oversized_page_is_rejected(board: &Board) {
        let mut psram = board.psram(4 * 1024 * 1024);
        let mut asm = SnapshotAssembler::new(160 * 1024, Some(0), 0..4 * 1024 * 1024);
        let middle = PAGE_400_ROWS.len() / 2 / 4096;
        let result = PAGE_400_ROWS
            .chunks(4096)
            .enumerate()
            .find_map(|(i, chunk)| {
                let mut chunk = chunk.to_vec();
                chunk[0] ^= u8::from(i == middle);
                asm.push(&mut psram, &mut Images::new(), &chunk).transpose()
            });
        assert!(matches!(result, Some(Err(SnapshotError::InvalidEnvelope))));
    }

    fn skip_to_finish_handles_huge_history_with_zero_buffering(board: &Board) {
        let mut asm = SnapshotAssembler {
            phase: Phase::SkippingToFinish {
                hdr: [0u8; RECORD_HEADER_LEN],
                hdr_len: 0,
                skip_body: 0,
                finish_seen: false,
                is_image: false,
                total_bytes: 1000,
            },
            max_bytes: 32 * 1024,
            max_history_pages: Some(0),
            spill_area: 0..0,
        };

        // Feed a 256 KiB history record (tag=3) + FINISH (tag=6) + live tail_vt in 137-byte chunks
        let record = |tag: u16, len: u32| {
            [&tag.to_le_bytes()[..], &len.to_le_bytes(), &[0; 4]].concat()
        };
        let start = record(3, 256 * 1024);
        let end = [&record(TAG_FINISH, 0)[..], b"LIVE_VT_TAIL"].concat();
        let mut stream = start
            .into_iter()
            .chain(core::iter::repeat_n(0xAA, 256 * 1024))
            .chain(end);

        let mut psram = board.psram(0);
        let mut finished = None;
        while finished.is_none() {
            let chunk: Vec<u8> = stream.by_ref().take(137).collect();
            assert!(!chunk.is_empty(), "must finish after 256 KiB history");
            finished = asm.push(&mut psram, &mut Images::new(), &chunk).unwrap();
        }
        match finished.unwrap() {
            SnapshotEvent::Finished {
                tail_vt,
                total_bytes,
            } => {
                assert_eq!(tail_vt, b"LIVE_VT_TAIL");
                assert_eq!(total_bytes, 1000 + 10 + 256 * 1024 + 10);
            }
            SnapshotEvent::Ready { .. } => panic!("expected Finished event"),
        }
    }
}
