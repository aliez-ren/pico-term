//! Multi-server RP2350 Embassy connection pool ([`MAX_CONCURRENT_SERVERS`]).
//!
//! Each worker task independently maintains one encrypted SSH (`sunset`) or plain TCP
//! WebSocket tunnel + `/api/control` heartbeat & event stream, while sharing a single
//! active `/api/data` terminal stream across the device. State and SSH buffers are part of
//! the task, and buffers to receive are in `room.rs`, so that there is always memory to connect.

use core::fmt::{Display, Write};
use core::ops::Range;

use embassy_futures::select::{Either, Either3, select, select3};
use embassy_net::IpEndpoint;
use embassy_sync::channel::Channel;
use embassy_sync::mutex::{Mutex, MutexGuard};
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer, with_timeout};

use pico_term_core::config::{RexServerProfile, ServerId, ServerKind};
use pico_term_core::events::News;
use pico_term_core::fixed::{Line, whole};
use pico_term_core::i18n::Text;
use pico_term_core::inbox::{self, Inbox, Spare};
use pico_term_core::json::Json;
use pico_term_core::protocol::{
    CONTROL_PATH, CONTROL_SUBPROTOCOL, ControlIncoming, DATA_PATH, DATA_SUBPROTOCOL, REQUEST_END,
    WRITE_METHOD, decode_control_incoming, decode_data_welcome, encode_control_hello,
    encode_data_hello, parse_rex_notification, parse_rex_size, parse_rex_status, request_start,
};
use pico_term_core::rex_output::Out;
use pico_term_core::text;
use pico_term_core::tree::ServerConnState;
use pico_term_core::ws::{StreamEvent, WsEvent};
use pico_term_vt::num::to_u32;
use sunset::SignKey;

use crate::herdr_client::serve_herdr_slot;
use crate::hw::{HwCtx, SharedPsram};
use crate::live::{Live, Output};
use crate::net::Dialer;
use crate::room::ReadBuffers;
use crate::shared::{Shared, SharedCell, SharedRawMutex, at_once};
use crate::ssh::{
    DEFAULT_DIAL_STDIO_CMD, HC_CONNECT_CMD, SshConfig, SshFailReason, SshTunnel, run_ssh_tunnel,
};
use crate::stage::SharedStage;
use crate::ws_client::{
    ANSWER_TIMEOUT, NetError, Stream, WsClient, parse_ipv4_endpoint_with_default_port,
};

/// Maximum simultaneous Rex server connections kept alive in RP2350 SRAM.
pub const MAX_CONCURRENT_SERVERS: usize = inbox::SERVERS;

/// The longest SSH packet: 4 KiB of data, as sunset allows, with what is around it. Others, such as the
/// lists of algorithms and a banner, have to fit as well.
const SSH_IN: usize = 5 * 1024;
const SSH_OUT: usize = 1536;

/// With less room for it, no more output is read.
const MIN_ROOM: usize = 1024;

/// The parameters of a call: what is typed at once, where each byte can take six in JSON.
const MAX_REQUEST: usize = 4 * 1024;

/// The most of an OpenSSH private key.
const MAX_KEY: usize = 4 * 1024;

/// How long the app has to make room before output is dropped.
const FULL_WAIT: Duration = Duration::from_millis(50);
/// The same while the answer is to what was typed. The app does not wait for that, and goes on to take output.
const FULL_WAIT_TYPING: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy)]
pub enum WorkerCmd {
    /// To [`ServerSlot::profile`].
    Connect,
    /// The user does not want to wait for the next try. It may come when that has just connected.
    Retry,
    Disconnect,
    /// Calls the method with the [request](ServerPool::request).
    Rpc {
        /// See [`ServerSlot::asked`].
        call: u32,
        method: &'static str,
    },
    /// Opens the terminal stream that the request says, see `PlatformHal::open_data_stream`.
    OpenData {
        call: u32,
    },
    CloseData,
    /// There is input for the terminal stream (herdr-core only).
    Write,
}

/// What the app asks for, in JSON.
type Request = heapless::String<MAX_REQUEST>;

/// To log in with, the same for all servers.
pub struct SshKey {
    /// `None` if there is no file, or an error if we cannot use what is in it.
    pub key: Option<Result<SignKey, ()>>,
    pub sd_mounted: bool,
    /// Of the file that the key is from. To make the key takes 27 ms.
    mark: [u8; 3],
}

impl SshKey {
    const NONE: Self = Self { key: None, sd_mounted: false, mark: [0; 3] };

