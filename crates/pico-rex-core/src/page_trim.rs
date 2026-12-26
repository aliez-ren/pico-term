//! Shrinks a `GHOSTSNP` PAGE record to the rows and styles the live screen needs.
//!
//! Rex server sends the native page that holds the active area whole. That page also carries up
//! to ~600 rows of older history and every style those rows use, so with colorful output a single
//! record reaches 400 KiB: more than the RP2350's whole heap. [`PageSpill`] streams such a record
//! into PSRAM instead, then [`PageSpill::finish`] builds an equivalent record in SRAM that keeps
//! only the newest rows. The formats are documented in libghostty-vt's
//! `src/terminal/snapshot/{record,page,grid}.zig`.

use alloc::vec::Vec;
use pico_rex_vt::VtError;

use crate::psram::PsramStore;
use crate::snapshot_stream::{RECORD_HEADER_LEN, SnapshotError, TAG_PAGE};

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
        let mut c = i as u32;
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
        crc = CRC32C[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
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
    out.try_reserve_exact(additional)
        .map_err(|_| SnapshotError::Vt(VtError::OutOfMemory))
}

/// One PAGE record on its way into PSRAM.
pub struct PageSpill {
    addr: usize,
    len: usize,
    written: usize,
    crc: u32,
    expected_crc: u32,
}

impl PageSpill {
    /// `header` is the record header that announced a payload to store at `addr`.
    pub fn new(header: &[u8; RECORD_HEADER_LEN], addr: usize) -> Self {
        Self {
            addr,
            len: u32_at(header, 2) as usize,
            written: 0,
            crc: crc32c_update(!0, &header[..6]),
            expected_crc: u32_at(header, 6),
        }
    }

    pub fn is_complete(&self) -> bool {
        self.written == self.len
    }

    pub fn written(&self) -> usize {
        self.written
    }

    /// Stores as much of `bytes` as still belongs to this record and returns that length.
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

    /// Appends a complete PAGE record with only the last `keep_rows` rows to `out`.
    ///
    /// Hyperlinks are dropped, as the embedded libghostty-vt build has no room for them.
    pub fn finish<P: PsramStore>(
        self,
        psram: &mut P,
        keep_rows: u16,
        out: &mut Vec<u8>,
    ) -> Result<(), SnapshotError> {
        if !self.is_complete() || !self.crc != self.expected_crc {
            return Err(SnapshotError::InvalidEnvelope);
        }
        let mut header = [0u8; PAGE_HEADER_LEN];
        self.read(psram, 0, &mut header)?;
        let rows = u16_at(&header, 2);
        let style_count = u16_at(&header, 4);
        let skipped = rows.saturating_sub(keep_rows);
        let kept = rows - skipped;

        let styles_end = PAGE_HEADER_LEN + style_count as usize * STYLE_LEN;
        let rows_start = self.skip_hyperlinks(psram, styles_end, u16_at(&header, 6))?;
        let kept_start = self.skip_rows(psram, rows_start, skipped)?;
        let kept_end = self.skip_rows(psram, kept_start, kept)?;

        let mut grid = Vec::new();
        reserve(&mut grid, kept_end - kept_start)?;
        grid.resize(kept_end - kept_start, 0);
        self.read(psram, kept_start, &mut grid)?;
        let used_styles = clean_grid(&mut grid, kept)?;

        let record_start = out.len();
        reserve(
            out,
            RECORD_HEADER_LEN + PAGE_HEADER_LEN + used_styles.len() * STYLE_LEN + grid.len() + 4,
        )?;
        out.extend_from_slice(&TAG_PAGE.to_le_bytes());
        out.extend_from_slice(&[0u8; RECORD_HEADER_LEN - 2]);
        out.extend_from_slice(&header);

        let mut kept_styles = 0u16;
        let mut block = [0u8; STYLE_LEN * 16];
        let mut at = PAGE_HEADER_LEN;
        while at < styles_end {
            let n = block.len().min(styles_end - at);
            self.read(psram, at, &mut block[..n])?;
            for style in block[..n].chunks_exact(STYLE_LEN) {
                if used_styles.binary_search(&u16_at(style, 0)).is_ok() {
                    // Within the reservation unless the server repeats an ID.
                    reserve(out, STYLE_LEN)?;
                    out.extend_from_slice(style);
                    kept_styles += 1;
                }
            }
            at += n;
        }
        reserve(out, grid.len() + 4)?;
        out.extend_from_slice(&grid);
        drop(grid);
        self.copy_graphemes(psram, kept_end, skipped, out)?;

        let page = record_start + RECORD_HEADER_LEN;
        out[page + 2..page + 4].copy_from_slice(&kept.to_le_bytes());
        out[page + 4..page + 6].copy_from_slice(&kept_styles.to_le_bytes());
        out[page + 6..page + 8].fill(0);

        let len = (out.len() - page) as u32;
        out[record_start + 2..record_start + 6].copy_from_slice(&len.to_le_bytes());
        let crc = crc32c_update(!0, &out[record_start..record_start + 6]);
        let crc = !crc32c_update(crc, &out[page..]);
        out[record_start + 6..page].copy_from_slice(&crc.to_le_bytes());
        Ok(())
    }

    /// Copies the grapheme suffixes of rows from `skipped` on, renumbered to the kept rows.
    fn copy_graphemes<P: PsramStore>(
        &self,
        psram: &mut P,
        at: usize,
        skipped: u16,
        out: &mut Vec<u8>,
    ) -> Result<(), SnapshotError> {
        let mut count = [0u8; 4];
        self.read(psram, at, &mut count)?;
        let mut at = at + 4;
        let count_at = out.len();
        out.extend_from_slice(&count);
        let mut kept = 0u32;
        for _ in 0..u32::from_le_bytes(count) {
            let mut head = [0u8; GRAPHEME_HEADER_LEN];
            self.read(psram, at, &mut head)?;
            at += GRAPHEME_HEADER_LEN;
            let len = u16_at(&head, 4) as usize * 4;
            if let Some(row) = u16_at(&head, 0).checked_sub(skipped) {
                out.try_reserve(GRAPHEME_HEADER_LEN + len)
                    .map_err(|_| SnapshotError::Vt(VtError::OutOfMemory))?;
                out.extend_from_slice(&row.to_le_bytes());
                out.extend_from_slice(&head[2..]);
                let text_at = out.len();
                out.resize(text_at + len, 0);
                self.read(psram, at, &mut out[text_at..])?;
                kept += 1;
            }
            at += len;
        }
        out[count_at..count_at + 4].copy_from_slice(&kept.to_le_bytes());
        Ok(())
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
            let style = (word >> 26) as u16;
            if style != last {
                last = style;
                if let Err(i) = used.binary_search(&style)
                    && style != 0
                {
                    used.try_reserve(1)
                        .map_err(|_| SnapshotError::Vt(VtError::OutOfMemory))?;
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
    use pico_rex_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        crc32c_matches_the_published_check_value,
    ];

    fn crc32c_matches_the_published_check_value() {
        assert_eq!(!crc32c_update(!0, b"123456789"), 0xE306_9283);
    }
}
