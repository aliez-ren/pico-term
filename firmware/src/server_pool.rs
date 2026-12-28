//! Multi-server RP2350 Embassy connection pool ([`MAX_CONCURRENT_SERVERS`]).
//!
//! Each worker task independently maintains one encrypted SSH (`sunset`) or plain TCP
//! WebSocket tunnel + `/api/control` heartbeat & event stream, while sharing a single
//! active `/api/data` terminal stream across the device. State and SSH buffers are part of
//! the task, and TCP buffers are in `room.rs`, so that there is always memory to connect.

use alloc::collections::VecDeque;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::ops::Range;

use embassy_futures::select::{Either, Either3, select, select3};
use embassy_net::IpEndpoint;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::channel::{Channel, TrySendError};
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer, with_timeout};

use pico_term_core::app::DataPoll;
use pico_term_core::config::{RexServerProfile, ServerId, ServerKind};
use pico_term_core::events::{RexNotification, SizeChange, StatusChange};
use pico_term_core::i18n::Text;
use pico_term_core::inbox::{self, Inbox, Spare};
use pico_term_core::json::Json;
use pico_term_core::protocol::{
    CONTROL_PATH, CONTROL_SUBPROTOCOL, ControlIncoming, DATA_PATH, DATA_SUBPROTOCOL,
    decode_control_incoming, decode_data_welcome, encode_control_hello, encode_control_request,
    encode_data_hello, parse_rex_notification, parse_rex_size, parse_rex_status,
};
use pico_term_core::text;
use pico_term_core::tree::ServerConnState;
use pico_term_core::ws::{StreamEvent, WsEvent};
use pico_term_vt::num::to_u32;

use crate::herdr_client::serve_herdr_slot;
use crate::hw::SharedPsram;
use crate::net::Dialer;
use crate::room;
use crate::ssh::{
    DEFAULT_DIAL_STDIO_CMD, HC_CONNECT_CMD, SshConfig, SshFailReason, SshTunnel, run_ssh_tunnel,
};
use crate::ws_client::{
    ANSWER_TIMEOUT, NetError, Stream, WsClient, parse_ipv4_endpoint_with_default_port,
};

/// Maximum simultaneous Rex server connections kept alive in RP2350 SRAM.
pub const MAX_CONCURRENT_SERVERS: usize = inbox::SERVERS;

/// Heap buffers for reads from the control and data WebSockets.
const CTRL_READ_BUF: usize = 1024;
const DATA_READ_BUF: usize = 2048;

/// The longest SSH packet: 4 KiB of data, as sunset allows, with what is around it. Others, such as the
/// lists of algorithms and a banner, have to fit as well.
const SSH_IN: usize = 5 * 1024;
const SSH_OUT: usize = 1536;

/// Terminal output held in SRAM during an RPC. Little builds up until the app's queue in PSRAM is
/// full: the app empties `data_ch` into it faster than output arrives.
pub const MAX_PENDING_DATA: usize = 8 * 1024;

/// How long the app has to make room before output is dropped.
const FULL_WAIT: Duration = Duration::from_millis(50);

/// herdr-core sends at most 256 KiB of a stream that we did not say to have consumed. It hears of
/// it in steps of this size.
pub const LIVE_CREDIT_STEP: u32 = 32 * 1024;

#[derive(Debug)]
pub enum WorkerCmd {
    Connect {
        profile: RexServerProfile,
        ssh_key: Rc<str>,
        sd_mounted: bool,
    },
    Disconnect,
    Rpc {
        /// See [`ServerSlot::asked`].
        call: u32,
        method: &'static str,
        /// JSON.
        params: String,
    },
    /// See `PlatformHal::open_data_stream`.
    OpenData {
        request: String,
    },
    CloseData,
    /// Input for the terminal stream (herdr-core only).
    Write(Vec<u8>),
}

#[derive(Clone)]
pub struct SlotStatus {
    /// `None` if the slot is free.
    pub server_id: Option<ServerId>,
    pub label: String,
    pub conn_state: ServerConnState,
    pub has_event: bool,
    pub notifications: Vec<RexNotification>,
    /// The last one of each pane.
    pub statuses: Vec<StatusChange>,
    /// The last one of each terminal.
    pub sizes: Vec<SizeChange>,
    pub last_used: u64,
    pub data_open: bool,
}

