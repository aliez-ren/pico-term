//! Minimal `#![no_std]` RFC 6455 WebSocket client framing & handshake.
//!
//! Transport-agnostic: the caller moves the bytes.

use base64::{Engine, engine::general_purpose::STANDARD};
use pico_term_vt::num::{to_u8, to_u16};

use crate::fixed::cut;
use crate::rex_output::{InflaterMemory, Out, RexOutput};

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
}

/// What arrived next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsEvent<'a> {
    Part(Part<'a>),
    Ping(Short),
    Close,
}

/// The next bytes of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part<'a> {
    pub bytes: &'a [u8],
    /// The message is.
    pub compressed: bool,
    /// These are its last.
    pub ends: bool,
}

/// What came with a ping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Short {
    bytes: [u8; Self::MAX],
    len: usize,
}

impl Short {
    /// Longer ones are not allowed.
    const MAX: usize = 125;
    const EMPTY: Self = Self { bytes: [0; Self::MAX], len: 0 };

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// The longest request for a WebSocket, with the longest address.
pub type UpgradeRequest = heapless::String<640>;

/// Builds an HTTP/1.1 WebSocket upgrade request with a caller-supplied 16-byte nonce.
#[must_use]
pub fn build_upgrade_request(
    host_header: &str,
    path: &str,
    subprotocol: &str,
    nonce: &[u8; 16],
    compress: bool,
) -> UpgradeRequest {
    let mut key = [0; 24];
    let len = STANDARD.encode_slice(nonce, &mut key).unwrap_or(0);
    let key = core::str::from_utf8(&key[..len]).unwrap_or_default();
    let extensions = if compress {
        // Each message by itself, so that nothing has to be kept in between.
        "Sec-WebSocket-Extensions: permessage-deflate; server_no_context_takeover; client_no_context_takeover\r\n"
    } else {
        ""
    };
    cut(format_args!(
        "GET {path} HTTP/1.1\r\n\
         Host: {host_header}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {key}\r\n\
         Sec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Protocol: {subprotocol}\r\n\
         {extensions}\r\n"
    ))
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

/// What goes before a payload of this length, which has to be [masked](apply_mask).
#[must_use]
pub fn frame_header(opcode: u8, len: usize, mask: [u8; 4]) -> heapless::Vec<u8, 14> {
    let mut header = heapless::Vec::new();
    let mut add = |bytes: &[u8]| {
        // This is the most that there can be.
        let _ = header.extend_from_slice(bytes);
    };
    add(&[0x80 | (opcode & 0x0F)]);
    if len < 126 {
        add(&[0x80 | to_u8(len)]);
    } else if len <= 65535 {
        add(&[0x80 | 0x7E]);
        add(&to_u16(len).to_be_bytes());
    } else {
        add(&[0x80 | 0x7F]);
        add(&(len as u64).to_be_bytes());
    }
    add(&mask);
    header
}

/// Masks a part of a payload, before which there are `at` bytes.
pub fn apply_mask(part: &mut [u8], at: usize, mask: [u8; 4]) {
    for (i, byte) in part.iter_mut().enumerate() {
        *byte ^= mask[(at + i) & 3];
    }
}

/// Takes the frames of RFC 6455 apart as they arrive, without keeping any of the messages.
pub struct WsDecoder {
    /// Of the frame, and how much of it there is.
    header: [u8; 10],
    header_len: usize,
    /// Bytes of the payload still to come, if the header is complete.
    left: Option<usize>,
    /// More frames of the message follow.
    in_message: bool,
    compressed: bool,
    short: Short,
}

impl Default for WsDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl WsDecoder {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            header: [0; 10],
            header_len: 0,
            left: None,
            in_message: false,
            compressed: false,
            short: Short::EMPTY,
        }
    }

