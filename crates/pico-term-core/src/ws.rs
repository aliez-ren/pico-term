//! Minimal `#![no_std]` + `alloc` RFC 6455 WebSocket client framing & handshake.
//!
//! Transport-agnostic: the caller moves the bytes.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use base64::{Engine, engine::general_purpose::STANDARD};
use pico_term_vt::num::{to_u8, to_u16};

use crate::rex_output::RexOutput;

pub const OP_CONT: u8 = 0x0;
pub const OP_TEXT: u8 = 0x1;
pub const OP_BINARY: u8 = 0x2;
pub const OP_CLOSE: u8 = 0x8;
pub const OP_PING: u8 = 0x9;
pub const OP_PONG: u8 = 0xA;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsError {
    BadHandshake,
    FrameTooLarge,
    Protocol,
    InvalidUtf8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsMessage {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(u16),
}

/// Builds an HTTP/1.1 WebSocket upgrade request with a caller-supplied 16-byte nonce.
#[must_use]
pub fn build_upgrade_request(
    host_header: &str,
    path: &str,
    subprotocol: &str,
    nonce: &[u8; 16],
    compress: bool,
) -> String {
    let key = STANDARD.encode(nonce);
    let extensions = if compress {
        // Each message by itself, so that nothing has to be kept in between.
        "Sec-WebSocket-Extensions: permessage-deflate; server_no_context_takeover; client_no_context_takeover\r\n"
    } else {
        ""
    };
    format!(
        "GET {path} HTTP/1.1\r\n\
         Host: {host_header}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {key}\r\n\
         Sec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Protocol: {subprotocol}\r\n\
         {extensions}\r\n"
    )
}

/// Whether the server agreed to compress, given its HTTP response header.
#[must_use]
pub fn is_compression_accepted(header: &[u8]) -> bool {
    header.split(|&byte| byte == b'\n').any(|line| {
        let mut parts = line.splitn(2, |&byte| byte == b':');
        let (name, value) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        name.eq_ignore_ascii_case(b"Sec-WebSocket-Extensions")
            && value.trim_ascii_start().starts_with(b"permessage-deflate")
    })
}

/// Checks whether `buf` contains a complete HTTP response header (`\r\n\r\n`).
/// Returns `Ok(Some(header_end_offset))` if HTTP 101 Switching Protocols succeeded,
/// `Ok(None)` if more bytes are needed, or `Err(WsError::BadHandshake)` if rejected.
///
/// # Errors
/// If the server refuses, or its answer is too long.
pub fn parse_upgrade_response(buf: &[u8]) -> Result<Option<usize>, WsError> {
    let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        if buf.len() > 4096 {
            return Err(WsError::BadHandshake);
        }
        return Ok(None);
    };
    let head = core::str::from_utf8(&buf[..pos]).map_err(|_| WsError::BadHandshake)?;
    let status_line = head.lines().next().ok_or(WsError::BadHandshake)?;
    if !status_line.starts_with("HTTP/1.1 101") && !status_line.starts_with("HTTP/1.0 101") {
        return Err(WsError::BadHandshake);
    }
    Ok(Some(pos + 4))
}

/// Encodes a single masked RFC 6455 client-to-server frame.
#[must_use]
pub fn encode_client_frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let len = payload.len();
    let header_len = if len < 126 {
        2 + 4
    } else if len <= 65535 {
        4 + 4
    } else {
        10 + 4
    };
    let mut out = Vec::with_capacity(header_len + len);
    out.push(0x80 | (opcode & 0x0F));
    if len < 126 {
        out.push(0x80 | to_u8(len));
    } else if len <= 65535 {
        out.push(0x80 | 0x7E);
        out.extend_from_slice(&to_u16(len).to_be_bytes());
    } else {
        out.push(0x80 | 0x7F);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        out.push(b ^ mask[i & 3]);
    }
    out
}

#[must_use]
pub fn encode_text(text: &str, mask: [u8; 4]) -> Vec<u8> {
    encode_client_frame(OP_TEXT, text.as_bytes(), mask)
}

#[must_use]
pub fn encode_binary(data: &[u8], mask: [u8; 4]) -> Vec<u8> {
    encode_client_frame(OP_BINARY, data, mask)
}

#[must_use]
pub fn encode_pong(payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    encode_client_frame(OP_PONG, payload, mask)
}

