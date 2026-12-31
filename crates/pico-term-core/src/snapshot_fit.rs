//! Makes a `GHOSTSNP` snapshot fit our screen, whatever the server sends.
//!
//! Rex server sends the native pages that hold the active area whole. They also carry up to ~600 rows
//! of older history and every style those rows use, so with colorful output a single record reaches 400
//! KiB. The screen may have another size too, if another client gave it that. So the snapshot goes to
//! PSRAM first, and [`fit`] writes another one there, with only what our screen shows, in records that
//! each fit a page of our `libghostty-vt`. The formats are documented in its
//! `src/terminal/snapshot/{record,terminal,screen,page,grid}.zig`.

use core::ops::Range;

use pico_term_vt::memory::{MAX_PAGE_CELLS, page_rows};
use pico_term_vt::num::{to_u16, to_u32};

use crate::font::FontSize;
use crate::psram::PsramStore;
use crate::snapshot_stream::{ENVELOPE, RECORD_HEADER_LEN, SnapshotError};

pub(crate) const TAG_TERMINAL: u16 = 1;
pub(crate) const TAG_SCREEN: u16 = 2;
pub(crate) const TAG_PAGE: u16 = 3;
pub(crate) const TAG_READY: u16 = 5;
pub(crate) const TAG_FINISH: u16 = 6;
const TAG_CONTINUATION: u16 = 7;

/// More than [`fit`] ever writes: 26 bytes for each cell of two screens, their characters of several
/// code points, and some KiB for the rest.
pub(crate) const FITTED_LEN: usize = 256 * 1024;

/// What a TERMINAL record has before its tab stops.
const TERMINAL_HEADER_LEN: usize = 103;
/// What a SCREEN record has before its saved cursor, whether it has one, and how long that is.
const SCREEN_HEADER_LEN: usize = 53;
const HAS_SAVED_CURSOR_AT: usize = 52;
const SAVED_CURSOR_LEN: usize = 23;
const PAGE_HEADER_LEN: usize = 20;
/// Encoded style ID (`u16`) + style entry.
const STYLE_LEN: usize = 2 + 16;
const ROW_HEADER_LEN: usize = 3;
/// Row (`u16`), column (`u16`), codepoint count (`u16`).
const GRAPHEME_HEADER_LEN: usize = 6;
/// Code points of a character, besides the first. No more than two of them show, see [`pico_term_vt::join`].
const MAX_CODE_POINTS: u16 = 4;
/// Characters of several code points on a screen, which are most of it if the language has many marks.
const MAX_GRAPHEMES: usize = 1500;
/// Of an escape sequence that the snapshot is in the middle of. What is longer than this is text for
/// the clipboard, a title, or an image, and we show none of them.
const MAX_CONTINUATION: usize = 512;
const MAX_COLS: usize = FontSize::Px8.cols() as usize;

const fn crc32c_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = to_u32(i);
        let mut bit = 0;
        while bit < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0x82F6_3B78 } else { c >> 1 };
            bit += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

static CRC32C: [u32; 256] = crc32c_table();