    /// Takes the next part off the front of `input`, or returns `None` once it needs more.
    ///
    /// # Errors
    /// If the server breaks the protocol.
    pub fn next<'a>(&mut self, input: &mut &'a [u8]) -> Result<Option<WsEvent<'a>>, WsError> {
        loop {
            let left = match self.left {
                Some(left) => left,
                None => match self.read_header(input)? {
                    Some(left) => left,
                    None => return Ok(None),
                },
            };
            if left > 0 && input.is_empty() {
                self.left = Some(left);
                return Ok(None);
            }
            let (bytes, rest) = input.split_at(left.min(input.len()));
            *input = rest;
            let left = left - bytes.len();
            self.left = (left > 0).then_some(left);
            let [first, ..] = self.header;
            match first & 0x0F {
                OP_CONT | OP_TEXT | OP_BINARY => {
                    let ends = left == 0 && !self.in_message;
                    if ends || !bytes.is_empty() {
                        let compressed = self.compressed;
                        return Ok(Some(WsEvent::Part(Part { bytes, compressed, ends })));
                    }
                }
                opcode => {
                    let len = self.short.len + bytes.len();
                    self.short.bytes[self.short.len..len].copy_from_slice(bytes);
                    self.short.len = len;
                    match opcode {
                        _ if left > 0 => {}
                        OP_PING => return Ok(Some(WsEvent::Ping(self.short))),
                        OP_CLOSE => return Ok(Some(WsEvent::Close)),
                        // A pong.
                        _ => {}
                    }
                }
            }
        }
    }

    /// Returns the length of the payload once all of the header is there.
    fn read_header(&mut self, input: &mut &[u8]) -> Result<Option<usize>, WsError> {
        loop {
            let len = match self.header[1] & 0x7F {
                _ if self.header_len < 2 => 2,
                126 => 4,
                127 => 10,
                _ => 2,
            };
            if self.header_len == len {
                break;
            }
            let Some((&byte, rest)) = input.split_first() else {
                return Ok(None);
            };
            *input = rest;
            self.header[self.header_len] = byte;
            self.header_len += 1;
        }
        self.header_len = 0;
        let [first, second, long @ ..] = self.header;
        let len = match second {
            // Servers do not mask.
            0x80.. => return Err(WsError::Protocol),
            126 => u16::from_be_bytes([long[0], long[1]]).into(),
            127 => usize::try_from(u64::from_be_bytes(long)).map_err(|_| WsError::FrameTooLarge)?,
            len => len.into(),
        };
        let (is_last, opcode) = (first & 0x80 != 0, first & 0x0F);
        match opcode {
            OP_TEXT | OP_BINARY if !self.in_message => self.compressed = first & 0x40 != 0,
            OP_CONT if self.in_message => {}
            // They may come between the frames of a message.
            OP_PING | OP_PONG | OP_CLOSE if is_last && len <= Short::MAX => {
                self.short.len = 0;
                return Ok(Some(len));
            }
            _ => return Err(WsError::Protocol),
        }
        self.in_message = !is_last;
        Ok(Some(len))
    }

    /// The last bytes of the part that [`Self::next`] returned come again.
    fn give_back(&mut self, len: usize) {
        self.left = Some(self.left.unwrap_or(0) + len);
    }

    /// Like [`Self::next`] for a stream of terminal output, which goes through `output` to `out`.
    ///
    /// # Errors
    /// If the server breaks the protocol.
    pub fn next_output<M: InflaterMemory>(
        &mut self,
        output: &mut RexOutput<M>,
        input: &mut &[u8],
        out: &mut Out<'_>,
    ) -> Result<Option<StreamEvent>, WsError> {
        loop {
            output.go_on(out).map_err(|_| WsError::Protocol)?;
            if out.is_full() {
                return Ok(Some(StreamEvent::Full));
            }
            let before = *input;
            match self.next(input)? {
                None => return Ok(None),
                Some(WsEvent::Ping(ping)) => return Ok(Some(StreamEvent::Ping(ping))),
                Some(WsEvent::Close) => return Ok(Some(StreamEvent::Close)),
                Some(WsEvent::Part(Part { bytes, compressed, ends })) => {
                    let taken = output.take(bytes, compressed, out);
                    let left = bytes.len() - taken.map_err(|_| WsError::Protocol)?;
                    if left > 0 {
                        self.give_back(left);
                        *input = &before[before.len() - input.len() - left..];
                    } else if ends && compressed {
                        output.end_message();
                    }
                }
            }
        }
    }
}