    /// Nearly always another one for another file.
    fn mark(text: &str) -> [u8; 3] {
        // FNV-1a. It has these bytes as there is room for them without more memory.
        let hash = text.bytes().fold(0x811C_9DC5, |hash: u32, byte| {
            (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
        });
        let [a, b, c, d] = hash.to_le_bytes();
        [a ^ d, b, c]
    }
}

pub struct SlotStatus {
    /// `None` if the slot is free.
    pub server_id: Option<ServerId>,
    pub label: Line,
    pub conn_state: ServerConnState,
    /// It was set since the app looked last.
    pub has_new_state: bool,
    pub has_event: bool,
    pub last_used: u64,
    pub data_open: bool,
}

impl SlotStatus {
    const fn empty() -> Self {
        Self {
            server_id: None,
            label: Line::new(),
            conn_state: ServerConnState::Disconnected,
            has_new_state: false,
            has_event: false,
            last_used: 0,
            data_open: false,
        }
    }
}

pub struct ServerSlot {
    pub cmd_ch: Channel<SharedRawMutex, WorkerCmd, 4>,
    /// What to connect to.
    profile: Shared<RexServerProfile>,
    /// The call that the app waits for. It gives up on one that takes too long.
    asked: SharedCell<Option<u32>>,
    /// Where the answer to it is, see [`Inbox::hand_over`].
    pub rpc_resp: Signal<SharedRawMutex, Result<Range<usize>, ()>>,
    pub open_data_resp: Signal<SharedRawMutex, Result<(), ()>>,
    pub close_data_done: Signal<SharedRawMutex, ()>,
    pub status: Shared<SlotStatus>,
}

impl ServerSlot {
    pub const fn new() -> Self {
        Self {
            cmd_ch: Channel::new(),
            profile: Shared::new(RexServerProfile::EMPTY),
            asked: SharedCell::new(None),
            rpc_resp: Signal::new(),
            open_data_resp: Signal::new(),
            close_data_done: Signal::new(),
            status: Shared::new(SlotStatus::empty()),
        }
    }

    /// Sets how the connection is, at a time when no terminal stream is open.
    pub fn set_state(&self, state: ServerConnState) {
        let mut st = self.status.borrow_mut();
        st.conn_state = state;
        st.has_new_state = true;
        st.data_open = false;
        st.has_event = true;
    }

    pub fn take_event_flag(&self) -> bool {
        let mut st = self.status.borrow_mut();
        let ev = st.has_event;
        st.has_event = false;
        ev
    }

    pub fn record_control_event(&self, event: Json<'_>, news: &Shared<News>) {
        let server_id = self.status.borrow().server_id;
        if let Some(server_id) = server_id {
            // First, as that takes long, and the app waits while this has the news.
            let status = parse_rex_status(server_id, event);
            let size = parse_rex_size(server_id, event);
            let notification = parse_rex_notification(server_id, event);
            let mut news = news.borrow_mut();
            if let Some(status) = status {
                news.add_status(status);
            }
            if let Some(size) = size {
                news.add_size(size);
            }
            if let Some(notification) = notification {
                news.add_notification(notification);
            }
        }
        self.status.borrow_mut().has_event = true;
    }

    /// Notes that the app waits for an answer. Returns the number of the call.
    pub fn ask(&self, pool: &ServerPool) -> u32 {
        let call = pool.calls.get().wrapping_add(1);
        pool.calls.set(call);
        self.rpc_resp.reset();
        self.asked.set(Some(call));
        call
    }

    /// Notes that the app does not wait any more.
    pub fn stop_asking(&self) {
        self.asked.set(None);
    }

    /// Whether the app still waits for the answer to a call.
    pub fn is_asked(&self, call: u32) -> bool {
        self.asked.get() == Some(call)
    }

    /// Answers a call, if the app still waits for it. `inbox` has the answer.
    pub fn answer(
        &self,
        pool: &ServerPool,
        inbox: &mut Inbox<SharedPsram>,
        call: u32,
        result: Result<Range<usize>, ()>,
    ) {
        // Or the app could give up in between, and ask for something else.
        at_once(|| {
            if self.is_asked(call) {
                self.asked.set(None);
                if result.is_ok() {
                    inbox.hand_over(&pool.spare);
                }
                self.rpc_resp.signal(result);
            }
        });
    }

    /// The same for a terminal stream, of which the `output` begins if there is one. Returns whether the app
    /// has it now.
    pub fn answer_open(&self, call: u32, output: Option<Output<'_>>) -> bool {
        at_once(|| {
            if !self.is_asked(call) {
                return false;
            }
            self.asked.set(None);
            self.status.borrow_mut().data_open = output.is_some();
            if let Some(output) = output {
                output.open();
            }
            self.open_data_resp.signal(output.map(drop).ok_or(()));
            output.is_some()
        })
    }

