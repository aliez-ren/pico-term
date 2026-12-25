//! Streaming `GHOSTSNP\x01\x00` snapshot boundary detector for `rex.data.terminal.v1`.
//!
//! When `max_history_pages == Some(0)` (viewport-only mode, used on RP2350 and the
//! simulator), decodes `pico_rex_vt::Terminal` as soon as the `READY` record (`tag == 5`)
//! arrives, immediately frees the prefix buffer, and streams/skips all subsequent
//! scrollback history records until `FINISH` (`tag == 6`) with zero heap allocation—
//! allowing arbitrarily large server scrollback histories to open cleanly on 520 KiB SRAM.

use alloc::vec::Vec;
use pico_rex_vt::{Terminal, VtError};

const ENVELOPE: &[u8; 10] = b"GHOSTSNP\x01\x00";
const RECORD_HEADER_LEN: usize = 10;
const TAG_READY: u16 = 5;
const TAG_FINISH: u16 = 6;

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
        /// Raw snapshot bytes (populated only when full-history buffering is enabled).
        snapshot_bytes: Vec<u8>,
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

enum Phase {
    /// Accumulating records up to `TAG_READY` (if `max_history_pages == Some(0)`)
    /// or `TAG_FINISH` (otherwise).
    Buffering { buf: Vec<u8>, scan: usize },
    /// Viewport already decoded and handed to the caller at `TAG_READY`; skipping
    /// history records in-place with zero heap allocation until `TAG_FINISH` completes.
    SkippingToFinish {
        hdr: [u8; RECORD_HEADER_LEN],
        hdr_len: usize,
        skip_body: usize,
        finish_seen: bool,
        total_bytes: usize,
    },
}

pub struct SnapshotAssembler {
    phase: Phase,
    max_bytes: usize,
    max_history_pages: Option<usize>,
}

impl SnapshotAssembler {
    pub fn new(max_bytes: usize, max_history_pages: Option<usize>) -> Self {
        Self {
            phase: Phase::Buffering {
                buf: Vec::new(),
                scan: 0,
            },
            max_bytes,
            max_history_pages,
        }
    }

    /// Total snapshot bytes seen so far (useful for progress indication while skipping history).
    pub fn total_bytes(&self) -> usize {
        match &self.phase {
            Phase::Buffering { buf, .. } => buf.len(),
            Phase::SkippingToFinish { total_bytes, .. } => *total_bytes,
        }
    }

    /// Feeds the next binary chunk from `/api/data`.
    ///
    /// In viewport-only mode (`max_history_pages == Some(0)`), emits [`SnapshotEvent::Ready`]
    /// as soon as `TAG_READY` arrives (so the terminal renders in ~200ms even for multi-MB
    /// scrollback panes), followed by [`SnapshotEvent::Finished`] once `TAG_FINISH` passes.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Option<SnapshotEvent>, SnapshotError> {
        let viewport_only = self.max_history_pages == Some(0);