/// What a stream of terminal output needs next.
#[derive(Debug, PartialEq, Eq)]
pub enum StreamEvent {
    /// More room for output.
    Full,
    Ping(Short),
    Close,
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::string::String;
    use alloc::vec::Vec;

    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        upgrade_request_and_response,
        frames_may_arrive_in_any_pieces,
        broken_frames_are_refused,
        our_frames_are_masked,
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

    /// The messages in `input`, which arrives in pieces of this size, and what is between them.
    fn decode(input: &[u8], piece: usize) -> Result<Vec<Vec<u8>>, WsError> {
        let mut decoder = WsDecoder::new();
        let (mut all, mut message) = (Vec::new(), Vec::new());
        for mut piece in input.chunks(piece) {
            while let Some(event) = decoder.next(&mut piece)? {
                match event {
                    WsEvent::Part(Part { bytes, compressed, ends }) => {
                        assert!(!compressed && (ends || !bytes.is_empty()));
                        message.extend_from_slice(bytes);
                        if ends {
                            all.push(core::mem::take(&mut message));
                        }
                    }
                    WsEvent::Ping(ping) => all.push([b"ping ", ping.as_bytes()].concat()),
                    WsEvent::Close => all.push(b"close".to_vec()),
                }
            }
            assert_eq!(piece, b"");
        }
        Ok(all)
    }

    fn frames_may_arrive_in_any_pieces() {
        let long = [b'x'; 300];
        let input = [
            &[0x81, 5][..],
            b"hello",
            // One in three frames, with a ping and a pong in between.
            &[0x02, 3],
            b"abc",
            &[0x89, 2],
            b"42",
            &[0x00, 0, 0x8A, 1, b'!', 0x80, 2],
            b"de",
            &[0x81, 0],
            &[0x82, 126, 1, 44],
            &long,
            &[0x82, 127, 0, 0, 0, 0, 0, 0, 0, 1, b'y'],
            &[0x89, 0, 0x88, 2, 3, 0xE8],
        ]
        .concat();
        let want = [&b"hello"[..], b"ping 42", b"abcde", b"", &long, b"y", b"ping ", b"close"];
        for piece in 1..=input.len() {
            assert!(decode(&input, piece).unwrap() == want, "pieces of {piece}");
        }
    }

    fn broken_frames_are_refused() {
        for (input, error) in [
            // Masked, the rest of no message, another message in one, and a ping in two frames.
            (&[0x81, 0x81, 1, 2, 3, 4, 5][..], WsError::Protocol),
            (&[0x80, 0], WsError::Protocol),
            (&[0x01, 0, 0x81, 0], WsError::Protocol),
            (&[0x09, 0], WsError::Protocol),
            (&[0x89, 126, 0, 126], WsError::Protocol),
            (&[0x83, 0], WsError::Protocol),
            (&[0x82, 127, 1, 0, 0, 0, 0, 0, 0, 0], WsError::FrameTooLarge),
        ] {
            assert_eq!(decode(input, 100), Err(error), "{input:?}");
        }
    }

    fn our_frames_are_masked() {
        let mask = [0x12, 0x34, 0x56, 0x78];
        for len in [0, 5, 125, 126, 300] {
            let text: String = ('a'..='z').cycle().take(len).collect();
            let header = frame_header(OP_TEXT, len, mask);
            let at = if len < 126 { 2 } else { 4 };
            assert_eq!((header[0], header[1] & 0x80, &header[at..]), (0x81, 0x80, &mask[..]));
            let mut payload = text.clone().into_bytes();
            for (i, part) in payload.chunks_mut(7).enumerate() {
                apply_mask(part, 7 * i, mask);
            }
            for (i, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[i % 4];
            }
            assert_eq!(payload, text.as_bytes());
        }
    }
}
