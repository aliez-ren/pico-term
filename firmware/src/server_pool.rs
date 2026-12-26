//! Multi-server RP2350 Embassy connection pool (`MAX_CONCURRENT_SERVERS = 5`).
//!
//! Each worker task independently maintains one encrypted SSH (`sunset`) or plain TCP
//! WebSocket tunnel + `/api/control` heartbeat & event stream, while sharing a single
//! active `/api/data` terminal stream across the device. I/O buffers (~14.5 KiB per SSH
//! server) are allocated fallibly on the heap only while a slot is active.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use embassy_futures::select::{Either, Either3, select, select3};
use embassy_net::tcp::TcpSocket;
use embassy_net::{IpEndpoint, Stack};
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::channel::{Channel, TrySendError};
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_io_async::{Read, Write};
use serde_json::Value;
use sunset_async::ChanInOut;

use pico_rex_core::app::DataPoll;
use pico_rex_core::config::{RexServerProfile, ServerKind};
use pico_rex_core::protocol::{
    CONTROL_PATH, CONTROL_SUBPROTOCOL, ControlIncoming, DATA_PATH, DATA_SUBPROTOCOL,
    RexNotification, ServerConnState, decode_control_incoming, decode_data_welcome,
    encode_control_hello, encode_control_request, encode_data_hello, parse_rex_notification,
};
use pico_rex_core::ws::WsMessage;

use crate::herdr_client::serve_herdr_slot;
use crate::ssh::{
    DEFAULT_DIAL_STDIO_CMD, HC_CONNECT_CMD, SshConfig, SshFailReason, SshTunnel, run_ssh_tunnel,
};
use crate::ws_client::{NetError, WsClient, parse_ipv4_endpoint_with_default_port};

/// Maximum simultaneous Rex server connections kept alive in RP2350 SRAM.
pub const MAX_CONCURRENT_SERVERS: usize = 5;

/// Heap buffers for reads from the control and data WebSockets.
const CTRL_READ_BUF: usize = 1024;
const DATA_READ_BUF: usize = 2048;

/// TCP receive buffer of connections that carry terminal output: the most that can arrive per
/// round trip.
const STREAM_TCP_RX_BUF: usize = 8 * 1024;

/// Terminal output held in SRAM during an RPC. Little builds up until the app's queue in PSRAM is
/// full: the app empties `data_ch` into it faster than output arrives.
const MAX_PENDING_DATA: usize = 8 * 1024;

/// herdr-core sends at most 256 KiB of a stream that we did not say to have consumed. It hears of
/// it in steps of this size.
pub const LIVE_CREDIT_STEP: u32 = 32 * 1024;

#[derive(Debug)]
pub enum WorkerCmd {
    Connect {
        profile: RexServerProfile,
        ssh_key: String,
        sd_mounted: bool,
    },
    Disconnect,
    Rpc {
        method: String,
        payload: Value,
    },
    /// See `PlatformHal::open_data_stream`.
    OpenData {
        request: String,
    },
    CloseData,
    /// Input for the terminal stream (herdr-core only, like the next one).
    Write(Vec<u8>),
    /// Fetches history into `ServerPool::history_ch`, and answers on `rpc_resp`.
    OpenHistory {
        request: String,
        generation: u8,
    },
}

#[derive(Debug)]
pub enum RpcReply {
    Value(Value),
    /// The whole message from herdr-core.
    Json(Vec<u8>),
}

/// Part of the history that `WorkerCmd::OpenHistory` with this generation asked for.
#[derive(Debug)]
pub enum HistoryItem {
    Text(u8, Vec<u8>),
    /// Whether all of it came.
    End(u8, bool),
}

#[derive(Clone)]
pub struct SlotStatus {
    pub server_id: String,
    pub label: String,
    pub conn_state: ServerConnState,
    pub has_event: bool,
    pub notifications: Vec<RexNotification>,
    pub last_error: Option<String>,
    pub last_used: u64,
    pub data_open: bool,
}

impl SlotStatus {
    const fn empty() -> Self {
        Self {
            server_id: String::new(),
            label: String::new(),
            conn_state: ServerConnState::Disconnected,
            has_event: false,
            notifications: Vec::new(),
            last_error: None,
            last_used: 0,
            data_open: false,
        }
    }
}

pub struct ServerSlot {
    pub cmd_ch: Channel<NoopRawMutex, WorkerCmd, 4>,
    pub rpc_resp: Signal<NoopRawMutex, Result<RpcReply, ()>>,
    pub open_data_resp: Signal<NoopRawMutex, Result<(), ()>>,
    pub close_data_done: Signal<NoopRawMutex, ()>,
    pub data_ch: Channel<NoopRawMutex, DataPoll, 6>,
    /// Terminal output was dropped. All of it is until the data stream is closed, as a new
    /// snapshot has to replace it.
    pub data_lost: Cell<bool>,
    pub status: RefCell<SlotStatus>,
}

