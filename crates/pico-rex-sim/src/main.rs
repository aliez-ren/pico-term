//! macOS 320x320 desktop simulator for PicoCalc `pico-rex`.
//!
//! Supports three Rex transports (all sharing `pico_rex_core::ws`):
//!   --url local                     connect directly via `rex __internal dial-stdio` (no --allow-anonymous!)
//!   --url ssh://[user@]host[:port]  connect via SSH exec `rex __internal dial-stdio` (no --allow-anonymous!)
//!   --url ws://127.0.0.1:7297       connect directly via plain TCP WebSocket
//!   --demo                          offline 320x320 ChillBitmap 7x7 + libghostty-vt demo
//!
//! Window: `--scale N` draws each LCD pixel as NxN physical pixels (default: largest that
//! fits the display); `--bare` shows only the LCD.

mod chassis;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::env;
use std::fs::{self, File};
use std::future::Future;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, TcpStream};
use std::path::PathBuf;
use std::pin::pin;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc::{self, Receiver, Sender}};
use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use minifb::{Key as FbKey, KeyRepeat, Scale, Window, WindowOptions};
use crate::chassis::{PicoCalcChassis, fit_lcd_scale};
use pico_rex_core::app::{AppConfig, DataPoll, HalServerInfo, PicoRexApp, PlatformHal};
use pico_rex_core::config::{PicoConfig, RexServerProfile, WifiAp};
use pico_rex_core::font::{FONT_LINE_H, FONT_NAME, FONT_WIDE_W};
use pico_rex_core::ime::{
    BUILTIN_DICT_BYTES, DictSource, ImeAction, PinyinIme, PrdbDict, PsramCachedDict,
    SliceDictSource, UserDb,
};
use pico_rex_core::key::Key;
use pico_rex_core::protocol::{
    BootstrapPayload, CONTROL_PATH, CONTROL_SUBPROTOCOL, ControlIncoming, DATA_PATH,
    DATA_SUBPROTOCOL, DataConnectPayload, DataConnectResponse, EmptyPayload, PaneEntry,
    RexNotification, ServerConnState, SessionAttachPayload, TERMINAL_DATA_REF, TerminalWriteArgs,
    TerminalWritePayload, decode_control_incoming, decode_data_welcome, encode_control_hello,
    encode_control_request, encode_data_hello, extract_panes_from_view, parse_rex_notification,
    parse_session_list, session_create_shell_payload,
};
use pico_rex_core::psram::{MockPsram, PICOCALC_PSRAM_BYTES, PsramSnapshotCache, PsramStore};
use pico_rex_core::renderer::{
    DisplaySink, SCREEN_H, SCREEN_W, StripRenderer, TERM_COLS, TERM_ROWS,
};
use pico_rex_core::snapshot_stream::{SnapshotAssembler, SnapshotEvent};
use pico_rex_core::ws::{
    WsDecoder, WsMessage, build_upgrade_request, encode_binary, encode_close, encode_pong,
    encode_text, parse_upgrade_response,
};
use pico_rex_vt::{DirtyState, RenderState, Terminal, memory_stats, reset_peak_memory};
use serde_json::Value;

/// Remote shell snippet that locates `rex` on macOS and Linux even under minimal SSH PATH.
const REMOTE_DIAL_STDIO_CMD: &str = "sh -lc 'for d in \"$HOME/.local/bin\" /opt/homebrew/bin \"$HOME/Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS\"; do PATH=\"$PATH:$d\"; done; exec rex __internal dial-stdio'";

/// 320x320 ARGB8888 surface fed solely via `DisplaySink::push_strip` (matching SPI LCD DMA).
struct SimDisplay {
    argb: Vec<u32>,
}

impl SimDisplay {
    fn new() -> Self {
        Self {
            argb: vec![0xFF00_0000; SCREEN_W * SCREEN_H],
        }
    }

    fn rgb565_to_argb(px: u16) -> u32 {
        let r5 = ((px >> 11) & 0x1F) as u32;
        let g6 = ((px >> 5) & 0x3F) as u32;
        let b5 = (px & 0x1F) as u32;
        let r = (r5 << 3) | (r5 >> 2);
        let g = (g6 << 2) | (g6 >> 4);
        let b = (b5 << 3) | (b5 >> 2);
        0xFF00_0000 | (r << 16) | (g << 8) | b
    }

    fn save_ppm(&self, path: &str) -> std::io::Result<()> {
        let mut f = std::fs::File::create(path)?;
        write!(f, "P6\n{SCREEN_W} {SCREEN_H}\n255\n")?;
        let mut rgb = Vec::with_capacity(SCREEN_W * SCREEN_H * 3);
        for &px in &self.argb {
            rgb.push(((px >> 16) & 0xFF) as u8);
            rgb.push(((px >> 8) & 0xFF) as u8);
            rgb.push((px & 0xFF) as u8);
        }
        f.write_all(&rgb)
    }
}

