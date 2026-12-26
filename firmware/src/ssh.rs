//! Embedded `#![no_std]` SSH client tunnel (`sunset` + `sunset-async`) for RP2350.
//!
//! Opens a single encrypted SSH connection to the user's Rex host and multiplexes
//! `rex __internal dial-stdio` exec channels for `/api/control` and `/api/data`
//! WebSockets — matching official Rex SSH transport without needing `--allow-anonymous`
//! or any plain HTTP listener on the host.

use alloc::format;
use alloc::string::String;
use core::cell::{Cell, RefCell};

use embassy_futures::select::{Either3, select3};
use embassy_net::tcp::TcpSocket;
use embassy_net::{IpEndpoint, Stack};
use embassy_rp::clocks::RoscRng;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer, with_timeout};
use sunset::{CliEvent, SignKey};
use sunset_async::{ChanInOut, ProgressHolder, SSHClient};

use crate::ws_client::NetError;

/// Exact connection stage failure reported back to the Server Config UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshFailReason {
    MissingUser,
    TcpTimeout,
    TcpRefused,
    KeyParseFailed,
    NoCredentials,
    NoCredentialsNoSd,
    AuthRejected(&'static str),
    AuthTimeout(&'static str),
    ChannelTimeout,
    ChannelFailed,
    WsHandshakeTimeout,
    WsHandshakeFailed,
    RexHelloFailed,
    #[allow(dead_code)]
    RexBootstrapFailed,
    Detail(String),
}

impl SshFailReason {
    pub fn message(&self) -> String {
        match self {
            Self::MissingUser => String::from("SSH: username is empty"),
            Self::TcpTimeout => String::from("SSH: TCP connect timeout"),
            Self::TcpRefused => String::from("SSH: TCP connect refused"),
            Self::KeyParseFailed => String::from("SSH: invalid SSH key format"),
            Self::NoCredentials => String::from("SSH: no Pass or SSH.KEY on SD"),
            Self::NoCredentialsNoSd => String::from("SSH: no Pass (SD not mounted!)"),
            Self::AuthRejected(stage) => format!("SSH[{stage}]: auth rejected (user/pass/key)"),
            Self::AuthTimeout(stage) => format!("SSH[{stage}]: handshake/auth timeout"),
            Self::ChannelTimeout => String::from("SSH: dial-stdio channel timeout"),
            Self::ChannelFailed => String::from("SSH: exec rex dial-stdio failed"),
            Self::WsHandshakeTimeout => String::from("SSH: rex WS handshake timeout"),
            Self::WsHandshakeFailed => String::from("SSH: rex not running or bad WS"),
            Self::RexHelloFailed => String::from("SSH: rex control hello failed"),
            Self::RexBootstrapFailed => String::from("SSH: rex session bootstrap failed"),
            Self::Detail(s) => s.clone(),
        }
    }
}

fn format_sunset_err(stage: &'static str, err: &sunset::Error) -> String {
    match err {
        sunset::Error::AlgoNoMatch { algo } => format!("SSH[{stage}]: no {algo} match"),
        sunset::Error::BigPacket { size } => format!("SSH[{stage}]: big pkt {size}B"),
        sunset::Error::NoAuthMethods => format!("SSH[{stage}]: no supported auth method"),
        sunset::Error::NotSSH => format!("SSH[{stage}]: peer is not SSH-2.0"),
        sunset::Error::BadKex => format!("SSH[{stage}]: bad KEX"),
        sunset::Error::BadSig => format!("SSH[{stage}]: bad hostkey sig"),
        sunset::Error::BadDecrypt => format!("SSH[{stage}]: bad decrypt"),
        sunset::Error::BadKey => format!("SSH[{stage}]: bad key"),
        sunset::Error::NoRoom { .. } => format!("SSH[{stage}]: SSH buf full"),
        sunset::Error::SSHProto { .. } => format!("SSH[{stage}]: SSH proto err"),
        sunset::Error::SSHProtoUnsupported => format!("SSH[{stage}]: unsupported SSH proto"),
        sunset::Error::Custom { msg } => format!("SSH[{stage}]: {msg}"),
        other => format!("SSH[{stage}]: {other}"),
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

/// The same for `hc`, which speaks the API of herdr-core on stdin and stdout.
pub const HC_CONNECT_CMD: &str = concat!(
    "PATH=\"$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\" ",
    "exec hc connect 2>/dev/null"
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
    // Keep-alive MUST be set whenever `set_timeout` is enabled in smoltcp/embassy-net,
    // otherwise idle SSH connections are forcibly closed after the timeout expires!
    sock.set_keep_alive(Some(Duration::from_secs(15)));
    sock.set_timeout(Some(Duration::from_secs(60)));
    sock.set_nagle_enabled(false);
    match with_timeout(Duration::from_secs(10), sock.connect(endpoint)).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => return Err(SshFailReason::TcpRefused),
        Err(_) => return Err(SshFailReason::TcpTimeout),
    }

    let (mut tcp_rx, mut tcp_tx) = sock.split();
    let client = SSHClient::new(ssh_in_buf, ssh_out_buf);
    let auth_ready = Signal::<NoopRawMutex, ()>::new();
    let session_opened = Signal::<NoopRawMutex, ()>::new();

    let stage = Cell::new("KEX");
    let authenticated = Cell::new(false);
    let pubkey_tried = Cell::new(false);
    let pass_tried = Cell::new(false);
    let key_parse_failed = Cell::new(false);
    let fail_reason: RefCell<Option<SshFailReason>> = RefCell::new(None);

    let set_fail = |r: SshFailReason| {
        let mut slot = fail_reason.borrow_mut();
        if slot.is_none() {
            *slot = Some(r);
        }
    };

    let classify_no_auth = || {
        let st = stage.get();
        if key_parse_failed.get() && !pass_tried.get() {
            SshFailReason::KeyParseFailed
        } else if pubkey_tried.get() || pass_tried.get() {
            SshFailReason::AuthRejected(st)
        } else if cfg.pass.is_empty() && cfg.key.trim().is_empty() {
            if cfg.sd_mounted {
                SshFailReason::NoCredentials
            } else {
                SshFailReason::NoCredentialsNoSd
            }
        } else {
            SshFailReason::Detail(format!("SSH[{st}]: server needs pubkey/kbd-int"))
        }
    };

    let classify_eof = || {
        let st = stage.get();
        if authenticated.get() {
            SshFailReason::Detail(format!("SSH[{st}]: closed after auth"))
        } else if key_parse_failed.get() && !pass_tried.get() {
            SshFailReason::KeyParseFailed
        } else if pubkey_tried.get() || pass_tried.get() {
            SshFailReason::AuthRejected(st)
        } else if cfg.pass.is_empty() && cfg.key.trim().is_empty() {
            if cfg.sd_mounted {
                SshFailReason::NoCredentials
            } else {
                SshFailReason::NoCredentialsNoSd
            }
        } else {
            SshFailReason::Detail(format!("SSH[{st}]: TCP EOF / closed"))
        }
    };

    let ssh_io = async {
        let res = client.run(&mut tcp_rx, &mut tcp_tx).await;
        // Allow `ssh_events` to drain any buffered `Disconnected` / `Defunct` / `Err`
        // before `select3` tears down the event loop on TCP EOF.
        Timer::after(Duration::from_millis(250)).await;
        if let Err(e) = res {
            set_fail(SshFailReason::Detail(format_sunset_err(stage.get(), &e)));
        }
    };

    let ssh_events = async {
        loop {
            let mut ph = ProgressHolder::new();
            match client.progress(&mut ph).await {
                Ok(CliEvent::Hostkey(r)) => {
                    stage.set("Hostkey");
                    if let Err(e) = r.accept() {
                        set_fail(SshFailReason::Detail(format_sunset_err("Hostkey", &e)));
                        return;
                    }
                }
                Ok(CliEvent::Username(r)) => {
                    stage.set("User");
                    if let Err(e) = r.username(cfg.user) {
                        set_fail(SshFailReason::Detail(format_sunset_err("User", &e)));
                        return;
                    }
                }
                Ok(CliEvent::Pubkey(r)) => {
                    stage.set("Pubkey");
                    if !pubkey_tried.get() && !cfg.key.trim().is_empty() {
                        pubkey_tried.set(true);
                        match SignKey::from_openssh(cfg.key.trim()) {
                            Ok(sign_key) => {
                                if let Err(e) = r.pubkey(sign_key) {
                                    set_fail(SshFailReason::Detail(format_sunset_err(
                                        "Pubkey", &e,
                                    )));
                                    return;
                                }
                                continue;
                            }
                            Err(_) => {
                                key_parse_failed.set(true);
                            }
                        }
                    }
                    if let Err(e) = r.skip() {
                        if matches!(e, sunset::Error::NoAuthMethods) {
                            set_fail(classify_no_auth());
                        } else {
                            set_fail(SshFailReason::Detail(format_sunset_err("Pubkey", &e)));
                        }
                        return;
                    }
                }
                Ok(CliEvent::Password(r)) => {
                    stage.set("Pass");
                    if !pass_tried.get() && !cfg.pass.is_empty() {
                        pass_tried.set(true);
                        if let Err(e) = r.password(cfg.pass) {
                            set_fail(SshFailReason::Detail(format_sunset_err("Pass", &e)));
                            return;
                        }
                    } else if let Err(e) = r.skip() {
                        if matches!(e, sunset::Error::NoAuthMethods) {
                            set_fail(classify_no_auth());
                        } else {
                            set_fail(SshFailReason::Detail(format_sunset_err("Pass", &e)));
                        }
                        return;
                    }
                }
                Ok(CliEvent::Authenticated) => {
                    stage.set("AuthOK");
                    authenticated.set(true);
                    auth_ready.signal(());
                }
                Ok(CliEvent::SessionOpened(mut opener)) => {
                    stage.set("Exec");
                    if opener.exec(cfg.cmd).is_err() {
                        set_fail(SshFailReason::ChannelFailed);
                        return;
                    }
                    session_opened.signal(());
                }
                Ok(CliEvent::Disconnected(d)) => {
                    let st = stage.get();
                    let code = d.reason_code();
                    let desc = d.desc().unwrap_or("").trim();
                    let msg = if desc.is_empty() {
                        format!("SSH[{st}]: disc({code})")
                    } else {
                        let short: String = desc.chars().take(34).collect();
                        format!("SSH[{st}]: disc({code}) {short}")
                    };
                    set_fail(SshFailReason::Detail(msg));
                    return;
                }
                Ok(CliEvent::Defunct) => {
                    set_fail(classify_eof());
                    return;
                }
                Err(e) => {
                    if matches!(e, sunset::Error::NoAuthMethods) {
                        set_fail(classify_no_auth());
                    } else {
                        set_fail(SshFailReason::Detail(format_sunset_err(stage.get(), &e)));
                    }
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
            return Err(SshFailReason::AuthTimeout(stage.get()));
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
            Err(fail_reason.into_inner().unwrap_or_else(classify_eof))
        }
    }
}
