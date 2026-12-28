//! Shrinks a `GHOSTSNP` PAGE record to the rows and styles the live screen needs.
//!
//! Rex server sends the native page that holds the active area whole. That page also carries up
//! to ~600 rows of older history and every style those rows use, so with colorful output a single
//! record reaches 400 KiB: more than the RP2350's whole heap. [`PageSpill`] streams such a record
//! into PSRAM instead, then [`PageSpill::finish`] replaces it there with an equivalent record that
//! keeps only the newest rows. The formats are documented in libghostty-vt's
//! `src/terminal/snapshot/{record,page,grid}.zig`.

use alloc::vec::Vec;
use pico_term_vt::VtError;
use pico_term_vt::num::to_u32;

use crate::psram::PsramStore;
use crate::snapshot_stream::{RECORD_HEADER_LEN, SnapshotError, TAG_PAGE, check_size};

const PAGE_HEADER_LEN: usize = 20;
/// Encoded style ID (`u16`) + style entry.
const STYLE_LEN: usize = 2 + 16;
const ROW_HEADER_LEN: usize = 3;
/// Row (`u16`), column (`u16`), codepoint count (`u16`).
const GRAPHEME_HEADER_LEN: usize = 6;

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

fn crc32c_update(mut crc: u32, bytes: &[u8]) -> u32 {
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

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn reserve(out: &mut Vec<u8>, additional: usize) -> Result<(), SnapshotError> {
    out.try_reserve_exact(additional).map_err(|_| SnapshotError::Vt(VtError::OutOfMemory))
}

/// Writes a record to PSRAM.
struct RecordWriter<'a, P> {
    psram: &'a mut P,
    at: usize,
    /// Of what was written, for an initial value of 0.
    crc: u32,
}

