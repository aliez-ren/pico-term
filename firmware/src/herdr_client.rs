//! Serves a slot of the server pool from herdr-core: `hc connect` over one SSH channel, which
//! carries calls, events and terminal streams at once (see `pico_term_core::herdr`).

use core::ops::Range;

use embassy_futures::select::{Either4, select4};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_io_async::{Read, Write};

use pico_term_core::events::RexNotification;
use pico_term_core::herdr::{
    CLOSE, CREDIT, DATA, FrameDecoder, HELLO, Incoming, REQUEST_END, Refresh, ResponseHead,
    frame_header, hello_accepted, parse_event, request_start,
};
use pico_term_core::i18n::Text;
use pico_term_core::inbox::Inbox;
use pico_term_core::text;
use pico_term_core::tree::ServerConnState;
use pico_term_vt::num::to_u32;

use crate::hw::SharedPsram;
use crate::live::{CREDIT_STEP, Output};
use crate::room::READ;
use crate::server_pool::{ServerPool, ServerSlot, WorkerCmd};
use crate::ssh::SshFailReason;

const CALL_TIMEOUT: Duration = Duration::from_secs(12);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Pause between two lists of the terminals when only their titles change.
const REFRESH_PAUSE: Duration = Duration::from_secs(2);

type Res<T> = Result<T, SshFailReason>;

fn fail<T>(reason: Text) -> Res<T> {
    Err(SshFailReason::Detail(reason.into()))
}

/// What may work the next time.
fn lost<T>(reason: Text) -> Res<T> {
    Err(SshFailReason::Passing(reason.into()))
}

/// What to do with the response to a call.
enum Call {
    Subscribe,
    /// See [`ServerSlot::answer`].
    Rpc(u32),
    /// See [`ServerSlot::answer_open`].
    OpenData(u32),
}

struct Events<'a> {
    channel: Option<u32>,
    lines: &'a mut Inbox<SharedPsram>,
    consumed: u32,
    refreshed: Option<Instant>,
    refresh_at: Option<Instant>,
    last_notification: Option<RexNotification>,
}

struct Connection<'a, C> {
    pool: &'a ServerPool,
    slot: &'a ServerSlot,
    io: C,
    inbox: &'a mut Inbox<SharedPsram>,
    last_id: u32,
    call: Option<(u32, Instant, Call)>,
    /// The channel of the open terminal stream.
    live: Option<u32>,
    events: Events<'a>,
    output: Output<'a>,
}

/// Runs a connected slot. Returns `Ok(Some(cmd))` if interrupted by a newer `Connect` command,
/// `Ok(None)` on explicit `Disconnect`, or `Err(reason)` if the transport dropped.
pub async fn serve_herdr_slot<C: Read + Write>(
    pool: &ServerPool,
    slot_idx: usize,
    mut io: C,
    inbox: &mut Inbox<SharedPsram>,
    lines: &mut Inbox<SharedPsram>,
) -> Res<Option<WorkerCmd>> {
    let slot = &pool.slots[slot_idx];
    let buf = &mut [0; READ];
    let Ok(rest) = with_timeout(CALL_TIMEOUT, say_hello(&mut io, lines, buf)).await else {
        return lost(text::HC_NO_ANSWER);
    };
    let rest = rest?;

    let mut conn = Connection {
        pool,
        slot,
        io,
        inbox,
        last_id: 0,
        call: None,
        live: None,
        events: Events {
            channel: None,
            lines,
            consumed: 0,
            refreshed: None,
            refresh_at: None,
            last_notification: None,
        },
        output: Output { live: &pool.live, slot: slot_idx },
    };
    conn.start_call(Call::Subscribe, "events.subscribe", "{}").await?;
    let mut decoder = FrameDecoder::default();
    conn.receive(&mut decoder, &buf[rest]).await?;

    loop {
        conn.send_live_credit().await?;
        let wake_at = conn.wake_at();
        let Connection { io, live, output, .. } = &mut conn;
        let output = *output;
        let read = async {
            // The app always makes room soon: during a call, whose response may be behind the output, it
            // moves that to PSRAM.
            output.has_room(READ).await;
            io.read(buf).await
        };
        let app_took_something = async {
            if live.is_none() {
                core::future::pending::<()>().await;
            }
            pool.live.credit.wait().await;
        };
        match select4(slot.cmd_ch.receive(), read, app_took_something, Timer::at(wake_at)).await {
            Either4::First(cmd @ WorkerCmd::Connect) => return Ok(Some(cmd)),
            Either4::First(WorkerCmd::Disconnect) => return Ok(None),
            Either4::First(cmd) => conn.command(cmd).await?,
            Either4::Second(Ok(n)) if n > 0 => conn.receive(&mut decoder, &buf[..n]).await?,
            Either4::Second(_) => return lost(text::HC_DROPPED),
            Either4::Third(()) => {}
            Either4::Fourth(()) => conn.on_time()?,
        }
    }
}

