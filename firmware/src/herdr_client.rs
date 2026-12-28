//! Serves a slot of the server pool from herdr-core: `hc connect` over one SSH channel, which
//! carries calls, events and terminal streams at once (see `pico_term_core::herdr`).

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

use embassy_futures::select::{Either4, select, select4};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_io_async::{Read, Write};
use serde_json::Value;

use pico_term_core::app::DataPoll;
use pico_term_core::herdr::{
    CLOSE, CREDIT, DATA, FrameDecoder, HELLO, Incoming, MAX_MESSAGE, Refresh, ResponseHead,
    encode_frame, encode_request, hello_accepted, parse_event,
};
use pico_term_core::i18n::Text;
use pico_term_core::protocol::{RexNotification, ServerConnState};
use pico_term_core::text;
use pico_term_vt::num::to_u32;

use crate::server_pool::{
    LIVE_CREDIT_STEP, RpcReply, ServerPool, ServerSlot, WorkerCmd, flush_pending_data,
    pending_data_can_move,
};
use crate::ssh::SshFailReason;

const READ_BUF: usize = 2048;
const CALL_TIMEOUT: Duration = Duration::from_secs(12);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Reading stops while the app has yet to take this much terminal output. It always does soon:
/// during a call, whose response may be behind that output, the app moves it to PSRAM.
const MAX_PENDING_DATA: usize = 8 * 1024;
/// Small pieces of output are put together up to this size.
const CHUNK: usize = 2048;

/// Pause between two lists of the terminals when only their titles change.
const REFRESH_PAUSE: Duration = Duration::from_secs(2);

type Res<T> = Result<T, SshFailReason>;

fn fail<T>(reason: Text) -> Res<T> {
    Err(SshFailReason::Detail(reason.into()))
}

/// What to do with the response to a call.
enum Call {
    Subscribe,
    Rpc,
    OpenData { terminal: String, size: (u16, u16) },
}

struct Live {
    channel: u32,
    terminal: String,
    /// The columns and rows we asked for.
    size: (u16, u16),
    /// Another client gave the terminal its own size, so its output does not fit our screen.
    foreign_size: bool,
}

#[derive(Default)]
struct Events {
    channel: Option<u32>,
    line: Vec<u8>,
    line_too_long: bool,
    consumed: u32,
    refreshed: Option<Instant>,
    refresh_at: Option<Instant>,
    last_notification: Option<RexNotification>,
}

struct Connection<'a, C> {
    pool: &'a ServerPool,
    slot: &'a ServerSlot,
    io: C,
    last_id: u32,
    call: Option<(u32, Instant, Call)>,
    live: Option<Live>,
    events: Events,
    pending_data: VecDeque<DataPoll>,
}

/// Runs a connected slot. Returns `Ok(Some(cmd))` if interrupted by a newer `Connect` command,
/// `Ok(None)` on explicit `Disconnect`, or `Err(reason)` if the transport dropped.
pub async fn serve_herdr_slot<C: Read + Write>(
    pool: &ServerPool,
    slot: &ServerSlot,
    mut io: C,
) -> Res<Option<WorkerCmd>> {
    let mut buf = Vec::new();
    if buf.try_reserve_exact(READ_BUF).is_err() {
        return fail(text::HC_NO_MEMORY);
    }
    buf.resize(READ_BUF, 0);
    let Ok(rest) = with_timeout(CALL_TIMEOUT, say_hello(&mut io, &mut buf)).await else {
        return fail(text::HC_NO_ANSWER);
    };
    let rest = rest?;

    let mut conn = Connection {
        pool,
        slot,
        io,
        last_id: 0,
        call: None,
        live: None,
        events: Events::default(),
        pending_data: VecDeque::new(),
    };
    conn.start_call(Call::Subscribe, "events.subscribe", "{}").await?;
    let mut decoder = FrameDecoder::default();
    conn.receive(&mut decoder, &rest).await?;
    drop(rest);

    loop {
        flush_pending_data(slot, &mut conn.pending_data);
        conn.send_live_credit().await?;
        let room = conn.has_room();
        let wake_at = conn.wake_at();
        let Connection { io, live, pending_data, .. } = &mut conn;
        let read = async {
            if !room {
                core::future::pending::<()>().await;
            }
            io.read(&mut buf).await
        };
        let app_took_something = select(pending_data_can_move(slot, pending_data), async {
            if live.is_none() {
                core::future::pending::<()>().await;
            }
            pool.live_credit.wait().await;
        });
        match select4(slot.cmd_ch.receive(), read, app_took_something, Timer::at(wake_at)).await {
            Either4::First(cmd @ WorkerCmd::Connect { .. }) => return Ok(Some(cmd)),
            Either4::First(WorkerCmd::Disconnect) => return Ok(None),
            Either4::First(cmd) => conn.command(cmd).await?,
            Either4::Second(Ok(n)) if n > 0 => conn.receive(&mut decoder, &buf[..n]).await?,
            Either4::Second(_) => return fail(text::HC_DROPPED),
            Either4::Third(_) => {}
            Either4::Fourth(()) => conn.on_time()?,
        }
    }
}

