//! Streaming `GHOSTSNP\x01\x00` snapshot boundary detector for `rex.data.terminal.v1`.
//!
//! Accumulates the initial binary snapshot frames until the FINISH record (`tag == 6`),
//! restores a `pico_rex_vt::Terminal` with a configurable history-page cap (so RP2350
//! only keeps the active viewport in SRAM), and yields any trailing live VT bytes.

use alloc::vec::Vec;
use pico_rex_vt::{Terminal, VtError};

const ENVELOPE: &[u8; 10] = b"GHOSTSNP\x01\x00";
const RECORD_HEADER_LEN: usize = 10;
const TAG_FINISH: u16 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotError {
    InvalidEnvelope,
    TooLarge,
    Vt(VtError),
}

pub struct SnapshotResult {
    pub terminal: Terminal,
    pub tail_vt: Vec<u8>,
    pub snapshot_bytes: Vec<u8>,
}

pub struct SnapshotAssembler {
    buf: Vec<u8>,
    scan: usize,
    max_bytes: usize,
    max_history_pages: Option<usize>,
}

impl SnapshotAssembler {
    pub fn new(max_bytes: usize, max_history_pages: Option<usize>) -> Self {
        Self {
            buf: Vec::new(),
            scan: 0,
            max_bytes,
            max_history_pages,
        }
    }

    /// Feeds the next binary chunk from `/api/data`.
    /// Returns `Ok(Some(SnapshotResult))` once the FINISH record has arrived and decoded.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Option<SnapshotResult>, SnapshotError> {
        if self.buf.len().saturating_add(chunk.len()) > self.max_bytes {
            return Err(SnapshotError::TooLarge);
        }
        self.buf.extend_from_slice(chunk);

        if self.scan == 0 {
            if self.buf.len() < ENVELOPE.len() {
                return Ok(None);
            }
            if &self.buf[..10] != ENVELOPE {
                return Err(SnapshotError::InvalidEnvelope);
            }
            self.scan = 10;
        }

        while self.buf.len() >= self.scan + RECORD_HEADER_LEN {
            let hdr = &self.buf[self.scan..self.scan + RECORD_HEADER_LEN];
            let tag = u16::from_le_bytes([hdr[0], hdr[1]]);
            let len = u32::from_le_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]) as usize;
            if len > self.max_bytes.saturating_sub(self.scan + RECORD_HEADER_LEN) {
                return Err(SnapshotError::TooLarge);
            }
            let end = self.scan + RECORD_HEADER_LEN + len;
            if end > self.buf.len() {
                return Ok(None);
            }
            self.scan = end;

            if tag == TAG_FINISH {
                let (terminal, _consumed) =
                    Terminal::from_snapshot(&self.buf[..end], self.max_history_pages)
                        .map_err(SnapshotError::Vt)?;
                let tail_vt = self.buf[end..].to_vec();
                let mut snapshot_bytes = core::mem::take(&mut self.buf);
                snapshot_bytes.truncate(end);
                self.scan = 0;
                return Ok(Some(SnapshotResult {
                    terminal,
                    tail_vt,
                    snapshot_bytes,
                }));
            }
        }

        Ok(None)
    }
}