impl SlotStatus {
    const fn empty() -> Self {
        Self {
            server_id: None,
            label: String::new(),
            conn_state: ServerConnState::Disconnected,
            has_event: false,
            notifications: Vec::new(),
            statuses: Vec::new(),
            sizes: Vec::new(),
            last_used: 0,
            data_open: false,
        }
    }
}

pub struct ServerSlot {
    pub cmd_ch: Channel<NoopRawMutex, WorkerCmd, 4>,
    /// The call that the app waits for. It gives up on one that takes too long.
    asked: Cell<Option<u32>>,
    /// Where the answer to it is, see [`Inbox::hand_over`].
    pub rpc_resp: Signal<NoopRawMutex, Result<Range<usize>, ()>>,
    pub open_data_resp: Signal<NoopRawMutex, Result<(), ()>>,
    pub close_data_done: Signal<NoopRawMutex, ()>,
    pub data_ch: Channel<NoopRawMutex, DataPoll, 6>,
    /// Terminal output was dropped. All of it is until the data stream is closed, as a new
    /// snapshot has to replace it.
    pub data_lost: Cell<bool>,
    /// Bytes of history in the data stream that were dropped on arrival.
    pub dropped_history: Cell<usize>,
    pub status: RefCell<SlotStatus>,
}

impl ServerSlot {
    pub const fn new() -> Self {
        Self {
            cmd_ch: Channel::new(),
            asked: Cell::new(None),
            rpc_resp: Signal::new(),
            open_data_resp: Signal::new(),
            close_data_done: Signal::new(),
            data_ch: Channel::new(),
            data_lost: Cell::new(false),
            dropped_history: Cell::new(0),
            status: RefCell::new(SlotStatus::empty()),
        }
    }

    /// Sets how the connection is, at a time when no terminal stream is open.
    pub fn set_state(&self, state: ServerConnState) {
        let mut st = self.status.borrow_mut();
        st.conn_state = state;
        st.data_open = false;
        st.has_event = true;
    }

    pub fn take_event_flag(&self) -> bool {
        let mut st = self.status.borrow_mut();
        let ev = st.has_event;
        st.has_event = false;
        ev
    }

    pub fn record_control_event(&self, event: Json<'_>) {
        let mut st = self.status.borrow_mut();
        st.has_event = true;
        let Some(server_id) = st.server_id else {
            return;
        };
        let notif = parse_rex_notification(server_id, event);
        let status = parse_rex_status(server_id, event);
        let size = parse_rex_size(server_id, event);
        drop(st);
        if let Some(status) = status {
            self.push_status(status);
        }
        if let Some(size) = size {
            self.push_size(size);
        }
        if let Some(notif) = notif {
            self.push_notification(notif);
        }
    }

    pub fn push_notification(&self, notif: RexNotification) {
        let mut st = self.status.borrow_mut();
        if st.notifications.len() >= 4 {
            st.notifications.remove(0);
        }
        st.notifications.push(notif);
    }

    pub fn push_status(&self, change: StatusChange) {
        let mut st = self.status.borrow_mut();
        st.statuses
            .retain(|old| old.block_id != change.block_id || old.server_id != change.server_id);
        st.statuses.push(change);
    }

    pub fn take_statuses(&self) -> Vec<StatusChange> {
        core::mem::take(&mut self.status.borrow_mut().statuses)
    }

    pub fn push_size(&self, change: SizeChange) {
        let mut st = self.status.borrow_mut();
        st.sizes.retain(|old| old.block_id != change.block_id || old.server_id != change.server_id);
        st.sizes.push(change);
    }

    pub fn take_sizes(&self) -> Vec<SizeChange> {
        core::mem::take(&mut self.status.borrow_mut().sizes)
    }

