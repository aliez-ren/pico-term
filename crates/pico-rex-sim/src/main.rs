//! macOS 320x320 desktop simulator for PicoCalc `pico-rex`.
//!
//! Supports three Rex transports (all sharing `pico_rex_core::ws`):
//!   --url local                     connect directly via `rex __internal dial-stdio` (no --allow-anonymous!)
//!   --url ssh://[user@]host[:port]  connect via SSH exec `rex __internal dial-stdio` (no --allow-anonymous!)
//!   --url ws://127.0.0.1:7297       connect directly via plain TCP WebSocket
//!   --demo                          offline 320x320 ChillBitmap 7x7 + libghostty-vt demo

mod chassis;

use std::collections::VecDeque;
use std::env;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc::{self, Receiver, Sender}};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use minifb::{Key as FbKey, KeyRepeat, Scale, Window, WindowOptions};
use crate::chassis::{PicoCalcChassis, WIN_H, WIN_W};
use pico_rex_core::ime::{
    BUILTIN_DICT_BYTES, DictSource, ImeAction, PinyinIme, PrdbDict, SliceDictSource, UserDb,
};
use pico_rex_core::key::Key;
use pico_rex_core::protocol::{
    BootstrapPayload, CONTROL_PATH, CONTROL_SUBPROTOCOL, ControlIncoming, DATA_PATH,
    DATA_SUBPROTOCOL, DataConnectPayload, DataConnectResponse, EmptyPayload, PaneEntry,
    PickerRowKind, SessionAttachPayload, SessionDisownBlockPayload, SessionNode,
    SessionOwnBlockPayload, TERMINAL_DATA_REF, TerminalResizeArgs, TerminalResizePayload,
    TerminalWriteArgs, TerminalWritePayload, TreePickerState, decode_control_incoming,
    decode_data_welcome, encode_control_hello, encode_control_request, encode_data_hello,
    extract_panes_from_view, parse_session_list, parse_session_view, session_create_shell_payload,
};
use pico_rex_core::psram::{MockPsram, PICOCALC_PSRAM_BYTES, PsramSnapshotCache};
use pico_rex_core::renderer::{
    CELL_H, CELL_W, DisplaySink, SCREEN_H, SCREEN_W, StripRenderer, TERM_COLS, TERM_ROWS,
};
use pico_rex_core::snapshot_stream::SnapshotAssembler;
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

#[derive(Clone, Debug)]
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
}

