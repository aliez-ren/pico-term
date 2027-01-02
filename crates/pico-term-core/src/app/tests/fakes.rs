//! A device with servers that are made up.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::{Display, Write};
use core::ops::Range;

use serde_json::Value;

use crate::app::{DataPoll, GiveUp, HalServerInfo, InputPath, LiveFrame, PlatformHal, frame_end};
use crate::config::{MAX_SERVERS, PicoConfig, ServerId, ServerKind};
use crate::events::{RexNotification, SizeChange, StatusChange};
use crate::ime::{DictFile, UserDb};
use crate::inbox::MAX_MESSAGE;
use crate::key::Key;
use crate::psram::{MESSAGES_PSRAM_AREA, PICOCALC_PSRAM_BYTES, PsramStore};
use crate::renderer::DisplaySink;
use crate::scrollback::{SCROLLBACK_MAX_LINES, SCROLLBACK_PSRAM_CAP};
use crate::selftest::{Board, BoardPsram};
use crate::tailscale::TailscaleView;
use crate::theme::{CardThemes, Colors};

use super::ROWS;

fn to_usize(n: u64) -> usize {
    n.try_into().unwrap()
}

/// Keeps a hash of each strip's pixels, at its `y`. Each strip takes 1 ms.
pub(super) struct TestDisplay {
    pub(super) clock_us: u64,
    pub(super) strips: usize,
    pub(super) pixels: Vec<u64>,
}

impl DisplaySink for TestDisplay {
    fn push_strip(&mut self, y: u16, _height: u16, rgb565: &[u16]) {
        self.pixels[y as usize] = rgb565
            .iter()
            .fold(0, |hash, &pixel| (hash ^ u64::from(pixel)).wrapping_mul(0x100_0000_01B3));
        self.strips += 1;
        self.clock_us += 1000;
    }
}

/// Text too large for the heap, in PSRAM that the app uses only for the dictionary, which
/// these tests have in flash.
#[derive(Clone)]
pub(super) struct Blob {
    pub(super) psram: BoardPsram,
    pub(super) len: usize,
}

impl Blob {
    const BASE: usize = 5 * 1024 * 1024;

    pub(super) fn read(&self, offset: usize, len: usize) -> Vec<u8> {
        let mut out = alloc::vec![0; len.min(self.len - offset)];
        assert!(self.psram.clone().read(Self::BASE + offset, &mut out));
        out
    }

    fn is_char_boundary(&self, offset: usize) -> bool {
        self.read(offset, 1).first().is_none_or(|byte| byte & 0xC0 != 0x80)
    }

    /// Start and length of the lines that scrollback must hold once loaded.
    pub(super) fn newest_lines(&self) -> VecDeque<(usize, usize)> {
        let window = self.len.saturating_sub(SCROLLBACK_PSRAM_CAP);
        let mut lines = VecDeque::new();
        let (mut start, mut last) = (0, 0);
        // Lines at the end without text do not count.
        let (mut newest_text, mut skipped) = (0, 0);
        let mut end_line = |start: usize, end: usize, last: u8| {
            if start < window {
                return;
            }
            let len = end - start - usize::from(end > start && last == b'\r');
            lines.push_back((start, len));
            if len > 0 {
                newest_text = skipped + lines.len();
            }
            // Enough for the empty lines that these tests have at the end.
            if lines.len() > SCROLLBACK_MAX_LINES + 8 {
                lines.pop_front();
                skipped += 1;
            }
        };
        for offset in (0..self.len).step_by(4096) {
            for (i, byte) in self.read(offset, 4096).into_iter().enumerate() {
                if byte == b'\n' {
                    end_line(start, offset + i, last);
                    start = offset + i + 1;
                }
                last = byte;
            }
        }
        end_line(start, self.len, last);
        lines.truncate(newest_text - skipped);
        lines.split_off(lines.len().saturating_sub(SCROLLBACK_MAX_LINES))
    }
}

impl Write for Blob {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let at = Self::BASE + self.len;
        self.len += text.len();
        self.psram.write(at, text.as_bytes()).then_some(()).ok_or(core::fmt::Error)
    }
}