/// Switches the connection to frames. Returns where the first bytes of those are in `buf`.
async fn say_hello<C: Read + Write>(
    io: &mut C,
    lines: &mut Inbox<SharedPsram>,
    buf: &mut [u8],
) -> Res<Range<usize>> {
    if io.write_all(HELLO.as_bytes()).await.is_err() || io.flush().await.is_err() {
        return lost(text::HC_DROPPED);
    }
    loop {
        let len = match io.read(buf).await {
            Ok(len) if len > 0 => len,
            _ => return fail(text::HC_FAILED),
        };
        let mut at = 0;
        for part in buf[..len].split_inclusive(|&byte| byte == b'\n') {
            at += part.len();
            lines.push(part);
            // Others are from something else, such as a login script.
            if part.ends_with(b"\n")
                && let Some(line) = lines.finish()
                && let Some(accepted) = hello_accepted(lines.read(line).json())
            {
                return if accepted { Ok(at..len) } else { fail(text::HC_VERSION) };
            }
        }
    }
}

impl<C: Read + Write> Connection<'_, C> {
    /// Sends a frame with all the `parts`.
    async fn send(&mut self, channel: u32, kind: u8, parts: &[&[u8]]) -> Res<()> {
        let header = frame_header(channel, kind, parts.iter().map(|part| part.len()).sum());
        let write = async {
            self.io.write_all(&header).await?;
            for part in parts {
                self.io.write_all(part).await?;
            }
            self.io.flush().await
        };
        match with_timeout(WRITE_TIMEOUT, write).await {
            Ok(Ok(())) => Ok(()),
            _ => lost(text::HC_DROPPED),
        }
    }

    async fn send_credit(&mut self, channel: u32, consumed: u32) -> Res<()> {
        self.send(channel, CREDIT, &[&consumed.to_le_bytes()]).await
    }

    /// Calls are made one at a time, so this gives up on the one before.
    async fn start_call(&mut self, call: Call, method: &str, params: &str) -> Res<()> {
        self.last_id += 1;
        self.call = Some((self.last_id, Instant::now() + CALL_TIMEOUT, call));
        let start = request_start(self.last_id, method);
        let parts = [start.as_bytes(), params.as_bytes(), REQUEST_END.as_bytes()];
        self.send(0, DATA, &parts).await
    }

    async fn command(&mut self, cmd: WorkerCmd) -> Res<()> {
        let pool = self.pool;
        match cmd {
            WorkerCmd::Rpc { call, method } => {
                let Some(params) = pool.request(self.slot, call).await else { return Ok(()) };
                self.start_call(Call::Rpc(call), method, &params).await
            }
            WorkerCmd::OpenData { call } => {
                self.close_live().await?;
                let Some(params) = pool.request(self.slot, call).await else { return Ok(()) };
                self.start_call(Call::OpenData(call), "terminal.attach", &params).await
            }
            WorkerCmd::Write => self.send_input().await,
            WorkerCmd::CloseData => {
                self.close_live().await?;
                self.slot.close_data_done.signal(());
                Ok(())
            }
            WorkerCmd::Connect | WorkerCmd::Disconnect => Ok(()),
        }
    }

    /// Sends all that was typed.
    async fn send_input(&mut self) -> Res<()> {
        let Some(channel) = self.live.filter(|_| self.output.is_open()) else {
            return Ok(());
        };
        let mut buf = [0; 128];
        while let Ok(len) = self.pool.live.input.try_read(&mut buf) {
            self.send(channel, DATA, &[&buf[..len]]).await?;
        }
        Ok(())
    }

    async fn close_live(&mut self) -> Res<()> {
        self.output.close();
        self.slot.status.borrow_mut().data_open = false;
        match self.live.take() {
            Some(channel) => self.send(channel, CLOSE, &[]).await,
            None => Ok(()),
        }
    }

    async fn receive(&mut self, decoder: &mut FrameDecoder, mut input: &[u8]) -> Res<()> {
        while let Some(incoming) = decoder.next(&mut input) {
            match incoming {
                Incoming::Message { bytes, ends } => {
                    self.inbox.push(bytes);
                    if ends {
                        match self.inbox.finish() {
                            Some(message) => self.on_message(message).await?,
                            None => self.fail_call()?,
                        }
                    }
                }
                Incoming::Stream { channel, bytes } => self.on_stream(channel, bytes).await?,
                Incoming::Close { channel } => self.on_close(channel)?,
            }
        }
        Ok(())
    }

    async fn on_message(&mut self, message: Range<usize>) -> Res<()> {
        let head = ResponseHead::parse(self.inbox.read(message.clone()).json());
        let Some((_, _, call)) = self.call.take_if(|(id, ..)| head.id == Some(*id)) else {
            // Nobody waits for this stream any more.
            return match head.channel {
                Some(channel) => self.send(channel, CLOSE, &[]).await,
                None => Ok(()),
            };
        };
        match call {
            Call::Rpc(call) if head.is_ok => {
                self.slot.answer(self.pool, self.inbox, call, Ok(message));
                return Ok(());
            }
            Call::Subscribe if head.channel.is_some() => {
                self.events.channel = head.channel;
                // Not before: the app makes calls at once, and the first would take the place of this.
                self.slot.set_state(ServerConnState::Connected);
            }
            Call::OpenData(call) if head.channel.is_some() => {
                self.live = head.channel;
                if !self.slot.is_asked(call) {
                    return self.close_live().await;
                }
                self.output.open();
                self.slot.answer_open(call, true);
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
            Some((.., Call::OpenData(call))) => self.slot.answer_open(call, false),
            Some((.., Call::Rpc(call))) => {
                self.slot.answer(self.pool, self.inbox, call, Err(()));
            }
            None => {}
        }
        Ok(())
    }

    async fn on_stream(&mut self, channel: u32, bytes: &[u8]) -> Res<()> {
        if self.live == Some(channel) {
            self.output.push(bytes);
        } else if self.events.channel == Some(channel) {
            for part in bytes.split_inclusive(|&byte| byte == b'\n') {
                self.events.lines.push(part);
                if part.ends_with(b"\n") {
                    self.on_event();
                }
            }
            self.events.consumed += to_u32(bytes.len());
            if self.events.consumed >= CREDIT_STEP {
                let consumed = core::mem::take(&mut self.events.consumed);
                return self.send_credit(channel, consumed).await;
            }
        }
        Ok(())
    }

    fn on_close(&mut self, channel: u32) -> Res<()> {
        if self.live.take_if(|live| *live == channel).is_some() {
            self.output.end();
            self.slot.status.borrow_mut().data_open = false;
        } else if self.events.channel == Some(channel) {
            return fail(text::HC_NO_EVENTS);
        }
        Ok(())
    }

    fn on_event(&mut self) {
        let Some(line) = self.events.lines.finish() else {
            self.refresh();
            return;
        };
        let Some(server_id) = self.slot.status.borrow().server_id else {
            return;
        };
        let line = self.events.lines.read(line);
        let event = parse_event(server_id, line.json());
        match event.refresh {
            Refresh::No => {}
            Refresh::Now => self.refresh(),
            Refresh::Soon => {
                let next = self.events.refreshed.map(|last| last + REFRESH_PAUSE);
                self.events.refresh_at = Some(next.unwrap_or(Instant::MIN));
            }
        }
        let mut news = self.pool.news.borrow_mut();
        if let Some(size) = event.size {
            news.add_size(size);
        }
        if let Some(status) = event.status {
            news.add_status(status);
        }
        // Programs that report several things at once cause the same event again and again.
        if let Some(notification) = event.notification
            && self.events.last_notification.as_ref() != Some(&notification)
        {
            self.events.last_notification = Some(notification.clone());
            news.add_notification(notification);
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

    async fn send_live_credit(&mut self) -> Res<()> {
        let Some(channel) = self.live else { return Ok(()) };
        match self.pool.live.take_credit() {
            Some(consumed) => self.send_credit(channel, consumed).await,
            None => Ok(()),
        }
    }
}