    pub fn take_notifications(&self) -> Vec<RexNotification> {
        core::mem::take(&mut self.status.borrow_mut().notifications)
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

    /// Answers a call, if the app still waits for it. `inbox` has the answer.
    pub fn answer(
        &self,
        pool: &ServerPool,
        inbox: &mut Inbox<SharedPsram>,
        call: u32,
        result: Result<Range<usize>, ()>,
    ) {
        if self.asked.get() != Some(call) {
            return;
        }
        self.asked.set(None);
        if result.is_ok() {
            inbox.hand_over(&pool.spare);
        }
        self.rpc_resp.signal(result);
    }

    pub fn drain_data_channel(&self) {
        while self.data_ch.try_receive().is_ok() {}
    }

    /// Gives the slot something new to do, instead of all that it had.
    fn restart(&self, cmd: WorkerCmd) {
        self.drain_data_channel();
        while self.cmd_ch.try_receive().is_ok() {}
        let _ = self.cmd_ch.try_send(cmd);
    }
}

pub struct ServerPool {
    pub slots: [ServerSlot; MAX_CONCURRENT_SERVERS],
    /// Bytes of the open terminal stream that the app took and herdr-core does not know of yet.
    pub live_consumed: Cell<u32>,
    /// Set when they reach [`LIVE_CREDIT_STEP`].
    pub live_credit: Signal<NoopRawMutex, ()>,
    use_counter: RefCell<u64>,
    calls: Cell<u32>,
    spare: Spare,
    /// The same one for all servers.
    ssh_key: RefCell<Option<Rc<str>>>,
}

impl ServerPool {
    pub const fn new() -> Self {
        Self {
            slots: [const { ServerSlot::new() }; MAX_CONCURRENT_SERVERS],
            live_consumed: Cell::new(0),
            live_credit: Signal::new(),
            use_counter: RefCell::new(0),
            calls: Cell::new(0),
            spare: Spare::new(),
            ssh_key: RefCell::new(None),
        }
    }

    /// Notes that the app took `bytes` of the open terminal stream.
    pub fn consume_live(&self, bytes: usize) {
        let consumed = self.live_consumed.get().saturating_add(to_u32(bytes));
        self.live_consumed.set(consumed);
        if consumed >= LIVE_CREDIT_STEP {
            self.live_credit.signal(());
        }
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
    pub fn start_connect(
        &self,
        profile: RexServerProfile,
        ssh_key: &str,
        sd_mounted: bool,
    ) -> usize {
        let sid = profile.server_id();
        let label = profile.tree_label();
        let seq = self.next_use_seq();

        let mut shared = self.ssh_key.borrow_mut();
        let ssh_key = match &*shared {
            Some(key) if **key == *ssh_key => key.clone(),
            _ => shared.insert(ssh_key.into()).clone(),
        };
        drop(shared);
        let connect = WorkerCmd::Connect { profile, ssh_key, sd_mounted };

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
                let _ = slot.cmd_ch.try_send(connect);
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
        slot.restart(connect);
        idx
    }

    pub fn update_label(&self, server_id: ServerId, new_label: String) {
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
                Some(ControlIncoming::Event(event)) => self.slot.record_control_event(event),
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
        let hello = encode_control_hello("other", "picocalc");
        self.ws.send_text(&hello).await.map_err(|_| ())?;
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
enum DataOpener<'t, 'c, 'buf> {
    Ssh(&'t SshTunnel<'c, 'buf>),
    Tcp { dialer: Dialer, endpoint: IpEndpoint, host_header: String },
}

impl<'c> DataOpener<'_, 'c, '_> {
    /// Whether unread terminal output also holds up the control stream.
    const fn shares_transport(&self) -> bool {
        matches!(self, Self::Ssh(_))
    }

    async fn open(&self) -> Result<WsClient<'c>, NetError> {
        let (stream, host_header) = match self {
            Self::Ssh(tunnel) => (Stream::Ssh(tunnel.open_dial_stdio().await?), "localhost"),
            Self::Tcp { dialer, endpoint, host_header } => {
                let socket = dialer.dial(*endpoint).await?;
                (Stream::Tcp(socket), host_header.as_str())
            }
        };
        WsClient::connect_stream(
            stream,
            host_header,
            DATA_PATH,
            DATA_SUBPROTOCOL,
            DATA_READ_BUF,
            mask_seed() ^ 0x1357_9BDF,
            room::inflater(),
        )
        .await
    }
}

async fn close_data_ws(ws: WsClient<'_>) {
    if let Stream::Ssh(channel) = ws.into_inner() {
        let _ = with_timeout(Duration::from_secs(2), channel.close_channel()).await;
    }
}

/// Terminal output on its way to the app, which takes it from [`ServerSlot::data_ch`].
pub struct Output<'a> {
    slot: &'a ServerSlot,
    /// What `data_ch` has no room for.
    pub waiting: VecDeque<DataPoll>,
}

impl<'a> Output<'a> {
    pub const fn new(slot: &'a ServerSlot) -> Self {
        Self { slot, waiting: VecDeque::new() }
    }

