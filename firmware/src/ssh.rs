//! Embedded `#![no_std]` SSH client tunnel (`sunset` + `sunset-async`) for RP2350.
//!
//! Opens a single encrypted SSH connection to the user's Rex host and multiplexes
//! `rex __internal dial-stdio` exec channels for `/api/control` and `/api/data`
//! WebSockets — matching official Rex SSH transport without needing `--allow-anonymous`
//! or any plain HTTP listener on the host.

use core::cell::Cell;

use embassy_futures::select::{Either3, select3};
use embassy_net::tcp::TcpSocket;
use embassy_net::{IpEndpoint, Stack};
use embassy_rp::clocks::RoscRng;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, with_timeout};
use sunset::{CliEvent, SignKey};
use sunset_async::{ChanInOut, ProgressHolder, SSHClient};

use crate::ws_client::NetError;

/// Exact connection stage failure reported back to the Server Config UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshFailReason {
    MissingUser,
    TcpTimeout,
    TcpRefused,
    KeyParseFailed,
    NoCredentials,
    NoCredentialsNoSd,
    AuthRejected,
    AuthTimeout,
    Disconnected,
    ChannelTimeout,
    ChannelFailed,
    WsHandshakeTimeout,
    WsHandshakeFailed,
    RexHelloFailed,
    RexBootstrapFailed,
}

impl SshFailReason {
    pub fn message(self) -> &'static str {
        match self {
            Self::MissingUser => "SSH: username is empty",
            Self::TcpTimeout => "SSH: TCP connect timeout",
            Self::TcpRefused => "SSH: TCP connect refused",
            Self::KeyParseFailed => "SSH: invalid SSH key format",
            Self::NoCredentials => "SSH: no Pass or SSH.KEY on SD",
            Self::NoCredentialsNoSd => "SSH: no Pass (SD not mounted!)",
            Self::AuthRejected => "SSH: auth rejected (user/pass/key)",
            Self::AuthTimeout => "SSH: handshake/auth timeout",
            Self::Disconnected => "SSH: peer disconnected",
            Self::ChannelTimeout => "SSH: dial-stdio channel timeout",
            Self::ChannelFailed => "SSH: exec rex dial-stdio failed",
            Self::WsHandshakeTimeout => "SSH: rex WS handshake timeout",
            Self::WsHandshakeFailed => "SSH: rex not running or bad WS",
            Self::RexHelloFailed => "SSH: rex control hello failed",
            Self::RexBootstrapFailed => "SSH: rex session bootstrap failed",
        }
    }
}

/// Custom `getrandom` backend backed by RP2350's hardware ring oscillator RNG.
#[unsafe(no_mangle)]
unsafe extern "Rust" fn __getrandom_v03_custom(
    dest: *mut u8,
    len: usize,
) -> Result<(), getrandom::Error> {
    if dest.is_null() {
        return Err(getrandom::Error::new_custom(1));
    }
    let slice = unsafe { core::slice::from_raw_parts_mut(dest, len) };
    let mut rng = RoscRng;
    rng.fill_bytes(slice);
    Ok(())
}

/// Default remote command that locates `rex` even in non-interactive macOS/Linux
/// SSH shells (where `/opt/homebrew/bin` or `~/.local/bin` may not be on `PATH`)
/// and discards stderr so it can never stall an SSH channel window.
pub const DEFAULT_DIAL_STDIO_CMD: &str = concat!(
    "PATH=\"$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:",
    "$HOME/Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS:",
    "$PATH\" exec rex __internal dial-stdio 2>/dev/null"
);

#[derive(Clone, Copy)]
pub struct SshConfig<'a> {
    pub user: &'a str,
    pub pass: &'a str,
    pub key: &'a str,
    pub sd_mounted: bool,
    pub cmd: &'a str,
}

/// Handle passed to the Rex session loop once SSH authentication succeeds.
pub struct SshTunnel<'c, 'buf> {
    client: &'c SSHClient<'buf>,
    session_opened: &'c Signal<NoopRawMutex, ()>,
}

impl<'c, 'buf> SshTunnel<'c, 'buf> {
    /// Opens a fresh `rex __internal dial-stdio` exec channel over the existing
    /// encrypted SSH connection.
    pub async fn open_dial_stdio(&self) -> Result<ChanInOut<'c>, NetError> {
        self.session_opened.reset();
        let (io, _stderr) = with_timeout(Duration::from_secs(10), self.client.open_session_nopty())
            .await
            .map_err(|_| NetError::Timeout)?
            .map_err(|_| NetError::Connect)?;
        with_timeout(Duration::from_secs(10), self.session_opened.wait())
            .await
            .map_err(|_| NetError::Timeout)?;
        Ok(io)
    }
}