pub(super) fn blob<T: core::fmt::Display>(
    board: &Board,
    parts: impl IntoIterator<Item = T>,
) -> Blob {
    let mut blob = Blob { psram: board.psram(PICOCALC_PSRAM_BYTES), len: 0 };
    let mut buf = String::new();
    for part in parts {
        write!(buf, "{part}").unwrap();
        if buf.len() >= 4096 {
            blob.write_str(&buf).unwrap();
            buf.clear();
        }
    }
    blob.write_str(&buf).unwrap();
    blob
}

/// Serves `blob` like Rex server: reads end on a character boundary, but each stray
/// continuation byte at the start of a read is replaced with U+FFFD.
#[expect(clippy::struct_excessive_bools, reason = "each is something else that may go wrong")]
pub(super) struct BlobHal {
    pub(super) blob: Blob,
    pub(super) psram: BoardPsram,
    pub(super) display: TestDisplay,
    pub(super) output: VecDeque<Vec<u8>>,
    /// Report `DataPoll::Lost` until the stream is opened, which then sends this.
    pub(super) snapshot_after_loss: Option<Vec<u8>>,
    /// `(requested offset, starts on a character boundary)` per `blob_read`.
    pub(super) reads: Vec<(usize, bool)>,
    pub(super) keys: VecDeque<Key>,
    pub(super) idles: usize,
    /// Not on the stack, as it is not there on the board.
    pub(super) saved: Box<PicoConfig>,
    /// How often it went to the card.
    pub(super) saves: usize,
    /// Names and files.
    pub(super) themes: Vec<(&'static str, &'static str)>,
    /// The same for the words that were chosen.
    pub(super) word_saves: usize,
    pub(super) herdr: FakeHerdr,
    pub(super) servers: Vec<HalServerInfo>,
    pub(super) rex: FakeRex,
    pub(super) news: VecDeque<RexNotification>,
    pub(super) statuses: VecDeque<StatusChange>,
    pub(super) sizes: VecDeque<SizeChange>,
    pub(super) chimes: usize,
    pub(super) standby: bool,
    pub(super) network_lost: bool,
    /// What the pane got on Rex.
    pub(super) typed: String,
    pub(super) beeps: usize,
    /// The next chunk of output is lost.
    pub(super) loses_output: bool,
    /// The program has ended.
    pub(super) ended: bool,
    /// No request is answered.
    pub(super) unreachable: bool,
    /// The same, and it takes the app [`ANSWER_US`] to find out, unless it gives up before that.
    pub(super) hangs: bool,
    give_up: Option<GiveUp>,
    gave_up: bool,
    /// What the user did that with.
    way_out: Option<Key>,
    /// How often the app has to ask for the answer to a post, and how often it still has to.
    pub(super) answers_late: usize,
    posted: Option<(usize, Result<Range<usize>, ()>)>,
    /// What the app stopped for.
    pub(super) wanted: Option<DictFile>,
}

/// Id of a Rex server.
pub(super) const REX: ServerId = ServerId::new(ServerKind::Rex, "10.0.0.6|me|");