impl ServerSlot {
    pub const fn new() -> Self {
        Self {
            cmd_ch: Channel::new(),
            rpc_resp: Signal::new(),
            open_data_resp: Signal::new(),
            close_data_done: Signal::new(),
            data_ch: Channel::new(),
            data_lost: Cell::new(false),
            status: RefCell::new(SlotStatus::empty()),
        }
    }

    pub fn snapshot(&self) -> SlotStatus {
        self.status.borrow().clone()
    }

    pub fn take_event_flag(&self) -> bool {
        let mut st = self.status.borrow_mut();
        let ev = st.has_event;
        st.has_event = false;
        ev
    }

    pub fn record_control_event(&self, payload: &Value) {
        let mut st = self.status.borrow_mut();
        st.has_event = true;
        let notif = parse_rex_notification(&st.server_id, payload);
        drop(st);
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

    pub fn take_notifications(&self) -> Vec<RexNotification> {
        core::mem::take(&mut self.status.borrow_mut().notifications)
    }

    pub fn drain_data_channel(&self) {
        while self.data_ch.try_receive().is_ok() {}
    }
}

pub struct ServerPool {
    pub slots: [ServerSlot; MAX_CONCURRENT_SERVERS],
    pub history_ch: Channel<NoopRawMutex, HistoryItem, 4>,
    /// Bytes of the open terminal stream that the app took and herdr-core does not know of yet.
    pub live_consumed: Cell<u32>,
    /// Set when they reach [`LIVE_CREDIT_STEP`].
    pub live_credit: Signal<NoopRawMutex, ()>,
    use_counter: RefCell<u64>,
}

impl ServerPool {
    pub const fn new() -> Self {
        Self {
            slots: [const { ServerSlot::new() }; MAX_CONCURRENT_SERVERS],
            history_ch: Channel::new(),
            live_consumed: Cell::new(0),
            live_credit: Signal::new(),
            use_counter: RefCell::new(0),
        }
    }

    /// Notes that the app took `bytes` of the open terminal stream.
    pub fn consume_live(&self, bytes: usize) {
        let consumed = self.live_consumed.get().saturating_add(bytes as u32);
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

    pub fn find_slot_by_id(&self, server_id: &str) -> Option<usize> {
        self.slots
            .iter()
            .position(|s| s.status.borrow().server_id == server_id)
    }

    /// Starts (or ensures) connection to `profile` in a slot.
    /// Returns the slot index assigned.
    pub fn start_connect(
        &self,
        profile: RexServerProfile,
        ssh_key: String,
        sd_mounted: bool,
    ) -> usize {
        let sid = profile.server_id();
        let label = profile.tree_label();
        let seq = self.next_use_seq();

        // 1. Reuse existing slot for the same endpoint if already present.
        if let Some(idx) = self.find_slot_by_id(&sid) {
            let need_connect = {
                let mut st = self.slots[idx].status.borrow_mut();
                st.label = label;
                st.last_used = seq;
                matches!(
                    st.conn_state,
                    ServerConnState::Disconnected | ServerConnState::Error(_)
                )
            };
            if need_connect {
                let mut st = self.slots[idx].status.borrow_mut();
                st.conn_state = ServerConnState::Connecting;
                st.last_error = None;
                st.has_event = true;
                drop(st);
                let _ = self.slots[idx].cmd_ch.try_send(WorkerCmd::Connect {
                    profile,
                    ssh_key,
                    sd_mounted,
                });
            }
            return idx;
        }

        // 2. Pick an idle/disconnected slot, or evict the least-recently-used non-data slot.
        let idx = self
            .slots
            .iter()
            .position(|s| {
                let st = s.status.borrow();
                st.server_id.is_empty()
                    || matches!(
                        st.conn_state,
                        ServerConnState::Disconnected | ServerConnState::Error(_)
                    )
            })
            .unwrap_or_else(|| {
                (0..MAX_CONCURRENT_SERVERS)
                    .filter(|&i| !self.slots[i].status.borrow().data_open)
                    .min_by_key(|&i| self.slots[i].status.borrow().last_used)
                    .unwrap_or(0)
            });

        {
            let mut st = self.slots[idx].status.borrow_mut();
            st.server_id = sid;
            st.label = label;
            st.conn_state = ServerConnState::Connecting;
            st.last_error = None;
            st.has_event = true;
            st.last_used = seq;
            st.data_open = false;
        }
        self.slots[idx].drain_data_channel();
        // Flush stale pending commands if any before sending Connect.
        while self.slots[idx].cmd_ch.try_receive().is_ok() {}
        let _ = self.slots[idx].cmd_ch.try_send(WorkerCmd::Connect {
            profile,
            ssh_key,
            sd_mounted,
        });
        idx
    }

    pub fn update_label(&self, server_id: &str, new_label: String) {
        if let Some(idx) = self.find_slot_by_id(server_id) {
            let mut st = self.slots[idx].status.borrow_mut();
            if st.label != new_label {
                st.label = new_label;
                st.has_event = true;
            }
        }
    }

    pub fn disconnect_slot(&self, idx: usize) {
        if idx >= MAX_CONCURRENT_SERVERS {
            return;
        }
        {
            let mut st = self.slots[idx].status.borrow_mut();
            st.server_id.clear();
            st.label.clear();
            st.conn_state = ServerConnState::Disconnected;
            st.last_error = None;
            st.has_event = true;
            st.data_open = false;
        }
        self.slots[idx].drain_data_channel();
        while self.slots[idx].cmd_ch.try_receive().is_ok() {}
        let _ = self.slots[idx].cmd_ch.try_send(WorkerCmd::Disconnect);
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

fn alloc_zeroed_box(len: usize) -> Result<Box<[u8]>, ()> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| ())?;
    v.resize(len, 0);
    Ok(v.into_boxed_slice())
}

#[allow(async_fn_in_trait)]
trait DataOpener {
    type Stream: Read + Write;
    /// Whether unread terminal output also holds up the control stream.
    const SHARES_TRANSPORT: bool;
    async fn open_data_ws(&mut self) -> Result<WsClient<Self::Stream>, NetError>;
    async fn close_data_ws(&mut self, ws: WsClient<Self::Stream>);
}

struct SshDataOpener<'t, 'c, 'buf> {
    tunnel: &'t SshTunnel<'c, 'buf>,
}

impl<'c, 'buf> DataOpener for SshDataOpener<'_, 'c, 'buf> {
    type Stream = ChanInOut<'c>;
    const SHARES_TRANSPORT: bool = true;