impl DisplaySink for SimDisplay {
    fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
        let y0 = y as usize;
        let h = height as usize;
        for row in 0..h {
            let dst_y = y0 + row;
            if dst_y >= SCREEN_H {
                break;
            }
            let src_row = &rgb565[row * SCREEN_W..(row + 1) * SCREEN_W];
            let dst_row = &mut self.argb[dst_y * SCREEN_W..(dst_y + 1) * SCREEN_W];
            for (d, &s) in dst_row.iter_mut().zip(src_row.iter()) {
                *d = Self::rgb565_to_argb(s);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EndpointSpec {
    /// Local `rex __internal dial-stdio` (direct Unix socket, no --allow-anonymous)
    Local,
    /// `ssh://[user@]host[:port]` executing `rex __internal dial-stdio`
    Ssh { target: String, port: Option<u16> },
    /// Plain `ws://host:port`
    Ws { addr: String },
}

impl EndpointSpec {
    fn parse(raw: &str) -> Result<Self, String> {
        if raw == "local" || raw == "unix" {
            return Ok(Self::Local);
        }
        if let Some(rest) = raw.strip_prefix("ssh://") {
            let rest = rest.trim_end_matches('/');
            if rest.is_empty() {
                return Err("empty ssh:// host".into());
            }
            let (target, port) = if let Some((h, p)) = rest.rsplit_once(':') {
                if let Ok(port_num) = p.parse::<u16>() {
                    (h.to_string(), Some(port_num))
                } else {
                    (rest.to_string(), None)
                }
            } else {
                (rest.to_string(), None)
            };
            return Ok(Self::Ssh { target, port });
        }
        let addr = raw
            .strip_prefix("ws://")
            .or_else(|| raw.strip_prefix("http://"))
            .unwrap_or(raw)
            .split('/')
            .next()
            .unwrap_or("")
            .to_string();
        if addr.is_empty() {
            return Err(format!("invalid endpoint: {raw}"));
        }
        Ok(Self::Ws { addr })
    }

    fn from_profile(profile: &RexServerProfile) -> Result<Self, String> {
        let host = profile.host.trim();
        if host.is_empty() {
            return Err("Host cannot be empty".into());
        }
        if profile.is_local() {
            return Ok(Self::Local);
        }
        if profile.is_ws() {
            return Self::parse(host);
        }
        let target = if !profile.user.trim().is_empty() && !host.contains('@') {
            format!("ssh://{}@{host}", profile.user.trim())
        } else {
            format!("ssh://{host}")
        };
        Self::parse(&target)
    }

    fn display_label(&self) -> String {
        match self {
            Self::Local => "local (dial-stdio)".into(),
            Self::Ssh { target, port } => match port {
                Some(p) => format!("ssh://{target}:{p}"),
                None => format!("ssh://{target}"),
            },
            Self::Ws { addr } => format!("ws://{addr}"),
        }
    }

    fn host_header(&self) -> String {
        match self {
            Self::Local | Self::Ssh { .. } => "localhost".into(),
            Self::Ws { addr } => addr.clone(),
        }
    }
}

#[derive(Clone)]
enum StreamAbort {
    Child(Arc<Mutex<Option<Child>>>),
    Tcp(Arc<TcpStream>),
}

impl StreamAbort {
    fn abort(&self) {
        match self {
            Self::Child(c) => {
                if let Ok(mut guard) = c.lock() {
                    if let Some(mut child) = guard.take() {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                }
            }
            Self::Tcp(sock) => {
                let _ = sock.shutdown(Shutdown::Both);
            }
        }
    }
}

struct AbortOnDrop(StreamAbort);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Opens a raw byte stream `(reader, writer, abort_handle)` to the Rex server.
fn open_byte_stream(
    ep: &EndpointSpec,
) -> Result<(Box<dyn Read + Send>, Box<dyn Write + Send>, StreamAbort), String> {
    match ep {
        EndpointSpec::Local => {
            let mut child = Command::new("rex")
                .args(["__internal", "dial-stdio"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .map_err(|e| format!("spawn rex dial-stdio: {e}"))?;
            let stdin = child.stdin.take().ok_or("missing stdin")?;
            let stdout = child.stdout.take().ok_or("missing stdout")?;
            Ok((
                Box::new(stdout),
                Box::new(stdin),
                StreamAbort::Child(Arc::new(Mutex::new(Some(child)))),
            ))
        }
        EndpointSpec::Ssh { target, port } => {
            let mut cmd = Command::new("ssh");
            cmd.arg("-T").arg("-o").arg("BatchMode=no");
            if let Some(p) = port {
                cmd.arg("-p").arg(p.to_string());
            }
            cmd.arg(target).arg(REMOTE_DIAL_STDIO_CMD);
            let mut child = cmd
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .map_err(|e| format!("spawn ssh {target}: {e}"))?;
            let stdin = child.stdin.take().ok_or("missing ssh stdin")?;
            let stdout = child.stdout.take().ok_or("missing ssh stdout")?;
            Ok((
                Box::new(stdout),
                Box::new(stdin),
                StreamAbort::Child(Arc::new(Mutex::new(Some(child)))),
            ))
        }
        EndpointSpec::Ws { addr } => {
            let tcp = TcpStream::connect(addr).map_err(|e| format!("tcp connect {addr}: {e}"))?;
            let tcp_read = tcp.try_clone().map_err(|e| format!("tcp clone: {e}"))?;
            let tcp_abort = tcp.try_clone().map_err(|e| format!("tcp clone: {e}"))?;
            Ok((
                Box::new(tcp_read),
                Box::new(tcp),
                StreamAbort::Tcp(Arc::new(tcp_abort)),
            ))
        }
    }
}

fn next_seed() -> u32 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0x1234_5678);
    nanos ^ 0xA5A5_5A5A
}

enum WsEvent {
    Msg(WsMessage),
    Closed(String),
}

/// WebSocket client over any byte stream (TCP, local `dial-stdio`, or SSH `dial-stdio`),
/// powered by `pico_rex_core::ws` with a background reader thread for non-blocking polling.
struct SimWs {
    writer: Box<dyn Write + Send>,
    rx: Receiver<WsEvent>,
    mask_state: u32,
    abort: AbortOnDrop,
}

impl SimWs {
    fn connect(
        ep: &EndpointSpec,
        path: &str,
        subprotocol: &str,
        max_frame_bytes: usize,
    ) -> Result<Self, String> {
        let (mut reader, mut writer, abort_handle) = open_byte_stream(ep)?;
        let abort = AbortOnDrop(abort_handle);

        let mut st = next_seed();
        let mut nonce = [0u8; 16];
        for chunk in nonce.chunks_mut(4) {
            st ^= st << 13;
            st ^= st >> 17;
            st ^= st << 5;
            chunk.copy_from_slice(&st.to_le_bytes());
        }

        let req = build_upgrade_request(&ep.host_header(), path, subprotocol, &nonce);
        writer
            .write_all(req.as_bytes())
            .and_then(|_| writer.flush())
            .map_err(|e| format!("ws upgrade write: {e}"))?;

        // Read HTTP 101 Switching Protocols response
        let mut resp_buf = Vec::new();
        let mut tmp = [0u8; 512];
        let leftover = loop {
            let n = reader
                .read(&mut tmp)
                .map_err(|e| format!("ws upgrade read: {e}"))?;
            if n == 0 {
                return Err("EOF during WebSocket handshake".into());
            }
            resp_buf.extend_from_slice(&tmp[..n]);
            match parse_upgrade_response(&resp_buf) {
                Ok(Some(end)) => break resp_buf[end..].to_vec(),
                Ok(None) => {}
                Err(e) => {
                    let preview = String::from_utf8_lossy(&resp_buf);
                    return Err(format!("ws upgrade rejected ({e:?}): {preview}"));
                }
            }
        };

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut decoder = WsDecoder::new(max_frame_bytes);
            if !leftover.is_empty() {
                decoder.push_bytes(&leftover);
            }
            let mut buf = [0u8; 4096];
            loop {
                loop {
                    match decoder.next_message() {
                        Ok(Some(msg)) => {
                            let is_close = matches!(msg, WsMessage::Close(_));
                            if tx.send(WsEvent::Msg(msg)).is_err() || is_close {
                                return;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let _ = tx.send(WsEvent::Closed(format!("ws decode: {e:?}")));
                            return;
                        }
                    }
                }
                match reader.read(&mut buf) {
                    Ok(0) => {
                        let _ = tx.send(WsEvent::Closed("stream EOF".into()));
                        return;
                    }
                    Ok(n) => decoder.push_bytes(&buf[..n]),
                    Err(e) => {
                        let _ = tx.send(WsEvent::Closed(format!("stream read: {e}")));
                        return;
                    }
                }
            }
        });

        Ok(Self {
            writer,
            rx,
            mask_state: st,
            abort,
        })
    }

    fn abort_handle(&self) -> StreamAbort {
        self.abort.0.clone()
    }

    fn next_mask(&mut self) -> [u8; 4] {
        let mut x = self.mask_state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.mask_state = x;
        x.to_le_bytes()
    }

    fn send_text(&mut self, text: &str) -> Result<(), String> {
        let mask = self.next_mask();
        let frame = encode_text(text, mask);
        self.writer
            .write_all(&frame)
            .and_then(|_| self.writer.flush())
            .map_err(|e| format!("send text: {e}"))
    }

    fn send_binary(&mut self, data: &[u8]) -> Result<(), String> {
        let mask = self.next_mask();
        let frame = encode_binary(data, mask);
        self.writer
            .write_all(&frame)
            .and_then(|_| self.writer.flush())
            .map_err(|e| format!("send binary: {e}"))
    }

    fn send_pong(&mut self, payload: &[u8]) {
        let mask = self.next_mask();
        let frame = encode_pong(payload, mask);
        let _ = self.writer.write_all(&frame).and_then(|_| self.writer.flush());
    }

    fn send_close(&mut self) {
        let mask = self.next_mask();
        let frame = encode_close(1000, mask);
        let _ = self.writer.write_all(&frame).and_then(|_| self.writer.flush());
    }

    fn recv(&mut self) -> Result<WsMessage, String> {
        loop {
            match self.rx.recv() {
                Ok(WsEvent::Msg(WsMessage::Ping(p))) => self.send_pong(&p),
                Ok(WsEvent::Msg(msg)) => return Ok(msg),
                Ok(WsEvent::Closed(r)) => return Err(r),
                Err(_) => return Err("ws reader terminated".into()),
            }
        }
    }

    fn try_recv(&mut self) -> Option<Result<WsMessage, String>> {
        loop {
            match self.rx.try_recv() {
                Ok(WsEvent::Msg(WsMessage::Ping(p))) => self.send_pong(&p),
                Ok(WsEvent::Msg(msg)) => return Some(Ok(msg)),
                Ok(WsEvent::Closed(r)) => return Some(Err(r)),
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Some(Err("ws reader disconnected".into()));
                }
            }
        }
    }
}

struct ControlClient {
    ws: SimWs,
    next_id: u64,
    pending_events: VecDeque<Value>,
    has_tree_event: bool,
    pending_notifications: Vec<RexNotification>,
}

impl ControlClient {
    /// Connects `/api/control` and completes HELLO/WELCOME without sending `session.bootstrap`
    /// (used by `SimHal`, since `PicoRexApp::init` sends `session.bootstrap`).
    fn connect_raw(ep: &EndpointSpec) -> Result<Self, String> {
        let mut ws = SimWs::connect(ep, CONTROL_PATH, CONTROL_SUBPROTOCOL, 4 * 1024 * 1024)?;
        let hello = encode_control_hello("macos", Some("pico-rex-sim"), None);
        ws.send_text(&hello)?;

        loop {
            if let WsMessage::Text(txt) = ws.recv()? {
                match decode_control_incoming(&txt) {
                    Ok(ControlIncoming::Welcome(_w)) => {
                        return Ok(Self {
                            ws,
                            next_id: 1,
                            pending_events: VecDeque::new(),
                            has_tree_event: false,
                            pending_notifications: Vec::new(),
                        });
                    }
                    other => return Err(format!("expected welcome, got {other:?}")),
                }
            }
        }
    }

    fn connect(ep: &EndpointSpec) -> Result<Self, String> {
        let mut client = Self::connect_raw(ep)?;
        let _ = client.call(
            "session.bootstrap",
            &BootstrapPayload {
                event_scope: "session",
                attach_session_ids: None,
            },
        )?;
        Ok(client)
    }

    fn call<P: serde::Serialize>(&mut self, method: &str, payload: &P) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let (id_str, text) =
            encode_control_request(id, method, payload).map_err(|e| format!("{e:?}"))?;
        self.ws.send_text(&text)?;

        loop {
            match self.ws.recv()? {
                WsMessage::Text(txt) => match decode_control_incoming(&txt) {
                    Ok(ControlIncoming::Response {
                        id: resp_id,
                        payload,
                        error,
                        ..
                    }) if resp_id == id_str => {
                        if let Some(err) = error {
                            return Err(format!("{}: {} ({})", err.code, err.message, err.status));
                        }
                        return Ok(payload.unwrap_or(Value::Null));
                    }
                    Ok(ControlIncoming::Event { payload, .. }) => {
                        self.pending_events.push_back(payload);
                    }
                    _ => {}
                },
                WsMessage::Close(_) => return Err("control socket closed".into()),
                _ => {}
            }
        }
    }

    fn drain_incoming(&mut self, server_id: &str) {
        while let Some(payload) = self.pending_events.pop_front() {
            self.has_tree_event = true;
            if let Some(n) = parse_rex_notification(server_id, &payload) {
                self.pending_notifications.push(n);
            }
        }
        while let Some(res) = self.ws.try_recv() {
            if let Ok(WsMessage::Text(txt)) = res {
                if let Ok(ControlIncoming::Event { payload, .. }) = decode_control_incoming(&txt) {
                    self.has_tree_event = true;
                    if let Some(n) = parse_rex_notification(server_id, &payload) {
                        self.pending_notifications.push(n);
                    }
                }
            }
        }
    }

    fn poll_has_events(&mut self, server_id: &str) -> bool {
        self.drain_incoming(server_id);
        core::mem::take(&mut self.has_tree_event)
    }

    fn take_notifications(&mut self, server_id: &str) -> Vec<RexNotification> {
        self.drain_incoming(server_id);
        core::mem::take(&mut self.pending_notifications)
    }

    fn list_all_panes(&mut self) -> Result<Vec<PaneEntry>, String> {
        let resp = self.call("session.list", &EmptyPayload {})?;
        let sessions = parse_session_list(&resp);
        let mut panes = Vec::new();
        for s in sessions {
            if let Ok(view) = self.call(
                "session.attach",
                &SessionAttachPayload {
                    session_id: &s.session_id,
                },
            ) {
                extract_panes_from_view("smoke", &view, &mut panes);
            }
        }
        Ok(panes)
    }

    fn create_shell_pane(&mut self) -> Result<PaneEntry, String> {
        let created = self.call("session.create", &session_create_shell_payload())?;
        let session_id = created
            .get("session_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "session.create missing session_id".to_string())?;
        let view = self.call("session.attach", &SessionAttachPayload { session_id })?;
        let mut new_panes = Vec::new();
        extract_panes_from_view("smoke", &view, &mut new_panes);
        new_panes
            .into_iter()
            .next()
            .ok_or_else(|| "created session has no terminal pane".to_string())
    }

    fn request_terminal_ticket(&mut self, pane: &PaneEntry) -> Result<String, String> {
        let resp = self.call(
            "data.connect",
            &DataConnectPayload {
                session_id: &pane.session_id,
                block_id: &pane.block_id,
                data_ref_id: TERMINAL_DATA_REF,
                subprotocol: DATA_SUBPROTOCOL,
            },
        )?;
        let parsed: DataConnectResponse =
            serde_json::from_value(resp).map_err(|e| format!("parse data.connect: {e}"))?;
        Ok(parsed.ticket)
    }

    fn terminal_write(&mut self, pane: &PaneEntry, data: &str) -> Result<(), String> {
        let _ = self.call(
            "com.superlogical.terminal.write",
            &TerminalWritePayload {
                session_id: &pane.session_id,
                block_id: &pane.block_id,
                args: TerminalWriteArgs { data },
            },
        )?;
        Ok(())
    }
}

enum DataEvent {
    Chunk(Vec<u8>),
    Closed(String),
}

/// Dropping this handle immediately closes the `/api/data` WebSocket and joins
/// its reader thread so Rex frees the `(client, block_id)` stream slot right away.
struct DataStreamHandle {
    cancelled: Arc<AtomicBool>,
    abort: Arc<Mutex<Option<StreamAbort>>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for DataStreamHandle {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Ok(guard) = self.abort.lock() {
            if let Some(a) = guard.as_ref() {
                a.abort();
            }
        }
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

fn spawn_data_stream(
    ep: EndpointSpec,
    ticket: String,
    tx: Sender<DataEvent>,
) -> DataStreamHandle {
    let cancelled = Arc::new(AtomicBool::new(false));
    let abort_slot: Arc<Mutex<Option<StreamAbort>>> = Arc::new(Mutex::new(None));
    let cancelled_bg = cancelled.clone();
    let abort_bg = abort_slot.clone();

    let handle = thread::spawn(move || {
        let mut ws = match SimWs::connect(&ep, DATA_PATH, DATA_SUBPROTOCOL, 8 * 1024 * 1024) {
            Ok(w) => w,
            Err(e) => {
                let _ = tx.send(DataEvent::Closed(e));
                return;
            }
        };
        if let Ok(mut guard) = abort_bg.lock() {
            *guard = Some(ws.abort_handle());
        }
        if cancelled_bg.load(Ordering::SeqCst) {
            ws.send_close();
            return;
        }

        let hello = match encode_data_hello(&ticket) {
            Ok(h) => h,
            Err(e) => {
                let _ = tx.send(DataEvent::Closed(format!("ticket encode: {e:?}")));
                return;
            }
        };
        if let Err(e) = ws.send_binary(&hello) {
            let _ = tx.send(DataEvent::Closed(format!("send data hello: {e}")));
            return;
        }
        loop {
            match ws.recv() {
                Ok(WsMessage::Binary(b)) => match decode_data_welcome(&b) {
                    Ok(_welcome) => break,
                    Err(e) => {
                        let _ = tx.send(DataEvent::Closed(format!("data welcome: {e:?}")));
                        return;
                    }
                },
                Ok(WsMessage::Close(c)) => {
                    let _ = tx.send(DataEvent::Closed(format!("closed ({c}) before welcome")));
                    return;
                }
                Err(e) => {
                    let _ = tx.send(DataEvent::Closed(format!("read welcome: {e}")));
                    return;
                }
                _ => {}
            }
        }

        loop {
            match ws.recv() {
                Ok(WsMessage::Binary(b)) => {
                    if tx.send(DataEvent::Chunk(b)).is_err() {
                        ws.send_close();
                        return;
                    }
                }
                Ok(WsMessage::Close(c)) => {
                    let _ = tx.send(DataEvent::Closed(format!("closed ({c})")));
                    return;
                }
                Err(e) => {
                    if !cancelled_bg.load(Ordering::SeqCst) {
                        let _ = tx.send(DataEvent::Closed(format!("read data: {e}")));
                    }
                    return;
                }
                _ => {}
            }
        }
    });

    DataStreamHandle {
        cancelled,
        abort: abort_slot,
        thread: Some(handle),
    }
}

fn run_smoke_test(ep: &EndpointSpec, ppm_out: Option<&str>) -> Result<(), String> {
    reset_peak_memory();
    println!("[smoke] connecting to {} ...", ep.display_label());
    let mut ctrl = ControlClient::connect(ep)?;
    let panes = ctrl.list_all_panes()?;
    println!("[smoke] discovered {} terminal pane(s):", panes.len());
    for (i, p) in panes.iter().enumerate() {
        println!(
            "  [{i}] {}/{} ({}) block={}",
            p.session_label, p.window_label, p.title, p.block_id
        );
    }

    let (pane, created_by_smoke) = if let Some(p) = panes.first().cloned() {
        (p, false)
    } else {
        println!("[smoke] server has 0 panes, creating a new shell session via session.create ...");
        let p = ctrl.create_shell_pane()?;
        println!(
            "[smoke] created {}/{} ({}) block={}",
            p.session_label, p.window_label, p.title, p.block_id
        );
        (p, true)
    };

    let (mut term, tail, total_snap_bytes) = {
        let ticket = ctrl.request_terminal_ticket(&pane)?;
        let (tx, rx) = mpsc::channel();
        let _handle = spawn_data_stream(ep.clone(), ticket, tx);

        let mut assembler = SnapshotAssembler::new(4 * 1024 * 1024, Some(0));
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ready_term: Option<Terminal> = None;
        let mut ready_tail = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("timeout waiting for GHOSTSNP snapshot".into());
            }
            match rx.recv_timeout(remaining) {
                Ok(DataEvent::Chunk(chunk)) => {
                    match assembler
                        .push(&chunk)
                        .map_err(|e| format!("snapshot decode: {e:?}"))?
                    {
                        Some(SnapshotEvent::Ready {
                            terminal,
                            tail_vt,
                            total_bytes,
                            history_pending,
                            ..
                        }) => {
                            if !history_pending {
                                break (terminal, tail_vt, total_bytes);
                            }
                            ready_term = Some(terminal);
                            ready_tail = tail_vt;
                        }
                        Some(SnapshotEvent::Finished {
                            tail_vt,
                            total_bytes,
                        }) => {
                            let term = ready_term
                                .take()
                                .ok_or("Finished arrived before Ready")?;
                            ready_tail.extend_from_slice(&tail_vt);
                            break (term, ready_tail, total_bytes);
                        }
                        None => {}
                    }
                }
                Ok(DataEvent::Closed(reason)) => {
                    return Err(format!("data stream closed: {reason}"));
                }
                Err(_) => return Err("timeout waiting for snapshot chunk".into()),
            }
        }
    };

    // Verify reopening the SAME pane immediately succeeds (regression check for REJECT 0x02).
    {
        let ticket2 = ctrl.request_terminal_ticket(&pane)?;
        let (tx2, rx2) = mpsc::channel();
        let _handle2 = spawn_data_stream(ep.clone(), ticket2, tx2);
        let mut assembler2 = SnapshotAssembler::new(4 * 1024 * 1024, Some(0));
        let deadline2 = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline2.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("timeout waiting for GHOSTSNP snapshot on reopen".into());
            }
            match rx2.recv_timeout(remaining) {
                Ok(DataEvent::Chunk(chunk)) => {
                    if let Some(SnapshotEvent::Ready { .. }) = assembler2
                        .push(&chunk)
                        .map_err(|e| format!("reopen snapshot decode: {e:?}"))?
                    {
                        break;
                    }
                }
                Ok(DataEvent::Closed(reason)) => {
                    return Err(format!("reopen same pane failed: {reason}"));
                }
                Err(_) => return Err("timeout waiting for reopen snapshot chunk".into()),
            }
        }
        println!("[smoke] reopen same pane verified OK!");
    }