    /// Gives the slot something new to do, instead of all that it had.
    fn restart(&self, cmd: WorkerCmd) {
        while self.cmd_ch.try_receive().is_ok() {}
        let _ = self.cmd_ch.try_send(cmd);
    }
}

pub struct ServerPool {
    pub slots: [ServerSlot; MAX_CONCURRENT_SERVERS],
    /// Of all servers.
    pub news: Shared<News>,
    pub live: Live,
    request: Mutex<SharedRawMutex, Request>,
    pub ssh_key: Shared<SshKey>,
    use_counter: Shared<u64>,
    calls: SharedCell<u32>,
    spare: Spare,
}

impl ServerPool {
    pub const fn new() -> Self {
        Self {
            slots: [const { ServerSlot::new() }; MAX_CONCURRENT_SERVERS],
            news: Shared::new(News::new()),
            live: Live::new(),
            request: Mutex::new(Request::new()),
            ssh_key: Shared::new(SshKey::NONE),
            use_counter: Shared::new(0),
            calls: SharedCell::new(0),
            spare: Spare::new(),
        }
    }

    /// Puts down what the app asks for next. Fails if it is too long, or the one before is still on its
    /// way to a server that takes no more.
    pub async fn write_request(&self, params: &dyn Display) -> Result<(), ()> {
        /// The app may come while a task is about to send the one before.
        const SENT_WITHIN: Duration = Duration::from_millis(300);
        let mut request = with_timeout(SENT_WITHIN, self.request.lock()).await.map_err(|_| ())?;
        request.clear();
        write!(request, "{params}").map_err(|_| ())
    }

    /// What the app asked for with `call`, unless it gave up on that.
    pub async fn request(
        &self,
        slot: &ServerSlot,
        call: u32,
    ) -> Option<MutexGuard<'_, SharedRawMutex, Request>> {
        let request = self.request.lock().await;
        slot.is_asked(call).then_some(request)
    }

    /// Reads the key again, in case there is another card.
    ///
    /// Not inlined, so that only this has room for the file on the stack.
    #[inline(never)]
    pub fn load_ssh_key(&self, hw: &HwCtx) {
        let mut file = heapless::Vec::<u8, MAX_KEY>::new();
        hw.load_ssh_key(&mut file);
        let text = core::str::from_utf8(&file).unwrap_or_default();
        let text = text.trim_start_matches('\u{feff}').trim();
        let mark = SshKey::mark(text);
        let is_known = {
            let known = self.ssh_key.borrow();
            known.key.is_some() && known.mark == mark
        };
        // Before it is borrowed, as nothing else goes on during that.
        let new = (!is_known)
            .then(|| (!text.is_empty()).then(|| SignKey::from_openssh(text).map_err(drop)));
        file.fill(0);
        core::hint::black_box(&file);
        let mut known = self.ssh_key.borrow_mut();
        if let Some(new) = new {
            (known.key, known.mark) = (new, mark);
        }
        known.sd_mounted = hw.sd.is_some();
    }

    fn next_use_seq(&self) -> u64 {
        let mut c = self.use_counter.borrow_mut();
        *c = c.wrapping_add(1);
        *c
    }

    pub fn find_slot_by_id(&self, server_id: ServerId) -> Option<usize> {
        self.slots.iter().position(|s| s.status.borrow().server_id == Some(server_id))
    }

    /// Starts (or ensures) connection to `profile` in a slot.
    /// Returns the slot index assigned.
    pub fn start_connect(&self, profile: &RexServerProfile) -> usize {
        let sid = profile.server_id();
        let label = profile.tree_label();
        let seq = self.next_use_seq();

        // 1. Reuse existing slot for the same endpoint if already present.
        if let Some(idx) = self.find_slot_by_id(sid) {
            let slot = &self.slots[idx];
            let mut st = slot.status.borrow_mut();
            st.label = label;
            st.last_used = seq;
            let need_connect = can_connect(&st.conn_state);
            drop(st);
            if need_connect {
                slot.set_state(ServerConnState::Connecting);
                slot.profile.borrow_mut().clone_from(profile);
                let _ = slot.cmd_ch.try_send(WorkerCmd::Retry);
            }
            return idx;
        }

        // 2. Pick an idle/disconnected slot, or evict the least-recently-used non-data slot.
        let idx = self
            .slots
            .iter()
            .position(|s| s.status.borrow().server_id.is_none())
            // These still say why they are not connected.
            .or_else(|| self.slots.iter().position(|s| can_connect(&s.status.borrow().conn_state)))
            .unwrap_or_else(|| {
                (0..MAX_CONCURRENT_SERVERS)
                    .filter(|&i| !self.slots[i].status.borrow().data_open)
                    .min_by_key(|&i| self.slots[i].status.borrow().last_used)
                    .unwrap_or(0)
            });

        let slot = &self.slots[idx];
        let mut st = slot.status.borrow_mut();
        st.server_id = Some(sid);
        st.label = label;
        st.last_used = seq;
        drop(st);
        slot.set_state(ServerConnState::Connecting);
        slot.profile.borrow_mut().clone_from(profile);
        slot.restart(WorkerCmd::Connect);
        idx
    }