    async fn open_data_ws(&mut self) -> Result<WsClient<Self::Stream>, NetError> {
        let io = self.tunnel.open_dial_stdio().await?;
        WsClient::connect_stream(
            io,
            "localhost",
            DATA_PATH,
            DATA_SUBPROTOCOL,
            96 * 1024,
            DATA_READ_BUF,
            (Instant::now().as_ticks() as u32) ^ 0x1357_9BDF,
        )
        .await
    }

    async fn close_data_ws(&mut self, ws: WsClient<Self::Stream>) {
        let _ = with_timeout(Duration::from_secs(2), ws.into_inner().close_channel()).await;
    }
}

struct HeapTcpDataOpener {
    stack: Stack<'static>,
    endpoint: IpEndpoint,
    host_header: String,
}

impl DataOpener for HeapTcpDataOpener {
    type Stream = OwnedTcpSocket;
    const SHARES_TRANSPORT: bool = false;

    async fn open_data_ws(&mut self) -> Result<WsClient<Self::Stream>, NetError> {
        let mut owned = OwnedTcpSocket::try_new(self.stack)?;
        owned.connect(self.endpoint).await?;
        WsClient::connect_stream(
            owned,
            &self.host_header,
            DATA_PATH,
            DATA_SUBPROTOCOL,
            96 * 1024,
            DATA_READ_BUF,
            (Instant::now().as_ticks() as u32) ^ 0x1357_9BDF,
        )
        .await
    }

    async fn close_data_ws(&mut self, ws: WsClient<Self::Stream>) {
        drop(ws);
    }
}

struct OwnedTcpSocket {
    sock: TcpSocket<'static>,
    _rx: Box<[u8]>,
    _tx: Box<[u8]>,
}

impl OwnedTcpSocket {
    fn try_new(stack: Stack<'static>) -> Result<Self, NetError> {
        let mut rx = alloc_zeroed_box(STREAM_TCP_RX_BUF).map_err(|_| NetError::Io)?;
        let mut tx = alloc_zeroed_box(1024).map_err(|_| NetError::Io)?;
        let rx_slice: &'static mut [u8] =
            unsafe { core::slice::from_raw_parts_mut(rx.as_mut_ptr(), rx.len()) };
        let tx_slice: &'static mut [u8] =
            unsafe { core::slice::from_raw_parts_mut(tx.as_mut_ptr(), tx.len()) };
        let sock = TcpSocket::new(stack, rx_slice, tx_slice);
        Ok(Self {
            sock,
            _rx: rx,
            _tx: tx,
        })
    }