    let mut psram = MockPsram::new(PICOCALC_PSRAM_BYTES);
    let mut cache = PsramSnapshotCache::new(0, 256 * 1024, 16);

    let cached = cache.put(&mut psram, &pane.block_id, b"smoke-ok");
    if !tail.is_empty() {
        term.vt_write(&tail);
    }

    let mut rs = RenderState::new().map_err(|e| format!("render state: {e:?}"))?;
    let _ = rs.update(&term).map_err(|e| format!("update: {e:?}"))?;
    let (cols, rows) = rs.dims();
    let (live, peak) = memory_stats();
    println!(
        "[smoke] GHOSTSNP restored! raw={} B (psram_cached={}), dims={}x{}, vt_live={} B, vt_peak={} B",
        total_snap_bytes,
        cached,
        cols,
        rows,
        live,
        peak
    );

    let mut display = SimDisplay::new();
    let mut renderer = StripRenderer::new();
    renderer
        .draw_terminal(&mut display, &mut rs, true)
        .map_err(|e| format!("draw_terminal: {e:?}"))?;
    renderer.draw_status_bar(
        &mut display,
        &format!("REX: {}/{}", pane.session_label, pane.title),
        &format!("VT {}KB", live / 1024),
    );

    if let Some(path) = ppm_out {
        display
            .save_ppm(path)
            .map_err(|e| format!("save ppm {path}: {e}"))?;
        println!("[smoke] saved 320x320 render to {path}");
    }

