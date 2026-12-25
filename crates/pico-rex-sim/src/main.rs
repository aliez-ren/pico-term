//! macOS 320x320 desktop simulator for PicoCalc `pico-rex`.
//!
//! Usage:
//!   cargo run -p pico-rex-sim -- --url ws://127.0.0.1:7297
//!   cargo run -p pico-rex-sim -- --url ws://127.0.0.1:7297 --smoke-test
//!   cargo run -p pico-rex-sim -- --demo

use std::collections::VecDeque;
use std::env;
use std::io::Write;
use std::net::TcpStream;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use minifb::{Key as FbKey, KeyRepeat, Scale, Window, WindowOptions};
use pico_rex_core::key::Key;
use pico_rex_core::protocol::{
    BootstrapPayload, CONTROL_PATH, CONTROL_SUBPROTOCOL, ControlIncoming, DATA_PATH,
    DATA_SUBPROTOCOL, DataConnectPayload, DataConnectResponse, EmptyPayload, PaneEntry,
    SessionAttachPayload, TERMINAL_DATA_REF, TerminalResizeArgs, TerminalResizePayload,
    TerminalWriteArgs, TerminalWritePayload, decode_control_incoming, decode_data_welcome,
    encode_control_hello, encode_control_request, encode_data_hello, extract_panes_from_view,
    parse_session_list, session_create_shell_payload,
};
use pico_rex_core::psram::{MockPsram, PICOCALC_PSRAM_BYTES, PsramSnapshotCache};
use pico_rex_core::renderer::{
    CELL_H, CELL_W, DisplaySink, SCREEN_H, SCREEN_W, StripRenderer, TERM_COLS, TERM_ROWS,
};
use pico_rex_core::snapshot_stream::SnapshotAssembler;
use pico_rex_vt::{DirtyState, RenderState, Terminal, memory_stats, reset_peak_memory};
use serde_json::Value;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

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

fn ws_connect(base_url: &str, path: &str, subprotocol: &str) -> Result<WebSocket<MaybeTlsStream<TcpStream>>, String> {
    let url = format!("{}{}", base_url.trim_end_matches('/'), path);
    let host_hdr = url
        .strip_prefix("ws://")
        .or_else(|| url.strip_prefix("wss://"))
        .unwrap_or(&url)
        .split('/')
        .next()
        .unwrap_or("127.0.0.1");

    let req = http::Request::builder()
        .uri(&url)
        .header("Host", host_hdr)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header(
            "Sec-WebSocket-Key",
            tungstenite::handshake::client::generate_key(),
        )
        .header("Sec-WebSocket-Protocol", subprotocol)
        .body(())
        .map_err(|e| format!("request build error: {e}"))?;

    let (ws, _resp) = tungstenite::connect(req).map_err(|e| format!("ws connect {url}: {e}"))?;
    Ok(ws)
}

struct ControlClient {
    ws: WebSocket<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    pending_events: VecDeque<Value>,
}