    async fn connect(&mut self, endpoint: IpEndpoint) -> Result<(), NetError> {
        self.sock.set_keep_alive(Some(Duration::from_secs(15)));
        self.sock.set_timeout(Some(Duration::from_secs(60)));
        self.sock.set_nagle_enabled(false);
        with_timeout(Duration::from_secs(8), self.sock.connect(endpoint))
            .await
            .map_err(|_| NetError::ConnectTimeout)?
            .map_err(|_| NetError::Connect)
    }
}

impl embedded_io_async::ErrorType for OwnedTcpSocket {
    type Error = embassy_net::tcp::Error;
}

impl Read for OwnedTcpSocket {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        self.sock.read(buf).await
    }
}

impl Write for OwnedTcpSocket {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        self.sock.write(buf).await
    }

    async fn flush(&mut self) -> Result<(), Self::Error> {
        self.sock.flush().await
    }
}

/// Moves queued terminal output to the app while it has room.
pub fn flush_pending_data(slot: &ServerSlot, pending_data: &mut VecDeque<DataPoll>) {
    while let Some(item) = pending_data.pop_front() {
        if let Err(TrySendError::Full(item)) = slot.data_ch.try_send(item) {
            pending_data.push_front(item);
            return;
        }
    }
}

/// Waits until [`flush_pending_data`] can move something. Unlike `data_ch.send(item)`, dropping
/// this future in a `select` loses nothing.
pub async fn pending_data_can_move(slot: &ServerSlot, pending_data: &VecDeque<DataPoll>) {
    if pending_data.is_empty() {
        core::future::pending::<()>().await;
    }
    core::future::poll_fn(|cx| slot.data_ch.poll_ready_to_send(cx)).await
}

enum RpcError {
    /// The server refused the request or did not answer in time.
    Failed,
    /// The control stream ended or lost bytes, so no later response can be read from it either.
    ControlLost,
}

async fn exec_control_rpc<C: Read + Write, D: DataOpener>(
    ctrl_ws: &mut WsClient<C>,
    data_ws: &mut Option<WsClient<D::Stream>>,
    pending_data: &mut VecDeque<DataPoll>,
    next_id: &mut u64,
    method: &str,
    payload: &Value,
    slot: &ServerSlot,
) -> Result<Value, RpcError> {
    let id = *next_id;
    *next_id += 1;
    let (id_str, text) =
        encode_control_request(id, method, payload).map_err(|_| RpcError::Failed)?;
    ctrl_ws
        .send_text(&text)
        .await
        .map_err(|_| RpcError::ControlLost)?;

    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        loop {
            match ctrl_ws
                .try_pop_message()
                .map_err(|_| RpcError::ControlLost)?
            {
                Some(WsMessage::Ping(p)) => ctrl_ws.send_pong(&p).await,
                Some(WsMessage::Text(txt)) => match decode_control_incoming(&txt) {
                    Ok(ControlIncoming::Response {
                        id: resp_id,
                        payload,
                        error,
                        ..
                    }) if resp_id == id_str => {
                        if error.is_some() {
                            return Err(RpcError::Failed);
                        }
                        return Ok(payload.unwrap_or(Value::Null));
                    }
                    Ok(ControlIncoming::Event { payload, .. }) => {
                        slot.record_control_event(&payload);
                    }
                    _ => {}
                },
                Some(WsMessage::Close(_)) => return Err(RpcError::ControlLost),
                Some(_) => {}
                None => break,
            }
        }

        let now = Instant::now();
        if now >= deadline {
            return Err(RpcError::Failed);
        }

        // The app moves output from `data_ch` to PSRAM while it waits for this RPC, so
        // `pending_data` stays short.
        flush_pending_data(slot, pending_data);
        let queued: usize = pending_data
            .iter()
            .map(|p| match p {
                DataPoll::Chunk(c) => c.len(),
                _ => 0,
            })
            .sum();
        let full = queued >= MAX_PENDING_DATA;
        let read_data = async {
            match data_ws.as_mut() {
                // Over SSH, output left unread would block the response as well.
                Some(dws) if !full || D::SHARES_TRANSPORT => dws.read_raw_into_decoder().await,
                _ => core::future::pending().await,
            }
        };
        match with_timeout(
            deadline - now,
            select3(
                ctrl_ws.read_raw_into_decoder(),
                read_data,
                pending_data_can_move(slot, pending_data),
            ),
        )
        .await
        {
            Err(_) => return Err(RpcError::Failed),
            Ok(Either3::First(Ok(_)) | Either3::Third(())) => {}
            Ok(Either3::First(Err(_))) => return Err(RpcError::ControlLost),
            Ok(Either3::Second(Ok(_))) => {
                while let Some(dws) = data_ws.as_mut() {
                    match dws.try_pop_stream_event() {
                        Ok(Some(WsMessage::Ping(p))) => dws.send_pong(&p).await,
                        Ok(Some(WsMessage::Binary(_))) if slot.data_lost.get() => {}
                        // The app has to open the stream again, but that beats a stuck connection.
                        Ok(Some(WsMessage::Binary(_))) if full => {
                            pending_data.clear();
                            slot.drain_data_channel();
                            slot.data_lost.set(true);
                        }
                        Ok(Some(WsMessage::Binary(chunk))) => {
                            pending_data.push_back(DataPoll::Chunk(chunk));
                        }
                        Ok(Some(WsMessage::Close(_))) | Err(_) => {
                            pending_data.push_back(DataPoll::Closed);
                            *data_ws = None;
                        }
                        Ok(Some(_)) => {}
                        Ok(None) => break,
                    }
                }
            }
            Ok(Either3::Second(Err(_))) => {
                pending_data.push_back(DataPoll::Closed);
                *data_ws = None;
            }
        }
    }
}