    pub fn update_label(&self, server_id: ServerId, new_label: Line) {
        if let Some(idx) = self.find_slot_by_id(server_id) {
            let mut st = self.slots[idx].status.borrow_mut();
            if st.label != new_label {
                st.label = new_label;
                st.has_event = true;
            }
        }
    }

    pub fn disconnect_slot(&self, idx: usize) {
        let Some(slot) = self.slots.get(idx) else {
            return;
        };
        let mut st = slot.status.borrow_mut();
        st.server_id = None;
        st.label.clear();
        drop(st);
        slot.set_state(ServerConnState::Disconnected);
        slot.restart(WorkerCmd::Disconnect);
    }

    pub fn disconnect_all(&self) {
        for i in 0..MAX_CONCURRENT_SERVERS {
            self.disconnect_slot(i);
        }
    }

    pub fn touch_slot(&self, idx: usize) {
        let seq = self.next_use_seq();
        self.slots[idx].status.borrow_mut().last_used = seq;
    }
}

/// The control stream of a Rex server.
struct Control<'a, 'c> {
    slot: &'a ServerSlot,
    news: &'a Shared<News>,
    ws: WsClient<'c>,
    inbox: &'a mut Inbox<SharedPsram>,
}

/// A message on the control stream, but for events.
enum Received {
    Welcome,
    /// The server refused if there is no message.
    Response {
        id: u64,
        message: Result<Range<usize>, ()>,
    },
    /// Whatever it was.
    TooLong,
}

impl Control<'_, '_> {
    /// Takes what has arrived, up to the next message that is not an event. Fails with the reason if
    /// the stream is of no more use.
    async fn next(&mut self) -> Result<Option<Received>, Text> {
        loop {
            let ends = match self.ws.next_event().map_err(|_| text::CONTROL_DAMAGED)? {
                Some(WsEvent::Part(part)) => {
                    self.inbox.push(part.bytes);
                    part.ends
                }
                Some(WsEvent::Ping(ping)) => {
                    self.ws.send_pong(ping).await;
                    false
                }
                Some(WsEvent::Close) => return Err(text::CONTROL_CLOSED),
                None => return Ok(None),
            };
            if !ends {
                continue;
            }
            let Some(message) = self.inbox.finish() else {
                return Ok(Some(Received::TooLong));
            };
            match decode_control_incoming(self.inbox.read(message.clone()).json()) {
                Some(ControlIncoming::Welcome) => return Ok(Some(Received::Welcome)),
                Some(ControlIncoming::Response { id, failed }) => {
                    let message = if failed { Err(()) } else { Ok(message) };
                    return Ok(Some(Received::Response { id, message }));
                }
                Some(ControlIncoming::Event(event)) => {
                    self.slot.record_control_event(event, self.news);
                }
                Some(ControlIncoming::Unknown) | None => {}
            }
        }
    }

    /// Takes all that has arrived while nobody waits for a response.
    async fn take_events(&mut self) -> Result<(), Text> {
        while let Some(received) = self.next().await? {
            if matches!(received, Received::TooLong) {
                // It may have been an event.
                self.slot.status.borrow_mut().has_event = true;
            }
        }
        Ok(())
    }

    /// Says hello, and waits for the answer.
    async fn greet(&mut self) -> Result<(), ()> {
        let hello = whole::<320>(encode_control_hello("other", "picocalc")).ok_or(())?;
        self.ws.send_text([&hello, "", ""]).await.map_err(|_| ())?;
        let welcome = async {
            loop {
                match self.next().await.map_err(|_| ())? {
                    Some(Received::Welcome) => return Ok(()),
                    Some(_) => return Err(()),
                    None => self.ws.fill().await.map_err(|_| ())?,
                }
            }
        };
        with_timeout(ANSWER_TIMEOUT, welcome).await.map_err(|_| ())?
    }
}

/// Opens streams of terminal output, next to a control stream of the same kind.
struct DataOpener<'t, 'c, 'buf> {
    transport: Transport<'t, 'c, 'buf>,
    buffers: &'c ReadBuffers,
    stage: SharedStage,
}