impl<P: PsramStore> RecordWriter<'_, P> {
    fn write(&mut self, bytes: &[u8]) -> Result<(), SnapshotError> {
        if !self.psram.write(self.at, bytes) {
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
}

/// One PAGE record on its way into PSRAM.
pub struct PageSpill {
    /// Where the payload starts, just past the room for a record header.
    addr: usize,
    len: usize,
    written: usize,
    crc: u32,
    expected_crc: u32,
}

impl PageSpill {
    /// `header` is the record header that announced the payload. The record is stored at `addr`.
    #[must_use]
    pub fn new(header: &[u8; RECORD_HEADER_LEN], addr: usize) -> Self {
        Self {
            addr: addr + RECORD_HEADER_LEN,
            len: u32_at(header, 2) as usize,
            written: 0,
            crc: crc32c_update(!0, &header[..6]),
            expected_crc: u32_at(header, 6),
        }
    }

    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.written == self.len
    }

    #[must_use]
    pub fn written(&self) -> usize {
        self.written
    }

    /// Stores as much of `bytes` as still belongs to this record and returns that length.
    ///
    /// # Errors
    /// If the PSRAM fails.
    pub fn push<P: PsramStore>(
        &mut self,
        psram: &mut P,
        bytes: &[u8],
    ) -> Result<usize, SnapshotError> {
        let n = bytes.len().min(self.len - self.written);
        if !psram.write(self.addr + self.written, &bytes[..n]) {
            return Err(SnapshotError::TooLarge);
        }
        self.crc = crc32c_update(self.crc, &bytes[..n]);
        self.written += n;
        Ok(n)
    }

    fn read<P: PsramStore>(
        &self,
        psram: &mut P,
        at: usize,
        dst: &mut [u8],
    ) -> Result<(), SnapshotError> {
        if at.checked_add(dst.len()).is_none_or(|end| end > self.len)
            || !psram.read(self.addr + at, dst)
        {
            return Err(SnapshotError::InvalidEnvelope);
        }
        Ok(())
    }

    /// Offset just past the hyperlink table that starts at `at`.
    fn skip_hyperlinks<P: PsramStore>(
        &self,
        psram: &mut P,
        mut at: usize,
        count: u16,
    ) -> Result<usize, SnapshotError> {
        for _ in 0..count {
            // ID (`u16`), kind (`u8`), then the implicit ID or the explicit ID's length.
            let mut head = [0u8; 7];
            self.read(psram, at, &mut head)?;
            at += head.len();
            match head[2] {
                1 => {}
                2 => at = at.saturating_add(u32_at(&head, 3) as usize),
                _ => return Err(SnapshotError::InvalidEnvelope),
            }
            let mut uri_len = [0u8; 4];
            self.read(psram, at, &mut uri_len)?;
            at = (at + 4).saturating_add(u32::from_le_bytes(uri_len) as usize);
        }
        Ok(at)
    }

    /// Offset just past `count` rows that start at `at`.
    fn skip_rows<P: PsramStore>(
        &self,
        psram: &mut P,
        mut at: usize,
        count: u16,
    ) -> Result<usize, SnapshotError> {
        for _ in 0..count {
            let mut head = [0u8; ROW_HEADER_LEN];
            self.read(psram, at, &mut head)?;
            at += ROW_HEADER_LEN + row_cells_len(&head);
        }
        Ok(at)
    }

    /// Replaces the record in PSRAM with a complete one that has only the last `keep_rows` rows.
    /// Returns its length.
    ///
    /// Hyperlinks are dropped, as the embedded libghostty-vt build has no room for them.
    ///
    /// # Errors
    /// If the page is damaged, or the PSRAM fails.
    pub fn finish<P: PsramStore>(
        self,
        psram: &mut P,
        keep_rows: u16,
    ) -> Result<usize, SnapshotError> {
        if !self.is_complete() || !self.crc != self.expected_crc {
            return Err(SnapshotError::InvalidEnvelope);
        }
        let mut header = [0u8; PAGE_HEADER_LEN];
        self.read(psram, 0, &mut header)?;
        let rows = u16_at(&header, 2);
        let style_count = u16_at(&header, 4);
        let skipped = rows.saturating_sub(keep_rows);
        let kept = rows - skipped;
        check_size(u16_at(&header, 0), kept)?;

        let styles_end = PAGE_HEADER_LEN + style_count as usize * STYLE_LEN;
        let rows_start = self.skip_hyperlinks(psram, styles_end, u16_at(&header, 6))?;
        let kept_start = self.skip_rows(psram, rows_start, skipped)?;
        let kept_end = self.skip_rows(psram, kept_start, kept)?;

        let mut grid = Vec::new();
        reserve(&mut grid, kept_end - kept_start)?;
        grid.resize(kept_end - kept_start, 0);
        self.read(psram, kept_start, &mut grid)?;
        let used_styles = clean_grid(&mut grid, kept)?;

        // Everything moves towards the start of the record, so this never overwrites what is still
        // to be read. The headers come last, as they have the counts and the checksum.
        let body = self.addr + PAGE_HEADER_LEN;
        let mut out = RecordWriter { psram, at: body, crc: 0 };
        let mut kept_styles = 0u16;
        let mut block = [0u8; STYLE_LEN * 16];
        let mut at = PAGE_HEADER_LEN;
        while at < styles_end {
            let n = block.len().min(styles_end - at);
            self.read(out.psram, at, &mut block[..n])?;
            let mut kept_len = 0;
            for style in (0..n).step_by(STYLE_LEN) {
                if used_styles.binary_search(&u16_at(&block, style)).is_ok() {
                    block.copy_within(style..style + STYLE_LEN, kept_len);
                    kept_len += STYLE_LEN;
                    kept_styles += 1;
                }
            }
            out.write(&block[..kept_len])?;
            at += n;
        }
        out.write(&grid)?;
        drop(grid);
        self.copy_graphemes(&mut out, kept_end, skipped)?;
        let (end, body_crc) = (out.at, out.crc);

        header[2..4].copy_from_slice(&kept.to_le_bytes());
        header[4..6].copy_from_slice(&kept_styles.to_le_bytes());
        header[6..8].fill(0);
        let mut record = [0u8; RECORD_HEADER_LEN];
        record[..2].copy_from_slice(&TAG_PAGE.to_le_bytes());
        record[2..6].copy_from_slice(&to_u32(end - self.addr).to_le_bytes());
        let crc = crc32c_update(crc32c_update(!0, &record[..6]), &header);
        let crc = !(crc32c_over_zeros(crc, end - body) ^ body_crc);
        record[6..].copy_from_slice(&crc.to_le_bytes());
        let start = self.addr - RECORD_HEADER_LEN;
        if !psram.write(start, &record) || !psram.write(self.addr, &header) {
            return Err(SnapshotError::TooLarge);
        }
        Ok(end - start)
    }

    /// Copies the grapheme suffixes of rows from `skipped` on, renumbered to the kept rows.
    fn copy_graphemes<P: PsramStore>(
        &self,
        out: &mut RecordWriter<P>,
        at: usize,
        skipped: u16,
    ) -> Result<(), SnapshotError> {
        let mut count = [0u8; 4];
        self.read(out.psram, at, &mut count)?;
        let mut at = at + 4;
        let count_at = out.at;
        out.write(&[0; 4])?;
        let mut kept = 0u32;
        let mut block = [0u8; 64];
        for _ in 0..u32::from_le_bytes(count) {
            let mut head = [0u8; GRAPHEME_HEADER_LEN];
            self.read(out.psram, at, &mut head)?;
            at += GRAPHEME_HEADER_LEN;
            let end = at + u16_at(&head, 4) as usize * 4;
            if let Some(row) = u16_at(&head, 0).checked_sub(skipped) {
                head[..2].copy_from_slice(&row.to_le_bytes());
                out.write(&head)?;
                while at < end {
                    let text = &mut block[..(end - at).min(64)];
                    self.read(out.psram, at, text)?;
                    out.write(text)?;
                    at += text.len();
                }
                kept += 1;
            }
            at = end;
        }
        out.replace_zeros(count_at, &kept.to_le_bytes())
    }
}