/// Connects to `endpoint` over TCP, performs SSH handshake & authentication via
/// `sunset`, and runs `app(SshTunnel)` concurrently with the SSH transport pump
/// and event loop until any of them finishes or fails.
pub async fn run_ssh_tunnel<'buf, F>(
    stack: Stack<'static>,
    endpoint: IpEndpoint,
    cfg: SshConfig<'_>,
    tcp_rx_buf: &mut [u8],
    tcp_tx_buf: &mut [u8],
    ssh_in_buf: &'buf mut [u8],
    ssh_out_buf: &'buf mut [u8],
    app: F,
) -> Result<(), SshFailReason>
where
    F: AsyncFnOnce(SshTunnel<'_, 'buf>) -> Result<(), SshFailReason>,
{
    if cfg.user.is_empty() {
        return Err(SshFailReason::MissingUser);
    }

    let mut sock = TcpSocket::new(stack, tcp_rx_buf, tcp_tx_buf);
    sock.set_timeout(Some(Duration::from_secs(30)));
    match with_timeout(Duration::from_secs(10), sock.connect(endpoint)).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => return Err(SshFailReason::TcpRefused),
        Err(_) => return Err(SshFailReason::TcpTimeout),
    }

    let (mut tcp_rx, mut tcp_tx) = sock.split();
    let client = SSHClient::new(ssh_in_buf, ssh_out_buf);
    let auth_ready = Signal::<NoopRawMutex, ()>::new();
    let session_opened = Signal::<NoopRawMutex, ()>::new();

    let authenticated = Cell::new(false);
    let pubkey_tried = Cell::new(false);
    let pass_tried = Cell::new(false);
    let key_parse_failed = Cell::new(false);
    let fail_reason = Cell::new(None::<SshFailReason>);

    let set_fail = |r: SshFailReason| {
        if fail_reason.get().is_none() {
            fail_reason.set(Some(r));
        }
    };

    let classify_disconnect = || {
        if authenticated.get() {
            SshFailReason::Disconnected
        } else if key_parse_failed.get() && !pass_tried.get() {
            SshFailReason::KeyParseFailed
        } else if pubkey_tried.get() || pass_tried.get() {
            SshFailReason::AuthRejected
        } else if cfg.pass.is_empty() && cfg.key.trim().is_empty() {
            if cfg.sd_mounted {
                SshFailReason::NoCredentials
            } else {
                SshFailReason::NoCredentialsNoSd
            }
        } else {
            SshFailReason::Disconnected
        }
    };

    let ssh_io = async {
        let _ = client.run(&mut tcp_rx, &mut tcp_tx).await;
    };

    let ssh_events = async {
        loop {
            let mut ph = ProgressHolder::new();
            match client.progress(&mut ph).await {
                Ok(CliEvent::Hostkey(r)) => {
                    if r.accept().is_err() {
                        set_fail(SshFailReason::Disconnected);
                        return;
                    }
                }
                Ok(CliEvent::Username(r)) => {
                    if r.username(cfg.user).is_err() {
                        set_fail(SshFailReason::Disconnected);
                        return;
                    }
                }
                Ok(CliEvent::Pubkey(r)) => {
                    if !pubkey_tried.get() && !cfg.key.trim().is_empty() {
                        pubkey_tried.set(true);
                        match SignKey::from_openssh(cfg.key.trim()) {
                            Ok(sign_key) => {
                                if r.pubkey(sign_key).is_err() {
                                    set_fail(SshFailReason::AuthRejected);
                                    return;
                                }
                                continue;
                            }
                            Err(_) => {
                                key_parse_failed.set(true);
                            }
                        }
                    }
                    if r.skip().is_err() {
                        set_fail(classify_disconnect());
                        return;
                    }
                }
                Ok(CliEvent::Password(r)) => {
                    if !pass_tried.get() && !cfg.pass.is_empty() {
                        pass_tried.set(true);
                        if r.password(cfg.pass).is_err() {
                            set_fail(SshFailReason::AuthRejected);
                            return;
                        }
                    } else if r.skip().is_err() {
                        set_fail(classify_disconnect());
                        return;
                    }
                }
                Ok(CliEvent::Authenticated) => {
                    authenticated.set(true);
                    auth_ready.signal(());
                }
                Ok(CliEvent::SessionOpened(mut opener)) => {
                    if opener.exec(cfg.cmd).is_err() {
                        set_fail(SshFailReason::ChannelFailed);
                        return;
                    }
                    session_opened.signal(());
                }
                Ok(CliEvent::Defunct) | Ok(CliEvent::Disconnected(_)) | Err(_) => {
                    set_fail(classify_disconnect());
                    return;
                }
                Ok(_) => {}
            }
        }
    };

    let app_fut = async {
        if with_timeout(Duration::from_secs(15), auth_ready.wait())
            .await
            .is_err()
        {
            return Err(SshFailReason::AuthTimeout);
        }
        let tunnel = SshTunnel {
            client: &client,
            session_opened: &session_opened,
        };
        app(tunnel).await
    };

    match select3(ssh_io, ssh_events, app_fut).await {
        Either3::Third(res) => res,
        Either3::First(()) | Either3::Second(()) => {
            Err(fail_reason.get().unwrap_or_else(classify_disconnect))
        }
    }
}