    if created_by_smoke {
        let ticket = ctrl.request_terminal_ticket(&pane)?;
        let (tx, rx) = mpsc::channel();
        let _exit_handle = spawn_data_stream(ep.clone(), ticket, tx);
        ctrl.terminal_write(&pane, "exit\r")?;
        let close_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let rem = close_deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err("timeout waiting for exited pane data stream to close".into());
            }
            match rx.recv_timeout(rem) {
                Ok(DataEvent::Closed(_)) => break,
                Ok(DataEvent::Chunk(_)) => {}
                Err(_) => return Err("timeout waiting for close event".into()),
            }
        }
        let after = ctrl.list_all_panes()?;
        println!("[smoke] after exit, remaining pane(s): {}", after.len());
        if after.iter().any(|p| p.block_id == pane.block_id) {
            return Err("exited pane still appeared in list_all_panes()".into());
        }
    }
    Ok(())
}

/// Shared handle to simulated 8 MiB PicoCalc PSRAM (matching RP2350 `SharedPsram`:
/// lower 4 MiB snapshots/scrollback, upper 4 MiB Rime dictionary page cache).
#[derive(Clone)]
struct SharedMockPsram(Rc<RefCell<MockPsram>>);

impl PsramStore for SharedMockPsram {
    fn capacity(&self) -> usize {
        self.0.borrow().capacity()
    }

    fn read(&mut self, addr: usize, dst: &mut [u8]) -> bool {
        self.0.borrow_mut().read(addr, dst)
    }

    fn write(&mut self, addr: usize, src: &[u8]) -> bool {
        self.0.borrow_mut().write(addr, src)
    }
}

/// Host file backing for full `rime.bin` (simulating TF card `/PICO-REX/RIME.BIN`).
struct HostFileDict(File, usize);

impl DictSource for HostFileDict {
    fn len(&self) -> usize {
        self.1
    }

    fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
        let Some(end) = offset.checked_add(out.len()) else {
            return false;
        };
        if end > self.1 {
            return false;
        }
        self.0.seek(SeekFrom::Start(offset as u64)).is_ok() && self.0.read_exact(out).is_ok()
    }
}

/// Simulator dictionary source mirroring RP2350 `FirmwareDictSource`:
/// full `rime.bin` cached in upper 4 MiB PSRAM (Tier B), falling back to built-in Flash (Tier A).
enum SimDictSource {
    SdCached(PsramCachedDict<HostFileDict, SharedMockPsram>),
    Builtin(SliceDictSource),
}

impl DictSource for SimDictSource {
    fn len(&self) -> usize {
        match self {
            Self::SdCached(c) => c.len(),
            Self::Builtin(s) => s.len(),
        }
    }

    fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
        match self {
            Self::SdCached(c) => c.read_at(offset, out),
            Self::Builtin(s) => s.read_at(offset, out),
        }
    }
}

fn default_userdb_path() -> Option<PathBuf> {
    env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/pico-rex/userdb.bin"))
}

fn default_config_path() -> Option<PathBuf> {
    env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/pico-rex/config.json"))
}

/// Best-effort host Wi-Fi query for the macOS simulator (fast & non-fatal).
fn scan_host_wifi() -> Vec<WifiAp> {
    let mut aps = Vec::new();
    for iface in ["en0", "en1"] {
        if let Ok(out) = Command::new("networksetup")
            .args(["-getairportnetwork", iface])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if let Some(ssid) = text
                    .trim()
                    .strip_prefix("Current Wi-Fi Network:")
                    .map(str::trim)
                {
                    if !ssid.is_empty() && !aps.iter().any(|a: &WifiAp| a.ssid == ssid) {
                        aps.push(WifiAp {
                            ssid: ssid.to_string(),
                            rssi: -45,
                        });
                    }
                }
            }
        }
    }
    aps
}

fn load_sim_ime(
    psram: SharedMockPsram,
    dict_override: Option<&str>,
    userdb_path: Option<&PathBuf>,
) -> PinyinIme<SimDictSource> {
    // Match RP2350 hardware `UserDb` capacity (256 entries) for 1:1 behavior.
    let userdb = userdb_path
        .and_then(|p| fs::read(p).ok())
        .map(|b| UserDb::from_bytes(&b, 256))
        .unwrap_or_else(|| UserDb::new(256));

    let candidates: Vec<PathBuf> = if let Some(p) = dict_override {
        vec![PathBuf::from(p)]
    } else {
        let mut v = vec![PathBuf::from("poc/rime-ice/rime.bin")];
        if let Some(h) = env::var_os("HOME") {
            v.push(PathBuf::from(h).join(".config/pico-rex/rime.bin"));
        }
        v
    };

    for path in candidates {
        if let Ok(file) = File::open(&path) {
            if let Ok(meta) = file.metadata() {
                let len = meta.len() as usize;
                let cached =
                    PsramCachedDict::new(HostFileDict(file, len), psram.clone(), 4 * 1024 * 1024, 1024);
                if let Some(dict) = PrdbDict::open(SimDictSource::SdCached(cached)) {
                    eprintln!(
                        "[ime] loaded full dictionary {} via 4MB PSRAM cache ({} words)",
                        path.display(),
                        dict.total_words()
                    );
                    return PinyinIme::new(dict, userdb, "SD");
                }
            }
        }
    }

    let dict = PrdbDict::open(SimDictSource::Builtin(SliceDictSource(BUILTIN_DICT_BYTES)))
        .expect("built-in PRDB must be valid");
    eprintln!("[ime] loaded built-in dictionary ({} words)", dict.total_words());
    PinyinIme::new(dict, userdb, "ROM")
}

/// Polls an immediately-ready `SimHal` future synchronously without needing an async runtime.
fn block_on_ready<F: Future>(fut: F) -> F::Output {
    fn noop_clone(_: *const ()) -> RawWaker {
        RawWaker::new(core::ptr::null(), &VTABLE)
    }
    fn noop(_: *const ()) {}
    static VTABLE: RawWakerVTable = RawWakerVTable::new(noop_clone, noop, noop, noop);
    let waker = unsafe { Waker::from_raw(RawWaker::new(core::ptr::null(), &VTABLE)) };
    let mut cx = Context::from_waker(&waker);
    let fut = pin!(fut);
    match fut.poll(&mut cx) {
        Poll::Ready(out) => out,
        Poll::Pending => panic!("SimHal futures must never return Poll::Pending"),
    }
}