async fn open_data_stream_pumped<C: Read + Write, D: DataOpener>(
    opener: &mut D,
    ctrl_ws: &mut WsClient<C>,
    ticket: &str,
    slot: &ServerSlot,
) -> Result<WsClient<D::Stream>, ()> {
    let open_fut = async {
        let mut ws = opener.open_data_ws().await.map_err(|_| ())?;
        let hello = encode_data_hello(ticket).map_err(|_| ())?;
        if ws.send_binary(&hello).await.is_err() {
            opener.close_data_ws(ws).await;
            return Err(());
        }
        let ok = matches!(
            ws.recv().await,
            Ok(WsMessage::Binary(b)) if decode_data_welcome(&b).is_ok()
        );
        if !ok {
            opener.close_data_ws(ws).await;
            return Err(());
        }
        Ok(ws)
    };

    let ctrl_pump = async {
        loop {
            match ctrl_ws.read_raw_into_decoder().await {
                Ok(_) => {
                    while let Ok(Some(msg)) = ctrl_ws.try_pop_message() {
                        match msg {
                            WsMessage::Ping(p) => ctrl_ws.send_pong(&p).await,
                            WsMessage::Text(txt) => {
                                if let Ok(ControlIncoming::Event { payload, .. }) =
                                    decode_control_incoming(&txt)
                                {
                                    slot.record_control_event(&payload);
                                }
                            }
                            WsMessage::Close(_) => return,
                            _ => {}
                        }
                    }
                }
                Err(_) => return,
            }
        }
    };

    match select(open_fut, ctrl_pump).await {
        Either::First(Ok(ws)) => Ok(ws),
        _ => Err(()),
    }
}

