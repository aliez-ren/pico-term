//! Embedded `#![no_std]` SSH client tunnel (`sunset` + `sunset-async`) for RP2350.
//!
//! Opens a single encrypted SSH connection to the user's Rex host and multiplexes
//! `rex __internal dial-stdio` exec channels for `/api/control` and `/api/data`
//! WebSockets — matching official Rex SSH transport without needing `--allow-anonymous`
//! or any plain HTTP listener on the host.

use core::cell::{Cell, RefCell};

use embassy_futures::select::{Either3, select3};
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer, with_timeout};
use pico_term_core::config::{self, Typed};
use pico_term_core::fixed::{Line, cut};
use pico_term_core::{text, words};
use sunset::CliEvent;
use sunset_async::{ChanInOut, ProgressHolder, SSHClient};

use crate::net::{DialError, Socket};
use crate::server_pool::SshKey;
use crate::shared::Shared;
use crate::tailscale::Failure;
use crate::ws_client::NetError;

/// Exact connection stage failure reported back to the Server Config UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshFailReason {
    MissingUser,
    /// The user has not seen this fingerprint yet.
    NewHostKey(Typed),
    HostKeyChanged,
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
    /// One that will not go away by itself.
    Detail(Line),
    /// One that may.
    Passing(Line),
}

impl SshFailReason {
    /// Whether it may work later without the user. Too many wrong passwords can lock them out, so
    /// nothing about the login is here.
    pub const fn may_pass(&self) -> bool {
        matches!(
            self,
            Self::TcpTimeout
                | Self::TcpRefused
                | Self::AuthTimeout(_)
                | Self::ChannelTimeout
                | Self::WsHandshakeTimeout
                | Self::Passing(_)
        )
    }

    pub fn message(&self) -> Line {
        match self {
            Self::MissingUser => text::SSH_NEEDS_USER.into(),
            Self::NewHostKey(_) => text::CHECK_KEY.into(),
            Self::HostKeyChanged => text::KEY_CHANGED.into(),
            Self::TcpTimeout => text::TCP_TIMEOUT.into(),
            Self::TcpRefused => text::TCP_REFUSED.into(),
            Self::KeyParseFailed => text::KEY_UNREADABLE.into(),
            Self::NoCredentials => text::NO_CREDENTIALS.into(),
            Self::NoCredentialsNoSd => text::NO_CREDENTIALS_NO_CARD.into(),
            Self::AuthRejected(_) => text::AUTH_REJECTED.into(),
            Self::AuthTimeout(stage) => text::ssh_too_long(stage),
            Self::ChannelTimeout => text::CHANNEL_TIMEOUT.into(),
            Self::ChannelFailed => text::CHANNEL_FAILED.into(),
            Self::WsHandshakeTimeout => text::REX_NO_ANSWER.into(),
            Self::WsHandshakeFailed => text::REX_NOT_RUNNING.into(),
            Self::RexHelloFailed => text::REX_UNEXPECTED.into(),
            Self::Detail(s) | Self::Passing(s) => s.clone(),
        }
    }
}

fn format_sunset_err(stage: &'static str, err: &sunset::Error) -> Line {
    match err {
        sunset::Error::AlgoNoMatch { algo } => words!("SSH[{stage}]: no {algo} match"),
        sunset::Error::BigPacket { size } => words!("SSH[{stage}]: big pkt {size}B"),
        sunset::Error::NoAuthMethods => words!("SSH[{stage}]: no supported auth method"),
        sunset::Error::NotSSH => words!("SSH[{stage}]: peer is not SSH-2.0"),
        sunset::Error::BadKex => words!("SSH[{stage}]: bad KEX"),
        sunset::Error::BadSig => words!("SSH[{stage}]: bad hostkey sig"),
        sunset::Error::BadDecrypt => words!("SSH[{stage}]: bad decrypt"),
        sunset::Error::BadKey => words!("SSH[{stage}]: bad key"),
        sunset::Error::NoRoom { .. } => words!("SSH[{stage}]: SSH buf full"),
        sunset::Error::SSHProto { .. } => words!("SSH[{stage}]: SSH proto err"),
        sunset::Error::SSHProtoUnsupported => words!("SSH[{stage}]: unsupported SSH proto"),
        sunset::Error::Custom { msg } => words!("SSH[{stage}]: {msg}"),
        other => words!("SSH[{stage}]: {other}"),
    }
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
    pub key: &'a Shared<SshKey>,
    /// The fingerprint of the server's key, or empty if it is not known yet.
    pub host_key: &'a str,
    pub cmd: &'a str,
}

impl From<DialError> for SshFailReason {
    fn from(error: DialError) -> Self {
        match error {
            DialError::NoMemory => Self::Passing(text::SSH_NO_MEMORY.into()),
            DialError::Timeout => Self::TcpTimeout,
            DialError::Refused => Self::TcpRefused,
            DialError::Tailscale(Failure { error, may_pass: true }) => Self::Passing(error),
            DialError::Tailscale(Failure { error, .. }) => Self::Detail(error),
        }
    }
}

