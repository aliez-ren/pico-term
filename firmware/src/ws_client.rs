//! Async RFC 6455 WebSocket connection over `embassy-net` TCP sockets,
//! powered by `pico_rex_core::ws`.

use alloc::vec::Vec;
use embassy_net::tcp::TcpSocket;
use embassy_net::{IpAddress, IpEndpoint, Ipv4Address};
use embassy_time::{Duration, with_timeout};
use embedded_io_async::Write;
use pico_rex_core::ws::{
    WsDecoder, WsMessage, build_upgrade_request, encode_binary, encode_pong, encode_text,
    parse_upgrade_response,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetError {
    BadAddress,
    Connect,
    Handshake,
    Io,
    Protocol,
    Timeout,
}

/// Parses `"192.168.1.50:7297"` into `(IpEndpoint, "192.168.1.50:7297")`.
pub fn parse_ipv4_endpoint(s: &str) -> Result<IpEndpoint, NetError> {
    let (host, port_str) = s.rsplit_once(':').ok_or(NetError::BadAddress)?;
    let port: u16 = port_str.parse().map_err(|_| NetError::BadAddress)?;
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

pub struct WsClient<'a> {
    sock: TcpSocket<'a>,
    decoder: WsDecoder,
    mask_state: u32,
}

impl<'a> WsClient<'a> {
    pub async fn connect(
        mut sock: TcpSocket<'a>,
        endpoint: IpEndpoint,
        host_header: &str,
        path: &str,
        subprotocol: &str,
        max_frame_bytes: usize,
        seed: u32,
    ) -> Result<Self, NetError> {
        sock.set_timeout(Some(Duration::from_secs(15)));
        with_timeout(Duration::from_secs(8), sock.connect(endpoint))
            .await
            .map_err(|_| NetError::Timeout)?
            .map_err(|_| NetError::Connect)?;

        let mut nonce = [0u8; 16];
        let mut st = seed ^ 0xA5A5_5A5A;
        for chunk in nonce.chunks_mut(4) {
            st ^= st << 13;
            st ^= st >> 17;
            st ^= st << 5;
            chunk.copy_from_slice(&st.to_le_bytes());
        }

        let req = build_upgrade_request(host_header, path, subprotocol, &nonce);
        sock.write_all(req.as_bytes()).await.map_err(|_| NetError::Io)?;
        sock.flush().await.map_err(|_| NetError::Io)?;

        let mut resp_buf = Vec::new();
        let mut tmp = [0u8; 256];
        let leftover = loop {
            let n = with_timeout(Duration::from_secs(8), sock.read(&mut tmp))
                .await
                .map_err(|_| NetError::Timeout)?
                .map_err(|_| NetError::Io)?;
            if n == 0 {
                return Err(NetError::Handshake);
            }
            resp_buf.extend_from_slice(&tmp[..n]);
            match parse_upgrade_response(&resp_buf) {
                Ok(Some(end)) => break resp_buf[end..].to_vec(),
                Ok(None) => {}
                Err(_) => return Err(NetError::Handshake),
            }
        };

        let mut decoder = WsDecoder::new(max_frame_bytes);
        if !leftover.is_empty() {
            decoder.push_bytes(&leftover);
        }

        Ok(Self {
            sock,
            decoder,
            mask_state: st,
        })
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
        self.sock.write_all(&frame).await.map_err(|_| NetError::Io)?;
        self.sock.flush().await.map_err(|_| NetError::Io)
    }

    pub async fn send_binary(&mut self, data: &[u8]) -> Result<(), NetError> {
        let mask = self.next_mask();
        let frame = encode_binary(data, mask);
        self.sock.write_all(&frame).await.map_err(|_| NetError::Io)?;
        self.sock.flush().await.map_err(|_| NetError::Io)
    }

    /// Reads the next WebSocket message (auto-replying to Ping frames).
    pub async fn recv(&mut self) -> Result<WsMessage, NetError> {
        let mut tmp = [0u8; 1024];
        loop {
            match self.decoder.next_message() {
                Ok(Some(WsMessage::Ping(p))) => {
                    let mask = self.next_mask();
                    let pong = encode_pong(&p, mask);
                    let _ = self.sock.write_all(&pong).await;
                    let _ = self.sock.flush().await;
                    continue;
                }
                Ok(Some(msg)) => return Ok(msg),
                Ok(None) => {}
                Err(_) => return Err(NetError::Protocol),
            }
            let n = self.sock.read(&mut tmp).await.map_err(|_| NetError::Io)?;
            if n == 0 {
                return Err(NetError::Io);
            }
            self.decoder.push_bytes(&tmp[..n]);
        }
    }

    /// Non-blocking poll with a short timeout for interleaving keyboard polling.
    pub async fn recv_timeout(&mut self, dur: Duration) -> Result<Option<WsMessage>, NetError> {
        match self.decoder.next_message() {
            Ok(Some(WsMessage::Ping(p))) => {
                let mask = self.next_mask();
                let pong = encode_pong(&p, mask);
                let _ = self.sock.write_all(&pong).await;
                let _ = self.sock.flush().await;
                return Ok(None);
            }
            Ok(Some(msg)) => return Ok(Some(msg)),
            Ok(None) => {}
            Err(_) => return Err(NetError::Protocol),
        }

        let mut tmp = [0u8; 1024];
        match with_timeout(dur, self.sock.read(&mut tmp)).await {
            Ok(Ok(0)) => Err(NetError::Io),
            Ok(Ok(n)) => {
                self.decoder.push_bytes(&tmp[..n]);
                match self.decoder.next_message() {
                    Ok(Some(WsMessage::Ping(p))) => {
                        let mask = self.next_mask();
                        let pong = encode_pong(&p, mask);
                        let _ = self.sock.write_all(&pong).await;
                        let _ = self.sock.flush().await;
                        Ok(None)
                    }
                    Ok(other) => Ok(other),
                    Err(_) => Err(NetError::Protocol),
                }
            }
            Ok(Err(_)) => Err(NetError::Io),
            Err(_) => Ok(None),
        }
    }
}