/// Has the session `s`, with a pane in each tab, and the empty ones in `others`. Splits are in
/// the tab of the block that they name.
#[derive(Default)]
pub(super) struct FakeRex {
    pub(super) tabs: Vec<String>,
    pub(super) splits: Vec<(String, &'static str)>,
    pub(super) others: Vec<&'static str>,
    /// The panes that Claude runs in, what it says there, and how often it was asked.
    pub(super) agents: Vec<(&'static str, &'static str)>,
    pub(super) asked: usize,
    /// Sessions that were closed.
    pub(super) closed: Vec<String>,
    /// What a stream starts with, and how many were opened.
    pub(super) snapshot: Vec<u8>,
    pub(super) opened: usize,
    /// The sizes that were set after taking the pane over.
    pub(super) sizes: Vec<(u64, u64)>,
    pub(super) owned: bool,
    /// The background colors that panes got.
    pub(super) backgrounds: Vec<String>,
    /// Whether the program has the whole screen.
    pub(super) on_alternate: bool,
}

impl FakeRex {
    fn view(&self) -> Value {
        let windows = self.tabs.iter().map(|tab| {
            let creator = crate::protocol::TERMINAL_CREATOR;
            let splits = self.splits.iter().filter(|(of, _)| of == tab).map(|(_, block)| *block);
            let blocks: Vec<Value> = core::iter::once(tab.as_str())
                .chain(splits)
                .map(|id| serde_json::json!({"block_id": id, "title": id, "creator_name": creator}))
                .collect();
            let layer = serde_json::json!({"kind": "tiled", "blocks": blocks});
            serde_json::json!({"window_id": format!("w-{tab}"), "label": tab, "layers": [layer]})
        });
        let windows: Vec<Value> = windows.collect();
        serde_json::json!({"view": {"session_id": "s", "label": "work", "windows": windows}})
    }
}

/// Id of a herdr-core server.
pub(super) const HERDR: ServerId = ServerId::new(ServerKind::HerdrCore, "10.0.0.5|me|");

/// Line `i` of what the program on a herdr-core server wrote.
pub(super) fn herdr_line(i: usize) -> String {
    format!("\x1b[38;5;{}mline {i}\x1b[0m", i % 256)
}

/// Bytes that herdr-core sends at a time.
const CHUNK: usize = 1000;

#[derive(Default)]
pub(super) struct FakeHerdr {
    pub(super) terminals: &'static str,
    /// The spaces of the Herdr app on each machine.
    pub(super) documents: Vec<(&'static str, &'static str)>,
    /// Terminals that were started, and the addresses of those that were killed.
    pub(super) started: Vec<Value>,
    pub(super) killed: Vec<String>,
    /// Parameters of the streams opened.
    pub(super) attached: Vec<Value>,
    /// The size that the pane has between two of them.
    pub(super) unattached: Option<SizeChange>,
    pub(super) input: Vec<u8>,
    /// Lines of the history and the screen together. The first paint of a stream has them,
    /// unless there are none.
    pub(super) lines: usize,
}

impl FakeHerdr {
    /// What herdr-core sends first, in chunks. All of it in one piece is too long for the heap.
    pub(super) fn paint(&self, history: usize) -> VecDeque<Vec<u8>> {
        let screen = self.lines.saturating_sub(ROWS);
        let first = screen.saturating_sub(history);
        let mut chunks = VecDeque::new();
        let mut paint = String::from("\x18\x1b[!p\x1b[H\x1b[2J");
        for i in first..self.lines {
            if i == screen && first < screen {
                paint += "\x1b[0m\r";
                paint += &"\n".repeat(ROWS + 1);
                paint += "\x1b[H\x1b[2J";
            } else if i > first {
                paint += "\r\n";
            }
            paint += &herdr_line(i);
            while paint.len() >= CHUNK {
                chunks.push_back(paint.drain(..CHUNK).collect::<String>().into_bytes());
            }
        }
        paint += "\x1b[39;9H\x1b[?9001l";
        chunks.extend(paint.as_bytes().chunks(CHUNK).map(<[u8]>::to_vec));
        chunks
    }