impl ControlClient {
    fn connect(ep: &EndpointSpec) -> Result<Self, String> {
        let mut ws = SimWs::connect(ep, CONTROL_PATH, CONTROL_SUBPROTOCOL, 4 * 1024 * 1024)?;
        let hello = encode_control_hello("macos", Some("pico-rex-sim"), None);
        ws.send_text(&hello)?;

        loop {
            if let WsMessage::Text(txt) = ws.recv()? {
                match decode_control_incoming(&txt) {
                    Ok(ControlIncoming::Welcome(_w)) => {
                        let mut client = Self {
                            ws,
                            next_id: 1,
                            pending_events: VecDeque::new(),
                        };
                        let _ = client.call(
                            "session.bootstrap",
                            &BootstrapPayload {
                                event_scope: "session",
                                attach_session_ids: None,
                            },
                        )?;
                        return Ok(client);
                    }
                    other => return Err(format!("expected welcome, got {other:?}")),
                }
            }
        }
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

    fn poll_has_events(&mut self) -> bool {
        let mut saw = !self.pending_events.is_empty();
        self.pending_events.clear();
        while let Some(res) = self.ws.try_recv() {
            if let Ok(WsMessage::Text(txt)) = res {
                if let Ok(ControlIncoming::Event { .. }) = decode_control_incoming(&txt) {
                    saw = true;
                }
            }
        }
        saw
    }

    fn list_all_sessions(&mut self) -> Result<Vec<SessionNode>, String> {
        let resp = self.call("session.list", &EmptyPayload {})?;
        let summaries = parse_session_list(&resp);
        let mut nodes = Vec::new();
        for s in summaries {
            if let Ok(view) = self.call(
                "session.attach",
                &SessionAttachPayload {
                    session_id: &s.session_id,
                },
            ) {
                if let Some(node) = parse_session_view(&view) {
                    nodes.push(node);
                }
            }
        }
        Ok(nodes)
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
                extract_panes_from_view(&view, &mut panes);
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
        extract_panes_from_view(&view, &mut new_panes);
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

    fn own_block(&mut self, pane: &PaneEntry) -> Result<(), String> {
        let _ = self.call(
            "session.own_block",
            &SessionOwnBlockPayload {
                session_id: &pane.session_id,
                block_ids: [&pane.block_id],
                mode: "take",
            },
        )?;
        Ok(())
    }

    fn disown_block(&mut self, pane: &PaneEntry) -> Result<(), String> {
        let _ = self.call(
            "session.disown_block",
            &SessionDisownBlockPayload {
                session_id: &pane.session_id,
                block_ids: [&pane.block_id],
            },
        )?;
        Ok(())
    }

    fn terminal_resize(&mut self, pane: &PaneEntry, cols: u16, rows: u16) -> Result<(), String> {
        let _ = self.call(
            "com.superlogical.terminal.resize",
            &TerminalResizePayload {
                session_id: &pane.session_id,
                block_id: &pane.block_id,
                args: TerminalResizeArgs {
                    columns: cols,
                    rows,
                    cell_width_px: CELL_W as u16,
                    cell_height_px: CELL_H as u16,
                },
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

    let (mut term, tail, raw_snap) = {
        let ticket = ctrl.request_terminal_ticket(&pane)?;
        let (tx, rx) = mpsc::channel();
        let _handle = spawn_data_stream(ep.clone(), ticket, tx);

        let mut assembler = SnapshotAssembler::new(4 * 1024 * 1024, Some(0));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("timeout waiting for GHOSTSNP snapshot".into());
            }
            match rx.recv_timeout(remaining) {
                Ok(DataEvent::Chunk(chunk)) => {
                    if let Some(res) = assembler
                        .push(&chunk)
                        .map_err(|e| format!("snapshot decode: {e:?}"))?
                    {
                        break (res.terminal, res.tail_vt, res.snapshot_bytes);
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
                    if assembler2
                        .push(&chunk)
                        .map_err(|e| format!("reopen snapshot decode: {e:?}"))?
                        .is_some()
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

    let cached = cache.put(&mut psram, &pane.block_id, &raw_snap);
    if !tail.is_empty() {
        term.vt_write(&tail);
    }

    let mut rs = RenderState::new().map_err(|e| format!("render state: {e:?}"))?;
    let _ = rs.update(&term).map_err(|e| format!("update: {e:?}"))?;
    let (cols, rows) = rs.dims();
    let (live, peak) = memory_stats();
    println!(
        "[smoke] GHOSTSNP restored! raw={} B (psram_cached={}), dims={}x{}, vt_live={} B, vt_peak={} B",
        raw_snap.len(),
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

enum AppMode {
    Picker {
        status: String,
    },
    Terminal {
        pane: PaneEntry,
        assembler: Option<SnapshotAssembler>,
        term: Option<Terminal>,
        rx: Receiver<DataEvent>,
        _stream: DataStreamHandle,
    },
}

fn open_pane_mode(
    ctrl: &mut ControlClient,
    ep: &EndpointSpec,
    pane: PaneEntry,
) -> Result<AppMode, String> {
    // Take ownership first so Rex applies our 80x39 resize immediately on the PTY
    // BEFORE `data.connect` captures the initial GHOSTSNP snapshot.
    let _ = ctrl.own_block(&pane);
    let _ = ctrl.terminal_resize(&pane, TERM_COLS, TERM_ROWS);
    let ticket = ctrl.request_terminal_ticket(&pane)?;
    let (tx, rx) = mpsc::channel();
    let stream = spawn_data_stream(ep.clone(), ticket, tx);
    Ok(AppMode::Terminal {
        pane,
        assembler: Some(SnapshotAssembler::new(4 * 1024 * 1024, Some(0))),
        term: None,
        rx,
        _stream: stream,
    })
}

/// Simulator dictionary source: prefers full `rime.bin` on disk (matching Tier B TF card),
/// falling back to the built-in RP2350 Flash dictionary (Tier A).
enum SimDictSource {
    File(File, usize),
    Builtin(SliceDictSource),
}

impl DictSource for SimDictSource {
    fn len(&self) -> usize {
        match self {
            Self::File(_, len) => *len,
            Self::Builtin(s) => s.len(),
        }
    }

    fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
        match self {
            Self::File(f, len) => {
                let Some(end) = offset.checked_add(out.len()) else {
                    return false;
                };
                if end > *len {
                    return false;
                }
                f.seek(SeekFrom::Start(offset as u64)).is_ok() && f.read_exact(out).is_ok()
            }
            Self::Builtin(s) => s.read_at(offset, out),
        }
    }
}

fn default_userdb_path() -> Option<PathBuf> {
    env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/pico-rex/userdb.bin"))
}

fn load_sim_ime(dict_override: Option<&str>, userdb_path: Option<&PathBuf>) -> PinyinIme<SimDictSource> {
    let userdb = userdb_path
        .and_then(|p| fs::read(p).ok())
        .map(|b| UserDb::from_bytes(&b, 1024))
        .unwrap_or_else(|| UserDb::new(1024));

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
                if let Some(dict) = PrdbDict::open(SimDictSource::File(file, len)) {
                    eprintln!(
                        "[ime] loaded full dictionary {} ({} words)",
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
        FbKey::Up => Some(Key::Up),
        FbKey::Down => Some(Key::Down),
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
        FbKey::Space => Some(Key::Char(' ')),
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
) -> Result<(), String> {
    let (win_w, win_h, scale) = if bare {
        (SCREEN_W, SCREEN_H, Scale::X2)
    } else {
        (WIN_W, WIN_H, Scale::X1)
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

    let mut chassis = if bare { None } else { Some(PicoCalcChassis::new()) };
    let mut display = SimDisplay::new();
    let mut renderer = StripRenderer::new();
    let mut rs = RenderState::new().map_err(|e| format!("render state: {e:?}"))?;
    let mut psram = MockPsram::new(PICOCALC_PSRAM_BYTES);
    let mut snap_cache = PsramSnapshotCache::new(0, 256 * 1024, 16);
    let mut ime = load_sim_ime(ime_dict, ime_userdb.as_ref());
    let mut ime_bar_dirty = false;
    let mut last_os_caps = macos_capslock_flag();

    if let Some(ep) = endpoint {
        let ep_label = ep.display_label();
        let mut ctrl = ControlClient::connect(&ep)?;
        let mut tree = TreePickerState::new();
        tree.set_sessions(ctrl.list_all_sessions()?, None);
        let mut mode = AppMode::Picker {
            status: "Press Enter to create shell".into(),
        };
        let mut need_full = true;

        while window.is_open() {
            let now = Instant::now();
            let input_keys =
                collect_input_keys(&mut window, chassis.as_mut(), &mut last_os_caps, now);

            match &mut mode {
                AppMode::Picker { status } => {
                    if ctrl.poll_has_events() {
                        if let Ok(sessions) = ctrl.list_all_sessions() {
                            tree.set_sessions(sessions, None);
                            need_full = true;
                        }
                    }
                    for key in input_keys {
                        match key {
                            Key::Up => {
                                if tree.move_up() {
                                    need_full = true;
                                }
                            }
                            Key::Down => {
                                if tree.move_down() {
                                    need_full = true;
                                }
                            }
                            Key::Left => {
                                if tree.handle_left() {
                                    need_full = true;
                                }
                            }
                            Key::Right => {
                                if tree.handle_right() {
                                    need_full = true;
                                }
                            }
                            Key::Char('r') | Key::Char('R') => {
                                match ctrl.list_all_sessions() {
                                    Ok(sessions) => tree.set_sessions(sessions, None),
                                    Err(e) => *status = e,
                                }
                                need_full = true;
                            }
                            Key::Char('n') | Key::Char('N') => match ctrl.create_shell_pane() {
                                Ok(pane) => {
                                    if let Ok(sessions) = ctrl.list_all_sessions() {
                                        tree.set_sessions(sessions, Some(&pane.block_id));
                                    }
                                    match open_pane_mode(&mut ctrl, &ep, pane) {
                                        Ok(next_mode) => {
                                            mode = next_mode;
                                            need_full = true;
                                            break;
                                        }
                                        Err(e) => {
                                            *status = e;
                                            need_full = true;
                                        }
                                    }
                                }
                                Err(e) => {
                                    *status = e;
                                    need_full = true;
                                }
                            },
                            Key::Enter => match tree.selected_row().map(|r| r.kind.clone()) {
                                Some(PickerRowKind::Pane(pane)) => {
                                    match open_pane_mode(&mut ctrl, &ep, pane) {
                                        Ok(next_mode) => {
                                            mode = next_mode;
                                            need_full = true;
                                            break;
                                        }
                                        Err(e) => {
                                            *status = e;
                                            need_full = true;
                                        }
                                    }
                                }
                                Some(PickerRowKind::NewShell) => match ctrl.create_shell_pane() {
                                    Ok(pane) => {
                                        if let Ok(sessions) = ctrl.list_all_sessions() {
                                            tree.set_sessions(sessions, Some(&pane.block_id));
                                        }
                                        match open_pane_mode(&mut ctrl, &ep, pane) {
                                            Ok(next_mode) => {
                                                mode = next_mode;
                                                need_full = true;
                                                break;
                                            }
                                            Err(e) => {
                                                *status = e;
                                                need_full = true;
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        *status = e;
                                        need_full = true;
                                    }
                                },
                                Some(
                                    PickerRowKind::Session { .. }
                                    | PickerRowKind::Tab { .. }
                                    | PickerRowKind::Layer { .. }
                                    | PickerRowKind::Split { .. },
                                ) => {
                                    if tree.toggle_selected_fold() {
                                        need_full = true;
                                    }
                                }
                                _ => {}
                            },
                            _ => {}
                        }
                    }

                    if let AppMode::Picker { status } = &mode {
                        if need_full {
                            renderer.draw_tree_picker(
                                &mut display,
                                &format!("PICO-REX  {ep_label}"),
                                status,
                                &tree.rows,
                                tree.selected,
                            );
                            renderer.draw_status_bar(
                                &mut display,
                                "Ent:Open/Fold ←→:Tree N:New R:Ref",
                                &format!("{}s {}p", tree.sessions.len(), tree.total_panes()),
                            );
                            need_full = false;
                        }
                    }
                }
                AppMode::Terminal {
                    pane,
                    assembler,
                    term,
                    rx,
                    ..
                } => {
                    let mut back_to_picker = false;
                    for key in input_keys {
                        if key == Key::F(1) {
                            back_to_picker = true;
                            break;
                        }
                        match ime.handle_key(key) {
                            ImeAction::PassThrough => {
                                if let Some(seq) = key.to_vt_string() {
                                    let _ = ctrl.terminal_write(pane, &seq);
                                }
                            }
                            ImeAction::Consumed => {
                                ime_bar_dirty = true;
                            }
                            ImeAction::Commit(text) => {
                                let _ = ctrl.terminal_write(pane, &text);
                                flush_userdb_if_dirty(&mut ime, ime_userdb.as_ref());
                                ime_bar_dirty = true;
                            }
                        }
                    }
                    if back_to_picker {
                        ime.clear();
                        ime_bar_dirty = false;
                        let leaving_pane = pane.clone();
                        // Switch mode first so `DataStreamHandle::drop` closes `/api/data`
                        // immediately before we release ownership or re-open the same pane.
                        mode = AppMode::Picker {
                            status: "Returned to picker".into(),
                        };
                        let _ = ctrl.disown_block(&leaving_pane);
                        if let Ok(sessions) = ctrl.list_all_sessions() {
                            tree.set_sessions(sessions, Some(&leaving_pane.block_id));
                        }
                        need_full = true;
                        continue;
                    }

                    let mut closed_reason: Option<String> = None;
                    while let Ok(ev) = rx.try_recv() {
                        match ev {
                            DataEvent::Chunk(bytes) => {
                                if let Some(asm) = assembler.as_mut() {
                                    match asm.push(&bytes) {
                                        Ok(Some(res)) => {
                                            let _ = snap_cache.put(
                                                &mut psram,
                                                &pane.block_id,
                                                &res.snapshot_bytes,
                                            );
                                            let mut t = res.terminal;
                                            if !res.tail_vt.is_empty() {
                                                t.vt_write(&res.tail_vt);
                                            }
                                            *term = Some(t);
                                            *assembler = None;
                                            need_full = true;
                                        }
                                        Ok(None) => {}
                                        Err(e) => {
                                            eprintln!("snapshot err: {e:?}");
                                            *assembler = None;
                                        }
                                    }
                                } else if let Some(t) = term.as_mut() {
                                    t.vt_write(&bytes);
                                }
                            }
                            DataEvent::Closed(reason) => {
                                eprintln!("data closed: {reason}");
                                closed_reason = Some(reason);
                                break;
                            }
                        }
                    }

                    if let Some(reason) = closed_reason {
                        let leaving_pane = pane.clone();
                        mode = AppMode::Picker {
                            status: format!("Closed: {reason}"),
                        };
                        let _ = ctrl.disown_block(&leaving_pane);
                        if let Ok(sessions) = ctrl.list_all_sessions() {
                            tree.set_sessions(sessions, None);
                        }
                        need_full = true;
                        continue;
                    }

                    if let AppMode::Terminal {
                        pane,
                        term: Some(t),
                        ..
                    } = &mut mode
                    {
                        let mut redrew_bar = false;
                        if let Ok(dirty) = rs.update(t) {
                            if need_full || dirty != DirtyState::Clean {
                                let full = need_full || dirty == DirtyState::Full;
                                let _ = renderer.draw_terminal(&mut display, &mut rs, full);
                                let (live, _) = memory_stats();
                                draw_term_status_bar(
                                    &mut renderer,
                                    &mut display,
                                    &ime,
                                    &format!("F1:List | {}/{}", pane.session_label, pane.title),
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
                                &format!("F1:List | {}/{}", pane.session_label, pane.title),
                                live,
                            );
                            ime_bar_dirty = false;
                        }
                    }
                }
            }

            if let Some(ch) = chassis.as_mut() {
                ch.ime_active = ime.is_enabled();
                let frame = ch.compose(&display.argb, now);
                window
                    .update_with_buffer(frame, WIN_W, WIN_H)
                    .map_err(|e| format!("window update: {e}"))?;
            } else {
                window
                    .update_with_buffer(&display.argb, SCREEN_W, SCREEN_H)
                    .map_err(|e| format!("window update: {e}"))?;
            }
        }

        // Release block ownership when simulator window closes so desktop Rex restores its size.
        if let AppMode::Terminal { pane, .. } = mode {
            let _ = ctrl.disown_block(&pane);
        }
    } else {
        let mut term = Terminal::new(TERM_COLS, TERM_ROWS).map_err(|e| format!("{e:?}"))?;
        term.vt_write(
            "=== \x1b[1;36mpico-rex 320x320 Demo (ChillBitmap 7x7)\x1b[0m ===\r\n\
             Engine: \x1b[1;32mlibghostty-vt 1.1.0\x1b[0m (no_std)\r\n\
             Layout: 80 cols x 39 rows (dynamic width + 8px CJK @ 8px row)\r\n\
             Specimen: the quick brown fox jumps over the lazy dog\r\n\
             CJK:    \x1b[33m寒蝉点阵体_7px 中文8px宽 + 日本語テスト\x1b[0m\r\n\
             Box:    ╭──────────┬──────────╮\r\n\
                     │ PicoCalc │ RP2350 W │\r\n\
                     ╰──────────┴──────────╯\r\n\r\n$ "
                .as_bytes(),
        );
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
                    "F2/Ctrl+Spc:中 | DEMO",
                    live,
                );
                ime_bar_dirty = false;
            }
            if let Some(ch) = chassis.as_mut() {
                ch.ime_active = ime.is_enabled();
                let frame = ch.compose(&display.argb, now);
                window
                    .update_with_buffer(frame, WIN_W, WIN_H)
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

fn render_demo_chassis_ppm(path: &str, ime_dict: Option<&str>) -> Result<(), String> {
    let mut display = SimDisplay::new();
    let mut renderer = StripRenderer::new();
    let mut rs = RenderState::new().map_err(|e| format!("render state: {e:?}"))?;
    let mut term = Terminal::new(TERM_COLS, TERM_ROWS).map_err(|e| format!("{e:?}"))?;
    term.vt_write(
        "=== \x1b[1;36mpico-rex 320x320 PicoCalc Simulator\x1b[0m ===\r\n\
         Engine: \x1b[1;32mlibghostty-vt 1.1.0\x1b[0m + \x1b[1;33mRime rime-ice\x1b[0m\r\n\
         CJK:    \x1b[33m寒蝉点阵体_7px 中文输入法复用8px底栏\x1b[0m\r\n\
         Box:    ╭──────────┬──────────╮\r\n\
                 │ PicoCalc │ RP2350 W │\r\n\
                 ╰──────────┴──────────╯\r\n\r\n$ 你好 "
            .as_bytes(),
    );
    let _ = rs.update(&term).map_err(|e| format!("{e:?}"))?;
    renderer
        .draw_terminal(&mut display, &mut rs, true)
        .map_err(|e| format!("{e:?}"))?;

    let mut ime = load_sim_ime(ime_dict, None);
    ime.handle_key(Key::CapsLock);
    for c in "zhongwen".chars() {
        ime.handle_key(Key::Char(c));
    }
    let (live, _) = memory_stats();
    draw_term_status_bar(&mut renderer, &mut display, &ime, "F1:List | demo", live);

    let mut ch = PicoCalcChassis::new();
    let now = Instant::now();
    ch.latched_shift = true;
    ch.flash_key(FbKey::N, now);
    ch.compose(&display.argb, now);
    ch.save_ppm(path).map_err(|e| format!("save {path}: {e}"))?;
    println!("[demo-ppm] saved {WIN_W}x{WIN_H} PicoCalc chassis preview to {path}");
    Ok(())
}

fn render_tree_chassis_ppm(ep: &EndpointSpec, path: &str) -> Result<(), String> {
    let mut ctrl = ControlClient::connect(ep)?;
    let mut tree = TreePickerState::new();
    tree.set_sessions(ctrl.list_all_sessions()?, None);

    let mut display = SimDisplay::new();
    let mut renderer = StripRenderer::new();
    renderer.draw_tree_picker(
        &mut display,
        &format!("PICO-REX  {}", ep.display_label()),
        "Press Enter to create shell",
        &tree.rows,
        tree.selected,
    );
    renderer.draw_status_bar(
        &mut display,
        "Ent:Open/Fold ←→:Tree N:New R:Ref",
        &format!("{}s {}p", tree.sessions.len(), tree.total_panes()),
    );

    let mut ch = PicoCalcChassis::new();
    let now = Instant::now();
    ch.compose(&display.argb, now);
    ch.save_ppm(path).map_err(|e| format!("save {path}: {e}"))?;
    println!("[tree-ppm] saved {WIN_W}x{WIN_H} tree picker preview ({} rows) to {path}", tree.rows.len());
    Ok(())
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut url: Option<String> = None;
    let mut smoke_test = false;
    let mut ppm_out: Option<String> = None;
    let mut demo_ppm: Option<String> = None;
    let mut tree_ppm: Option<String> = None;
    let mut ime_dict: Option<String> = None;
    let mut ime_userdb: Option<PathBuf> = default_userdb_path();
    let mut bare = false;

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
            "--ppm" => {
                i += 1;
                ppm_out = args.get(i).cloned();
            }
            "--demo-ppm" => {
                i += 1;
                demo_ppm = args.get(i).cloned();
            }
            "--tree-ppm" => {
                i += 1;
                tree_ppm = args.get(i).cloned();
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

    let res = if let Some(path) = tree_ppm {
        let raw = url.unwrap_or_else(|| "local".into());
        EndpointSpec::parse(&raw).and_then(|ep| render_tree_chassis_ppm(&ep, &path))
    } else if let Some(path) = demo_ppm {
        render_demo_chassis_ppm(&path, ime_dict.as_deref())
    } else if smoke_test {
        let raw = url.unwrap_or_else(|| "local".into());
        EndpointSpec::parse(&raw).and_then(|ep| run_smoke_test(&ep, ppm_out.as_deref()))
    } else {
        match url {
            Some(raw) => EndpointSpec::parse(&raw)
                .and_then(|ep| run_gui(Some(ep), ime_dict.as_deref(), ime_userdb, bare)),
            None => run_gui(None, ime_dict.as_deref(), ime_userdb, bare),
        }
    };

    if let Err(e) = res {
        eprintln!("pico-rex-sim error: {e}");
        std::process::exit(1);
    }
}
