//! One TCP connection, over Wi-Fi directly or through Tailscale.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::alloc::Layout;
use core::pin::Pin;

use embassy_net::tcp::{TcpReader, TcpSocket, TcpWriter};
use embassy_net::{IpAddress, IpEndpoint, Stack};
use embassy_time::{Duration, Timer, with_timeout};
use embedded_io_async::{Error as _, ErrorKind, ErrorType, Read, Write};

use crate::room::TcpBuffers;
use crate::tailscale::{Tailscale, TailscaleStream};

pub const KEEP_ALIVE: Duration = Duration::from_secs(15);
pub const TIMEOUT: Duration = Duration::from_secs(60);
/// Longer than a connection through Tailscale takes to close.
const CLOSING: Duration = Duration::from_secs(6);

pub enum DialError {
    NoMemory,
    Timeout,
    Refused,
    Tailscale(String),
}

/// How to reach servers.
#[derive(Clone, Copy)]
pub struct Dialer {
    pub stack: Stack<'static>,
    pub tailscale: &'static Tailscale,
}

impl Dialer {
    /// Connects to `endpoint`, as one of several connections.
    pub async fn dial(&self, endpoint: IpEndpoint) -> Result<Socket, DialError> {
        self.dial_with(endpoint, TcpBuffers::one).await
    }

    /// The same for the only connection that there is, which gets more memory.
    pub async fn dial_alone(&self, endpoint: IpEndpoint) -> Result<Socket, DialError> {
        self.dial_with(endpoint, TcpBuffers::alone).await
    }

    async fn dial_with(
        &self,
        endpoint: IpEndpoint,
        buffers: fn() -> Option<TcpBuffers>,
    ) -> Result<Socket, DialError> {
        let IpAddress::Ipv4(address) = endpoint.addr;
        if self.tailscale.reaches(address) {
            let stream = self.tailscale.connect(address, endpoint.port).await;
            return stream.map(Socket::Tailscale).map_err(DialError::Tailscale);
        }
        // One that is closing may still have them, but not for long.
        let free = async {
            loop {
                match buffers() {
                    Some(buffers) => return buffers,
                    None => Timer::after_millis(50).await,
                }
            }
        };
        let buffers = with_timeout(CLOSING, free).await.map_err(|_| DialError::NoMemory)?;
        let mut wifi = WifiSocket::new(self.stack, buffers);
        let sock = &mut wifi.sock;
        // Keep-alive MUST be set whenever `set_timeout` is enabled in smoltcp/embassy-net,
        // otherwise idle connections are forcibly closed after the timeout expires!
        sock.set_keep_alive(Some(KEEP_ALIVE));
        sock.set_timeout(Some(TIMEOUT));
        sock.set_nagle_enabled(false);
        match with_timeout(Duration::from_secs(10), sock.connect(endpoint)).await {
            Ok(Ok(())) => Ok(Socket::Wifi(wifi)),
            Ok(Err(_)) => Err(DialError::Refused),
            Err(_) => Err(DialError::Timeout),
        }
    }
}

pub fn alloc_zeroed_box(len: usize) -> Option<Box<[u8]>> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).ok()?;
    v.resize(len, 0);
    Some(v.into_boxed_slice())
}

/// Makes a value on the heap without a copy on the stack. `None` when there is no memory.
#[inline(never)]
#[expect(unsafe_code, reason = "`Box::try_new` is not stable")]
pub fn try_boxed<T>(make: impl FnOnce() -> T) -> Option<Pin<Box<T>>> {
    const { assert!(size_of::<T>() > 0) };
    // SAFETY: a `T` has a size, see above.
    let place = unsafe { alloc::alloc::alloc(Layout::new::<T>()) }.cast::<T>();
    if place.is_null() {
        return None;
    }
    // SAFETY: there is room for a `T`, which only this knows of, and a box frees it with its layout.
    let boxed = unsafe {
        place.write(make());
        Box::from_raw(place)
    };
    Some(Pin::from(boxed))
}

/// A socket with its buffers, which have to go after it.
pub struct WifiSocket {
    sock: TcpSocket<'static>,
    _buffers: TcpBuffers,
}

impl WifiSocket {
    #[expect(unsafe_code, reason = "the socket borrows from the same struct")]
    fn new(stack: Stack<'static>, mut buffers: TcpBuffers) -> Self {
        let (rx, tx) = buffers.both();
        // SAFETY: only the socket uses them, nobody gets it out of the `WifiSocket`, and they are freed
        // after it, as the fields are dropped in order. Moving `buffers` leaves them where they are.
        let (rx_slice, tx_slice): (&'static mut [u8], &'static mut [u8]) = unsafe {
            (
                core::slice::from_raw_parts_mut(rx.as_mut_ptr(), rx.len()),
                core::slice::from_raw_parts_mut(tx.as_mut_ptr(), tx.len()),
            )
        };
        let sock = TcpSocket::new(stack, rx_slice, tx_slice);
        Self { sock, _buffers: buffers }
    }
}

pub enum Socket {
    Wifi(WifiSocket),
    Tailscale(TailscaleStream),
}

pub enum SocketReader<'a> {
    Wifi(TcpReader<'a>),
    Tailscale(&'a TailscaleStream),
}

pub enum SocketWriter<'a> {
    Wifi(TcpWriter<'a>),
    Tailscale(&'a TailscaleStream),
}

impl Socket {
    pub fn split(&mut self) -> (SocketReader<'_>, SocketWriter<'_>) {
        match self {
            Self::Wifi(wifi) => {
                let (rx, tx) = wifi.sock.split();
                (SocketReader::Wifi(rx), SocketWriter::Wifi(tx))
            }
            Self::Tailscale(stream) => {
                (SocketReader::Tailscale(stream), SocketWriter::Tailscale(stream))
            }
        }
    }
}

impl ErrorType for Socket {
    type Error = ErrorKind;
}

impl ErrorType for SocketReader<'_> {
    type Error = ErrorKind;
}

impl ErrorType for SocketWriter<'_> {
    type Error = ErrorKind;
}

impl Read for SocketReader<'_> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, ErrorKind> {
        match self {
            Self::Wifi(rx) => rx.read(buf).await.map_err(|e| e.kind()),
            Self::Tailscale(stream) => stream.read(buf).await.map_err(|e| e.kind()),
        }
    }
}

impl Write for SocketWriter<'_> {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, ErrorKind> {
        match self {
            Self::Wifi(tx) => tx.write(buf).await.map_err(|e| e.kind()),
            Self::Tailscale(stream) => stream.write(buf).await.map_err(|e| e.kind()),
        }
    }

    async fn flush(&mut self) -> Result<(), ErrorKind> {
        match self {
            Self::Wifi(tx) => tx.flush().await.map_err(|e| e.kind()),
            // What was written is sent at once. This would wait until the server has it.
            Self::Tailscale(_) => Ok(()),
        }
    }
}

impl Read for Socket {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, ErrorKind> {
        self.split().0.read(buf).await
    }
}

impl Write for Socket {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, ErrorKind> {
        self.split().1.write(buf).await
    }

    async fn flush(&mut self) -> Result<(), ErrorKind> {
        self.split().1.flush().await
    }
}
