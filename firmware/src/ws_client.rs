//! Async RFC 6455 WebSocket client over a [`Stream`].

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;
use embassy_net::{IpAddress, IpEndpoint, Ipv4Address};
use embassy_time::{Duration, Instant, with_deadline, with_timeout};
use embedded_io_async::{Error, ErrorKind, ErrorType, Read, Write};
use pico_term_core::rex_output::{Inflater, RexOutput};
use pico_term_core::text;
use pico_term_core::ws::{
    Short, StreamEvent, WsDecoder, WsEvent, build_upgrade_request, encode_binary, encode_close,
    encode_pong, encode_text, is_compression_accepted, parse_upgrade_response,
};
use sunset_async::ChanInOut;

use crate::net::{DialError, Socket};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    BadAddress,
    Connect,
    ConnectTimeout,
    Handshake,
    HandshakeTimeout,
    Io,
    Protocol,
    Timeout,
    Tailscale(String),
}

impl NetError {
    pub fn describe(&self) -> &str {
        match self {
            Self::BadAddress => text::WS_BAD_ADDRESS.get(),
            Self::Connect => text::WS_REFUSED.get(),
            Self::ConnectTimeout => text::WS_CONNECT_TIMEOUT.get(),
            Self::Handshake => text::WS_HANDSHAKE.get(),
            Self::HandshakeTimeout => text::WS_HANDSHAKE_TIMEOUT.get(),
            Self::Io => text::WS_IO.get(),
            Self::Protocol => text::WS_PROTOCOL.get(),
            Self::Timeout => text::WS_TIMEOUT.get(),
            Self::Tailscale(error) => error,
        }
    }
}

impl From<DialError> for NetError {
    fn from(error: DialError) -> Self {
        match error {
            DialError::NoMemory => Self::Io,
            DialError::Timeout => Self::ConnectTimeout,
            DialError::Refused => Self::Connect,
            DialError::Tailscale(error) => Self::Tailscale(error),
        }
    }
}

/// Parses `"192.168.1.50:7297"` or `"192.168.1.50"` (using `default_port`) into an `IpEndpoint`.
pub fn parse_ipv4_endpoint_with_default_port(
    s: &str,
    default_port: u16,
) -> Result<IpEndpoint, NetError> {
    let (host, port) = match s.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| NetError::BadAddress)?),
        None => (s, default_port),
    };
    let mut octets = [0u8; 4];
    let mut parts = host.split('.');
    for slot in &mut octets {
        let p = parts.next().ok_or(NetError::BadAddress)?;
        *slot = p.parse().map_err(|_| NetError::BadAddress)?;
    }
    if parts.next().is_some() {
        return Err(NetError::BadAddress);
    }
    Ok(IpEndpoint::new(
        IpAddress::Ipv4(Ipv4Address::new(octets[0], octets[1], octets[2], octets[3])),
        port,
    ))
}

/// An enum and not a type parameter, so that the flash only has one copy of what uses it.
pub enum Stream<'c> {
    Tcp(Socket),
    /// Runs `rex __internal dial-stdio`.
    Ssh(ChanInOut<'c>),
}

impl ErrorType for Stream<'_> {
    type Error = ErrorKind;
}

impl Read for Stream<'_> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, ErrorKind> {
        match self {
            Self::Tcp(socket) => socket.read(buf).await,
            Self::Ssh(channel) => channel.read(buf).await.map_err(|e| e.kind()),
        }
    }
}

impl Write for Stream<'_> {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, ErrorKind> {
        match self {
            Self::Tcp(socket) => socket.write(buf).await,
            Self::Ssh(channel) => channel.write(buf).await.map_err(|e| e.kind()),
        }
    }

    async fn flush(&mut self) -> Result<(), ErrorKind> {
        match self {
            Self::Tcp(socket) => socket.flush().await,
            Self::Ssh(channel) => channel.flush().await.map_err(|e| e.kind()),
        }
    }
}

/// How long a server has to answer.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(12);

pub struct WsClient<'c> {
    stream: Stream<'c>,
    decoder: WsDecoder,
    read_buf: Box<[u8]>,
    /// What the decoder did not take yet.
    unread: Range<usize>,
    mask_state: u32,
    output: RexOutput,
}