    #[inline(never)]
    fn answer(&mut self, method: &str, params: &Value) -> Result<Value, ()> {
        let terminal = params["terminal"].as_str().unwrap_or("");
        Ok(match method {
            "terminal.list" => {
                let mut list: Value = serde_json::from_str(self.terminals).unwrap();
                let terminals = list["terminals"].as_array_mut().unwrap();
                terminals.extend(self.started.iter().map(|started| {
                    let cwd = started["cwd"].as_str().unwrap_or("/home/me");
                    serde_json::json!({"address": started["address"], "cwd": cwd, "labels": started["labels"]})
                }));
                terminals
                    .retain(|t| !self.killed.iter().any(|killed| t["address"] == killed.as_str()));
                list
            }
            "doc.get" => {
                assert_eq!(params["name"], "herdr-app");
                let machine = params["on"].as_str().unwrap_or("");
                let (_, document) =
                    self.documents.iter().find(|(on, _)| *on == machine).ok_or(())?;
                let document: Value = serde_json::from_str(document).unwrap();
                serde_json::json!({"value": document, "version": 3})
            }
            "terminal.get" => {
                serde_json::json!({"address": terminal, "cwd": format!("/of/{terminal}")})
            }
            "terminal.run" if params["cwd"] == "/of/gone" => return Err(()),
            "terminal.run" => {
                let id = format!("t{}", 90 + self.started.len());
                let on = params["on"].as_str().map_or(String::new(), |on| format!("{on}/"));
                let mut terminal = params.clone();
                terminal["address"] = format!("{on}{id}").into();
                self.started.push(terminal.clone());
                terminal
            }
            "terminal.label" => {
                let started = self.started.iter_mut().find(|t| t["address"] == terminal).unwrap();
                for (key, value) in params["labels"].as_object().unwrap() {
                    started["labels"][key] = value.clone();
                }
                started.clone()
            }
            "terminal.kill" => {
                self.killed.push(String::from(terminal));
                serde_json::json!({"address": terminal, "state": "finished"})
            }
            _ => panic!("{method}"),
        })
    }
}

/// How long the app waits for a server.
pub(super) const ANSWER_US: u64 = 14_000_000;

impl BlobHal {
    /// Whether a server answers, after the time that it takes to find out.
    fn is_answered(&mut self) -> bool {
        if self.hangs && !self.gave_up {
            let at = match self.give_up {
                Some(GiveUp::OnKey(is_it)) => self.keys.iter().position(|&key| is_it(key)),
                _ => None,
            };
            self.way_out = at.and_then(|at| self.keys.drain(..=at).next_back());
            let (gives_up, us) = match self.give_up {
                Some(GiveUp::AfterUs(us)) => (true, us),
                _ if at.is_some() => (true, 0),
                _ => (false, ANSWER_US),
            };
            self.gave_up = gives_up;
            self.display.clock_us += us;
        }
        !self.unreachable && !self.hangs && !self.gave_up
    }

    fn read(&self, offset: usize, max_bytes: usize) -> (String, bool) {
        let mut end = (offset + max_bytes).min(self.blob.len);
        while !self.blob.is_char_boundary(end) {
            end -= 1;
        }
        let data = self.blob.read(offset, end - offset);
        (String::from_utf8_lossy(&data).into_owned(), end == self.blob.len)
    }