enum Transport<'t, 'c, 'buf> {
    Ssh(&'t SshTunnel<'c, 'buf>),
    Tcp { dialer: Dialer, endpoint: IpEndpoint, host_header: &'t str },
}

impl<'c> DataOpener<'_, 'c, '_> {
    /// Whether unread terminal output also holds up the control stream.
    const fn shares_transport(&self) -> bool {
        matches!(self.transport, Transport::Ssh(_))
    }

    async fn open(&self) -> Result<WsClient<'c>, NetError> {
        let (stream, host_header) = match &self.transport {
            Transport::Ssh(tunnel) => (Stream::Ssh(tunnel.open_dial_stdio().await?), "localhost"),
            Transport::Tcp { dialer, endpoint, host_header } => {
                let socket = dialer.dial(*endpoint).await?;
                (Stream::Tcp(socket), *host_header)
            }
        };
        WsClient::connect_stream(
            stream,
            self.buffers,
            host_header,
            DATA_PATH,
            DATA_SUBPROTOCOL,
            mask_seed() ^ 0x1357_9BDF,
            self.stage.inflater(),
        )
        .await
    }
}

async fn close_data_ws(ws: WsClient<'_>) {
    if let Stream::Ssh(channel) = ws.into_inner() {
        let _ = with_timeout(Duration::from_secs(2), channel.close_channel()).await;
    }
}

/// The stream of terminal output, if one is open.
struct DataStream<'a, 'c> {
    slot: &'a ServerSlot,
    ws: Option<WsClient<'c>>,
    output: Output<'a>,
    /// Some of what has arrived is still in `ws`, as there was no room for it. The app may have made room
    /// since, but nothing else would arrive that has it passed on.
    has_more: bool,
}

impl DataStream<'_, '_> {
    /// Whether the app has to take some of it first.
    fn is_full(&self) -> bool {
        self.has_more || self.output.room() < MIN_ROOM
    }

    /// Passes on what has arrived, as much as there is room for.
    async fn pass_on(&mut self) {
        self.has_more = false;
        while let Some(ws) = &mut self.ws {
            ws.ready().await;
            let output = self.output;
            let mut put = |bytes: &[u8]| output.push(bytes);
            let event = ws.next_output(&mut Out::new(output.room(), &mut put));
            output.set_dropped_history(ws.dropped_history());
            match event {
                Ok(None) => return,
                Ok(Some(StreamEvent::Full)) => {
                    self.has_more = true;
                    return;
                }
                Ok(Some(StreamEvent::Ping(ping))) => ws.send_pong(ping).await,
                Ok(Some(StreamEvent::Close)) | Err(_) => self.end(),
            }
        }
    }

    /// Waits until [`Self::pass_on`] has something to do. Reads no more while the app has no room.
    async fn wait(&mut self) {
        let is_full = self.is_full();
        match &mut self.ws {
            Some(_) if is_full => self.output.has_room(MIN_ROOM).await,
            Some(ws) => {
                if ws.fill().await.is_err() {
                    self.end();
                }
            }
            None => core::future::pending().await,
        }
    }

    /// The server closed it, or it broke.
    fn end(&mut self) {
        self.ws = None;
        self.output.end();
        self.slot.status.borrow_mut().data_open = false;
    }

    async fn close(&mut self) {
        self.output.close();
        self.slot.status.borrow_mut().data_open = false;
        if let Some(mut ws) = self.ws.take() {
            ws.send_close().await;
            close_data_ws(ws).await;
        }
    }
}

enum RpcError {
    /// The server refused the request or did not answer in time.
    Failed,
    /// The control stream ended or lost bytes, so no later response can be read from it either.
    ControlLost,
}

async fn exec_control_rpc(
    pool: &ServerPool,
    control: &mut Control<'_, '_>,
    data: &mut DataStream<'_, '_>,
    shares_transport: bool,
    id: u64,
    (call, method): (u32, &str),
) -> Result<Range<usize>, RpcError> {
    let request = pool.request(control.slot, call).await.ok_or(RpcError::Failed)?;
    let sent = control.ws.send_text([&request_start(id, method), &request, REQUEST_END]).await;
    drop(request);
    sent.map_err(|_| RpcError::ControlLost)?;

    let deadline = Instant::now() + ANSWER_TIMEOUT;
    let full_wait = if method == WRITE_METHOD { FULL_WAIT_TYPING } else { FULL_WAIT };
    loop {
        while let Some(received) = control.next().await.map_err(|_| RpcError::ControlLost)? {
            match received {
                Received::Response { id: answered, message } if answered == id => {
                    return message.map_err(|()| RpcError::Failed);
                }
                // Most likely the answer.
                Received::TooLong => return Err(RpcError::Failed),
                Received::Response { .. } | Received::Welcome => {}
            }
        }

        let now = Instant::now();
        if now >= deadline {
            return Err(RpcError::Failed);
        }

        // The app moves output to PSRAM while it waits for this RPC, so there soon is room.
        data.pass_on().await;
        let (full, output) = (data.is_full(), data.output);
        let read_data = async {
            match data.ws.as_mut() {
                Some(ws) if !full => ws.fill().await,
                // Over SSH, output left unread would block the response as well. But first the
                // app gets a chance to make room.
                Some(ws) if shares_transport => {
                    Timer::after(full_wait).await;
                    ws.fill().await
                }
                _ => core::future::pending().await,
            }
        };
        let has_room = async {
            if !full {
                core::future::pending::<()>().await;
            }
            output.has_room(MIN_ROOM).await;
        };
        let read = select3(control.ws.fill(), read_data, has_room);
        match with_timeout(deadline - now, read).await {
            Err(_) => return Err(RpcError::Failed),
            Ok(Either3::First(Err(_))) => return Err(RpcError::ControlLost),
            Ok(Either3::Second(Err(_))) => data.end(),
            // The app has to open the stream again, but that beats a stuck connection.
            Ok(Either3::Second(Ok(()))) if full => output.lose(),
            Ok(_) => {}
        }
    }
}