impl<'c> WsClient<'c> {
    /// Offers the server to compress if there is an `inflater`, for [`Self::next_output`].
    pub async fn connect_stream(
        mut stream: Stream<'c>,
        host_header: &str,
        path: &str,
        subprotocol: &str,
        read_buf_bytes: usize,
        seed: u32,
        mut inflater: Option<Inflater>,
    ) -> Result<Self, NetError> {
        let mut nonce = [0u8; 16];
        let mut st = seed ^ 0xA5A5_5A5A;
        for chunk in nonce.chunks_mut(4) {
            st ^= st << 13;
            st ^= st >> 17;
            st ^= st << 5;
            chunk.copy_from_slice(&st.to_le_bytes());
        }

        let req = build_upgrade_request(host_header, path, subprotocol, &nonce, inflater.is_some());
        with_timeout(Duration::from_secs(10), stream.write_all(req.as_bytes()))
            .await
            .map_err(|_| NetError::HandshakeTimeout)?
            .map_err(|_| NetError::Io)?;
        with_timeout(Duration::from_secs(10), stream.flush())
            .await
            .map_err(|_| NetError::HandshakeTimeout)?
            .map_err(|_| NetError::Io)?;

        let mut read_buf = Vec::new();
        read_buf.try_reserve_exact(read_buf_bytes).map_err(|_| NetError::Io)?;
        read_buf.resize(read_buf_bytes, 0);
        let mut len = 0;
        let deadline = Instant::now() + Duration::from_secs(10);
        let end = loop {
            // An answer that does not fit is none.
            let n = with_deadline(deadline, stream.read(&mut read_buf[len..]))
                .await
                .map_err(|_| NetError::HandshakeTimeout)?
                .map_err(|_| NetError::Io)?;
            if n == 0 {
                return Err(NetError::Handshake);
            }
            len += n;
            match parse_upgrade_response(&read_buf[..len]) {
                Ok(Some(end)) => break end,
                Ok(None) => {}
                Err(_) => return Err(NetError::Handshake),
            }
        };
        if !is_compression_accepted(&read_buf[..end]) {
            inflater = None;
        }

        Ok(Self {
            stream,
            decoder: WsDecoder::new(),
            read_buf: read_buf.into_boxed_slice(),
            unread: end..len,
            mask_state: st,
            output: RexOutput::new(inflater),
        })
    }

    /// Bytes of history that were dropped on arrival.
    pub fn dropped_history(&self) -> usize {
        self.output.dropped()
    }

    pub fn into_inner(self) -> Stream<'c> {
        self.stream
    }

    /// Takes the next part of what [`Self::fill`] read, or returns `None` once that has to read more.
    pub fn next_event(&mut self) -> Result<Option<WsEvent<'_>>, NetError> {
        let mut input = &self.read_buf[self.unread.clone()];
        let event = self.decoder.next(&mut input).map_err(|_| NetError::Protocol);
        self.unread.start = self.unread.end - input.len();
        event
    }

    /// The same, if the messages are a terminal's output from Rex.
    pub fn next_output(&mut self) -> Result<Option<StreamEvent>, NetError> {
        let mut input = &self.read_buf[self.unread.clone()];
        let event = self.decoder.next_output(&mut self.output, &mut input);
        self.unread.start = self.unread.end - input.len();
        event.map_err(|_| NetError::Protocol)
    }

    /// Waits for more, unless there is no room for it. Dropping this future loses nothing.
    pub async fn fill(&mut self) -> Result<(), NetError> {
        self.read_buf.copy_within(self.unread.clone(), 0);
        self.unread = 0..self.unread.len();
        let room = &mut self.read_buf[self.unread.end..];
        if room.is_empty() {
            return Ok(());
        }
        let n = self.stream.read(room).await.map_err(|_| NetError::Io)?;
        if n == 0 {
            return Err(NetError::Io);
        }
        self.unread.end += n;
        Ok(())
    }

    fn next_mask(&mut self) -> [u8; 4] {
        let mut x = self.mask_state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.mask_state = x;
        x.to_le_bytes()
    }

    async fn send(&mut self, frame: &[u8], timeout: Duration) -> Result<(), NetError> {
        with_timeout(timeout, self.stream.write_all(frame))
            .await
            .map_err(|_| NetError::Timeout)?
            .map_err(|_| NetError::Io)?;
        with_timeout(timeout, self.stream.flush())
            .await
            .map_err(|_| NetError::Timeout)?
            .map_err(|_| NetError::Io)
    }

    pub async fn send_pong(&mut self, ping: Short) {
        let answer = encode_pong(ping.as_bytes(), self.next_mask());
        let _ = self.send(&answer, Duration::from_secs(2)).await;
    }

    pub async fn send_text(&mut self, text: &str) -> Result<(), NetError> {
        let frame = encode_text(text, self.next_mask());
        self.send(&frame, Duration::from_secs(10)).await
    }

    pub async fn send_binary(&mut self, data: &[u8]) -> Result<(), NetError> {
        let frame = encode_binary(data, self.next_mask());
        self.send(&frame, Duration::from_secs(10)).await
    }

    pub async fn send_close(&mut self) {
        let frame = encode_close(1000, self.next_mask());
        let _ = self.send(&frame, Duration::from_secs(2)).await;
    }

    /// Waits for a message, which has to fit into `to`. Returns its length.
    pub async fn receive(&mut self, to: &mut [u8]) -> Result<usize, NetError> {
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        let mut len = 0;
        loop {
            match self.next_event()? {
                Some(WsEvent::Part(part)) => {
                    let room = to.get_mut(len..len + part.bytes.len()).ok_or(NetError::Protocol)?;
                    room.copy_from_slice(part.bytes);
                    len += part.bytes.len();
                    if part.ends {
                        return Ok(len);
                    }
                }
                Some(WsEvent::Ping(ping)) => self.send_pong(ping).await,
                Some(WsEvent::Close) => return Err(NetError::Io),
                None => {
                    with_deadline(deadline, self.fill()).await.map_err(|_| NetError::Timeout)??;
                }
            }
        }
    }
}