    /// Moves it to the app while that has room.
    pub fn flush(&mut self) {
        while let Some(item) = self.waiting.pop_front() {
            if let Err(TrySendError::Full(item)) = self.slot.data_ch.try_send(item) {
                self.waiting.push_front(item);
                return;
            }
        }
    }

    /// Waits until [`Self::flush`] can move something. Unlike `data_ch.send(item)`, dropping this
    /// future in a `select` loses nothing.
    pub async fn can_move(&self) {
        if self.waiting.is_empty() {
            core::future::pending::<()>().await;
        }
        core::future::poll_fn(|cx| self.slot.data_ch.poll_ready_to_send(cx)).await;
    }

    /// How much of it waits.
    pub fn bytes(&self) -> usize {
        let len = |item: &DataPoll| if let DataPoll::Chunk(chunk) = item { chunk.len() } else { 0 };
        self.waiting.iter().map(len).sum()
    }

    /// Tells the app, after all the output, that there is no more.
    pub fn end(&mut self) {
        self.waiting.push_back(DataPoll::Closed);
        self.slot.status.borrow_mut().data_open = false;
    }

    /// Drops all of it, as the stream is closed.
    pub fn clear(&mut self) {
        self.waiting.clear();
        self.slot.drain_data_channel();
        self.slot.data_lost.set(false);
        self.slot.dropped_history.set(0);
        self.slot.status.borrow_mut().data_open = false;
    }
}

/// The stream of terminal output, if one is open.
struct DataStream<'a, 'c> {
    ws: Option<WsClient<'c>>,
    output: Output<'a>,
}

impl DataStream<'_, '_> {
    /// Passes on what has arrived, until so many bytes wait for the app.
    async fn pass_on(&mut self, max: usize) {
        let slot = self.output.slot;
        loop {
            self.output.flush();
            if self.output.bytes() >= max {
                return;
            }
            let Some(ws) = &mut self.ws else {
                return;
            };
            let event = ws.next_output();
            slot.dropped_history.set(ws.dropped_history());
            match event {
                Ok(None) => return,
                Ok(Some(StreamEvent::Ping(ping))) => ws.send_pong(ping).await,
                Ok(Some(StreamEvent::Output(chunk))) => {
                    if !slot.data_lost.get() {
                        self.output.waiting.push_back(DataPoll::Chunk(chunk));
                    }
                }
                Ok(Some(StreamEvent::Close)) | Err(_) => self.end(),
            }
        }
    }

    /// Waits until [`Self::pass_on`] has something to do. Reads no more while the app has no room.
    async fn wait(&mut self) {
        if !self.output.waiting.is_empty() {
            self.output.can_move().await;
        } else if let Some(ws) = &mut self.ws {
            if ws.fill().await.is_err() {
                self.end();
            }
        } else {
            core::future::pending::<()>().await;
        }
    }

    /// The server closed it, or it broke.
    fn end(&mut self) {
        self.ws = None;
        self.output.end();
    }