async fn open_data_stream_pumped<'c>(
    opener: &DataOpener<'_, 'c, '_>,
    control: &mut Control<'_, '_>,
    hello: &[u8],
) -> Result<WsClient<'c>, ()> {
    let open_fut = async {
        let mut ws = opener.open().await.map_err(|_| ())?;
        let mut welcome = [0; 64];
        let ok = ws.send_binary(hello).await.is_ok()
            && ws
                .receive(&mut welcome)
                .await
                .is_ok_and(|len| decode_data_welcome(&welcome[..len]).is_ok());
        if !ok {
            close_data_ws(ws).await;
            return Err(());
        }
        Ok(ws)
    };

    let ctrl_pump = async {
        while control.ws.fill().await.is_ok() {
            control.take_events().await.map_err(|_| ())?;
        }
        Err::<(), ()>(())
    };

    match select(open_fut, ctrl_pump).await {
        Either::First(Ok(ws)) => Ok(ws),
        _ => Err(()),
    }
}

/// Another one for each connection.
fn mask_seed() -> u32 {
    (Instant::now().as_ticks() & 0xFFFF_FFFF) as u32
}

/// Runs the connected `/api/control` + optional `/api/data` actor loop for one slot.
/// Returns `Ok(Some(cmd))` if interrupted by a newer `Connect` command, `Ok(None)` on
/// explicit `Disconnect`, or `Err(reason)` if the transport dropped.
async fn serve_connected_slot(
    pool: &ServerPool,
    slot_idx: usize,
    mut control: Control<'_, '_>,
    opener: DataOpener<'_, '_, '_>,
) -> Result<Option<WorkerCmd>, SshFailReason> {
    let slot = control.slot;
    if control.greet().await.is_err() {
        return Err(SshFailReason::RexHelloFailed);
    }

    slot.set_state(ServerConnState::Connected);
    let output = Output { live: &pool.live, slot: slot_idx };
    let mut data = DataStream { slot, ws: None, output, has_more: false };
    let ended = serve_commands(pool, &mut control, &mut data, &opener).await;
    data.close().await;
    if ended.is_ok() {
        control.ws.send_close().await;
    }
    ended
}

/// The loop of [`serve_connected_slot`], which closes the streams after it.
async fn serve_commands<'c>(
    pool: &ServerPool,
    control: &mut Control<'_, '_>,
    data: &mut DataStream<'_, 'c>,
    opener: &DataOpener<'_, 'c, '_>,
) -> Result<Option<WorkerCmd>, SshFailReason> {
    let slot = data.slot;
    let mut next_id: u64 = 1;
    loop {
        data.pass_on().await;
        let next = select3(slot.cmd_ch.receive(), control.ws.fill(), data.wait());
        let cmd = match next.await {
            Either3::First(cmd) => cmd,
            Either3::Second(Ok(())) => {
                let failed = |reason: Text| SshFailReason::Detail(reason.into());
                control.take_events().await.map_err(failed)?;
                continue;
            }
            Either3::Second(Err(_)) => {
                return Err(SshFailReason::Passing(text::CONNECTION_LOST.into()));
            }
            Either3::Third(()) => continue,
        };
        match cmd {
            WorkerCmd::Disconnect => return Ok(None),
            WorkerCmd::Connect => return Ok(Some(cmd)),
            WorkerCmd::Rpc { call, method } => {
                let (shares, call_method) = (opener.shares_transport(), (call, method));
                let res = exec_control_rpc(pool, control, data, shares, next_id, call_method).await;
                next_id += 1;
                let lost = matches!(res, Err(RpcError::ControlLost));
                slot.answer(pool, control.inbox, call, res.map_err(|_| ()));
                if lost {
                    return Err(SshFailReason::Passing(text::CONTROL_LOST.into()));
                }
            }
            WorkerCmd::OpenData { call } => {
                data.close().await;
                let ticket = pool.request(slot, call).await;
                let hello = ticket.and_then(|ticket| encode_data_hello(&ticket).ok());
                let result = match &hello {
                    Some(hello) => open_data_stream_pumped(opener, control, hello).await,
                    None => Err(()),
                };
                data.ws = result.ok();
                let output = data.ws.is_some().then_some(data.output);
                if !slot.answer_open(call, output) {
                    data.close().await;
                }
            }
            WorkerCmd::CloseData => {
                data.close().await;
                slot.close_data_done.signal(());
            }
            WorkerCmd::Retry | WorkerCmd::Write => {}
        }
    }
}