/// Handle passed to the Rex session loop once SSH authentication succeeds.
pub struct SshTunnel<'c, 'buf> {
    client: &'c SSHClient<'buf>,
    session_opened: &'c Signal<NoopRawMutex, ()>,
}

impl<'c> SshTunnel<'c, '_> {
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

/// Performs SSH handshake & authentication over `sock` via `sunset`, and runs `app(SshTunnel)` concurrently with the SSH transport pump
/// and event loop until any of them finishes or fails.
#[expect(clippy::too_many_lines, reason = "one loop, whose parts share the connection")]
pub async fn run_ssh_tunnel<'buf, F, T>(
    mut sock: Socket,
    cfg: SshConfig<'_>,
    ssh_in_buf: &'buf mut [u8],
    ssh_out_buf: &'buf mut [u8],
    app: F,
) -> Result<T, SshFailReason>
where
    F: AsyncFnOnce(SshTunnel<'_, 'buf>) -> Result<T, SshFailReason>,
{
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

    // `otherwise` if nothing explains why the server did not let us in.
    let not_let_in = |otherwise: &str| {
        let st = stage.get();
        if key_parse_failed.get() && !pass_tried.get() {
            SshFailReason::KeyParseFailed
        } else if pubkey_tried.get() || pass_tried.get() {
            SshFailReason::AuthRejected(st)
        } else if cfg.pass.is_empty() && cfg.key.borrow().key.is_none() {
            if cfg.key.borrow().sd_mounted {
                SshFailReason::NoCredentials
            } else {
                SshFailReason::NoCredentialsNoSd
            }
        } else {
            SshFailReason::Detail(words!("SSH[{st}]: {otherwise}"))
        }
    };

    let classify_eof = || {
        if authenticated.get() {
            SshFailReason::Passing(words!("SSH[{}]: closed after auth", stage.get()))
        } else {
            not_let_in("TCP EOF / closed")
        }
    };

    let classify_error = |e: &sunset::Error| {
        if matches!(e, sunset::Error::NoAuthMethods) {
            not_let_in("server needs pubkey/kbd-int")
        } else {
            SshFailReason::Detail(format_sunset_err(stage.get(), e))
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
                    let fingerprint = match r.hostkey().and_then(|key| key.fingerprint()) {
                        Ok(fingerprint) => cut::<{ config::MAX_TEXT }>(fingerprint),
                        Err(e) => {
                            set_fail(SshFailReason::Detail(format_sunset_err("Hostkey", &e)));
                            return;
                        }
                    };
                    // This comes before the login, so nobody else gets the password.
                    if fingerprint != cfg.host_key {
                        set_fail(if cfg.host_key.is_empty() {
                            SshFailReason::NewHostKey(fingerprint)
                        } else {
                            SshFailReason::HostKeyChanged
                        });
                        let _ = r.reject();
                        return;
                    }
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
                    // A copy, as the app waits while this has the key, and signing takes long.
                    let key = cfg.key.borrow().key.clone();
                    if !pubkey_tried.get()
                        && let Some(key) = key
                    {
                        pubkey_tried.set(true);
                        match key {
                            Ok(sign_key) => {
                                if let Err(e) = r.pubkey(sign_key) {
                                    set_fail(SshFailReason::Detail(format_sunset_err(
                                        "Pubkey", &e,
                                    )));
                                    return;
                                }
                                continue;
                            }
                            Err(()) => {
                                key_parse_failed.set(true);
                            }
                        }
                    }
                    if let Err(e) = r.skip() {
                        set_fail(classify_error(&e));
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
                        set_fail(classify_error(&e));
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
                        words!("SSH[{st}]: disc({code})")
                    } else {
                        let short = cut::<34>(desc);
                        words!("SSH[{st}]: disc({code}) {short}")
                    };
                    set_fail(SshFailReason::Detail(msg));
                    return;
                }
                Ok(CliEvent::Defunct) => {
                    set_fail(classify_eof());
                    return;
                }
                Err(e) => {
                    set_fail(classify_error(&e));
                    return;
                }
                Ok(_) => {}
            }
        }
    };

    let app_fut = async {
        if with_timeout(Duration::from_secs(15), auth_ready.wait()).await.is_err() {
            return Err(SshFailReason::AuthTimeout(stage.get()));
        }
        let tunnel = SshTunnel { client: &client, session_opened: &session_opened };
        app(tunnel).await
    };

    match select3(ssh_io, ssh_events, app_fut).await {
        Either3::Third(res) => res,
        Either3::First(()) | Either3::Second(()) => {
            Err(fail_reason.into_inner().unwrap_or_else(classify_eof))
        }
    }
}