pub(crate) fn crc32c_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        crc = CRC32C[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

/// `crc32c_update` with `n` zeros. The checksum is linear: that of "ab" is the one of "a" over as
/// many zeros as "b" has bytes, XOR the one of "b" for an initial value of 0.
fn crc32c_over_zeros(mut crc: u32, n: usize) -> u32 {
    for _ in 0..n {
        crc = CRC32C[(crc & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

pub(crate) fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

pub(crate) fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn set_u16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

/// Writes records to PSRAM.
struct Writer<'a, P> {
    psram: &'a mut P,
    at: usize,
    end: usize,
    /// Of the payload so far, for an initial value of 0.
    crc: u32,
}

impl<P: PsramStore> Writer<'_, P> {
    fn write(&mut self, bytes: &[u8]) -> Result<(), SnapshotError> {
        if bytes.len() > self.end - self.at || !self.psram.write(self.at, bytes) {
            return Err(SnapshotError::TooLarge);
        }
        self.crc = crc32c_update(self.crc, bytes);
        self.at += bytes.len();
        Ok(())
    }

    /// Fills in what was written as zeros at `at`.
    fn replace_zeros(&mut self, at: usize, bytes: &[u8]) -> Result<(), SnapshotError> {
        if !self.psram.write(at, bytes) {
            return Err(SnapshotError::TooLarge);
        }
        self.crc ^= crc32c_over_zeros(crc32c_update(0, bytes), self.at - at - bytes.len());
        Ok(())
    }

    /// Leaves room for the header of a record, and returns where the payload starts.
    fn begin(&mut self) -> Result<usize, SnapshotError> {
        self.write(&[0; RECORD_HEADER_LEN])?;
        self.crc = 0;
        Ok(self.at)
    }

    /// Ends the record whose payload starts at `payload`.
    fn finish(&mut self, tag: u16, payload: usize) -> Result<(), SnapshotError> {
        let len = self.at - payload;
        let mut header = [0; RECORD_HEADER_LEN];
        set_u16(&mut header, 0, tag);
        header[2..6].copy_from_slice(&to_u32(len).to_le_bytes());
        let crc = !(crc32c_over_zeros(crc32c_update(!0, &header[..6]), len) ^ self.crc);
        header[6..].copy_from_slice(&crc.to_le_bytes());
        if self.psram.write(payload - RECORD_HEADER_LEN, &header) {
            Ok(())
        } else {
            Err(SnapshotError::TooLarge)
        }
    }

    fn record(&mut self, tag: u16, payload: &[u8]) -> Result<(), SnapshotError> {
        let start = self.begin()?;
        self.write(payload)?;
        self.finish(tag, start)
    }
}

/// A part of the PSRAM to read from.
#[derive(Clone)]
struct Input(Range<usize>);

impl Input {
    /// Reads the start of it, which it then no longer has.
    fn read<P: PsramStore>(&mut self, psram: &mut P, to: &mut [u8]) -> Result<(), SnapshotError> {
        let at = self.0.start;
        self.skip(to.len())?;
        if psram.read(at, to) { Ok(()) } else { Err(SnapshotError::Damaged) }
    }

    fn skip(&mut self, len: usize) -> Result<(), SnapshotError> {
        if len > self.0.len() {
            return Err(SnapshotError::Damaged);
        }
        self.0.start += len;
        Ok(())
    }

    /// The tag and the payload of the next record.
    fn next_record<P: PsramStore>(&mut self, psram: &mut P) -> Result<(u16, Self), SnapshotError> {
        let mut header = [0; RECORD_HEADER_LEN];
        self.read(psram, &mut header)?;
        let start = self.0.start;
        self.skip(u32_at(&header, 2) as usize)?;
        Ok((u16_at(&header, 0), Self(start..self.0.start)))
    }
}

/// Writes the snapshot of `from` to `to`, for a screen of `size`. Returns where it ends. The checksums
/// of `from` have to be right.
pub(crate) fn fit<P: PsramStore>(
    psram: &mut P,
    from: Range<usize>,
    to: Range<usize>,
    size: (u16, u16),
) -> Result<usize, SnapshotError> {
    let mut input = Input(from);
    let mut out = Writer { psram, at: to.start, end: to.end, crc: 0 };
    input.skip(ENVELOPE.len())?;
    out.write(ENVELOPE)?;
    let mut old_size = None;
    loop {
        let (tag, mut record) = input.next_record(out.psram)?;
        match (tag, old_size) {
            (TAG_TERMINAL, None) => old_size = Some(fit_terminal(&mut out, record, size)?),
            (TAG_SCREEN, Some(old_size)) => {
                Fit { old_size, size }.screen(&mut out, record, &mut input)?;
            }
            (TAG_CONTINUATION, Some(_)) => {
                // Its start leaves the terminal in the same state as all of it.
                let mut start = [0; MAX_CONTINUATION];
                let start = &mut start[..record.0.len().min(MAX_CONTINUATION)];
                record.read(out.psram, start)?;
                out.record(tag, start)?;
            }
            (TAG_READY, Some(_)) => {
                out.record(tag, b"")?;
                return Ok(out.at);
            }
            (TAG_TERMINAL..=TAG_PAGE | TAG_READY | TAG_FINISH, _) => {
                return Err(SnapshotError::Damaged);
            }
            // Images.
            _ => {}
        }
    }
}

/// Returns the size that the terminal had. Its title and its folder are left out.
fn fit_terminal<P: PsramStore>(
    out: &mut Writer<P>,
    mut record: Input,
    (cols, rows): (u16, u16),
) -> Result<(u16, u16), SnapshotError> {
    let mut header = [0; TERMINAL_HEADER_LEN];
    record.read(out.psram, &mut header)?;
    let old_size = (u16_at(&header, 0), u16_at(&header, 2));
    if old_size.0 == 0 || old_size.1 == 0 {
        return Err(SnapshotError::Damaged);
    }
    if old_size != (cols, rows) {
        // The scrolling region is the whole screen.
        for (at, value) in [(0, cols), (2, rows), (12, 0), (14, rows - 1), (16, 0), (18, cols - 1)]
        {
            set_u16(&mut header, at, value);
        }
    }
    // A bit for each column, of which every eighth has one.
    let mut tabs = [1; MAX_COLS.div_ceil(8)];
    let tabs = &mut tabs[..usize::from(cols).div_ceil(8)];
    let old_tabs_len = usize::from(old_size.0).div_ceil(8);
    let kept = old_tabs_len.min(tabs.len());
    record.read(out.psram, &mut tabs[..kept])?;
    record.skip(old_tabs_len - kept)?;

    let payload = out.begin()?;
    out.write(&header)?;
    out.write(tabs)?;
    // The palette, and a bit for each color that the program changed.
    let mut mask = [0; 32];
    copy(out, &mut record, 256 * 3)?;
    record.read(out.psram, &mut mask)?;
    out.write(&mask)?;
    let changed: u32 = mask.iter().map(|byte| byte.count_ones()).sum();
    copy(out, &mut record, changed as usize * 3)?;
    out.write(&[0; 8])?;
    out.finish(TAG_TERMINAL, payload)?;
    Ok(old_size)
}

fn copy<P: PsramStore>(
    out: &mut Writer<P>,
    from: &mut Input,
    mut len: usize,
) -> Result<(), SnapshotError> {
    let mut block = [0; 64];
    while len > 0 {
        let part = &mut block[..len.min(64)];
        from.read(out.psram, part)?;
        out.write(part)?;
        len -= part.len();
    }
    Ok(())
}

struct Fit {
    old_size: (u16, u16),
    size: (u16, u16),
}

impl Fit {
    /// Writes a SCREEN record and its pages, which follow it in `input`.
    fn screen<P: PsramStore>(
        &self,
        out: &mut Writer<P>,
        mut record: Input,
        input: &mut Input,
    ) -> Result<(), SnapshotError> {
        let (cols, rows) = self.size;
        let mut payload = [0; SCREEN_HEADER_LEN + SAVED_CURSOR_LEN + 1];
        record.read(out.psram, &mut payload[..SCREEN_HEADER_LEN])?;
        let mut len = SCREEN_HEADER_LEN;
        if payload[HAS_SAVED_CURSOR_AT] == 1 {
            record.read(out.psram, &mut payload[len..len + SAVED_CURSOR_LEN])?;
            len += SAVED_CURSOR_LEN;
        }
        // The hyperlink of the cursor: none.
        let payload = &mut payload[..=len];

        // Ours has the cursor, and what is above it.
        let hidden = self.old_size.1.saturating_sub(rows);
        let top = (u16_at(payload, 14) + 1).saturating_sub(rows).min(hidden);
        if self.old_size != self.size {
            for (at, flags_at, pending_wrap) in
                [(12, 17, 1), (SCREEN_HEADER_LEN, SCREEN_HEADER_LEN + 20, 2)]
            {
                if at < len {
                    let (x, y) = (u16_at(payload, at), u16_at(payload, at + 2));
                    set_u16(payload, at, x.min(cols - 1));
                    set_u16(payload, at + 2, y.saturating_sub(top).min(rows - 1));
                    payload[flags_at] &= !pending_wrap;
                }
            }
        }

        // The old screen is the end of the pages.
        let page_count = u16_at(payload, 2);
        let mut pages = input.clone();
        let mut all_rows = 0;
        for _ in 0..page_count {
            all_rows += u32::from(PageInput::new(out.psram, &mut pages)?.rows);
        }
        let start = all_rows.saturating_sub(self.old_size.1.into()) + u32::from(top);
        let wanted = start..start + u32::from(rows);

        let record_at = out.begin()?;
        out.write(payload)?;
        let mut first = 0;
        let mut written = 0;
        let mut graphemes_left = MAX_GRAPHEMES;
        for _ in 0..page_count {
            let page = PageInput::new(out.psram, input)?;
            let end = first + u32::from(page.rows);
            let kept = wanted.start.clamp(first, end) - first..wanted.end.clamp(first, end) - first;
            written += self.page(out, page, kept, &mut graphemes_left)?;
            first = end;
        }

        // Now that it is known how many there are.
        set_u16(payload, 2, written);
        let end = core::mem::replace(&mut out.at, record_at);
        out.crc = 0;
        out.write(payload)?;
        out.finish(TAG_SCREEN, record_at)?;
        out.at = end;
        Ok(())
    }

    /// Writes the rows that are `kept` to records of their own. Returns how many.
    fn page<P: PsramStore>(
        &self,
        out: &mut Writer<P>,
        mut page: PageInput,
        kept: Range<u32>,
        graphemes_left: &mut usize,
    ) -> Result<u16, SnapshotError> {
        if kept.is_empty() {
            return Ok(0);
        }
        for _ in 0..kept.start {
            page.skip_row(out.psram)?;
        }
        let mut graphemes = page.clone();
        for _ in kept.start..page.rows.into() {
            graphemes.skip_row(out.psram)?;
        }
        let mut graphemes = Graphemes::new(out.psram, graphemes.grid)?;
        let rows_each = usize::from(page_rows(self.size.0));
        let mut records = 0;
        for start in kept.clone().step_by(rows_each) {
            let rows = start..kept.end.min(start + to_u32(rows_each));
            self.rows(out, &mut page, rows, &mut graphemes, graphemes_left)?;
            records += 1;
        }
        Ok(records)
    }

    /// Writes the next `rows` of `page` to a record.
    fn rows<P: PsramStore>(
        &self,
        out: &mut Writer<P>,
        page: &mut PageInput,
        rows: Range<u32>,
        graphemes: &mut Graphemes,
        graphemes_left: &mut usize,
    ) -> Result<(), SnapshotError> {
        let mut row = Row { flags: 0, width: 0, len: 0, words: [0; MAX_COLS] };
        // They get new numbers, by their place in here.
        let mut styles = Styles { ids: [0; MAX_PAGE_CELLS], len: 0 };
        let mut first_time = page.clone();
        for _ in rows.clone() {
            first_time.read_row(out.psram, &mut row, self)?;
            row.words().iter().for_each(|&word| styles.add(style_of(word)));
        }

        let payload = out.begin()?;
        out.write(&[0; PAGE_HEADER_LEN])?;
        let style_count = styles.copy(out, page.styles.clone())?;
        for _ in rows.clone() {
            page.read_row(out.psram, &mut row, self)?;
            for word in row.words() {
                let id = styles.new_id(style_of(*word));
                *word = *word & !(0xFFFF << STYLE_SHIFT) | u64::from(id) << STYLE_SHIFT;
            }
            row.write(out)?;
        }
        graphemes.copy(out, &rows, self.size.0, graphemes_left)?;

        let mut header = [0; PAGE_HEADER_LEN];
        let row_count = to_u16(rows.len());
        let sizes = [(0, self.size.0), (2, row_count), (4, style_count), (8, to_u16(styles.len))];
        for (at, value) in sizes {
            set_u16(&mut header, at, value);
        }
        out.replace_zeros(payload, &header)?;
        out.finish(TAG_PAGE, payload)
    }
}

const STYLE_SHIFT: u32 = 26;
const WIDTH_KIND: u64 = 0b11 << 42;
const WIDE: u64 = 1 << 42;
const SPACER_HEAD: u64 = 3 << 42;
/// The content of a cell, and that it takes two columns.
const TEXT: u64 = ((1 << STYLE_SHIFT) - 1) | WIDTH_KIND;
const HYPERLINK: u64 = 1 << 45 | 0xFFFF << 48;

fn style_of(word: u64) -> u16 {
    (word >> STYLE_SHIFT & 0xFFFF) as u16
}

struct Row {
    flags: u8,
    /// The power of two that is the length of a cell. Those of less than 4 bytes are only a code point.
    width: u8,
    len: usize,
    words: [u64; MAX_COLS],
}

impl Row {
    fn words(&mut self) -> &mut [u64] {
        &mut self.words[..self.len]
    }

    /// New numbers of styles may need all 8 bytes.
    fn write<P: PsramStore>(&self, out: &mut Writer<P>) -> Result<(), SnapshotError> {
        let (width, shift) = if self.width < 2 { (self.width, 2) } else { (3, 0) };
        let [low, high] = to_u16(self.len).to_le_bytes();
        out.write(&[self.flags & 0b1111 | width << 4, low, high])?;
        let mut bytes = [0; MAX_COLS * 8];
        for (cell, word) in bytes.chunks_exact_mut(1 << width).zip(&self.words) {
            cell.copy_from_slice(&(word >> shift).to_le_bytes()[..1 << width]);
        }
        out.write(&bytes[..self.len << width])
    }
}

/// A PAGE record.
#[derive(Clone)]
struct PageInput {
    cols: u16,
    rows: u16,
    styles: Input,
    /// The next row, and all after it.
    grid: Input,
}

impl PageInput {
    /// Takes the next record of `input`, which has to be a page.
    fn new<P: PsramStore>(psram: &mut P, input: &mut Input) -> Result<Self, SnapshotError> {
        let (TAG_PAGE, mut record) = input.next_record(psram)? else {
            return Err(SnapshotError::Damaged);
        };
        let mut header = [0; PAGE_HEADER_LEN];
        record.read(psram, &mut header)?;
        let styles = record.0.start;
        record.skip(usize::from(u16_at(&header, 4)) * STYLE_LEN)?;
        let styles = Input(styles..record.0.start);
        for _ in 0..u16_at(&header, 6) {
            // A hyperlink: ID (`u16`), kind (`u8`), then the implicit ID or the explicit ID's length.
            let mut head = [0; 7];
            record.read(psram, &mut head)?;
            match head[2] {
                1 => {}
                2 => record.skip(u32_at(&head, 3) as usize)?,
                _ => return Err(SnapshotError::Damaged),
            }
            let mut uri_len = [0; 4];
            record.read(psram, &mut uri_len)?;
            record.skip(u32::from_le_bytes(uri_len) as usize)?;
        }
        Ok(Self { cols: u16_at(&header, 0), rows: u16_at(&header, 2), styles, grid: record })
    }

    /// The flags of the next row, how many cells follow, and the power of two that is their length.
    fn row_header<P: PsramStore>(
        &mut self,
        psram: &mut P,
    ) -> Result<(u8, usize, u8), SnapshotError> {
        let mut head = [0; ROW_HEADER_LEN];
        self.grid.read(psram, &mut head)?;
        let count = u16_at(&head, 1);
        if count > self.cols {
            return Err(SnapshotError::Damaged);
        }
        Ok((head[0], count.into(), head[0] >> 4 & 0b11))
    }

    fn skip_row<P: PsramStore>(&mut self, psram: &mut P) -> Result<(), SnapshotError> {
        let (_, count, width) = self.row_header(psram)?;
        self.grid.skip(count << width)
    }

    /// Reads as much of the next row as our screen shows, without its hyperlinks.
    fn read_row<P: PsramStore>(
        &mut self,
        psram: &mut P,
        row: &mut Row,
        fit: &Fit,
    ) -> Result<(), SnapshotError> {
        let cols = usize::from(fit.size.0);
        let (flags, count, width) = self.row_header(psram)?;
        *row = Row { flags, width, len: count.min(cols), ..*row };
        let mut bytes = [0; MAX_COLS * 8];
        let bytes = &mut bytes[..row.len << width];
        self.grid.read(psram, bytes)?;
        self.grid.skip((count - row.len) << width)?;
        for (word, cell) in row.words.iter_mut().zip(bytes.chunks_exact(1 << width)) {
            let mut whole = [0; 8];
            whole[..cell.len()].copy_from_slice(cell);
            let whole = u64::from_le_bytes(whole);
            *word = if width < 2 { whole << 2 } else { whole & !HYPERLINK };
        }
        if fit.size.0 != fit.old_size.0 {
            // The lines no longer go on where they did.
            row.flags &= !0b11;
            for word in row.words() {
                if *word & WIDTH_KIND == SPACER_HEAD {
                    *word &= !WIDTH_KIND;
                }
            }
            // Only half of it is there.
            if let Some(last) = row.words().get_mut(cols - 1)
                && *last & WIDTH_KIND == WIDE
            {
                *last &= !TEXT;
            }
        }
        Ok(())
    }
}

/// The styles that a record needs, by their old number.
struct Styles {
    /// Sorted.
    ids: [u16; MAX_PAGE_CELLS],
    len: usize,
}

impl Styles {
    fn add(&mut self, id: u16) {
        if id != 0
            && let Err(at) = self.ids[..self.len].binary_search(&id)
        {
            self.ids.copy_within(at..self.len, at + 1);
            self.ids[at] = id;
            self.len += 1;
        }
    }

    /// 0 is that of no style.
    fn new_id(&self, id: u16) -> u16 {
        self.ids[..self.len].binary_search(&id).map_or(0, |at| to_u16(at + 1))
    }

    /// Copies them from the table. Returns how many there were.
    fn copy<P: PsramStore>(
        &self,
        out: &mut Writer<P>,
        mut table: Input,
    ) -> Result<u16, SnapshotError> {
        let mut found = 0;
        let mut block = [0; STYLE_LEN * 16];
        while !table.0.is_empty() && usize::from(found) < self.len {
            let block = &mut block[..table.0.len().min(STYLE_LEN * 16)];
            table.read(out.psram, block)?;
            for style in block.as_chunks_mut::<STYLE_LEN>().0 {
                let id = self.new_id(u16_at(style, 0));
                if id != 0 && usize::from(found) < self.len {
                    set_u16(style, 0, id);
                    out.write(style)?;
                    found += 1;
                }
            }
        }
        Ok(found)
    }
}

/// The characters of several code points of a page, from its first ones to its last ones.
struct Graphemes {
    /// The next one, and all after it.
    input: Input,
    left: u32,
}

impl Graphemes {
    fn new<P: PsramStore>(psram: &mut P, mut input: Input) -> Result<Self, SnapshotError> {
        let mut count = [0; 4];
        input.read(psram, &mut count)?;
        Ok(Self { input, left: u32::from_le_bytes(count) })
    }

    /// Copies those of `rows`, which count from the first one of the page.
    fn copy<P: PsramStore>(
        &mut self,
        out: &mut Writer<P>,
        rows: &Range<u32>,
        cols: u16,
        most: &mut usize,
    ) -> Result<(), SnapshotError> {
        let count_at = out.at;
        out.write(&[0; 4])?;
        let mut copied = 0u32;
        while self.left > 0 {
            let mut next = self.input.clone();
            let mut head = [0; GRAPHEME_HEADER_LEN];
            next.read(out.psram, &mut head)?;
            let (row, col, count) = (u16_at(&head, 0), u16_at(&head, 2), u16_at(&head, 4));
            if u32::from(row) >= rows.end {
                break;
            }
            let mut text = next.clone();
            next.skip(usize::from(count) * 4)?;
            self.input = next;
            self.left -= 1;
            if u32::from(row) >= rows.start && col < cols && *most > 0 {
                let count = count.min(MAX_CODE_POINTS);
                set_u16(&mut head, 0, to_u16((u32::from(row) - rows.start) as usize));
                set_u16(&mut head, 4, count);
                out.write(&head)?;
                copy(out, &mut text, usize::from(count) * 4)?;
                copied += 1;
                *most -= 1;
            }
        }
        out.replace_zeros(count_at, &copied.to_le_bytes())
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![crc32c_matches_the_published_check_value,];

    fn crc32c_matches_the_published_check_value() {
        assert_eq!(!crc32c_update(!0, b"123456789"), 0xE306_9283);
    }
}
