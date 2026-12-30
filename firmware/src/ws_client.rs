//! Async RFC 6455 WebSocket client over a [`Stream`].

use core::ops::Range;

use embassy_net::{IpAddress, IpEndpoint, Ipv4Address};
use embassy_time::{Duration, Instant, with_deadline, with_timeout};
use embedded_io_async::{Error, ErrorKind, ErrorType, Read, Write};
use heapless::Vec;
use pico_term_core::fixed::Line;
use pico_term_core::rex_output::{Out, RexOutput};
use pico_term_core::text;
use pico_term_core::ws::{
    OP_BINARY, OP_CLOSE, OP_PONG, OP_TEXT, Short, StreamEvent, WsDecoder, WsEvent, apply_mask,
    build_upgrade_request, frame_header, is_compression_accepted, parse_upgrade_response,
};
use sunset_async::ChanInOut;

use crate::net::{DialError, Socket};
use crate::room::{READ, ReadBuffer, ReadBuffers};
use crate::stage::{Inflater, InflaterMemory};
use crate::tailscale::Failure;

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
    Tailscale(Failure),
}

impl NetError {
    /// Whether it may work later without the user.
    pub const fn may_pass(&self) -> bool {
        match self {
            Self::BadAddress | Self::Handshake | Self::Protocol => false,
            Self::Connect
            | Self::ConnectTimeout
            | Self::HandshakeTimeout
            | Self::Io
            | Self::Timeout => true,
            Self::Tailscale(failure) => failure.may_pass,
        }
    }

    pub fn describe(&self) -> Line {
        match self {
            Self::BadAddress => text::WS_BAD_ADDRESS.into(),
            Self::Connect => text::WS_REFUSED.into(),
            Self::ConnectTimeout => text::WS_CONNECT_TIMEOUT.into(),
            Self::Handshake => text::WS_HANDSHAKE.into(),
            Self::HandshakeTimeout => text::WS_HANDSHAKE_TIMEOUT.into(),
            Self::Io => text::WS_IO.into(),
            Self::Protocol => text::WS_PROTOCOL.into(),
            Self::Timeout => text::WS_TIMEOUT.into(),
            Self::Tailscale(failure) => failure.error.clone(),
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

/// What is masked and sent at a time.
const PIECE: usize = 256;

pub struct WsClient<'c> {
    stream: Stream<'c>,
    decoder: WsDecoder,
    read_buf: ReadBuffer<'c>,
    /// What the decoder did not take yet.
    unread: Range<usize>,
    mask_state: u32,
    output: RexOutput<InflaterMemory>,
}

impl<'c> WsClient<'c> {
    /// Offers the server to compress if there is an `inflater`, for [`Self::next_output`].
    pub async fn connect_stream(
        mut stream: Stream<'c>,
        buffers: &'c ReadBuffers,
        host_header: &str,
        path: &str,
        subprotocol: &str,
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

        let read_buf = buffers.any().map(|part| part.hold(|| (), || [0; READ]));
        let mut read_buf = read_buf.ok_or(NetError::Io)?;
        let mut len = 0;
        let deadline = Instant::now() + Duration::from_secs(10);
        let end = loop {
            // An answer that does not fit is none.
            let n = with_deadline(deadline, stream.read(&mut read_buf.both().1[len..]))
                .await
                .map_err(|_| NetError::HandshakeTimeout)?
                .map_err(|_| NetError::Io)?;
            if n == 0 {
                return Err(NetError::Handshake);
            }
            len += n;
            match parse_upgrade_response(&read_buf.second()[..len]) {
                Ok(Some(end)) => break end,
                Ok(None) => {}
                Err(_) => return Err(NetError::Handshake),
            }
        };
        if !is_compression_accepted(&read_buf.second()[..end]) {
            inflater = None;
        }

        Ok(Self {
            stream,
            decoder: WsDecoder::new(),
            read_buf,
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
        let mut input = &self.read_buf.second()[self.unread.clone()];
        let event = self.decoder.next(&mut input).map_err(|_| NetError::Protocol);
        self.unread.start = self.unread.end - input.len();
        event
    }

    /// Waits until [`Self::next_output`] can decompress.
    pub async fn ready(&self) {
        if let Some(inflater) = self.output.inflater() {
            inflater.ready().await;
        }
    }

    /// The same as [`Self::next_event`], if the messages are a terminal's output from Rex, which goes to `out`.
    pub fn next_output(&mut self, out: &mut Out<'_>) -> Result<Option<StreamEvent>, NetError> {
        let mut input = &self.read_buf.second()[self.unread.clone()];
        let event = self.decoder.next_output(&mut self.output, &mut input, out);
        self.unread.start = self.unread.end - input.len();
        event.map_err(|_| NetError::Protocol)
    }

    /// Waits for more, unless there is no room for it. Dropping this future loses nothing.
    pub async fn fill(&mut self) -> Result<(), NetError> {
        let ((), read_buf) = self.read_buf.both();
        read_buf.copy_within(self.unread.clone(), 0);
        self.unread = 0..self.unread.len();
        let room = &mut read_buf[self.unread.end..];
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

    /// Sends the `parts` as one message.
    async fn send(
        &mut self,
        opcode: u8,
        parts: &[&[u8]],
        timeout: Duration,
    ) -> Result<(), NetError> {
        let mask = self.next_mask();
        let len = parts.iter().map(|part| part.len()).sum();
        let write = async {
            let mut buf = Vec::<u8, PIECE>::new();
            let _ = buf.extend_from_slice(&frame_header(opcode, len, mask));
            let mut at = 0;
            for &part in parts {
                let mut part = part;
                while !part.is_empty() {
                    let start = buf.len();
                    let (now, later) = part.split_at(part.len().min(PIECE - start));
                    let _ = buf.extend_from_slice(now);
                    apply_mask(&mut buf[start..], at, mask);
                    at += now.len();
                    part = later;
                    if buf.is_full() {
                        self.stream.write_all(&buf).await?;
                        buf.clear();
                    }
                }
            }
            self.stream.write_all(&buf).await?;
            self.stream.flush().await
        };
        with_timeout(timeout, write).await.map_err(|_| NetError::Timeout)?.map_err(|_| NetError::Io)
    }

    pub async fn send_pong(&mut self, ping: Short) {
        let _ = self.send(OP_PONG, &[ping.as_bytes()], Duration::from_secs(2)).await;
    }

    pub async fn send_text(&mut self, parts: [&str; 3]) -> Result<(), NetError> {
        self.send(OP_TEXT, &parts.map(str::as_bytes), Duration::from_secs(10)).await
    }

    pub async fn send_binary(&mut self, data: &[u8]) -> Result<(), NetError> {
        self.send(OP_BINARY, &[data], Duration::from_secs(10)).await
    }

    pub async fn send_close(&mut self) {
        const NORMAL: u16 = 1000;
        let _ = self.send(OP_CLOSE, &[&NORMAL.to_be_bytes()], Duration::from_secs(2)).await;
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