    /// What Rex has as the payload of its response.
    #[inline(never)]
    fn answer(&mut self, method: &str, payload: &Value) -> Result<Value, ()> {
        let max_bytes = payload["args"]["max_bytes"].as_u64().map_or(0, to_usize);
        match method {
            "com.superlogical.terminal.modes" => {
                let screen = if self.rex.on_alternate { "alternate" } else { "primary" };
                Ok(serde_json::json!({"screen": screen}))
            }
            "com.superlogical.terminal.format" => {
                let (content, _) = self.read(0, max_bytes);
                let total = self.blob.len;
                Ok(serde_json::json!({"id": 1, "content": content, "total": total}))
            }
            "com.superlogical.terminal.blob_read" => {
                let offset = to_usize(payload["args"]["offset"].as_u64().unwrap());
                self.reads.push((offset, self.blob.is_char_boundary(offset)));
                let (data, eof) = self.read(offset, max_bytes);
                Ok(serde_json::json!({"data": data, "eof": eof}))
            }
            "com.superlogical.terminal.write" => {
                self.typed.push_str(payload["args"]["data"].as_str().unwrap());
                Ok(Value::Null)
            }
            "com.superlogical.terminal.process" => {
                let agent = self.rex.agents.iter().find(|(block, _)| payload["block_id"] == *block);
                let name = if agent.is_some() { "claude" } else { "zsh" };
                Ok(serde_json::json!({"foreground": {"pid": 1, "name": name}}))
            }
            "com.superlogical.terminal.program_status" => {
                self.rex.asked += 1;
                let agent = self.rex.agents.iter().find(|(block, _)| payload["block_id"] == *block);
                let Some((_, state)) = agent else {
                    return Ok(serde_json::json!({"records": []}));
                };
                Ok(
                    serde_json::json!({"records": [{"id": "sub", "state": "done"}, {"state": state}]}),
                )
            }
            "session.own_block" => {
                self.rex.owned = payload["mode"] == "take";
                Ok(Value::Null)
            }
            "com.superlogical.terminal.resize" => {
                assert!(core::mem::take(&mut self.rex.owned));
                let number = |name| payload["args"][name].as_u64().unwrap();
                self.rex.sizes.push((number("columns"), number("rows")));
                Ok(Value::Null)
            }
            "com.superlogical.terminal.set_theme" => {
                let background = payload["args"]["background"].as_str().unwrap();
                self.rex.backgrounds.push(String::from(background));
                Ok(Value::Null)
            }
            "session.bootstrap" => Ok(Value::Null),
            "session.list" => {
                let ids = core::iter::once("s").chain(self.rex.others.iter().copied());
                let open = ids.filter(|id| !self.rex.closed.iter().any(|closed| closed == id));
                let sessions: Vec<Value> =
                    open.map(|id| serde_json::json!({"session_id": id, "label": id})).collect();
                Ok(serde_json::json!({"sessions": sessions}))
            }
            "session.attach" if payload["session_id"] == "s" => Ok(self.rex.view()),
            "session.attach" => {
                let id = &payload["session_id"];
                Ok(serde_json::json!({"view": {"session_id": id, "label": id, "windows": []}}))
            }
            "session.destroy" => {
                self.rex.closed.push(String::from(payload["session_id"].as_str().unwrap()));
                Ok(Value::Null)
            }
            "session.new_split" => {
                assert_eq!(
                    (&payload["session_id"], &payload["side"]),
                    (&"s".into(), &"after".into())
                );
                self.rex
                    .splits
                    .push((String::from(payload["anchor_id"].as_str().unwrap()), "split"));
                Ok(serde_json::json!({"block_ids": ["split"]}))
            }
            "session.new_window" if payload["session_id"] != "s" => Err(()),
            "session.new_window" => {
                self.rex.tabs.push(String::from("new"));
                Ok(serde_json::json!({"window_id": "w-new"}))
            }
            "block.close" => {
                self.rex.tabs.retain(|tab| payload["block_id"] != tab.as_str());
                self.rex.splits.retain(|(_, block)| payload["block_id"] != *block);
                Ok(Value::Null)
            }
            "data.connect" => Ok(serde_json::json!({"ticket": "t", "expires_in_ms": 1000})),
            _ => Err(()),
        }
    }
}

#[expect(clippy::unused_async_trait_impl, reason = "the trait is async for those that do wait")]
impl InputPath for BlobHal {
    /// The answer comes as soon as `answers_late` lets it.
    async fn post(
        &mut self,
        server_id: ServerId,
        method: &'static str,
        params: &dyn Display,
    ) -> Result<(), ()> {
        if self.hangs && self.posted.is_some() {
            // There is none to the last one.
            self.is_answered();
            self.posted = None;
            return Err(());
        }
        assert!(self.posted.as_ref().is_none_or(|(left, _)| *left == 0), "one at a time");
        if self.unreachable {
            return Err(());
        }
        let answer = if self.hangs { Err(()) } else { self.rpc(server_id, method, params).await };
        let late = if self.hangs { usize::MAX } else { self.answers_late };
        self.posted = Some((late, answer));
        Ok(())
    }
    fn posted(&mut self) -> Option<Result<Range<usize>, ()>> {
        if let Some((left @ 1.., _)) = &mut self.posted {
            *left -= 1;
            return None;
        }
        Some(self.posted.take().map_or(Ok(0..0), |(_, answer)| answer))
    }
    async fn write_data_stream(&mut self, input: &[u8]) -> Result<(), ()> {
        if !self.is_answered() {
            return Err(());
        }
        self.herdr.input.extend_from_slice(input);
        Ok(())
    }
    fn take_key(&mut self, wanted: impl FnOnce(Key) -> bool) -> Option<Key> {
        self.keys.front().copied().filter(|&key| wanted(key))?;
        self.keys.pop_front()
    }
}

#[expect(clippy::unused_async_trait_impl, reason = "the trait is async for those that do wait")]
impl PlatformHal for BlobHal {
    fn has_card(&self) -> bool {
        true
    }