enum SimConnState {
    Connected(ControlClient),
    Connecting(Receiver<Result<ControlClient, String>>),
    Error(String),
}

struct SimServerSlot {
    server_id: String,
    ep: EndpointSpec,
    label: String,
    state: SimConnState,
    state_changed: bool,
}

fn sim_ep_server_id(ep: &EndpointSpec) -> String {
    match ep {
        EndpointSpec::Local => String::from("local"),
        EndpointSpec::Ssh { target, port } => match port {
            Some(p) => format!("ssh:{target}:{p}"),
            None => format!("ssh:{target}"),
        },
        EndpointSpec::Ws { addr } => format!("ws:{addr}"),
    }
}

/// Thin macOS HAL adapter implementing [`PlatformHal`] so the simulator runs the
/// exact same multi-server [`PicoRexApp`] core as the RP2350 PicoCalc firmware.
struct SimHal {
    primary_ep: EndpointSpec,
    slots: Vec<SimServerSlot>,
    display: SimDisplay,
    psram: SharedMockPsram,
    key_queue: VecDeque<Key>,
    data_rx: Option<Receiver<DataEvent>>,
    data_handle: Option<DataStreamHandle>,
    userdb_path: Option<PathBuf>,
    config_path: Option<PathBuf>,
}

impl SimHal {
    fn read_config_from_disk(config_path: Option<&PathBuf>) -> PicoConfig {
        config_path
            .and_then(|p| fs::read(p).ok())
            .map(|b| PicoConfig::from_json_bytes(&b))
            .unwrap_or_default()
    }

    fn resolve_label_for_ep(ep: &EndpointSpec, config_path: Option<&PathBuf>) -> String {
        let cfg = Self::read_config_from_disk(config_path);
        if let Some(p) = cfg
            .servers
            .iter()
            .find(|s| EndpointSpec::from_profile(s).ok().as_ref() == Some(ep))
        {
            return p.tree_label();
        }
        ep.display_label()
    }

    fn connect(
        ep: EndpointSpec,
        psram: SharedMockPsram,
        userdb_path: Option<PathBuf>,
        config_path: Option<PathBuf>,
        label_override: Option<String>,
    ) -> Result<Self, String> {
        let label = label_override
            .unwrap_or_else(|| Self::resolve_label_for_ep(&ep, config_path.as_ref()));
        let ctrl = ControlClient::connect_raw(&ep)?;
        let sid = sim_ep_server_id(&ep);
        Ok(Self {
            primary_ep: ep.clone(),
            slots: vec![SimServerSlot {
                server_id: sid,
                ep,
                label,
                state: SimConnState::Connected(ctrl),
                state_changed: true,
            }],
            display: SimDisplay::new(),
            psram,
            key_queue: VecDeque::new(),
            data_rx: None,
            data_handle: None,
            userdb_path,
            config_path,
        })
    }

    fn spawn_connect_ep(&mut self, ep: EndpointSpec, label: String) {
        let sid = sim_ep_server_id(&ep);
        if let Some(slot) = self.slots.iter_mut().find(|s| s.server_id == sid) {
            slot.label = label;
            if matches!(slot.state, SimConnState::Connected(_) | SimConnState::Connecting(_)) {
                return;
            }
            let (tx, rx) = mpsc::channel();
            let ep_clone = ep.clone();
            thread::spawn(move || {
                let _ = tx.send(ControlClient::connect_raw(&ep_clone));
            });
            slot.state = SimConnState::Connecting(rx);
            slot.state_changed = true;
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ep_clone = ep.clone();
        thread::spawn(move || {
            let _ = tx.send(ControlClient::connect_raw(&ep_clone));
        });
        self.slots.push(SimServerSlot {
            server_id: sid,
            ep,
            label,
            state: SimConnState::Connecting(rx),
            state_changed: true,
        });
    }

    fn push_keys(&mut self, keys: Vec<Key>) {
        self.key_queue.extend(keys);
    }
}

impl PlatformHal for SimHal {
    type Display = SimDisplay;
    type Psram = SharedMockPsram;

    fn beep(&mut self) {
        #[cfg(target_os = "macos")]
        {
            unsafe extern "C" {
                fn NSBeep();
            }
            unsafe { NSBeep() };
        }
    }