/// The control stream of a Rex server.
async fn open_control<'c>(
    stream: Stream<'c>,
    buffers: &'c ReadBuffers,
    host_header: &str,
    slot_idx: usize,
) -> Result<WsClient<'c>, NetError> {
    WsClient::connect_stream(
        stream,
        buffers,
        host_header,
        CONTROL_PATH,
        CONTROL_SUBPROTOCOL,
        mask_seed() ^ (to_u32(slot_idx) * 0x9E37),
        None,
    )
    .await
}

/// Runs one server connection until it ends. Returns the command that ended it if that is still to
/// be done.
async fn run_server(
    pool: &'static ServerPool,
    slot_idx: usize,
    (inbox, lines): (&mut Inbox<SharedPsram>, &mut Inbox<SharedPsram>),
    dialer: Dialer,
    profile: &RexServerProfile,
) -> Result<Option<WorkerCmd>, SshFailReason> {
    let slot = &pool.slots[slot_idx];
    inbox.clear();
    lines.clear();
    if !inbox.is_there() {
        return Err(SshFailReason::Detail(text::NO_PSRAM.into()));
    }
    let herdr_core = profile.kind == ServerKind::HerdrCore;
    if herdr_core && profile.is_ws() {
        return Err(SshFailReason::Detail(text::HERDR_NEEDS_SSH.into()));
    }
    if !profile.is_ws() && profile.user.trim().is_empty() {
        return Err(SshFailReason::MissingUser);
    }
    let buffers = ReadBuffers::new();
    if let Some(ws_addr) = profile.ws_addr() {
        let endpoint = parse_ipv4_endpoint_with_default_port(ws_addr, 7297)
            .map_err(|_| SshFailReason::Detail(text::BAD_WS_HOST.into()))?;
        let connect = async {
            let stream = Stream::Tcp(dialer.dial(endpoint).await?);
            open_control(stream, &buffers, ws_addr, slot_idx).await
        };
        let ctrl_ws = match select(connect, slot.cmd_ch.receive()).await {
            Either::First(connected) => connected.map_err(|error: NetError| {
                let reason =
                    if error.may_pass() { SshFailReason::Passing } else { SshFailReason::Detail };
                reason(error.describe())
            })?,
            Either::Second(interrupt) => return Ok(Some(interrupt)),
        };
        let transport = Transport::Tcp { dialer, endpoint, host_header: ws_addr };
        let opener = DataOpener { transport, buffers: &buffers, stage: dialer.stage };
        let control = Control { slot, news: &pool.news, ws: ctrl_ws, inbox };
        return serve_connected_slot(pool, slot_idx, control, opener).await;
    }

    let endpoint = parse_ipv4_endpoint_with_default_port(profile.host.trim(), 22)
        .map_err(|_| SshFailReason::Detail(text::BAD_SSH_HOST.into()))?;
    let dial = select(dialer.dial(endpoint), slot.cmd_ch.receive());
    let sock = match dial.await {
        Either::First(result) => result?,
        Either::Second(interrupt) => return Ok(Some(interrupt)),
    };
    let mut ssh_in = [0; SSH_IN];
    let mut ssh_out = [0; SSH_OUT];
    let ssh_cfg = SshConfig {
        user: profile.user.trim(),
        pass: &profile.pass,
        key: &pool.ssh_key,
        host_key: &profile.host_key,
        cmd: if herdr_core { HC_CONNECT_CMD } else { DEFAULT_DIAL_STDIO_CMD },
    };
    run_ssh_tunnel(sock, ssh_cfg, &mut ssh_in, &mut ssh_out, async |tunnel| {
        let ctrl_io = tunnel.open_dial_stdio().await.map_err(|error| match error {
            NetError::Timeout => SshFailReason::ChannelTimeout,
            _ => SshFailReason::ChannelFailed,
        })?;
        if herdr_core {
            return serve_herdr_slot(pool, slot_idx, ctrl_io, inbox, lines).await;
        }
        let ctrl_ws = open_control(Stream::Ssh(ctrl_io), &buffers, "localhost", slot_idx).await;
        let ctrl_ws = ctrl_ws.map_err(|error| match error {
            NetError::HandshakeTimeout | NetError::Timeout => SshFailReason::WsHandshakeTimeout,
            _ => SshFailReason::WsHandshakeFailed,
        })?;
        let control = Control { slot, news: &pool.news, ws: ctrl_ws, inbox };
        let transport = Transport::Ssh(&tunnel);
        let opener = DataOpener { transport, buffers: &buffers, stage: dialer.stage };
        serve_connected_slot(pool, slot_idx, control, opener).await
    })
    .await
}