/// Runs the connected `/api/control` + optional `/api/data` actor loop for one slot.
/// Returns `Ok(Some(cmd))` if interrupted by a newer `Connect` command, `Ok(None)` on
/// explicit `Disconnect`, or `Err(reason)` if the transport dropped.
async fn serve_connected_slot<C: Read + Write, D: DataOpener>(
    slot: &ServerSlot,
    mut ctrl_ws: WsClient<C>,
    opener: &mut D,
) -> Result<Option<WorkerCmd>, SshFailReason> {
    let hello = encode_control_hello("other", Some("picocalc"), None);
    if ctrl_ws.send_text(&hello).await.is_err() {
        return Err(SshFailReason::RexHelloFailed);
    }
    let welcome_ok = matches!(
        ctrl_ws.recv().await,
        Ok(WsMessage::Text(t)) if matches!(decode_control_incoming(&t), Ok(ControlIncoming::Welcome(_)))
    );
    if !welcome_ok {
        return Err(SshFailReason::RexHelloFailed);
    }

    {
        let mut st = slot.status.borrow_mut();
        st.conn_state = ServerConnState::Connected;
        st.last_error = None;
        st.has_event = true;
        st.data_open = false;
    }

    let mut next_id: u64 = 1;
    let mut data_ws: Option<WsClient<D::Stream>> = None;
    let mut pending_data: VecDeque<DataPoll> = VecDeque::new();

    let close_active_data = async |dws: &mut Option<WsClient<D::Stream>>,
                                   op: &mut D,
                                   pd: &mut VecDeque<DataPoll>| {
        pd.clear();
        slot.drain_data_channel();
        slot.data_lost.set(false);
        slot.status.borrow_mut().data_open = false;
        if let Some(mut ws) = dws.take() {
            ws.send_close().await;
            op.close_data_ws(ws).await;
        }
    };

    loop {
        // Flush already-decoded data chunks into `slot.data_ch` while room is available.
        flush_pending_data(slot, &mut pending_data);

        // Also pop any already-buffered stream events from `data_ws` if queue has room.
        if pending_data.is_empty()
            && let Some(dws) = data_ws.as_mut()
        {
            while pending_data.len() < 4 {
                match dws.try_pop_stream_event() {
                    Ok(Some(WsMessage::Ping(p))) => dws.send_pong(&p).await,
                    Ok(Some(WsMessage::Binary(_))) if slot.data_lost.get() => {}
                    Ok(Some(WsMessage::Binary(bytes))) => {
                        if let Err(TrySendError::Full(ret)) =
                            slot.data_ch.try_send(DataPoll::Chunk(bytes))
                        {
                            pending_data.push_back(ret);
                            break;
                        }
                    }
                    Ok(Some(WsMessage::Close(_))) | Err(_) => {
                        pending_data.push_back(DataPoll::Closed);
                        data_ws = None;
                        slot.status.borrow_mut().data_open = false;
                        break;
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                }
            }
        }

        // Select concurrently across: commands, control WS, and (data WS or data_ch backpressure).
        enum Step {
            Cmd(WorkerCmd),
            CtrlRead(Result<usize, NetError>),
            DataRead(Result<usize, NetError>),
            DataFlushed,
        }

        let step = if !pending_data.is_empty() {
            match select3(
                slot.cmd_ch.receive(),
                ctrl_ws.read_raw_into_decoder(),
                pending_data_can_move(slot, &pending_data),
            )
            .await
            {
                Either3::First(c) => Step::Cmd(c),
                Either3::Second(r) => Step::CtrlRead(r),
                Either3::Third(()) => Step::DataFlushed,
            }
        } else if let Some(dws) = data_ws.as_mut() {
            match select3(
                slot.cmd_ch.receive(),
                ctrl_ws.read_raw_into_decoder(),
                dws.read_raw_into_decoder(),
            )
            .await
            {
                Either3::First(c) => Step::Cmd(c),
                Either3::Second(r) => Step::CtrlRead(r),
                Either3::Third(r) => Step::DataRead(r),
            }
        } else {
            match select(slot.cmd_ch.receive(), ctrl_ws.read_raw_into_decoder()).await {
                Either::First(c) => Step::Cmd(c),
                Either::Second(r) => Step::CtrlRead(r),
            }
        };

        match step {
            Step::DataFlushed => {}
            Step::CtrlRead(Ok(_)) => loop {
                {
                    let msg = match ctrl_ws.try_pop_message() {
                        Ok(Some(msg)) => msg,
                        Ok(None) => break,
                        Err(_) => {
                            close_active_data(&mut data_ws, opener, &mut pending_data).await;
                            return Err(SshFailReason::Detail(String::from(
                                "Control stream damaged",
                            )));
                        }
                    };
                    match msg {
                        WsMessage::Ping(p) => ctrl_ws.send_pong(&p).await,
                        WsMessage::Text(txt) => {
                            if let Ok(ControlIncoming::Event { payload, .. }) =
                                decode_control_incoming(&txt)
                            {
                                slot.record_control_event(&payload);
                            }
                        }
                        WsMessage::Close(_) => {
                            close_active_data(&mut data_ws, opener, &mut pending_data).await;
                            return Err(SshFailReason::Detail(String::from("Control WS closed")));
                        }
                        _ => {}
                    }
                }
            },
            Step::CtrlRead(Err(_)) => {
                close_active_data(&mut data_ws, opener, &mut pending_data).await;
                return Err(SshFailReason::Detail(String::from("Control stream dropped")));
            }
            Step::DataRead(Ok(_)) => {
                if let Some(dws) = data_ws.as_mut() {
                    while let Ok(Some(msg)) = dws.try_pop_stream_event() {
                        match msg {
                            WsMessage::Ping(p) => dws.send_pong(&p).await,
                            WsMessage::Binary(_) if slot.data_lost.get() => {}
                            WsMessage::Binary(bytes) => {
                                if let Err(TrySendError::Full(ret)) =
                                    slot.data_ch.try_send(DataPoll::Chunk(bytes))
                                {
                                    pending_data.push_back(ret);
                                    break;
                                }
                            }
                            WsMessage::Close(_) => {
                                pending_data.push_back(DataPoll::Closed);
                                data_ws = None;
                                slot.status.borrow_mut().data_open = false;
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }
            Step::DataRead(Err(_)) => {
                pending_data.push_back(DataPoll::Closed);
                data_ws = None;
                slot.status.borrow_mut().data_open = false;
            }
            Step::Cmd(WorkerCmd::Disconnect) => {
                close_active_data(&mut data_ws, opener, &mut pending_data).await;
                ctrl_ws.send_close().await;
                return Ok(None);
            }
            Step::Cmd(cmd @ WorkerCmd::Connect { .. }) => {
                close_active_data(&mut data_ws, opener, &mut pending_data).await;
                ctrl_ws.send_close().await;
                return Ok(Some(cmd));
            }
            Step::Cmd(WorkerCmd::Rpc { method, payload }) => {
                let res = exec_control_rpc::<C, D>(
                    &mut ctrl_ws,
                    &mut data_ws,
                    &mut pending_data,
                    &mut next_id,
                    &method,
                    &payload,
                    slot,
                )
                .await;
                let lost = matches!(res, Err(RpcError::ControlLost));
                slot.rpc_resp.signal(res.map(RpcReply::Value).map_err(|_| ()));
                if lost {
                    close_active_data(&mut data_ws, opener, &mut pending_data).await;
                    return Err(SshFailReason::Detail(String::from("Control stream lost")));
                }
            }
            Step::Cmd(WorkerCmd::OpenData { request: ticket }) => {
                close_active_data(&mut data_ws, opener, &mut pending_data).await;
                let res = open_data_stream_pumped(opener, &mut ctrl_ws, &ticket, slot).await;
                match res {
                    Ok(ws) => {
                        data_ws = Some(ws);
                        slot.status.borrow_mut().data_open = true;
                        slot.open_data_resp.signal(Ok(()));
                    }
                    Err(()) => {
                        slot.open_data_resp.signal(Err(()));
                    }
                }
            }
            Step::Cmd(WorkerCmd::CloseData) => {
                close_active_data(&mut data_ws, opener, &mut pending_data).await;
                slot.close_data_done.signal(());
            }
            Step::Cmd(WorkerCmd::Write(_)) => {}
            Step::Cmd(WorkerCmd::OpenHistory { .. }) => slot.rpc_resp.signal(Err(())),
        }
    }
}

/// Long-lived Embassy worker task (pool of [`MAX_CONCURRENT_SERVERS`] instances)
/// managing one independent Rex server connection.
#[embassy_executor::task(pool_size = MAX_CONCURRENT_SERVERS)]
pub async fn server_worker_task(
    pool: &'static ServerPool,
    slot_idx: usize,
    stack: Stack<'static>,
) -> ! {
    let slot = &pool.slots[slot_idx];
    let mut pending_cmd: Option<WorkerCmd> = None;

    loop {
        let cmd = match pending_cmd.take() {
            Some(c) => c,
            None => slot.cmd_ch.receive().await,
        };

        let (profile, ssh_key, sd_mounted) = match cmd {
            WorkerCmd::Connect {
                profile,
                ssh_key,
                sd_mounted,
            } => (profile, ssh_key, sd_mounted),
            WorkerCmd::Disconnect => {
                let mut st = slot.status.borrow_mut();
                st.conn_state = ServerConnState::Disconnected;
                st.data_open = false;
                st.has_event = true;
                continue;
            }
            WorkerCmd::Rpc { .. } | WorkerCmd::OpenHistory { .. } => {
                slot.rpc_resp.signal(Err(()));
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

        let mut next_cmd_slot: Option<WorkerCmd> = None;
        let herdr_core = profile.kind == ServerKind::HerdrCore;
        let run_res: Result<(), SshFailReason> = if herdr_core && profile.is_ws() {
            Err(SshFailReason::Detail(String::from("herdr-core needs SSH, not ws://")))
        } else if let Some(ws_addr) = profile.ws_addr() {
            let ws_target = String::from(ws_addr);
            match parse_ipv4_endpoint_with_default_port(&ws_target, 7297) {
                Err(_) => Err(SshFailReason::Detail(String::from(
                    "Bad WS Host (use ws://IP:port)",
                ))),
                Ok(endpoint) => {
                    let bufs = (alloc_zeroed_box(4096), alloc_zeroed_box(1024));
                    match bufs {
                        (Ok(mut tcp_rx), Ok(mut tcp_tx)) => {
                            let ctrl_sock = TcpSocket::new(stack, &mut tcp_rx, &mut tcp_tx);
                            let connect_fut = WsClient::connect_tcp(
                                ctrl_sock,
                                endpoint,
                                &ws_target,
                                CONTROL_PATH,
                                CONTROL_SUBPROTOCOL,
                                64 * 1024,
                                CTRL_READ_BUF,
                                (Instant::now().as_ticks() as u32) ^ (slot_idx as u32 * 0x9E37),
                            );
                            match select(connect_fut, slot.cmd_ch.receive()).await {
                                Either::First(Ok(ctrl_ws)) => {
                                    let mut opener = HeapTcpDataOpener {
                                        stack,
                                        endpoint,
                                        host_header: ws_target,
                                    };
                                    match serve_connected_slot(slot, ctrl_ws, &mut opener).await {
                                        Ok(next) => {
                                            next_cmd_slot = next;
                                            Ok(())
                                        }
                                        Err(e) => Err(e),
                                    }
                                }
                                Either::First(Err(err)) => {
                                    Err(SshFailReason::Detail(err.describe().to_string()))
                                }
                                Either::Second(interrupt) => {
                                    next_cmd_slot = Some(interrupt);
                                    Ok(())
                                }
                            }
                        }
                        _ => Err(SshFailReason::Detail(String::from("WS: OOM alloc buffers"))),
                    }
                }
            }
        } else {
            match parse_ipv4_endpoint_with_default_port(profile.host.trim(), 22) {
                Err(_) => Err(SshFailReason::Detail(String::from(
                    "Bad SSH Host (use IP or IP:port)",
                ))),
                Ok(endpoint) => {
                    let bufs = (
                        alloc_zeroed_box(STREAM_TCP_RX_BUF),
                        alloc_zeroed_box(1024),
                        alloc_zeroed_box(8192),
                        alloc_zeroed_box(1536),
                    );
                    match bufs {
                        (Ok(mut tcp_rx), Ok(mut tcp_tx), Ok(mut ssh_in), Ok(mut ssh_out)) => {
                            let ssh_cfg = SshConfig {
                                user: profile.user.trim(),
                                pass: &profile.pass,
                                key: &ssh_key,
                                sd_mounted,
                                cmd: if herdr_core { HC_CONNECT_CMD } else { DEFAULT_DIAL_STDIO_CMD },
                            };
                            run_ssh_tunnel(
                                stack,
                                endpoint,
                                ssh_cfg,
                                &mut tcp_rx,
                                &mut tcp_tx,
                                &mut ssh_in,
                                &mut ssh_out,
                                async |tunnel| {
                                    let ctrl_io = match tunnel.open_dial_stdio().await {
                                        Ok(io) => io,
                                        Err(NetError::Timeout) => {
                                            return Err(SshFailReason::ChannelTimeout);
                                        }
                                        Err(_) => return Err(SshFailReason::ChannelFailed),
                                    };
                                    if herdr_core {
                                        next_cmd_slot =
                                            serve_herdr_slot(pool, slot, ctrl_io).await?;
                                        return Ok(());
                                    }
                                    let ctrl_ws = match WsClient::connect_stream(
                                        ctrl_io,
                                        "localhost",
                                        CONTROL_PATH,
                                        CONTROL_SUBPROTOCOL,
                                        64 * 1024,
                                        CTRL_READ_BUF,
                                        (Instant::now().as_ticks() as u32)
                                            ^ (slot_idx as u32 * 0x517C),
                                    )
                                    .await
                                    {
                                        Ok(ws) => ws,
                                        Err(NetError::HandshakeTimeout | NetError::Timeout) => {
                                            return Err(SshFailReason::WsHandshakeTimeout);
                                        }
                                        Err(_) => return Err(SshFailReason::WsHandshakeFailed),
                                    };
                                    let mut opener = SshDataOpener { tunnel: &tunnel };
                                    match serve_connected_slot(slot, ctrl_ws, &mut opener).await {
                                        Ok(next) => {
                                            next_cmd_slot = next;
                                            Ok(())
                                        }
                                        Err(e) => Err(e),
                                    }
                                },
                            )
                            .await
                        }
                        _ => Err(SshFailReason::Detail(String::from(
                            "SSH: OOM alloc buffers",
                        ))),
                    }
                }
            }
        };

        // Release any active data state & update slot connection status.
        slot.drain_data_channel();
        if let Some(next) = next_cmd_slot {
            pending_cmd = Some(next);
            let mut st = slot.status.borrow_mut();
            st.data_open = false;
            continue;
        }

        match run_res {
            Ok(()) => {
                let mut st = slot.status.borrow_mut();
                st.conn_state = ServerConnState::Disconnected;
                st.data_open = false;
                st.has_event = true;
            }
            Err(reason) => {
                let msg = reason.message();
                let mut st = slot.status.borrow_mut();
                st.last_error = Some(msg.clone());
                st.conn_state = ServerConnState::Error(msg);
                st.data_open = false;
                st.has_event = true;
            }
        }
        // Brief yield so Embassy reclaims TCP socket state cleanly before any immediate retry.
        Timer::after(Duration::from_millis(50)).await;
    }
}