impl ControlClient {
    fn connect(base_url: &str) -> Result<Self, String> {
        let mut ws = ws_connect(base_url, CONTROL_PATH, CONTROL_SUBPROTOCOL)?;
        let hello = encode_control_hello("macos", Some("pico-rex-sim"), None);
        ws.send(Message::Text(hello.into()))
            .map_err(|e| format!("send hello: {e}"))?;

        loop {
            let msg = ws.read().map_err(|e| format!("read welcome: {e}"))?;
            if let Message::Text(txt) = msg {
                match decode_control_incoming(&txt) {
                    Ok(ControlIncoming::Welcome(_w)) => {
                        let mut client = Self {
                            ws,
                            next_id: 1,
                            pending_events: VecDeque::new(),
                        };
                        // Send session.bootstrap once on a new connection to enable event streaming.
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
        self.ws
            .send(Message::Text(text.into()))
            .map_err(|e| format!("send {method}: {e}"))?;

        loop {
            let msg = self.ws.read().map_err(|e| format!("read {method}: {e}"))?;
            match msg {
                Message::Text(txt) => match decode_control_incoming(&txt) {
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
                Message::Ping(p) => {
                    let _ = self.ws.send(Message::Pong(p));
                }
                Message::Close(_) => return Err("control socket closed".into()),
                _ => {}
            }
        }
    }

    /// Non-blocking check for any server-pushed control events (e.g. `block_closed`,
    /// `session_created`, `session_destroyed`) while idling on the picker screen.
    fn poll_has_events(&mut self) -> bool {
        if !self.pending_events.is_empty() {
            self.pending_events.clear();
            return true;
        }
        if let MaybeTlsStream::Plain(tcp) = self.ws.get_ref() {
            let _ = tcp.set_nonblocking(true);
        }
        let mut saw_event = false;
        loop {
            match self.ws.read() {
                Ok(Message::Text(txt)) => {
                    if let Ok(ControlIncoming::Event { .. }) = decode_control_incoming(&txt) {
                        saw_event = true;
                    }
                }
                Ok(Message::Ping(p)) => {
                    let _ = self.ws.send(Message::Pong(p));
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(ref e))
                    if e.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    break;
                }
                Err(_) => break,
            }
        }
        if let MaybeTlsStream::Plain(tcp) = self.ws.get_ref() {
            let _ = tcp.set_nonblocking(false);
        }
        saw_event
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

fn spawn_data_stream(
    base_url: String,
    ticket: String,
    tx: Sender<DataEvent>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut ws = match ws_connect(&base_url, DATA_PATH, DATA_SUBPROTOCOL) {
            Ok(w) => w,
            Err(e) => {
                let _ = tx.send(DataEvent::Closed(e));
                return;
            }
        };
        let hello = match encode_data_hello(&ticket) {
            Ok(h) => h,
            Err(e) => {
                let _ = tx.send(DataEvent::Closed(format!("ticket encode: {e:?}")));
                return;
            }
        };
        if let Err(e) = ws.send(Message::Binary(hello.to_vec().into())) {
            let _ = tx.send(DataEvent::Closed(format!("send data hello: {e}")));
            return;
        }
        // Wait for binary WELCOME
        loop {
            match ws.read() {
                Ok(Message::Binary(b)) => match decode_data_welcome(&b) {
                    Ok(_welcome) => break,
                    Err(e) => {
                        let _ = tx.send(DataEvent::Closed(format!("data welcome: {e:?}")));
                        return;
                    }
                },
                Ok(Message::Ping(p)) => {
                    let _ = ws.send(Message::Pong(p));
                }
                Ok(Message::Close(_)) => {
                    let _ = tx.send(DataEvent::Closed("closed before welcome".into()));
                    return;
                }
                Err(e) => {
                    let _ = tx.send(DataEvent::Closed(format!("read welcome: {e}")));
                    return;
                }
                _ => {}
            }
        }

        // Stream snapshot + live VT bytes
        loop {
            match ws.read() {
                Ok(Message::Binary(b)) => {
                    if tx.send(DataEvent::Chunk(b.to_vec())).is_err() {
                        return;
                    }
                }
                Ok(Message::Ping(p)) => {
                    let _ = ws.send(Message::Pong(p));
                }
                Ok(Message::Close(f)) => {
                    let _ = tx.send(DataEvent::Closed(format!("closed: {f:?}")));
                    return;
                }
                Err(e) => {
                    let _ = tx.send(DataEvent::Closed(format!("read data: {e}")));
                    return;
                }
                _ => {}
            }
        }
    })
}

fn run_smoke_test(base_url: &str, ppm_out: Option<&str>) -> Result<(), String> {
    reset_peak_memory();
    println!("[smoke] connecting to {base_url} ...");
    let mut ctrl = ControlClient::connect(base_url)?;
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

    let ticket = ctrl.request_terminal_ticket(&pane)?;
    let (tx, rx) = mpsc::channel();
    let _handle = spawn_data_stream(base_url.to_string(), ticket, tx);

    // Use RP2350-style history cap (0 extra history pages -> viewport only!)
    let mut assembler = SnapshotAssembler::new(4 * 1024 * 1024, Some(0));
    let mut psram = MockPsram::new(PICOCALC_PSRAM_BYTES);
    let mut cache = PsramSnapshotCache::new(0, 256 * 1024, 16);

    let deadline = Instant::now() + Duration::from_secs(5);
    let (mut term, tail, raw_snap) = loop {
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
            Ok(DataEvent::Closed(reason)) => return Err(format!("data stream closed: {reason}")),
            Err(_) => return Err("timeout waiting for snapshot chunk".into()),
        }
    };

    let cached = cache.put(&mut psram, &pane.block_id, &raw_snap);
    if !tail.is_empty() {
        term.vt_write(&tail);
    }
    term.resize(TERM_COLS, TERM_ROWS, CELL_W as u32, CELL_H as u32)
        .map_err(|e| format!("resize: {e:?}"))?;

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
        selected: usize,
        status: String,
    },
    Terminal {
        pane: PaneEntry,
        assembler: Option<SnapshotAssembler>,
        term: Option<Terminal>,
        rx: Receiver<DataEvent>,
    },
}

fn translate_key(k: FbKey, ctrl: bool, shift: bool) -> Option<Key> {
    if ctrl {
        let ch = match k {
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
        FbKey::F1 => Some(Key::F(1)),
        FbKey::F2 => Some(Key::F(2)),
        FbKey::F3 => Some(Key::F(3)),
        FbKey::F4 => Some(Key::F(4)),
        FbKey::F5 => Some(Key::F(5)),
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
            Some(Key::Char(if shift { pair.1 } else { pair.0 }))
        }
    }
}

fn run_gui(base_url: Option<String>) -> Result<(), String> {
    let mut window = Window::new(
        "pico-rex simulator (320x320 PicoCalc)",
        SCREEN_W,
        SCREEN_H,
        WindowOptions {
            scale: Scale::X2,
            ..WindowOptions::default()
        },
    )
    .map_err(|e| format!("create window: {e}"))?;
    window.set_target_fps(30);

    let mut display = SimDisplay::new();
    let mut renderer = StripRenderer::new();
    let mut rs = RenderState::new().map_err(|e| format!("render state: {e:?}"))?;
    let mut psram = MockPsram::new(PICOCALC_PSRAM_BYTES);
    let mut snap_cache = PsramSnapshotCache::new(0, 256 * 1024, 16);

    if let Some(url) = base_url {
        let mut ctrl = ControlClient::connect(&url)?;
        let mut panes = ctrl.list_all_panes()?;
        let mut mode = AppMode::Picker {
            selected: 0,
            status: "No terminal panes found".into(),
        };
        let mut need_full = true;

        while window.is_open() {
            let ctrl_down = window.is_key_down(FbKey::LeftCtrl) || window.is_key_down(FbKey::RightCtrl);
            let shift_down = window.is_key_down(FbKey::LeftShift) || window.is_key_down(FbKey::RightShift);
            let pressed = window.get_keys_pressed(KeyRepeat::Yes);

            match &mut mode {
                AppMode::Picker { selected, status } => {
                    if ctrl.poll_has_events() {
                        if let Ok(p) = ctrl.list_all_panes() {
                            panes = p;
                            *selected = (*selected).min(panes.len());
                            need_full = true;
                        }
                    }
                    for k in pressed {
                        match k {
                            FbKey::Up if *selected > 0 => {
                                *selected -= 1;
                                need_full = true;
                            }
                            FbKey::Down if *selected < panes.len() => {
                                *selected += 1;
                                need_full = true;
                            }
                            FbKey::R => {
                                match ctrl.list_all_panes() {
                                    Ok(p) => {
                                        panes = p;
                                        *selected = (*selected).min(panes.len());
                                    }
                                    Err(e) => *status = e,
                                }
                                need_full = true;
                            }
                            FbKey::N => match ctrl.create_shell_pane() {
                                Ok(pane) => {
                                    panes.push(pane.clone());
                                    let _ = ctrl.terminal_resize(&pane, TERM_COLS, TERM_ROWS);
                                    match ctrl.request_terminal_ticket(&pane) {
                                        Ok(ticket) => {
                                            let (tx, rx) = mpsc::channel();
                                            spawn_data_stream(url.clone(), ticket, tx);
                                            mode = AppMode::Terminal {
                                                pane,
                                                assembler: Some(SnapshotAssembler::new(
                                                    4 * 1024 * 1024,
                                                    Some(0),
                                                )),
                                                term: None,
                                                rx,
                                            };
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
                            FbKey::Enter | FbKey::NumPadEnter => {
                                let target_pane = if *selected < panes.len() {
                                    Ok(panes[*selected].clone())
                                } else {
                                    ctrl.create_shell_pane().map(|p| {
                                        panes.push(p.clone());
                                        p
                                    })
                                };
                                match target_pane {
                                    Ok(pane) => {
                                        let _ = ctrl.terminal_resize(&pane, TERM_COLS, TERM_ROWS);
                                        match ctrl.request_terminal_ticket(&pane) {
                                            Ok(ticket) => {
                                                let (tx, rx) = mpsc::channel();
                                                spawn_data_stream(url.clone(), ticket, tx);
                                                mode = AppMode::Terminal {
                                                    pane,
                                                    assembler: Some(SnapshotAssembler::new(
                                                        4 * 1024 * 1024,
                                                        Some(0),
                                                    )),
                                                    term: None,
                                                    rx,
                                                };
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
                                }
                            }
                            _ => {}
                        }
                    }

                    if let AppMode::Picker { selected, status } = &mode {
                        if need_full {
                            renderer.draw_picker(
                                &mut display,
                                &format!("PICO-REX  {url}"),
                                status,
                                &panes,
                                *selected,
                            );
                            renderer.draw_status_bar(
                                &mut display,
                                "Ent:Open/New N:New R:Ref",
                                &format!("{} panes", panes.len()),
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
                } => {
                    // F1 returns to pane picker (just like PicoCalc Fn/F1 menu key)
                    let mut back_to_picker = false;
                    for k in pressed {
                        if k == FbKey::F1 {
                            back_to_picker = true;
                            break;
                        }
                        if let Some(key) = translate_key(k, ctrl_down, shift_down) {
                            if let Some(seq) = key.to_vt_string() {
                                let _ = ctrl.terminal_write(pane, &seq);
                            }
                        }
                    }
                    if back_to_picker {
                        if let Ok(p) = ctrl.list_all_panes() {
                            panes = p;
                        }
                        mode = AppMode::Picker {
                            selected: 0,
                            status: "Returned to picker".into(),
                        };
                        need_full = true;
                        continue;
                    }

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
                                            let _ = t.resize(
                                                TERM_COLS,
                                                TERM_ROWS,
                                                CELL_W as u32,
                                                CELL_H as u32,
                                            );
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
                                if let Ok(p) = ctrl.list_all_panes() {
                                    panes = p;
                                }
                                mode = AppMode::Picker {
                                    selected: 0,
                                    status: "Pane closed".into(),
                                };
                                need_full = true;
                                break;
                            }
                        }
                    }

                    if let AppMode::Terminal {
                        pane,
                        term: Some(t),
                        ..
                    } = &mut mode
                    {
                        if let Ok(dirty) = rs.update(t) {
                            if need_full || dirty != DirtyState::Clean {
                                let full = need_full || dirty == DirtyState::Full;
                                let _ = renderer.draw_terminal(&mut display, &mut rs, full);
                                let (live, _) = memory_stats();
                                renderer.draw_status_bar(
                                    &mut display,
                                    &format!("F1:List | {}/{}", pane.session_label, pane.title),
                                    &format!("VT {}KB", live / 1024),
                                );
                                need_full = false;
                            }
                        }
                    }
                }
            }

            window
                .update_with_buffer(&display.argb, SCREEN_W, SCREEN_H)
                .map_err(|e| format!("window update: {e}"))?;
        }
    } else {
        // Offline local VT demo mode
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
            let ctrl_down = window.is_key_down(FbKey::LeftCtrl) || window.is_key_down(FbKey::RightCtrl);
            let shift_down = window.is_key_down(FbKey::LeftShift) || window.is_key_down(FbKey::RightShift);
            for k in window.get_keys_pressed(KeyRepeat::Yes) {
                if let Some(key) = translate_key(k, ctrl_down, shift_down) {
                    if let Some(seq) = key.to_vt_bytes() {
                        if seq == b"\r" {
                            term.vt_write(b"\r\n$ ");
                        } else {
                            term.vt_write(&seq);
                        }
                    }
                }
            }
            if let Ok(dirty) = rs.update(&term) {
                if need_full || dirty != DirtyState::Clean {
                    let _ = renderer.draw_terminal(
                        &mut display,
                        &mut rs,
                        need_full || dirty == DirtyState::Full,
                    );
                    let (live, _) = memory_stats();
                    renderer.draw_status_bar(
                        &mut display,
                        "pico-rex DEMO (80x39 8px)",
                        &format!("VT {}KB", live / 1024),
                    );
                    need_full = false;
                }
            }
            window
                .update_with_buffer(&display.argb, SCREEN_W, SCREEN_H)
                .map_err(|e| format!("window update: {e}"))?;
        }
    }

    Ok(())
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut url: Option<String> = None;
    let mut smoke_test = false;
    let mut ppm_out: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--url" => {
                i += 1;
                url = args.get(i).cloned();
            }
            "--smoke-test" => smoke_test = true,
            "--ppm" => {
                i += 1;
                ppm_out = args.get(i).cloned();
            }
            "--demo" => url = None,
            _ => {}
        }
        i += 1;
    }

    let res = if smoke_test {
        let u = url.unwrap_or_else(|| "ws://127.0.0.1:7297".into());
        run_smoke_test(&u, ppm_out.as_deref())
    } else {
        run_gui(url)
    };

    if let Err(e) = res {
        eprintln!("pico-rex-sim error: {e}");
        std::process::exit(1);
    }
}