/// Whether nothing goes on in a slot with this state.
const fn can_connect(state: &ServerConnState) -> bool {
    matches!(
        state,
        ServerConnState::Disconnected | ServerConnState::NewKey(_) | ServerConnState::Error(_)
    )
}

/// How long to wait before each try to connect again. A server that is off should not cost much.
const RETRY_SECS: [u64; 6] = [3, 10, 30, 60, 120, 300];

/// Long-lived Embassy worker task (pool of [`MAX_CONCURRENT_SERVERS`] instances)
/// managing one independent Rex server connection.
#[embassy_executor::task(pool_size = MAX_CONCURRENT_SERVERS)]
pub async fn server_worker_task(
    pool: &'static ServerPool,
    slot_idx: usize,
    psram: SharedPsram,
    dialer: Dialer,
) -> ! {
    let slot = &pool.slots[slot_idx];
    let mut inbox = Inbox::new(psram, slot_idx);
    let mut lines = Inbox::for_lines(psram, slot_idx);
    let mut pending_cmd: Option<WorkerCmd> = None;
    // To connect again without the user, how often that failed one after another.
    let mut failures: Option<usize> = None;

    loop {
        let pause = failures.map(|count| RETRY_SECS[count.min(RETRY_SECS.len() - 1)]);
        let cmd = match (pending_cmd.take(), pause) {
            (Some(cmd), _) => cmd,
            (None, None) => slot.cmd_ch.receive().await,
            (None, Some(pause)) => {
                let next = with_timeout(Duration::from_secs(pause), slot.cmd_ch.receive()).await;
                // It still says why it is not connected, or the user would hear of each failure.
                next.unwrap_or(WorkerCmd::Connect)
            }
        };

        match cmd {
            WorkerCmd::Connect | WorkerCmd::Retry => {}
            WorkerCmd::Disconnect => {
                failures = None;
                slot.set_state(ServerConnState::Disconnected);
                continue;
            }
            WorkerCmd::Rpc { call, .. } => {
                slot.answer(pool, &mut inbox, call, Err(()));
                continue;
            }
            WorkerCmd::Write => continue,
            WorkerCmd::OpenData { call } => {
                slot.answer_open(call, None);
                continue;
            }
            WorkerCmd::CloseData => {
                slot.close_data_done.signal(());
                continue;
            }
        }

        // In a block, as each worker would keep what is left of the result during the pause below.
        let state = {
            // With its buffers this is most of the task, so it is where servers take turns.
            let inboxes = (&mut inbox, &mut lines);
            let profile = slot.profile.borrow().clone();
            let space = dialer.stage.server(slot_idx);
            let run = || run_server(pool, slot_idx, inboxes, dialer, &profile);
            let ended = match &space {
                Some(space) => space.run(run).await,
                None => Err(SshFailReason::Detail(text::NO_PSRAM.into())),
            };
            Output { live: &pool.live, slot: slot_idx }.close();
            let was_connected = slot.status.borrow().conn_state == ServerConnState::Connected;
            failures = match (&ended, failures) {
                (Err(reason), Some(count)) if reason.may_pass() && !was_connected => {
                    Some(count + 1)
                }
                (Err(reason), _) if reason.may_pass() => Some(0),
                _ => None,
            };
            match ended {
                Ok(Some(next)) => {
                    pending_cmd = Some(next);
                    slot.status.borrow_mut().data_open = false;
                    continue;
                }
                Ok(None) => ServerConnState::Disconnected,
                Err(SshFailReason::NewHostKey(fingerprint)) => ServerConnState::NewKey(fingerprint),
                Err(reason) => ServerConnState::Error(reason.message()),
            }
        };
        slot.set_state(state);
        // Brief yield so Embassy reclaims TCP socket state cleanly before any immediate retry.
        Timer::after(Duration::from_millis(50)).await;
    }
}