    async fn close(&mut self) {
        self.output.clear();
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
    control: &mut Control<'_, '_>,
    data: &mut DataStream<'_, '_>,
    shares_transport: bool,
    id: u64,
    method: &str,
    params: &str,
) -> Result<Range<usize>, RpcError> {
    let slot = data.output.slot;
    let text = encode_control_request(id, method, params);
    control.ws.send_text(&text).await.map_err(|_| RpcError::ControlLost)?;

    let deadline = Instant::now() + ANSWER_TIMEOUT;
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

        // The app moves output from `data_ch` to PSRAM while it waits for this RPC, so little waits.
        data.pass_on(MAX_PENDING_DATA).await;
        let full = data.output.bytes() >= MAX_PENDING_DATA;
        let read_data = async {
            match data.ws.as_mut() {
                Some(ws) if !full => ws.fill().await,
                // Over SSH, output left unread would block the response as well. But first the
                // app gets a chance to make room.
                Some(ws) if shares_transport => {
                    Timer::after(FULL_WAIT).await;
                    ws.fill().await
                }
                _ => core::future::pending().await,
            }
        };
        let read = select3(control.ws.fill(), read_data, data.output.can_move());
        match with_timeout(deadline - now, read).await {
            Err(_) => return Err(RpcError::Failed),
            Ok(Either3::First(Err(_))) => return Err(RpcError::ControlLost),
            Ok(Either3::Second(Err(_))) => data.end(),
            // The app has to open the stream again, but that beats a stuck connection.
            Ok(Either3::Second(Ok(()))) if full => {
                data.output.waiting.clear();
                slot.drain_data_channel();
                slot.data_lost.set(true);
            }
            Ok(_) => {}
        }
    }
}

async fn open_data_stream_pumped<'c>(
    opener: &DataOpener<'_, 'c, '_>,
    control: &mut Control<'_, '_>,
    ticket: &str,
) -> Result<WsClient<'c>, ()> {
    let open_fut = async {
        let mut ws = opener.open().await.map_err(|_| ())?;
        let hello = encode_data_hello(ticket).map_err(|_| ())?;
        let mut welcome = [0; 64];
        let ok = ws.send_binary(&hello).await.is_ok()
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
    mut control: Control<'_, '_>,
    opener: DataOpener<'_, '_, '_>,
) -> Result<Option<WorkerCmd>, SshFailReason> {
    let slot = control.slot;
    if control.greet().await.is_err() {
        return Err(SshFailReason::RexHelloFailed);
    }

    slot.set_state(ServerConnState::Connected);
    let mut data = DataStream { ws: None, output: Output::new(slot) };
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
    let slot = data.output.slot;
    let mut next_id: u64 = 1;
    loop {
        // One chunk that the app has no room for is enough to stop reading.
        data.pass_on(1).await;
        let next = select3(slot.cmd_ch.receive(), control.ws.fill(), data.wait());
        let cmd = match next.await {
            Either3::First(cmd) => cmd,
            Either3::Second(Ok(())) => {
                let failed = |reason: Text| SshFailReason::Detail(reason.into());
                control.take_events().await.map_err(failed)?;
                continue;
            }
            Either3::Second(Err(_)) => {
                return Err(SshFailReason::Detail(text::CONNECTION_LOST.into()));
            }
            Either3::Third(()) => continue,
        };
        match cmd {
            WorkerCmd::Disconnect => return Ok(None),
            WorkerCmd::Connect { .. } => return Ok(Some(cmd)),
            WorkerCmd::Rpc { call, method, params } => {
                let shares = opener.shares_transport();
                let res = exec_control_rpc(control, data, shares, next_id, method, &params).await;
                next_id += 1;
                let lost = matches!(res, Err(RpcError::ControlLost));
                slot.answer(pool, control.inbox, call, res.map_err(|_| ()));
                if lost {
                    return Err(SshFailReason::Detail(text::CONTROL_LOST.into()));
                }
            }
            WorkerCmd::OpenData { request: ticket } => {
                data.close().await;
                let result = open_data_stream_pumped(opener, control, &ticket).await;
                slot.open_data_resp.signal(result.map(|ws| {
                    data.ws = Some(ws);
                    slot.status.borrow_mut().data_open = true;
                }));
            }
            WorkerCmd::CloseData => {
                data.close().await;
                slot.close_data_done.signal(());
            }
            WorkerCmd::Write(_) => {}
        }
    }
}

/// The control stream of a Rex server.
async fn open_control<'c>(
    stream: Stream<'c>,
    host_header: &str,
    slot_idx: usize,
) -> Result<WsClient<'c>, NetError> {
    WsClient::connect_stream(
        stream,
        host_header,
        CONTROL_PATH,
        CONTROL_SUBPROTOCOL,
        CTRL_READ_BUF,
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
    profile: RexServerProfile,
    ssh_key: Rc<str>,
    sd_mounted: bool,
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
    if let Some(ws_addr) = profile.ws_addr() {
        let endpoint = parse_ipv4_endpoint_with_default_port(ws_addr, 7297)
            .map_err(|_| SshFailReason::Detail(text::BAD_WS_HOST.into()))?;
        let connect = async {
            let stream = Stream::Tcp(dialer.dial(endpoint).await?);
            open_control(stream, ws_addr, slot_idx).await
        };
        let ctrl_ws = match select(connect, slot.cmd_ch.receive()).await {
            Either::First(connected) => connected
                .map_err(|err: NetError| SshFailReason::Detail(err.describe().to_string()))?,
            Either::Second(interrupt) => return Ok(Some(interrupt)),
        };
        let opener = DataOpener::Tcp { dialer, endpoint, host_header: String::from(ws_addr) };
        return serve_connected_slot(pool, Control { slot, ws: ctrl_ws, inbox }, opener).await;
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
        key: &ssh_key,
        host_key: &profile.host_key,
        sd_mounted,
        cmd: if herdr_core { HC_CONNECT_CMD } else { DEFAULT_DIAL_STDIO_CMD },
    };
    run_ssh_tunnel(sock, ssh_cfg, &mut ssh_in, &mut ssh_out, async |tunnel| {
        let ctrl_io = tunnel.open_dial_stdio().await.map_err(|error| match error {
            NetError::Timeout => SshFailReason::ChannelTimeout,
            _ => SshFailReason::ChannelFailed,
        })?;
        if herdr_core {
            return serve_herdr_slot(pool, slot, ctrl_io, inbox, lines).await;
        }
        let ctrl_ws = open_control(Stream::Ssh(ctrl_io), "localhost", slot_idx).await;
        let ctrl_ws = ctrl_ws.map_err(|error| match error {
            NetError::HandshakeTimeout | NetError::Timeout => SshFailReason::WsHandshakeTimeout,
            _ => SshFailReason::WsHandshakeFailed,
        })?;
        let control = Control { slot, ws: ctrl_ws, inbox };
        serve_connected_slot(pool, control, DataOpener::Ssh(&tunnel)).await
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
    let mut inbox = Inbox::new(psram.clone(), slot_idx);
    let mut lines = Inbox::for_lines(psram, slot_idx);
    let mut pending_cmd: Option<WorkerCmd> = None;

    loop {
        let cmd = match pending_cmd.take() {
            Some(c) => c,
            None => slot.cmd_ch.receive().await,
        };

        let (profile, ssh_key, sd_mounted) = match cmd {
            WorkerCmd::Connect { profile, ssh_key, sd_mounted } => (profile, ssh_key, sd_mounted),
            WorkerCmd::Disconnect => {
                slot.set_state(ServerConnState::Disconnected);
                continue;
            }
            WorkerCmd::Rpc { call, .. } => {
                slot.answer(pool, &mut inbox, call, Err(()));
                continue;
            }
            WorkerCmd::Write(_) => continue,
            WorkerCmd::OpenData { .. } => {
                slot.open_data_resp.signal(Err(()));
                continue;
            }
            WorkerCmd::CloseData => {
                slot.close_data_done.signal(());
                continue;
            }
        };

        // In a block, as each worker would keep what is left of the result during the pause below.
        let state = {
            // With its buffers this is most of the task, so each server has its memory from the start.
            let inboxes = (&mut inbox, &mut lines);
            let ended =
                run_server(pool, slot_idx, inboxes, dialer, profile, ssh_key, sd_mounted).await;
            // Release any active data state.
            slot.drain_data_channel();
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