    fn download_dictionary(&mut self, file: DictFile) {
        self.wanted = Some(file);
    }

    type Display = TestDisplay;
    type Psram = BoardPsram;

    fn display_mut(&mut self) -> &mut TestDisplay {
        &mut self.display
    }
    fn psram_mut(&mut self) -> &mut BoardPsram {
        &mut self.psram
    }
    fn servers(&self) -> impl Iterator<Item = HalServerInfo> {
        self.servers.iter().cloned()
    }
    fn is_network_lost(&mut self) -> bool {
        self.network_lost
    }
    fn next_notification(&mut self) -> Option<RexNotification> {
        self.news.pop_front()
    }
    fn next_status(&mut self) -> Option<StatusChange> {
        self.statuses.pop_front()
    }
    fn notify_sound(&mut self) {
        self.chimes += 1;
    }
    fn beep(&mut self) {
        self.beeps += 1;
    }
    fn is_standby(&self) -> bool {
        self.standby
    }
    fn now_us(&self) -> u64 {
        self.display.clock_us
    }
    fn config(&self) -> &PicoConfig {
        &self.saved
    }
    fn config_mut(&mut self) -> &mut PicoConfig {
        &mut self.saved
    }
    fn card_themes(&mut self) -> CardThemes {
        let mut themes = CardThemes::default();
        self.themes.iter().for_each(|(name, _)| themes.add(name));
        themes
    }
    fn card_theme(&mut self, name: &str) -> Option<Colors> {
        let (_, mut file) = *self.themes.iter().find(|(other, _)| *other == name)?;
        Colors::read(|out| {
            let (now, later) = file.as_bytes().split_at(file.len().min(out.len()));
            out[..now.len()].copy_from_slice(now);
            file = core::str::from_utf8(later).unwrap();
            now.len()
        })
    }
    fn save_config(&mut self) -> bool {
        self.saves += 1;
        true
    }
    async fn show<R: Send>(
        &mut self,
        draw: impl FnOnce(&mut TestDisplay, &PicoConfig, &TailscaleView) -> R + Send,
    ) -> R {
        draw(&mut self.display, &self.saved, &TailscaleView::EMPTY)
    }
    async fn poll_key(&mut self) -> Option<Key> {
        self.keys.pop_front()
    }
    async fn idle(&mut self) {
        self.idles += 1;
    }
    async fn rpc(
        &mut self,
        server_id: ServerId,
        method: &'static str,
        params: &dyn Display,
    ) -> Result<Range<usize>, ()> {
        if !self.is_answered() {
            return Err(());
        }
        let params = serde_json::from_str(&params.to_string()).unwrap();
        let message = if server_id.kind() == ServerKind::HerdrCore {
            serde_json::json!({"id": 1, "result": self.herdr.answer(method, &params)?})
        } else {
            serde_json::json!({"type": "response", "id": "1", "payload": self.answer(method, &params)?})
        };
        let message = message.to_string();
        let start = MESSAGES_PSRAM_AREA.start;
        assert!(message.len() <= MAX_MESSAGE);
        assert!(self.psram.write(start, message.as_bytes()));
        let range = start..start + message.len();
        Ok(range)
    }
    async fn answered(&mut self) -> Result<Range<usize>, ()> {
        self.posted.take().map_or(Ok(0..0), |(_, answer)| answer)
    }
    fn drop_post(&mut self) {
        self.posted = None;
    }
    async fn tell(&mut self, server_id: ServerId, method: &'static str, params: &dyn Display) {
        if !self.hangs {
            let _ = self.rpc(server_id, method, params).await;
        }
    }
    fn give_up(&mut self, when: Option<GiveUp>) -> Option<Key> {
        self.give_up = when;
        self.gave_up = false;
        self.way_out.take()
    }
    async fn draw_while(
        &mut self,
        mut draw: impl FnMut(&mut TestDisplay, bool) + Send,
        frame: &mut impl LiveFrame<BoardPsram>,
    ) {
        let start = self.display.clock_us;
        loop {
            let is_more = frame.prepare();
            draw(&mut self.display, false);
            if !is_more {
                break;
            }
        }
        frame.send_keys(self, start).await;
        // As above, a chunk arrives per millisecond.
        for now in (start..self.display.clock_us).step_by(1000) {
            if !frame.takes_output() {
                break;
            }
            let Some(mut output) = self.output.pop_front() else {
                break;
            };
            if let Some(end) = frame_end(&output)
                && end < output.len()
            {
                self.output.push_front(output.split_off(end));
            }
            frame.take(&mut self.psram, &output, now);
        }
    }
    fn next_size(&mut self) -> Option<SizeChange> {
        self.sizes.pop_front()
    }
    async fn poll_control_events(&mut self) -> heapless::Vec<ServerId, MAX_SERVERS> {
        heapless::Vec::new()
    }
    async fn open_data_stream(
        &mut self,
        server_id: ServerId,
        request: &dyn Display,
    ) -> Result<(), ()> {
        if !self.is_answered() {
            return Err(());
        }
        if server_id == HERDR {
            let request: Value = serde_json::from_str(&request.to_string()).unwrap();
            self.output.clear();
            if self.herdr.lines > 0 {
                self.output = self.herdr.paint(to_usize(request["history"].as_u64().unwrap()));
            }
            self.herdr.attached.push(request);
            self.sizes.extend(self.herdr.unattached);
            return Ok(());
        }
        if server_id == REX {
            self.rex.opened += 1;
            self.output = [self.rex.snapshot.clone()].into();
            self.output.retain(|snapshot| !snapshot.is_empty());
            return Ok(());
        }
        self.output = [self.snapshot_after_loss.take().ok_or(())?].into();
        Ok(())
    }
    async fn close_data_stream(&mut self) {}
    /// A chunk arrives per millisecond, so only one is there at a time.
    async fn poll_data_chunk(&mut self, wait: bool, out: &mut [u8]) -> Result<DataPoll, ()> {
        if !wait {
            return Ok(DataPoll::None);
        }
        self.display.clock_us += if self.output.is_empty() { 3000 } else { 1000 };
        if self.snapshot_after_loss.is_some() || core::mem::take(&mut self.loses_output) {
            return Ok(DataPoll::Lost);
        }
        if self.ended {
            return Ok(DataPoll::Closed);
        }
        let Some(mut chunk) = self.output.pop_front() else {
            return Ok(DataPoll::None);
        };
        let len = frame_end(&chunk).unwrap_or(chunk.len()).min(out.len());
        out[..len].copy_from_slice(&chunk[..len]);
        if len < chunk.len() {
            chunk.drain(..len);
            self.output.push_front(chunk);
        }
        Ok(DataPoll::Chunk(len))
    }
    fn save_userdb(&mut self, _userdb: &UserDb) -> bool {
        self.word_saves += 1;
        true
    }
}

pub(super) fn test_hal(blob: Blob) -> BlobHal {
    BlobHal {
        psram: blob.psram.clone(),
        blob,
        display: TestDisplay {
            clock_us: 0,
            strips: 0,
            pixels: alloc::vec![0; crate::renderer::SCREEN_H],
        },
        output: VecDeque::new(),
        snapshot_after_loss: None,
        reads: Vec::new(),
        keys: VecDeque::new(),
        idles: 0,
        saved: Box::default(),
        saves: 0,
        themes: Vec::new(),
        word_saves: 0,
        herdr: FakeHerdr::default(),
        servers: Vec::new(),
        rex: FakeRex::default(),
        news: VecDeque::new(),
        statuses: VecDeque::new(),
        sizes: VecDeque::new(),
        chimes: 0,
        standby: false,
        network_lost: false,
        typed: String::new(),
        beeps: 0,
        loses_output: false,
        ended: false,
        unreachable: false,
        hangs: false,
        give_up: None,
        gave_up: false,
        way_out: None,
        answers_late: 0,
        posted: None,
        wanted: None,
    }
}