fn row_cells_len(row_header: &[u8]) -> usize {
    let cell_width = 1usize << ((row_header[0] >> 4) & 0b11);
    u16_at(row_header, 1) as usize * cell_width
}

/// Clears hyperlinks from encoded rows and returns the sorted IDs of the styles they use.
fn clean_grid(grid: &mut [u8], rows: u16) -> Result<Vec<u16>, SnapshotError> {
    const HYPERLINK_FLAG: u64 = 1 << 45;
    const HYPERLINK_ID: u64 = 0xFFFF << 48;

    let mut used: Vec<u16> = Vec::new();
    let mut at = 0;
    for _ in 0..rows {
        let head = &grid[at..at + ROW_HEADER_LEN];
        let cell_width = 1usize << ((head[0] >> 4) & 0b11);
        let cells = at + ROW_HEADER_LEN..at + ROW_HEADER_LEN + row_cells_len(head);
        at = cells.end;
        // Narrower cells carry only a codepoint.
        if cell_width < 4 {
            continue;
        }
        let mut last = 0u16;
        for cell in grid[cells].chunks_exact_mut(cell_width) {
            let mut word = [0u8; 8];
            word[..cell_width].copy_from_slice(cell);
            let word = u64::from_le_bytes(word);
            if cell_width == 8 {
                let unlinked = word & !(HYPERLINK_FLAG | HYPERLINK_ID);
                cell.copy_from_slice(&unlinked.to_le_bytes());
            }
            let style = (word >> 26 & 0xFFFF) as u16;
            if style != last {
                last = style;
                if let Err(i) = used.binary_search(&style)
                    && style != 0
                {
                    used.try_reserve(1).map_err(|_| SnapshotError::Vt(VtError::OutOfMemory))?;
                    used.insert(i, style);
                }
            }
        }
    }
    Ok(used)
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