/// Switches the connection to frames. Returns the first bytes of those.
async fn say_hello<C: Read + Write>(io: &mut C, buf: &mut [u8]) -> Res<Vec<u8>> {
    let mut received = Vec::new();
    if io.write_all(HELLO.as_bytes()).await.is_err() || io.flush().await.is_err() {
        return fail(text::HC_DROPPED);
    }
    loop {
        while let Some(end) = received.iter().position(|&byte| byte == b'\n') {
            let rest = received.split_off(end + 1);
            match hello_accepted(&received) {
                Some(true) => return Ok(rest),
                Some(false) => return fail(text::HC_VERSION),
                None => received = rest,
            }
        }
        match io.read(buf).await {
            Ok(n) if n > 0 && received.len() <= MAX_MESSAGE => {
                received.extend_from_slice(&buf[..n]);
            }
            _ => return fail(text::HC_FAILED),
        }
    }
}

impl<C: Read + Write> Connection<'_, C> {
    async fn send(&mut self, bytes: &[u8]) -> Res<()> {
        let write = async {
            self.io.write_all(bytes).await.map_err(|_| ())?;
            self.io.flush().await.map_err(|_| ())
        };
        match with_timeout(WRITE_TIMEOUT, write).await {
            Ok(Ok(())) => Ok(()),
            _ => fail(text::HC_DROPPED),
        }
    }

    async fn send_credit(&mut self, channel: u32, consumed: u32) -> Res<()> {
        self.send(&encode_frame(channel, CREDIT, &consumed.to_le_bytes())).await
    }

    /// Calls are made one at a time, so this gives up on the one before.
    async fn start_call(&mut self, call: Call, method: &str, params: &str) -> Res<()> {
        self.last_id += 1;
        self.call = Some((self.last_id, Instant::now() + CALL_TIMEOUT, call));
        self.send(&encode_request(self.last_id, method, params)).await
    }

    async fn command(&mut self, cmd: WorkerCmd) -> Res<()> {
        match cmd {
            WorkerCmd::Rpc { method, payload } => {
                self.start_call(Call::Rpc, &method, &alloc::format!("{payload}")).await
            }
            WorkerCmd::OpenData { request } => {
                self.close_live().await?;
                let params: Value = serde_json::from_str(&request).unwrap_or_default();
                let terminal = String::from(params["terminal"].as_str().unwrap_or(""));
                let number =
                    |name| params[name].as_u64().and_then(|n| n.try_into().ok()).unwrap_or(0);
                let size = (number("cols"), number("rows"));
                self.start_call(Call::OpenData { terminal, size }, "terminal.attach", &request)
                    .await
            }
            WorkerCmd::Write(input) => match &self.live {
                Some(live) => {
                    let frame = encode_frame(live.channel, DATA, &input);
                    self.send(&frame).await
                }
                None => Ok(()),
            },
            WorkerCmd::CloseData => {
                self.close_live().await?;
                self.slot.close_data_done.signal(());
                Ok(())
            }
            WorkerCmd::Connect { .. } | WorkerCmd::Disconnect => Ok(()),
        }
    }

    async fn close_live(&mut self) -> Res<()> {
        self.pending_data.clear();
        self.slot.drain_data_channel();
        self.slot.data_lost.set(false);
        self.slot.status.borrow_mut().data_open = false;
        self.pool.live_consumed.set(0);
        match self.live.take() {
            Some(live) => self.send(&encode_frame(live.channel, CLOSE, &[])).await,
            None => Ok(()),
        }
    }

    async fn receive(&mut self, decoder: &mut FrameDecoder, mut input: &[u8]) -> Res<()> {
        while let Some(incoming) = decoder.next(&mut input) {
            match incoming {
                Incoming::Message(message) => self.on_message(message).await?,
                Incoming::TooLong => self.fail_call()?,
                Incoming::Stream { channel, bytes } => self.on_stream(channel, bytes).await?,
                Incoming::Close { channel } => self.on_close(channel)?,
            }
        }
        Ok(())
    }

    async fn on_message(&mut self, message: Vec<u8>) -> Res<()> {
        let head = ResponseHead::parse(&message);
        let Some((_, _, call)) = self.call.take_if(|(id, ..)| head.id == Some(*id)) else {
            // Nobody waits for this stream any more.
            return match head.channel() {
                Some(channel) => self.send(&encode_frame(channel, CLOSE, &[])).await,
                None => Ok(()),
            };
        };
        match call {
            Call::Rpc if head.is_ok() => {
                self.slot.rpc_resp.signal(Ok(RpcReply::Json(message)));
                return Ok(());
            }
            Call::Subscribe if head.channel().is_some() => {
                self.events.channel = head.channel();
                // Not before: the app makes calls at once, and the first would take the place of this.
                let mut st = self.slot.status.borrow_mut();
                st.conn_state = ServerConnState::Connected;
                st.last_error = None;
                st.has_event = true;
                st.data_open = false;
            }
            Call::OpenData { terminal, size } if head.channel().is_some() => {
                self.live = head.channel().map(|channel| Live {
                    channel,
                    terminal,
                    size,
                    foreign_size: false,
                });
                self.slot.status.borrow_mut().data_open = true;
                self.slot.open_data_resp.signal(Ok(()));
            }
            call => {
                self.call = Some((0, Instant::now(), call));
                return self.fail_call();
            }
        }
        Ok(())
    }

    fn fail_call(&mut self) -> Res<()> {
        match self.call.take() {
            Some((.., Call::Subscribe)) => return fail(text::HC_NO_EVENTS),
            Some((.., Call::OpenData { .. })) => self.slot.open_data_resp.signal(Err(())),
            Some((.., Call::Rpc)) => self.slot.rpc_resp.signal(Err(())),
            None => {}
        }
        Ok(())
    }

    async fn on_stream(&mut self, channel: u32, bytes: &[u8]) -> Res<()> {
        if self.live.as_ref().is_some_and(|live| live.channel == channel) {
            match self.pending_data.back_mut() {
                Some(DataPoll::Chunk(last)) if last.len() + bytes.len() <= CHUNK => {
                    last.extend_from_slice(bytes);
                }
                _ => self.pending_data.push_back(DataPoll::Chunk(bytes.to_vec())),
            }
        } else if self.events.channel == Some(channel) {
            for part in bytes.split_inclusive(|&byte| byte == b'\n') {
                if self.events.line.len() + part.len() <= MAX_MESSAGE {
                    self.events.line.extend_from_slice(part);
                } else {
                    self.events.line_too_long = true;
                }
                if part.ends_with(b"\n") {
                    self.on_event();
                }
            }
            self.events.consumed += to_u32(bytes.len());
            if self.events.consumed >= LIVE_CREDIT_STEP {
                let consumed = core::mem::take(&mut self.events.consumed);
                return self.send_credit(channel, consumed).await;
            }
        }
        Ok(())
    }

    fn on_close(&mut self, channel: u32) -> Res<()> {
        if self.live.take_if(|live| live.channel == channel).is_some() {
            self.pending_data.push_back(DataPoll::Closed);
            self.slot.status.borrow_mut().data_open = false;
        } else if self.events.channel == Some(channel) {
            return fail(text::HC_NO_EVENTS);
        }
        Ok(())
    }

    fn on_event(&mut self) {
        let line = core::mem::take(&mut self.events.line);
        if core::mem::take(&mut self.events.line_too_long) {
            self.refresh();
            return;
        }
        let event = parse_event(&self.slot.status.borrow().server_id, &line);
        match event.refresh {
            Refresh::No => {}
            Refresh::Now => self.refresh(),
            Refresh::Soon => {
                let next = self.events.refreshed.map(|last| last + REFRESH_PAUSE);
                self.events.refresh_at = Some(next.unwrap_or(Instant::MIN));
            }
        }
        if let Some((terminal, cols, rows)) = event.size
            && let Some(live) = self.live.as_mut().filter(|live| live.terminal == terminal)
        {
            let was_foreign = live.foreign_size;
            live.foreign_size = (cols, rows) != live.size;
            // The output is for our size again, but the screen it goes on from is not.
            if was_foreign && !live.foreign_size {
                self.slot.data_lost.set(true);
            }
        }
        if let Some(status) = event.status {
            self.slot.push_status(status);
        }
        // Programs that report several things at once cause the same event again and again.
        if let Some(notification) = event.notification
            && self.events.last_notification.as_ref() != Some(&notification)
        {
            self.events.last_notification = Some(notification.clone());
            self.slot.push_notification(notification);
        }
    }

    fn refresh(&mut self) {
        self.events.refreshed = Some(Instant::now());
        self.events.refresh_at = None;
        self.slot.status.borrow_mut().has_event = true;
    }

    /// When [`Self::on_time`] has something to do.
    fn wake_at(&self) -> Instant {
        let deadline = self.call.as_ref().map(|call| call.1);
        deadline.into_iter().chain(self.events.refresh_at).min().unwrap_or(Instant::MAX)
    }

    fn on_time(&mut self) -> Res<()> {
        let now = Instant::now();
        if self.events.refresh_at.is_some_and(|at| at <= now) {
            self.refresh();
        }
        if self.call.as_ref().is_some_and(|call| call.1 <= now) {
            self.fail_call()?;
        }
        Ok(())
    }

    fn has_room(&self) -> bool {
        let pending: usize = self
            .pending_data
            .iter()
            .map(|item| match item {
                DataPoll::Chunk(chunk) => chunk.len(),
                _ => 0,
            })
            .sum();
        pending < MAX_PENDING_DATA
    }

    async fn send_live_credit(&mut self) -> Res<()> {
        match &self.live {
            Some(live) if self.pool.live_consumed.get() >= LIVE_CREDIT_STEP => {
                let consumed = self.pool.live_consumed.take();
                self.send_credit(live.channel, consumed).await
            }
            _ => Ok(()),
        }
    }
}
