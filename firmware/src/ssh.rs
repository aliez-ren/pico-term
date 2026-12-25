//! Embedded `#![no_std]` SSH client tunnel (`sunset` + `sunset-async`) for RP2350.
//!
//! Opens a single encrypted SSH connection to the user's Rex host and multiplexes
//! `rex __internal dial-stdio` exec channels for `/api/control` and `/api/data`
//! WebSockets — matching official Rex SSH transport without needing `--allow-anonymous`
//! or any plain HTTP listener on the host.

use embassy_futures::select::select3;
use embassy_net::tcp::TcpSocket;
use embassy_net::{IpEndpoint, Stack};
use embassy_rp::clocks::RoscRng;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, with_timeout};
use sunset::{CliEvent, SignKey};
use sunset_async::{ChanInOut, ProgressHolder, SSHClient};

use crate::ws_client::NetError;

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
pub struct SshConfig {
    pub user: &'static str,
    pub pass: &'static str,
    pub key: &'static str,
    pub cmd: &'static str,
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
        let (io, _stderr) = self
            .client
            .open_session_nopty()
            .await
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
    cfg: SshConfig,
    tcp_rx_buf: &mut [u8],
    tcp_tx_buf: &mut [u8],
    ssh_in_buf: &'buf mut [u8],
    ssh_out_buf: &'buf mut [u8],
    app: F,
) where
    F: AsyncFnOnce(SshTunnel<'_, 'buf>),
{
    let mut sock = TcpSocket::new(stack, tcp_rx_buf, tcp_tx_buf);
    sock.set_timeout(Some(Duration::from_secs(30)));
    if with_timeout(Duration::from_secs(10), sock.connect(endpoint))
        .await
        .ok()
        .and_then(|r| r.ok())
        .is_none()
    {
        return;
    }

    let (mut tcp_rx, mut tcp_tx) = sock.split();
    let client = SSHClient::new(ssh_in_buf, ssh_out_buf);
    let auth_ready = Signal::<NoopRawMutex, ()>::new();
    let session_opened = Signal::<NoopRawMutex, ()>::new();

    let ssh_io = async {
        let _ = client.run(&mut tcp_rx, &mut tcp_tx).await;
    };

    let ssh_events = async {
        let mut pubkey_tried = false;
        let mut pass_tried = false;
        loop {
            let mut ph = ProgressHolder::new();
            match client.progress(&mut ph).await {
                Ok(CliEvent::Hostkey(r)) => {
                    if r.accept().is_err() {
                        return;
                    }
                }
                Ok(CliEvent::Username(r)) => {
                    if r.username(cfg.user).is_err() {
                        return;
                    }
                }
                Ok(CliEvent::Pubkey(r)) => {
                    if !pubkey_tried && !cfg.key.trim().is_empty() {
                        pubkey_tried = true;
                        if let Ok(sign_key) = SignKey::from_openssh(cfg.key.trim()) {
                            if r.pubkey(sign_key).is_err() {
                                return;
                            }
                            continue;
                        }
                    }
                    if r.skip().is_err() {
                        return;
                    }
                }
                Ok(CliEvent::Password(r)) => {
                    if !pass_tried && !cfg.pass.is_empty() {
                        pass_tried = true;
                        if r.password(cfg.pass).is_err() {
                            return;
                        }
                    } else if r.skip().is_err() {
                        return;
                    }
                }
                Ok(CliEvent::Authenticated) => {
                    auth_ready.signal(());
                }
                Ok(CliEvent::SessionOpened(mut opener)) => {
                    if opener.exec(cfg.cmd).is_err() {
                        return;
                    }
                    session_opened.signal(());
                }
                Ok(CliEvent::Defunct) | Ok(CliEvent::Disconnected(_)) | Err(_) => {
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
            return;
        }
        let tunnel = SshTunnel {
            client: &client,
            session_opened: &session_opened,
        };
        app(tunnel).await;
    };

    let _ = select3(ssh_io, ssh_events, app_fut).await;
}