    fn notify_sound(&mut self) {
        #[cfg(target_os = "macos")]
        {
            // Distinct non-blocking macOS chime (different from NSBeep).
            let _ = Command::new("afplay")
                .arg("/System/Library/Sounds/Glass.aiff")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
    }

    fn display_mut(&mut self) -> &mut Self::Display {
        &mut self.display
    }

    fn psram_mut(&mut self) -> &mut Self::Psram {
        &mut self.psram
    }

    fn servers(&self) -> Vec<HalServerInfo> {
        let cfg = Self::read_config_from_disk(self.config_path.as_ref());
        let mut out = Vec::new();
        let mut seen = Vec::new();

        // Include primary CLI server first if not listed in config.json.
        let primary_sid = sim_ep_server_id(&self.primary_ep);
        let primary_in_cfg = cfg
            .servers
            .iter()
            .any(|p| EndpointSpec::from_profile(p).ok().as_ref() == Some(&self.primary_ep));
        if !primary_in_cfg {
            if let Some(slot) = self.slots.iter().find(|s| s.server_id == primary_sid) {
                let st = match &slot.state {
                    SimConnState::Connected(_) => ServerConnState::Connected,
                    SimConnState::Connecting(_) => ServerConnState::Connecting,
                    SimConnState::Error(e) => ServerConnState::Error(e.clone()),
                };
                seen.push(slot.server_id.clone());
                out.push(HalServerInfo {
                    server_id: slot.server_id.clone(),
                    label: slot.label.clone(),
                    config_idx: None,
                    state: st,
                });
            }
        }

        for (i, prof) in cfg.servers.iter().enumerate() {
            if !prof.is_valid() {
                continue;
            }
            let Ok(ep) = EndpointSpec::from_profile(prof) else {
                continue;
            };
            let sid = sim_ep_server_id(&ep);
            if seen.iter().any(|s| s == &sid) {
                continue;
            }
            seen.push(sid.clone());
            let state = match self.slots.iter().find(|s| s.server_id == sid) {
                Some(slot) => match &slot.state {
                    SimConnState::Connected(_) => ServerConnState::Connected,
                    SimConnState::Connecting(_) => ServerConnState::Connecting,
                    SimConnState::Error(e) => ServerConnState::Error(e.clone()),
                },
                None => ServerConnState::Disconnected,
            };
            out.push(HalServerInfo {
                server_id: sid,
                label: prof.tree_label(),
                config_idx: Some(i),
                state,
            });
        }
        out
    }

    async fn poll_key(&mut self) -> Option<Key> {
        self.key_queue.pop_front()
    }

    async fn control_rpc_raw(
        &mut self,
        server_id: &str,
        method: &str,
        payload: &Value,
    ) -> Result<Value, ()> {
        let slot = self
            .slots
            .iter_mut()
            .find(|s| s.server_id == server_id)
            .ok_or(())?;
        let SimConnState::Connected(ctrl) = &mut slot.state else {
            return Err(());
        };
        ctrl.call(method, payload).map_err(|e| {
            eprintln!("[rpc {server_id} {method}] {e}");
        })
    }

    async fn poll_control_events(&mut self) -> Vec<String> {
        let mut changed = Vec::new();
        for slot in &mut self.slots {
            if let SimConnState::Connecting(rx) = &slot.state {
                match rx.try_recv() {
                    Ok(Ok(ctrl)) => {
                        slot.state = SimConnState::Connected(ctrl);
                        slot.state_changed = true;
                    }
                    Ok(Err(e)) => {
                        eprintln!("[connect {}] {e}", slot.label);
                        slot.state = SimConnState::Error(e);
                        slot.state_changed = true;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        slot.state = SimConnState::Error(String::from("Connect aborted"));
                        slot.state_changed = true;
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
            let has_ev = match &mut slot.state {
                SimConnState::Connected(ctrl) => ctrl.poll_has_events(&slot.server_id),
                _ => false,
            };
            if slot.state_changed || has_ev {
                slot.state_changed = false;
                changed.push(slot.server_id.clone());
            }
        }
        changed
    }

    fn poll_notifications(&mut self) -> Vec<RexNotification> {
        let mut out = Vec::new();
        for slot in &mut self.slots {
            if let SimConnState::Connected(ctrl) = &mut slot.state {
                out.extend(ctrl.take_notifications(&slot.server_id));
            }
        }
        out
    }

    async fn open_data_stream(&mut self, server_id: &str, ticket: &str) -> Result<(), ()> {
        self.close_data_stream().await;
        let ep = self
            .slots
            .iter()
            .find(|s| s.server_id == server_id)
            .map(|s| s.ep.clone())
            .ok_or(())?;
        let (tx, rx) = mpsc::channel();
        let handle = spawn_data_stream(ep, ticket.to_string(), tx);
        self.data_rx = Some(rx);
        self.data_handle = Some(handle);
        Ok(())
    }

    async fn close_data_stream(&mut self) {
        self.data_rx = None;
        self.data_handle = None; // Drop immediately shuts down stream & joins reader thread
    }

    async fn poll_data_chunk(&mut self, _wait: bool) -> Result<DataPoll, ()> {
        let Some(rx) = self.data_rx.as_ref() else {
            return Ok(DataPoll::None);
        };
        match rx.try_recv() {
            Ok(DataEvent::Chunk(bytes)) => Ok(DataPoll::Chunk(bytes)),
            Ok(DataEvent::Closed(reason)) => {
                eprintln!("[data] closed: {reason}");
                Ok(DataPoll::Closed)
            }
            Err(mpsc::TryRecvError::Empty) => Ok(DataPoll::None),
            Err(mpsc::TryRecvError::Disconnected) => Ok(DataPoll::Closed),
        }
    }

    async fn connect_server(&mut self, config_idx: usize) -> Result<(), String> {
        let cfg = Self::read_config_from_disk(self.config_path.as_ref());
        let Some(prof) = cfg.servers.get(config_idx) else {
            return Err(String::from("Invalid server index"));
        };
        let ep = EndpointSpec::from_profile(prof)?;
        self.spawn_connect_ep(ep, prof.tree_label());
        Ok(())
    }

    fn save_userdb(&mut self, bytes: &[u8]) -> bool {
        let Some(p) = self.userdb_path.as_ref() else {
            return false;
        };
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(p, bytes).is_ok()
    }

    fn load_config(&mut self) -> PicoConfig {
        Self::read_config_from_disk(self.config_path.as_ref())
    }

    fn save_config(&mut self, cfg: &PicoConfig) -> bool {
        // Disconnect any non-primary slot removed from `cfg.servers`, and update aliases in-place.
        let primary_sid = sim_ep_server_id(&self.primary_ep);
        let valid_eps: Vec<(String, String)> = cfg
            .servers
            .iter()
            .filter_map(|p| {
                EndpointSpec::from_profile(p)
                    .ok()
                    .map(|ep| (sim_ep_server_id(&ep), p.tree_label()))
            })
            .collect();
        self.slots.retain(|slot| {
            slot.server_id == primary_sid
                || valid_eps.iter().any(|(sid, _)| sid == &slot.server_id)
        });
        for slot in &mut self.slots {
            if let Some((_, lbl)) = valid_eps.iter().find(|(sid, _)| sid == &slot.server_id) {
                slot.label = lbl.clone();
            }
        }

        let Some(p) = self.config_path.as_ref() else {
            return false;
        };
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let bytes = cfg.to_json_bytes();
        fs::write(p, bytes).is_ok()
    }

    fn net_status_label(&self) -> String {
        String::from("Host Network")
    }

    fn storage_tag(&self) -> &str {
        if self.config_path.is_some() {
            "Disk"
        } else {
            "RAM"
        }
    }

    async fn scan_wifi(&mut self) -> Vec<WifiAp> {
        scan_host_wifi()
    }

    async fn apply_wifi_config(&mut self, _cfg: &PicoConfig) -> Result<bool, String> {
        Ok(false)
    }

    async fn apply_server_config(&mut self, cfg: &PicoConfig) -> Result<bool, String> {
        let Some(prof) = cfg.active_profile() else {
            return Err(String::from("Host cannot be empty"));
        };
        let target_ep = EndpointSpec::from_profile(prof)?;
        let new_label = prof.tree_label();
        self.spawn_connect_ep(target_ep, new_label);
        Ok(false)
    }
}

fn flush_userdb_if_dirty<S: DictSource>(ime: &mut PinyinIme<S>, path: Option<&PathBuf>) {
    if !ime.userdb().is_dirty() {
        return;
    }
    if let Some(p) = path {
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let bytes = ime.userdb().to_bytes();
        if fs::write(p, &bytes).is_ok() {
            ime.userdb_mut().clear_dirty();
        }
    }
}

fn draw_term_status_bar<S: DictSource>(
    renderer: &mut StripRenderer,
    display: &mut SimDisplay,
    ime: &PinyinIme<S>,
    left: &str,
    live_bytes: usize,
) {
    if let Some(view) = ime.bar_view() {
        renderer.draw_ime_status_bar(display, &view);
    } else if ime.is_enabled() {
        renderer.draw_status_bar(
            display,
            left,
            &format!("中[{}] {}KB", ime.dict_tag(), live_bytes / 1024),
        );
    } else {
        renderer.draw_status_bar(display, left, &format!("VT {}KB", live_bytes / 1024));
    }
}

fn translate_key(k: FbKey, ctrl: bool, shift: bool, alt: bool) -> Option<Key> {
    if ctrl {
        let ch = match k {
            FbKey::Space => ' ',
            FbKey::A => 'a',
            FbKey::B => 'b',
            FbKey::C => 'c',
            FbKey::D => 'd',
            FbKey::E => 'e',
            FbKey::F => 'f',
            FbKey::G => 'g',
            FbKey::H => 'h',
            FbKey::K => 'k',
            FbKey::L => 'l',
            FbKey::N => 'n',
            FbKey::P => 'p',
            FbKey::R => 'r',
            FbKey::U => 'u',
            FbKey::W => 'w',
            FbKey::Z => 'z',
            _ => return None,
        };
        return Some(Key::Ctrl(ch));
    }

    match k {
        FbKey::Enter | FbKey::NumPadEnter => Some(Key::Enter),
        FbKey::Backspace => Some(Key::Backspace),
        FbKey::Tab => Some(Key::Tab),
        FbKey::Escape => Some(Key::Esc),
        FbKey::Up => Some(if shift { Key::PageUp } else { Key::Up }),
        FbKey::Down => Some(if shift { Key::PageDown } else { Key::Down }),
        FbKey::Left => Some(Key::Left),
        FbKey::Right => Some(Key::Right),
        FbKey::Home => Some(Key::Home),
        FbKey::End => Some(Key::End),
        FbKey::PageUp => Some(Key::PageUp),
        FbKey::PageDown => Some(Key::PageDown),
        FbKey::Delete => Some(Key::Delete),
        FbKey::CapsLock => Some(Key::CapsLock),
        FbKey::F1 => Some(Key::F(1)),
        FbKey::F2 => Some(Key::F(2)),
        FbKey::F3 => Some(Key::F(3)),
        FbKey::F4 => Some(Key::F(4)),
        FbKey::F5 => Some(Key::F(5)),
        FbKey::F6 => Some(Key::F(6)),
        FbKey::F7 => Some(Key::F(7)),
        FbKey::F8 => Some(Key::F(8)),
        FbKey::F9 => Some(Key::F(9)),
        FbKey::F10 => Some(Key::F(10)),
        FbKey::Space => Some(if shift { Key::ShiftSpace } else { Key::Char(' ') }),
        _ => {
            let pair = match k {
                FbKey::A => ('a', 'A'),
                FbKey::B => ('b', 'B'),
                FbKey::C => ('c', 'C'),
                FbKey::D => ('d', 'D'),
                FbKey::E => ('e', 'E'),
                FbKey::F => ('f', 'F'),
                FbKey::G => ('g', 'G'),
                FbKey::H => ('h', 'H'),
                FbKey::I => ('i', 'I'),
                FbKey::J => ('j', 'J'),
                FbKey::K => ('k', 'K'),
                FbKey::L => ('l', 'L'),
                FbKey::M => ('m', 'M'),
                FbKey::N => ('n', 'N'),
                FbKey::O => ('o', 'O'),
                FbKey::P => ('p', 'P'),
                FbKey::Q => ('q', 'Q'),
                FbKey::R => ('r', 'R'),
                FbKey::S => ('s', 'S'),
                FbKey::T => ('t', 'T'),
                FbKey::U => ('u', 'U'),
                FbKey::V => ('v', 'V'),
                FbKey::W => ('w', 'W'),
                FbKey::X => ('x', 'X'),
                FbKey::Y => ('y', 'Y'),
                FbKey::Z => ('z', 'Z'),
                FbKey::Key0 => ('0', ')'),
                FbKey::Key1 => ('1', '!'),
                FbKey::Key2 => ('2', '@'),
                FbKey::Key3 => ('3', '#'),
                FbKey::Key4 => ('4', '$'),
                FbKey::Key5 => ('5', '%'),
                FbKey::Key6 => ('6', '^'),
                FbKey::Key7 => ('7', '&'),
                FbKey::Key8 => ('8', '*'),
                FbKey::Key9 => ('9', '('),
                FbKey::Minus => ('-', '_'),
                FbKey::Equal => ('=', '+'),
                FbKey::LeftBracket => ('[', '{'),
                FbKey::RightBracket => (']', '}'),
                FbKey::Backslash => ('\\', '|'),
                FbKey::Semicolon => (';', ':'),
                FbKey::Apostrophe => ('\'', '"'),
                FbKey::Comma => (',', '<'),
                FbKey::Period => ('.', '>'),
                FbKey::Slash => ('/', '?'),
                FbKey::Backquote => ('`', '~'),
                _ => return None,
            };
            if alt {
                return Some(Key::Alt(pair.0));
            }
            Some(Key::Char(if shift { pair.1 } else { pair.0 }))
        }
    }
}

#[cfg(target_os = "macos")]
fn macos_capslock_flag() -> bool {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceFlagsState(state_id: i32) -> u64;
    }
    const K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE: i32 = 1;
    const K_CG_EVENT_FLAG_MASK_ALPHA_SHIFT: u64 = 0x0001_0000;
    (unsafe { CGEventSourceFlagsState(K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE) }
        & K_CG_EVENT_FLAG_MASK_ALPHA_SHIFT)
        != 0
}

#[cfg(not(target_os = "macos"))]
fn macos_capslock_flag() -> bool {
    false
}

/// Main display `(height in points, physical pixels per point)`.
#[cfg(target_os = "macos")]
fn main_display_metrics() -> (usize, usize) {
    use std::ffi::c_void;
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGDisplayCopyDisplayMode(display: u32) -> *mut c_void;
        fn CGDisplayModeGetHeight(mode: *mut c_void) -> usize;
        fn CGDisplayModeGetPixelHeight(mode: *mut c_void) -> usize;
        fn CGDisplayModeRelease(mode: *mut c_void);
    }
    unsafe {
        let mode = CGDisplayCopyDisplayMode(CGMainDisplayID());
        if mode.is_null() {
            return (900, 1);
        }
        let points = CGDisplayModeGetHeight(mode).max(1);
        let backing = (CGDisplayModeGetPixelHeight(mode) / points).max(1);
        CGDisplayModeRelease(mode);
        (points, backing)
    }
}

#[cfg(not(target_os = "macos"))]
fn main_display_metrics() -> (usize, usize) {
    (1080, 1)
}

fn collect_input_keys(
    window: &mut Window,
    chassis: Option<&mut PicoCalcChassis>,
    last_os_caps: &mut bool,
    now: Instant,
) -> Vec<Key> {
    let phys_ctrl = window.is_key_down(FbKey::LeftCtrl) || window.is_key_down(FbKey::RightCtrl);
    let phys_shift = window.is_key_down(FbKey::LeftShift) || window.is_key_down(FbKey::RightShift);
    let phys_alt = window.is_key_down(FbKey::LeftAlt) || window.is_key_down(FbKey::RightAlt);
    let pressed = window.get_keys_pressed(KeyRepeat::Yes);

    // minifb 0.28 on macOS omits NX_ALPHASHIFTMASK in flagsChanged:, so detect
    // every CapsLock toggle edge (OFF->ON and ON->OFF) via CoreGraphics HID flags.
    let cur_os_caps = macos_capslock_flag();
    let caps_toggled = if cur_os_caps != *last_os_caps {
        *last_os_caps = cur_os_caps;
        window.is_active()
    } else {
        false
    };

    if let Some(ch) = chassis {
        ch.sync_physical_keys(window, &pressed, now);
        if caps_toggled {
            ch.flash_key(FbKey::CapsLock, now);
        }
        let mut keys = ch.handle_mouse(window, phys_ctrl, phys_shift, phys_alt, now);
        if caps_toggled && !pressed.contains(&FbKey::CapsLock) {
            keys.push(Key::CapsLock);
        }
        let (eff_ctrl, eff_shift, eff_alt) = ch.effective_modifiers(phys_ctrl, phys_shift, phys_alt);
        let mut used_phys = false;
        for fk in pressed {
            if let Some(k) = translate_key(fk, eff_ctrl, eff_shift, eff_alt) {
                keys.push(k);
                used_phys = true;
            }
        }
        if used_phys {
            ch.clear_oneshot_modifiers();
        }
        keys
    } else {
        let mut keys: Vec<Key> = pressed
            .into_iter()
            .filter_map(|fk| translate_key(fk, phys_ctrl, phys_shift, phys_alt))
            .collect();
        if caps_toggled && !keys.contains(&Key::CapsLock) {
            keys.push(Key::CapsLock);
        }
        keys
    }
}

fn run_gui(
    endpoint: Option<EndpointSpec>,
    ime_dict: Option<&str>,
    ime_userdb: Option<PathBuf>,
    bare: bool,
    lcd_scale: Option<usize>,
) -> Result<(), String> {
    // The chassis buffer is in physical pixels, so on Retina the window is half its size.
    let (display_h, backing) = main_display_metrics();
    let mut chassis = (!bare).then(|| {
        const MENU_AND_TITLE_BAR: usize = 72;
        let avail = display_h.saturating_sub(MENU_AND_TITLE_BAR) * backing;
        PicoCalcChassis::new(lcd_scale.unwrap_or_else(|| fit_lcd_scale(avail)))
    });
    let (win_w, win_h, scale) = match &chassis {
        Some(ch) => (ch.size().0 / backing, ch.size().1 / backing, Scale::X1),
        None => (SCREEN_W, SCREEN_H, Scale::X2),
    };
    let mut window = Window::new(
        "pico-rex simulator (ClockworkPi PicoCalc)",
        win_w,
        win_h,
        WindowOptions {
            scale,
            ..WindowOptions::default()
        },
    )
    .map_err(|e| format!("create window: {e}"))?;
    window.set_target_fps(30);

    let psram = SharedMockPsram(Rc::new(RefCell::new(MockPsram::new(PICOCALC_PSRAM_BYTES))));
    let ime = load_sim_ime(psram.clone(), ime_dict, ime_userdb.as_ref());
    let mut last_os_caps = macos_capslock_flag();

    if let Some(ep) = endpoint {
        let mut app = PicoRexApp::new(ime, AppConfig::default())
            .map_err(|_| String::from("init PicoRexApp"))?;
        let config_path = default_config_path();

        let mut hal = SimHal::connect(
            ep,
            psram.clone(),
            ime_userdb.clone(),
            config_path,
            None,
        )?;
        block_on_ready(app.init(&mut hal))
            .map_err(|_| String::from("bootstrap Rex session"))?;

        while window.is_open() {
            let now = Instant::now();
            let input_keys =
                collect_input_keys(&mut window, chassis.as_mut(), &mut last_os_caps, now);
            hal.push_keys(input_keys);

            if !block_on_ready(app.step(&mut hal)) {
                break;
            }

            if let Some(ch) = chassis.as_mut() {
                ch.ime_active = app.is_ime_enabled();
                let (w, h) = ch.size();
                let frame = ch.compose(&hal.display.argb, now);
                window
                    .update_with_buffer(frame, w, h)
                    .map_err(|e| format!("window update: {e}"))?;
            } else {
                window
                    .update_with_buffer(&hal.display.argb, SCREEN_W, SCREEN_H)
                    .map_err(|e| format!("window update: {e}"))?;
            }
        }

        block_on_ready(app.shutdown(&mut hal));
    } else {
        let mut display = SimDisplay::new();
        let mut renderer = StripRenderer::new();
        let mut rs = RenderState::new().map_err(|e| format!("render state: {e:?}"))?;
        let mut ime = ime;
        let mut ime_bar_dirty = false;
        let mut term = Terminal::new(TERM_COLS, TERM_ROWS).map_err(|e| format!("{e:?}"))?;
        let demo_text = format!(
            "=== \x1b[1;36mpico-rex 320x320 ({FONT_NAME}) \x1b[0m===\r\n\
             Engine: \x1b[1;32mlibghostty-vt 1.1.0\x1b[0m (no_std)\r\n\
             Grid:   {TERM_COLS}x{TERM_ROWS} ({FONT_WIDE_W}px CJK @ {FONT_LINE_H}px row)\r\n\
             Latin:  the quick brown fox jumps over the lazy dog\r\n\
             CJK:    \x1b[33m{FONT_NAME} 中文字体 + 日本語テスト\x1b[0m\r\n\
             Box:    ╭──────────┬──────────╮\r\n\
                     │ PicoCalc │ RP2350 W │\r\n\
                     ╰──────────┴──────────╯\r\n\r\n$ "
        );
        term.vt_write(demo_text.as_bytes());
        let mut need_full = true;
        while window.is_open() {
            let now = Instant::now();
            let input_keys =
                collect_input_keys(&mut window, chassis.as_mut(), &mut last_os_caps, now);
            for key in input_keys {
                match ime.handle_key(key) {
                    ImeAction::PassThrough => {
                        if let Some(seq) = key.to_vt_bytes() {
                            if seq == b"\r" {
                                term.vt_write(b"\r\n$ ");
                            } else {
                                term.vt_write(&seq);
                            }
                        }
                    }
                    ImeAction::Consumed => {
                        ime_bar_dirty = true;
                    }
                    ImeAction::Commit(text) => {
                        term.vt_write(text.as_bytes());
                        flush_userdb_if_dirty(&mut ime, ime_userdb.as_ref());
                        ime_bar_dirty = true;
                    }
                }
            }
            let mut redrew_bar = false;
            if let Ok(dirty) = rs.update(&term) {
                if need_full || dirty != DirtyState::Clean {
                    let _ = renderer.draw_terminal(
                        &mut display,
                        &mut rs,
                        need_full || dirty == DirtyState::Full,
                    );
                    let (live, _) = memory_stats();
                    draw_term_status_bar(
                        &mut renderer,
                        &mut display,
                        &ime,
                        "CapsLK:中 | DEMO",
                        live,
                    );
                    need_full = false;
                    ime_bar_dirty = false;
                    redrew_bar = true;
                }
            }
            if ime_bar_dirty && !redrew_bar {
                let (live, _) = memory_stats();
                draw_term_status_bar(
                    &mut renderer,
                    &mut display,
                    &ime,
                    "CapsLK:中 | DEMO",
                    live,
                );
                ime_bar_dirty = false;
            }
            if let Some(ch) = chassis.as_mut() {
                ch.ime_active = ime.is_enabled();
                let (w, h) = ch.size();
                let frame = ch.compose(&display.argb, now);
                window
                    .update_with_buffer(frame, w, h)
                    .map_err(|e| format!("window update: {e}"))?;
            } else {
                window
                    .update_with_buffer(&display.argb, SCREEN_W, SCREEN_H)
                    .map_err(|e| format!("window update: {e}"))?;
            }
        }
    }

    Ok(())
}

fn render_demo_chassis_ppm(
    path: &str,
    ime_dict: Option<&str>,
    lcd_scale: usize,
) -> Result<(), String> {
    let mut display = SimDisplay::new();
    let mut renderer = StripRenderer::new();
    let mut rs = RenderState::new().map_err(|e| format!("render state: {e:?}"))?;
    let mut term = Terminal::new(TERM_COLS, TERM_ROWS).map_err(|e| format!("{e:?}"))?;
    let demo_text = format!(
        "=== \x1b[1;36mpico-rex ({FONT_NAME} {TERM_COLS}x{TERM_ROWS})\x1b[0m ===\r\n\
         Engine: \x1b[1;32mlibghostty-vt 1.1.0\x1b[0m + \x1b[1;33mRime\x1b[0m\r\n\
         CJK:    \x1b[33m精品点阵9x9/寒蝉7px 底栏复用{FONT_LINE_H}px\x1b[0m\r\n\
         Box:    ╭──────────┬──────────╮\r\n\
                 │ PicoCalc │ RP2350 W │\r\n\
                 ╰──────────┴──────────╯\r\n\r\n$ 你好 "
    );
    term.vt_write(demo_text.as_bytes());
    let _ = rs.update(&term).map_err(|e| format!("{e:?}"))?;
    renderer
        .draw_terminal(&mut display, &mut rs, true)
        .map_err(|e| format!("{e:?}"))?;

    let psram = SharedMockPsram(Rc::new(RefCell::new(MockPsram::new(PICOCALC_PSRAM_BYTES))));
    let mut ime = load_sim_ime(psram, ime_dict, None);
    ime.handle_key(Key::CapsLock);
    for c in "zhongwen".chars() {
        ime.handle_key(Key::Char(c));
    }
    let (live, _) = memory_stats();
    draw_term_status_bar(&mut renderer, &mut display, &ime, "F1:List | demo", live);

    let mut ch = PicoCalcChassis::new(lcd_scale);
    let now = Instant::now();
    ch.latched_shift = true;
    ch.flash_key(FbKey::N, now);
    ch.compose(&display.argb, now);
    ch.save_ppm(path).map_err(|e| format!("save {path}: {e}"))?;
    let (w, h) = ch.size();
    println!("[demo-ppm] saved {w}x{h} PicoCalc chassis preview to {path}");
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum PpmTarget {
    Auto,
    Demo,
    Tree,
    Wifi,
    Server,
}

fn parse_ppm_spec(raw: &str) -> (PpmTarget, &str) {
    if let Some(p) = raw.strip_prefix("demo:") {
        (PpmTarget::Demo, p)
    } else if let Some(p) = raw.strip_prefix("tree:") {
        (PpmTarget::Tree, p)
    } else if let Some(p) = raw.strip_prefix("wifi:") {
        (PpmTarget::Wifi, p)
    } else if let Some(p) = raw.strip_prefix("server:") {
        (PpmTarget::Server, p)
    } else {
        (PpmTarget::Auto, raw)
    }
}

fn render_chassis_ppm(
    target: PpmTarget,
    url: Option<&str>,
    path: &str,
    ime_dict: Option<&str>,
    lcd_scale: usize,
) -> Result<(), String> {
    let resolved = match target {
        PpmTarget::Auto => {
            if url.is_some() {
                PpmTarget::Tree
            } else {
                PpmTarget::Demo
            }
        }
        other => other,
    };

    match resolved {
        PpmTarget::Demo => render_demo_chassis_ppm(path, ime_dict, lcd_scale),
        PpmTarget::Tree | PpmTarget::Wifi | PpmTarget::Server => {
            let ep = EndpointSpec::parse(url.unwrap_or("local"))?;
            let psram = SharedMockPsram(Rc::new(RefCell::new(MockPsram::new(PICOCALC_PSRAM_BYTES))));
            let ime = load_sim_ime(psram.clone(), ime_dict, None);
            let mut hal = SimHal::connect(ep, psram, None, default_config_path(), None)?;
            let mut app = PicoRexApp::new(ime, AppConfig::default())
                .map_err(|_| String::from("init app"))?;
            block_on_ready(app.init(&mut hal)).map_err(|_| String::from("bootstrap Rex"))?;

            let mut ch = PicoCalcChassis::new(lcd_scale);
            let now = Instant::now();
            match resolved {
                PpmTarget::Wifi => {
                    hal.push_keys(vec![Key::Char('w')]);
                    let _ = block_on_ready(app.step(&mut hal));
                    ch.flash_key(FbKey::W, now);
                }
                PpmTarget::Server => {
                    hal.push_keys(vec![Key::Char('c')]);
                    let _ = block_on_ready(app.step(&mut hal));
                    ch.flash_key(FbKey::C, now);
                }
                _ => {}
            }
            let _ = block_on_ready(app.step(&mut hal));

            ch.compose(&hal.display.argb, now);
            ch.save_ppm(path).map_err(|e| format!("save {path}: {e}"))?;
            let (w, h) = ch.size();
            println!("[ppm] saved {w}x{h} {resolved:?} preview to {path}");
            Ok(())
        }
        PpmTarget::Auto => unreachable!(),
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut url: Option<String> = None;
    let mut smoke_test = false;
    let mut ppm_spec: Option<String> = None;
    let mut ime_dict: Option<String> = None;
    let mut ime_userdb: Option<PathBuf> = default_userdb_path();
    let mut bare = false;
    let mut lcd_scale: Option<usize> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--url" => {
                i += 1;
                url = args.get(i).cloned();
            }
            "--local" => url = Some("local".into()),
            "--smoke-test" => smoke_test = true,
            "--bare" => bare = true,
            "--scale" => {
                i += 1;
                lcd_scale = args.get(i).and_then(|s| s.parse().ok()).filter(|s| (1..=6).contains(s));
                if lcd_scale.is_none() {
                    eprintln!("pico-rex-sim error: --scale expects an integer from 1 to 6");
                    std::process::exit(2);
                }
            }
            "--ppm" => {
                i += 1;
                ppm_spec = args.get(i).cloned();
            }
            "--ime-dict" => {
                i += 1;
                ime_dict = args.get(i).cloned();
            }
            "--ime-userdb" => {
                i += 1;
                ime_userdb = args.get(i).map(PathBuf::from);
            }
            "--demo" => url = None,
            _ => {}
        }
        i += 1;
    }

    let res = if smoke_test {
        let raw = url.unwrap_or_else(|| "local".into());
        let ppm_path = ppm_spec.as_deref().map(|s| parse_ppm_spec(s).1);
        EndpointSpec::parse(&raw).and_then(|ep| run_smoke_test(&ep, ppm_path))
    } else if let Some(spec) = ppm_spec.as_deref() {
        let (target, path) = parse_ppm_spec(spec);
        render_chassis_ppm(
            target,
            url.as_deref(),
            path,
            ime_dict.as_deref(),
            lcd_scale.unwrap_or(2),
        )
    } else {
        match url {
            Some(raw) => EndpointSpec::parse(&raw)
                .and_then(|ep| run_gui(Some(ep), ime_dict.as_deref(), ime_userdb, bare, lcd_scale)),
            None => run_gui(None, ime_dict.as_deref(), ime_userdb, bare, lcd_scale),
        }
    };

    if let Err(e) = res {
        eprintln!("pico-rex-sim error: {e}");
        std::process::exit(1);
    }
}
