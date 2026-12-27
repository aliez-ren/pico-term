//! Async RFC 6455 WebSocket client over any `embedded_io_async::{Read, Write}`
//! stream (either a raw `embassy-net` `TcpSocket` or an encrypted `sunset` SSH
//! exec channel running `rex __internal dial-stdio`).

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use embassy_net::{IpAddress, IpEndpoint, Ipv4Address};
use embassy_time::{Duration, Instant, with_timeout};
use embedded_io_async::{Read, Write};
use pico_term_core::ws::{
    WsDecoder, WsMessage, build_upgrade_request, encode_binary, encode_close, encode_pong,
    encode_text, is_compression_accepted, parse_upgrade_response,
};
use pico_term_core::rex_output::{Inflater, RexOutput};
use pico_term_core::text;

use crate::net::DialError;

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

pub struct WsClient<S> {
    stream: S,
    decoder: WsDecoder,
    read_buf: Box<[u8]>,
    mask_state: u32,
    inflater: Option<Inflater>,
}

impl<S: Read + Write> WsClient<S> {
    /// Offers the server to compress if there is an `inflater`, which only
    /// [`Self::start_rex_output`] uses.
    #[expect(clippy::too_many_arguments, reason = "each is one of the connection's properties")]
    pub async fn connect_stream(
        mut stream: S,
        host_header: &str,
        path: &str,
        subprotocol: &str,
        max_frame_bytes: usize,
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

        let mut resp_buf = Vec::new();
        let mut tmp = [0u8; 256];
        let deadline = Instant::now() + Duration::from_secs(10);
        let leftover = loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(NetError::HandshakeTimeout);
            }
            let n = with_timeout(deadline - now, stream.read(&mut tmp))
                .await
                .map_err(|_| NetError::HandshakeTimeout)?
                .map_err(|_| NetError::Io)?;
            if n == 0 {
                return Err(NetError::Handshake);
            }
            resp_buf.try_reserve(n).map_err(|_| NetError::Handshake)?;
            resp_buf.extend_from_slice(&tmp[..n]);
            match parse_upgrade_response(&resp_buf) {
                Ok(Some(end)) => {
                    if !is_compression_accepted(&resp_buf[..end]) {
                        inflater = None;
                    }
                    break resp_buf[end..].to_vec();
                }
                Ok(None) => {}
                Err(_) => return Err(NetError::Handshake),
            }
        };

        let mut decoder = WsDecoder::new(max_frame_bytes);
        if !leftover.is_empty() {
            decoder
                .try_push_bytes(&leftover)
                .map_err(|_| NetError::Protocol)?;
        }

        let mut read_buf = Vec::new();
        read_buf
            .try_reserve_exact(read_buf_bytes)
            .map_err(|_| NetError::Io)?;
        read_buf.resize(read_buf_bytes, 0);

        Ok(Self {
            stream,
            decoder,
            read_buf: read_buf.into_boxed_slice(),
            mask_state: st,
            inflater,
        })
    }

    /// The messages from now on are a terminal's output from Rex.
    pub fn start_rex_output(&mut self) {
        self.decoder.set_rex_output(RexOutput::new(self.inflater.take()));
    }

    /// Bytes of history that were dropped on arrival.
    pub fn dropped_history(&self) -> usize {
        self.decoder.rex_output().map_or(0, RexOutput::dropped)
    }

    pub fn into_inner(self) -> S {
        self.stream
    }

    pub fn try_pop_message(&mut self) -> Result<Option<WsMessage>, NetError> {
        self.decoder.next_message().map_err(|_| NetError::Protocol)
    }

    pub fn try_pop_stream_event(&mut self) -> Result<Option<WsMessage>, NetError> {
        self.decoder
            .next_stream_event()
            .map_err(|_| NetError::Protocol)
    }

    pub async fn read_raw_into_decoder(&mut self) -> Result<usize, NetError> {
        let n = self
            .stream
            .read(&mut self.read_buf)
            .await
            .map_err(|_| NetError::Io)?;
        if n == 0 {
            return Err(NetError::Io);
        }
        self.decoder
            .try_push_bytes(&self.read_buf[..n])
            .map_err(|_| NetError::Protocol)?;
        Ok(n)
    }

    pub async fn send_pong(&mut self, payload: &[u8]) {
        let mask = self.next_mask();
        let pong = encode_pong(payload, mask);
        let _ = with_timeout(Duration::from_secs(2), self.stream.write_all(&pong)).await;
        let _ = with_timeout(Duration::from_secs(2), self.stream.flush()).await;
    }

    fn next_mask(&mut self) -> [u8; 4] {
        let mut x = self.mask_state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.mask_state = x;
        x.to_le_bytes()
    }

    pub async fn send_text(&mut self, text: &str) -> Result<(), NetError> {
        let mask = self.next_mask();
        let frame = encode_text(text, mask);
        with_timeout(Duration::from_secs(10), self.stream.write_all(&frame))
            .await
            .map_err(|_| NetError::Timeout)?
            .map_err(|_| NetError::Io)?;
        with_timeout(Duration::from_secs(10), self.stream.flush())
            .await
            .map_err(|_| NetError::Timeout)?
            .map_err(|_| NetError::Io)
    }

    pub async fn send_binary(&mut self, data: &[u8]) -> Result<(), NetError> {
        let mask = self.next_mask();
        let frame = encode_binary(data, mask);
        with_timeout(Duration::from_secs(10), self.stream.write_all(&frame))
            .await
            .map_err(|_| NetError::Timeout)?
            .map_err(|_| NetError::Io)?;
        with_timeout(Duration::from_secs(10), self.stream.flush())
            .await
            .map_err(|_| NetError::Timeout)?
            .map_err(|_| NetError::Io)
    }

    pub async fn send_close(&mut self) {
        let mask = self.next_mask();
        let frame = encode_close(1000, mask);
        let _ = with_timeout(Duration::from_secs(2), self.stream.write_all(&frame)).await;
        let _ = with_timeout(Duration::from_secs(2), self.stream.flush()).await;
    }

    /// Reads the next WebSocket message (auto-replying to Ping frames) with a 12s deadline.
    pub async fn recv(&mut self) -> Result<WsMessage, NetError> {
        let mut tmp = [0u8; 512];
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            match self.decoder.next_message() {
                Ok(Some(WsMessage::Ping(p))) => {
                    let mask = self.next_mask();
                    let pong = encode_pong(&p, mask);
                    let _ =
                        with_timeout(Duration::from_secs(2), self.stream.write_all(&pong)).await;
                    let _ = with_timeout(Duration::from_secs(2), self.stream.flush()).await;
                    continue;
                }
                Ok(Some(msg)) => return Ok(msg),
                Ok(None) => {}
                Err(_) => return Err(NetError::Protocol),
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(NetError::Timeout);
            }
            let n = with_timeout(deadline - now, self.stream.read(&mut tmp))
                .await
                .map_err(|_| NetError::Timeout)?
                .map_err(|_| NetError::Io)?;
            if n == 0 {
                return Err(NetError::Io);
            }
            self.decoder
                .try_push_bytes(&tmp[..n])
                .map_err(|_| NetError::Protocol)?;
        }
    }

    /// Non-blocking poll with a short timeout for interleaving keyboard polling.
    #[allow(dead_code)]
    pub async fn recv_timeout(&mut self, dur: Duration) -> Result<Option<WsMessage>, NetError> {
        match self.decoder.next_message() {
            Ok(Some(WsMessage::Ping(p))) => {
                let mask = self.next_mask();
                let pong = encode_pong(&p, mask);
                let _ = with_timeout(Duration::from_secs(2), self.stream.write_all(&pong)).await;
                let _ = with_timeout(Duration::from_secs(2), self.stream.flush()).await;
                return Ok(None);
            }
            Ok(Some(msg)) => return Ok(Some(msg)),
            Ok(None) => {}
            Err(_) => return Err(NetError::Protocol),
        }

        let mut tmp = [0u8; 512];
        match with_timeout(dur, self.stream.read(&mut tmp)).await {
            Ok(Ok(0) | Err(_)) => Err(NetError::Io),
            Ok(Ok(n)) => {
                self.decoder
                    .try_push_bytes(&tmp[..n])
                    .map_err(|_| NetError::Protocol)?;
                match self.decoder.next_message() {
                    Ok(Some(WsMessage::Ping(p))) => {
                        let mask = self.next_mask();
                        let pong = encode_pong(&p, mask);
                        let _ =
                            with_timeout(Duration::from_secs(2), self.stream.write_all(&pong))
                                .await;
                        let _ = with_timeout(Duration::from_secs(2), self.stream.flush()).await;
                        Ok(None)
                    }
                    Ok(other) => Ok(other),
                    Err(_) => Err(NetError::Protocol),
                }
            }
            Err(_) => Ok(None),
        }
    }
}