#[must_use]
pub fn encode_close(code: u16, mask: [u8; 4]) -> Vec<u8> {
    encode_client_frame(OP_CLOSE, &code.to_be_bytes(), mask)
}

struct FrameHeader {
    /// The opcode and the flags.
    b0: u8,
    masked: bool,
    /// Where the mask begins, or the payload if there is none.
    start: usize,
    /// Of the payload.
    len: usize,
}

/// Streaming RFC 6455 frame & fragmented-message decoder.
pub struct WsDecoder {
    buf: Vec<u8>,
    max_frame_bytes: usize,
    frag_opcode: Option<u8>,
    frag_buf: Vec<u8>,
    stream_bin_remaining: usize,
    /// The binary message being streamed is compressed, and this frame is its last.
    stream_compressed: bool,
    stream_fin: bool,
    rex_output: Option<RexOutput>,
}

impl WsDecoder {
    #[must_use]
    pub fn new(max_frame_bytes: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_frame_bytes,
            frag_opcode: None,
            frag_buf: Vec::new(),
            stream_bin_remaining: 0,
            stream_compressed: false,
            stream_fin: false,
            rex_output: None,
        }
    }

    /// From now on [`Self::next_stream_event`] returns what `output` makes of the messages.
    pub fn set_rex_output(&mut self, output: RexOutput) {
        self.rex_output = Some(output);
    }

    #[must_use]
    pub const fn rex_output(&self) -> Option<&RexOutput> {
        self.rex_output.as_ref()
    }

    /// Adds what was received. Returns `Err(WsError::FrameTooLarge)` if there is no memory for it,
    /// instead of a panic.
    ///
    /// # Errors
    /// If there is not enough memory.
    pub fn try_push_bytes(&mut self, data: &[u8]) -> Result<(), WsError> {
        if self.buf.capacity() - self.buf.len() < data.len() {
            // Grow to the size of the frame being received. Doubling instead asks for one block
            // of up to twice that size, which a fragmented heap may not have.
            let whole = self.buffered_frame_len().saturating_sub(self.buf.len());
            if whole <= data.len() || self.buf.try_reserve_exact(whole).is_err() {
                self.buf.try_reserve_exact(data.len()).map_err(|_| WsError::FrameTooLarge)?;
            }
        }
        self.buf.extend_from_slice(data);
        Ok(())
    }

    /// The header at the start of the buffer, or `None` if some of it is missing.
    fn frame_header(&self) -> Result<Option<FrameHeader>, WsError> {
        let Some((&[b0, b1], rest)) = self.buf.split_first_chunk() else {
            return Ok(None);
        };
        let (start, len) = match (b1 & 0x7F, rest.first_chunk(), rest.first_chunk()) {
            (126, Some(&len), _) => (4, u16::from_be_bytes(len).into()),
            (127, _, Some(&len)) => {
                let len = u64::from_be_bytes(len);
                (10, usize::try_from(len).map_err(|_| WsError::FrameTooLarge)?)
            }
            (126.., ..) => return Ok(None),
            (len, ..) => (2, len.into()),
        };
        Ok(Some(FrameHeader { b0, masked: b1 & 0x80 != 0, start, len }))
    }

    /// Total length of the frame at the start of the buffer if [`Self::next_message`] would wait
    /// for all of it, otherwise 0.
    fn buffered_frame_len(&self) -> usize {
        let len = match self.frame_header() {
            // Those with a longer header.
            Ok(Some(frame)) if self.stream_bin_remaining == 0 && frame.start > 2 => {
                frame.start.saturating_add(frame.len)
            }
            _ => 0,
        };
        if len > self.max_frame_bytes { 0 } else { len }
    }

    fn maybe_shrink_buf(&mut self) {
        if self.buf.is_empty() && self.buf.capacity() > 1024 {
            self.buf = Vec::new();
        }
    }

    /// Streaming decoder for binary data channels (`/api/data`): yields unmasked
    /// server->client binary frame payloads incrementally as bytes arrive without
    /// ever buffering a whole 64 KiB+ WebSocket frame in SRAM.
    ///
    /// # Errors
    /// If the server breaks the protocol, or a frame is too large.
    pub fn next_stream_event(&mut self) -> Result<Option<WsMessage>, WsError> {
        loop {
            if let Some(output) = &mut self.rex_output
                && let Some(chunk) = output.next_chunk().map_err(|_| WsError::Protocol)?
            {
                return Ok(Some(WsMessage::Binary(chunk)));
            }
            match (self.next_stream_part()?, &mut self.rex_output) {
                (Some(WsMessage::Binary(part)), Some(output)) => {
                    let ends = self.stream_fin && self.stream_bin_remaining == 0;
                    output.push(part, self.stream_compressed, ends);
                }
                (event, _) => return Ok(event),
            }
        }
    }

    fn next_stream_part(&mut self) -> Result<Option<WsMessage>, WsError> {
        loop {
            if self.stream_bin_remaining > 0 {
                if self.buf.is_empty() {
                    return Ok(None);
                }
                let n = self.buf.len().min(self.stream_bin_remaining);
                let mut chunk = Vec::new();
                chunk.try_reserve_exact(n).map_err(|_| WsError::FrameTooLarge)?;
                chunk.extend_from_slice(&self.buf[..n]);
                self.buf.drain(..n);
                self.maybe_shrink_buf();
                self.stream_bin_remaining -= n;
                return Ok(Some(WsMessage::Binary(chunk)));
            }

            let Some(FrameHeader { b0, masked, start, len }) = self.frame_header()? else {
                return Ok(None);
            };
            let opcode = b0 & 0x0F;
            if !masked && (opcode == OP_BINARY || opcode == OP_CONT) {
                self.buf.drain(..start);
                self.maybe_shrink_buf();
                self.stream_bin_remaining = len;
                self.stream_fin = b0 & 0x80 != 0;
                if opcode == OP_BINARY {
                    self.stream_compressed = b0 & 0x40 != 0;
                }
                if len == 0 && self.stream_compressed {
                    // It may still end a message.
                    return Ok(Some(WsMessage::Binary(Vec::new())));
                }
                continue;
            }

            return self.next_message();
        }
    }

    /// Pops the next complete WebSocket message if available in the internal buffer.
    ///
    /// # Errors
    /// If the server breaks the protocol, or a frame is too large.
    pub fn next_message(&mut self) -> Result<Option<WsMessage>, WsError> {
        loop {
            let Some(FrameHeader { b0, masked, start, len }) = self.frame_header()? else {
                return Ok(None);
            };
            let fin = (b0 & 0x80) != 0;
            let opcode = b0 & 0x0F;
            if len > self.max_frame_bytes {
                return Err(WsError::FrameTooLarge);
            }

            let mask_len = if masked { 4 } else { 0 };
            let total_len = start + mask_len + len;
            if self.buf.len() < total_len {
                return Ok(None);
            }

            let rest = self.buf.len() - total_len;
            let in_place = !masked && len > 1024 && rest < len;
            let mut payload = Vec::new();
            payload
                .try_reserve_exact(if in_place { rest } else { len })
                .map_err(|_| WsError::FrameTooLarge)?;
            if in_place {
                // There may not be the memory for a long one twice.
                payload.extend_from_slice(&self.buf[total_len..]);
                core::mem::swap(&mut self.buf, &mut payload);
                payload.truncate(total_len);
                payload.drain(..start);
            } else {
                payload.extend_from_slice(&self.buf[start + mask_len..total_len]);
            }
            if masked {
                let mask = [
                    self.buf[start],
                    self.buf[start + 1],
                    self.buf[start + 2],
                    self.buf[start + 3],
                ];
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mask[i & 3];
                }
            }
            if !in_place {
                self.buf.drain(..total_len);
            }
            self.maybe_shrink_buf();

            // Control frames may be interleaved inside fragmented data messages.
            match opcode {
                OP_PING => return Ok(Some(WsMessage::Ping(payload))),
                OP_PONG => return Ok(Some(WsMessage::Pong(payload))),
                OP_CLOSE => {
                    let code = if payload.len() >= 2 {
                        u16::from_be_bytes([payload[0], payload[1]])
                    } else {
                        1000
                    };
                    return Ok(Some(WsMessage::Close(code)));
                }
                OP_TEXT | OP_BINARY => {
                    if fin {
                        return Ok(Some(Self::finish_data(opcode, payload)?));
                    }
                    if self.frag_opcode.is_some() {
                        return Err(WsError::Protocol);
                    }
                    self.frag_opcode = Some(opcode);
                    self.frag_buf = payload;
                }
                OP_CONT => {
                    let Some(orig_op) = self.frag_opcode else {
                        return Err(WsError::Protocol);
                    };
                    if self.frag_buf.len().saturating_add(payload.len()) > self.max_frame_bytes {
                        return Err(WsError::FrameTooLarge);
                    }
                    self.frag_buf.try_reserve(payload.len()).map_err(|_| WsError::FrameTooLarge)?;
                    self.frag_buf.extend_from_slice(&payload);
                    if fin {
                        self.frag_opcode = None;
                        let combined = core::mem::take(&mut self.frag_buf);
                        return Ok(Some(Self::finish_data(orig_op, combined)?));
                    }
                }
                _ => return Err(WsError::Protocol),
            }
        }
    }

    fn finish_data(opcode: u8, payload: Vec<u8>) -> Result<WsMessage, WsError> {
        if opcode == OP_TEXT {
            let s = String::from_utf8(payload).map_err(|_| WsError::InvalidUtf8)?;
            Ok(WsMessage::Text(s))
        } else {
            Ok(WsMessage::Binary(payload))
        }
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        upgrade_request_and_response,
        frame_roundtrip_and_fragmentation,
        streaming_binary_frame_yields_incremental_chunks_without_buffering,
    ];

    fn upgrade_request_and_response() {
        let req = build_upgrade_request(
            "192.168.1.50:7297",
            "/api/control",
            "rex.control.v1",
            &[7u8; 16],
            false,
        );
        assert!(req.starts_with("GET /api/control HTTP/1.1\r\n"));
        assert!(req.contains("Sec-WebSocket-Protocol: rex.control.v1\r\n"));
        assert!(req.ends_with("\r\n\r\n") && !req.contains("permessage-deflate"));
        let req = build_upgrade_request("h", "/api/data", "p", &[7u8; 16], true);
        assert!(req.contains("\r\nSec-WebSocket-Extensions: permessage-deflate;"));
        assert!(req.ends_with("\r\n\r\n"));
        // As Rex writes it.
        let accepted = b"HTTP/1.1 101 Switching Protocols\r\nSec-Websocket-Extensions: permessage-deflate; server_no_context_takeover\r\n\r\n";
        assert!(is_compression_accepted(accepted));
        assert!(!is_compression_accepted(
            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n"
        ));

        let resp = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\nEXTRA";
        let end = parse_upgrade_response(resp).unwrap().unwrap();
        assert_eq!(&resp[end..], b"EXTRA");
    }

    fn frame_roundtrip_and_fragmentation() {
        let frame = encode_text("hello rex!", [0x12, 0x34, 0x56, 0x78]);
        let mut dec = WsDecoder::new(64 * 1024);
        dec.try_push_bytes(&frame[..3]).unwrap();
        assert_eq!(dec.next_message().unwrap(), None);
        dec.try_push_bytes(&frame[3..]).unwrap();
        assert_eq!(dec.next_message().unwrap(), Some(WsMessage::Text(String::from("hello rex!"))));

        // Unmasked fragmented binary message from server
        let f1 = [0x02u8, 0x03, b'a', b'b', b'c'];
        let f2 = [0x80u8, 0x02, b'd', b'e'];
        dec.try_push_bytes(&f1).unwrap();
        assert_eq!(dec.next_message().unwrap(), None);
        dec.try_push_bytes(&f2).unwrap();
        assert_eq!(dec.next_message().unwrap(), Some(WsMessage::Binary(b"abcde".to_vec())));
    }

    fn streaming_binary_frame_yields_incremental_chunks_without_buffering() {
        // 200-byte unmasked binary frame header (len7=126, len=200)
        let mut dec = WsDecoder::new(64); // max_frame_bytes < 200: streaming ignores cap!
        let hdr = [0x82u8, 126, 0, 200];
        dec.try_push_bytes(&hdr).unwrap();
        assert_eq!(dec.next_stream_event().unwrap(), None);

        let mut collected = Vec::new();
        for i in 0..20u8 {
            dec.try_push_bytes(&[i; 10]).unwrap();
            if let Some(WsMessage::Binary(chunk)) = dec.next_stream_event().unwrap() {
                assert_eq!(chunk.len(), 10);
                collected.extend_from_slice(&chunk);
            }
        }
        assert_eq!(collected.len(), 200);
        // Followed immediately by a Close frame
        dec.try_push_bytes(&[0x88u8, 2, 0x03, 0xE8]).unwrap();
        assert_eq!(dec.next_stream_event().unwrap(), Some(WsMessage::Close(1000)));
    }
}