        match &mut self.phase {
            Phase::SkippingToFinish { .. } => self.skip_to_finish(chunk),
            Phase::Buffering { buf, scan } => {
                // In viewport-only mode, allow `chunk` to extend slightly past `READY`
                // while we locate the `TAG_READY` boundary, then immediately trim & free.
                let limit = if viewport_only {
                    self.max_bytes.saturating_add(chunk.len())
                } else {
                    self.max_bytes
                };
                if buf.len().saturating_add(chunk.len()) > limit {
                    return Err(SnapshotError::TooLarge);
                }
                if buf.capacity().saturating_sub(buf.len()) < chunk.len() {
                    let extra = chunk.len().max(4096).min(limit.saturating_sub(buf.len()));
                    if buf.try_reserve_exact(extra).is_err() {
                        buf.try_reserve_exact(chunk.len())
                            .map_err(|_| SnapshotError::TooLarge)?;
                    }
                }
                buf.extend_from_slice(chunk);

                if *scan == 0 {
                    if buf.len() < ENVELOPE.len() {
                        return Ok(None);
                    }
                    if &buf[..10] != ENVELOPE {
                        return Err(SnapshotError::InvalidEnvelope);
                    }
                    *scan = 10;
                }

                while buf.len() >= *scan + RECORD_HEADER_LEN {
                    let hdr = &buf[*scan..*scan + RECORD_HEADER_LEN];
                    let tag = u16::from_le_bytes([hdr[0], hdr[1]]);
                    let len = u32::from_le_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]) as usize;
                    if len > self.max_bytes.saturating_sub(*scan + RECORD_HEADER_LEN) {
                        return Err(SnapshotError::TooLarge);
                    }
                    let end = *scan + RECORD_HEADER_LEN + len;
                    if end > buf.len() {
                        return Ok(None);
                    }
                    *scan = end;

                    if viewport_only && tag == TAG_READY {
                        let (terminal, _consumed) =
                            Terminal::from_snapshot(&buf[..end], Some(0))
                                .map_err(SnapshotError::Vt)?;
                        let leftover = try_clone_slice(&buf[end..])?;
                        // Immediately drop `buf` before skipping history records!
                        self.phase = Phase::SkippingToFinish {
                            hdr: [0u8; RECORD_HEADER_LEN],
                            hdr_len: 0,
                            skip_body: 0,
                            finish_seen: false,
                            total_bytes: end,
                        };
                        return match self.skip_to_finish(&leftover)? {
                            Some(SnapshotEvent::Finished {
                                tail_vt,
                                total_bytes,
                            }) => Ok(Some(SnapshotEvent::Ready {
                                terminal,
                                tail_vt,
                                snapshot_bytes: Vec::new(),
                                total_bytes,
                                history_pending: false,
                            })),
                            _ => Ok(Some(SnapshotEvent::Ready {
                                terminal,
                                tail_vt: Vec::new(),
                                snapshot_bytes: Vec::new(),
                                total_bytes: self.total_bytes(),
                                history_pending: true,
                            })),
                        };
                    }

                    if tag == TAG_FINISH {
                        let (terminal, _consumed) =
                            Terminal::from_snapshot(&buf[..end], self.max_history_pages)
                                .map_err(SnapshotError::Vt)?;
                        let tail_vt = try_clone_slice(&buf[end..])?;
                        let mut snapshot_bytes = core::mem::take(buf);
                        snapshot_bytes.truncate(end);
                        *scan = 0;
                        return Ok(Some(SnapshotEvent::Ready {
                            terminal,
                            tail_vt,
                            snapshot_bytes,
                            total_bytes: end,
                            history_pending: false,
                        }));
                    }
                }

                if buf.len() > self.max_bytes {
                    return Err(SnapshotError::TooLarge);
                }
                Ok(None)
            }
        }
    }

    fn skip_to_finish(&mut self, mut slice: &[u8]) -> Result<Option<SnapshotEvent>, SnapshotError> {
        let Phase::SkippingToFinish {
            hdr,
            hdr_len,
            skip_body,
            finish_seen,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_to_finish_handles_huge_history_with_zero_buffering() {
        let mut asm = SnapshotAssembler {
            phase: Phase::SkippingToFinish {
                hdr: [0u8; RECORD_HEADER_LEN],
                hdr_len: 0,
                skip_body: 0,
                finish_seen: false,
                total_bytes: 1000,
            },
            max_bytes: 32 * 1024,
            max_history_pages: Some(0),
        };

        // Feed a 256 KiB history record (tag=3) + FINISH (tag=6) + live tail_vt in 137-byte chunks
        let mut stream = Vec::new();
        stream.extend_from_slice(&3u16.to_le_bytes());
        stream.extend_from_slice(&(256 * 1024u32).to_le_bytes());
        stream.extend_from_slice(&0u32.to_le_bytes());
        stream.resize(stream.len() + 256 * 1024, 0xAA);
        stream.extend_from_slice(&TAG_FINISH.to_le_bytes());
        stream.extend_from_slice(&0u32.to_le_bytes());
        stream.extend_from_slice(&0u32.to_le_bytes());
        stream.extend_from_slice(b"LIVE_VT_TAIL");

        let mut finished = None;
        for chunk in stream.chunks(137) {
            if let Some(ev) = asm.push(chunk).unwrap() {
                finished = Some(ev);
                break;
            }
        }
        match finished.expect("must finish after 256 KiB history") {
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
