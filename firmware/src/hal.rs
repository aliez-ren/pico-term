//! What the app sees of the hardware and of the servers.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::pin::pin;

use embassy_futures::select::{Either, select};
use embassy_net::Stack;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use pico_term_core::app::{DataPoll, HalServerInfo, PlatformHal};
use pico_term_core::config::{PicoConfig, RexServerProfile, WifiAp};
use pico_term_core::events::{RexNotification, SizeChange, StatusChange};
use pico_term_core::i18n::Text;
use pico_term_core::key::Key;
use pico_term_core::psram::{LIVE_DATA_PSRAM_AREA, PsramQueue};
use pico_term_core::tailscale::{TailscaleRequest, TailscaleView};
use pico_term_core::text;
use pico_term_core::tree::ServerConnState;
use pico_term_core::ui::Battery;
use serde_json::Value;

use crate::display::PicoCalcDisplay;
use crate::hw::{HwCtx, SharedPsram};
use crate::server_pool::{MAX_CONCURRENT_SERVERS, RpcReply, ServerPool, ServerSlot, WorkerCmd};
use crate::{audio, core1, keyboard};

/// How long the processor may sleep at a time in standby. The app notices the on/off key and what
/// other panes report only after that.
const STANDBY_PAUSE: Duration = Duration::from_millis(100);

/// Servers connect one after another, as that takes most of the processor, but do not wait longer
/// than this for one that does not answer.
const CONNECT_STAGGER: Duration = Duration::from_secs(4);

/// How long the app waits for something to do: `active`, or longer in standby. Output of the open
/// pane ends the wait.
fn pause(active: Duration) -> Duration {
    if keyboard::is_standby() { STANDBY_PAUSE } else { active }
}

/// Room kept in the PSRAM queue for the next chunk, which is at most one WebSocket read.
const LIVE_QUEUE_MIN_FREE: usize = 8 * 1024;

/// Multi-server RP2350 Embassy HAL routing `PicoTermApp` across up to 5 live worker slots. The Wi-Fi
/// page without a network has it, too, but nothing to connect: a HAL of its own would have the
/// compiler make all of the app twice.
pub(crate) struct MultiServerHal<'a> {
    pub(crate) hw: &'a mut HwCtx,
    /// Ids of the servers to connect once those before them are done.
    pub(crate) to_connect: VecDeque<String>,
    pub(crate) last_connect: Instant,
    pub(crate) stack: Stack<'static>,
    pub(crate) pool: &'static ServerPool,
    pub(crate) active_data_slot: Option<usize>,
    /// Terminal output that arrived while the app was waiting for an RPC response.
    pub(crate) live_queue: PsramQueue,
    /// The data stream closed after what is in `live_queue`.
    pub(crate) live_queue_closed: bool,
    /// What `dropped_history` returned last.
    pub(crate) dropped_history: usize,
    pub(crate) link_down_since: Option<Instant>,
}

impl<'a> MultiServerHal<'a> {
    pub(crate) fn new(
        hw: &'a mut HwCtx,
        stack: Stack<'static>,
        pool: &'static ServerPool,
        to_connect: VecDeque<String>,
    ) -> Self {
        Self {
            hw,
            to_connect,
            last_connect: Instant::now(),
            stack,
            pool,
            active_data_slot: None,
            live_queue: PsramQueue::new(LIVE_DATA_PSRAM_AREA),
            live_queue_closed: false,
            dropped_history: 0,
            link_down_since: None,
        }
    }

    fn connect_next(&mut self) {
        if self.to_connect.is_empty() {
            return;
        }
        let is_in = |slot: &ServerSlot, state| slot.status.borrow().conn_state == state;
        let busy = self.pool.slots.iter().any(|slot| is_in(slot, ServerConnState::Connecting));
        if busy && self.last_connect.elapsed() < CONNECT_STAGGER {
            return;
        }
        let Some(id) = self.to_connect.pop_front() else {
            return;
        };
        // The user may have connected it meanwhile, or taken all the places.
        let is_free = self.pool.find_slot_by_id(&id).is_none()
            && self.pool.slots.iter().any(|slot| is_in(slot, ServerConnState::Disconnected));
        let profile = self.hw.cfg.servers.iter().find(|p| p.is_valid() && p.server_id() == id);
        if let (true, Some(profile)) = (is_free, profile.cloned()) {
            self.start_connect(profile);
        }
    }

    fn start_connect(&mut self, profile: RexServerProfile) {
        let ssh_key = self.hw.load_ssh_key();
        self.pool.start_connect(profile, ssh_key, self.hw.sd.is_some());
        self.last_connect = Instant::now();
    }

    fn sync_pool_with_config(&self, cfg: &PicoConfig) {
        // Disconnect any slot whose profile was removed from `cfg.servers`, and update aliases in-place.
        for idx in 0..MAX_CONCURRENT_SERVERS {
            let sid = self.pool.slots[idx].status.borrow().server_id.clone();
            if sid.is_empty() {
                continue;
            }
            if let Some(prof) = cfg.servers.iter().find(|p| p.is_valid() && p.server_id() == sid) {
                self.pool.update_label(&sid, prof.tree_label());
            } else {
                self.pool.disconnect_slot(idx);
            }
        }
    }

    async fn rpc(&mut self, server_id: &str, method: &str, params: &Value) -> Result<RpcReply, ()> {
        let cmd = WorkerCmd::Rpc { method: method.to_string(), payload: params.clone() };
        self.call(server_id, cmd).await
    }

    /// Has the worker of `server_id` carry out `cmd`, which it answers on `rpc_resp`.
    async fn call(&mut self, server_id: &str, cmd: WorkerCmd) -> Result<RpcReply, ()> {
        self.hw.mark_active().await;
        let pool = self.pool;
        let idx = pool.find_slot_by_id(server_id).ok_or(())?;
        pool.touch_slot(idx);
        let slot = &pool.slots[idx];
        if slot.status.borrow().conn_state != ServerConnState::Connected {
            return Err(());
        }
        slot.rpc_resp.reset();
        if with_timeout(Duration::from_secs(2), slot.cmd_ch.send(cmd)).await.is_err() {
            return Err(());
        }
        with_timeout(Duration::from_secs(14), self.store_output_until(slot.rpc_resp.wait()))
            .await
            .map_err(|_| ())?
    }

    /// Waits for `done` and keeps the terminal's output flowing meanwhile: over SSH it shares the
    /// connection with what the app waits for, and the worker has little room for it.
    async fn store_output_until<T>(&mut self, done: impl Future<Output = T>) -> T {
        let mut done = pin!(done);
        loop {
            let output = async {
                match self.active_data_slot {
                    Some(data_idx)
                        if !self.live_queue_closed
                            && self.live_queue.free(&self.hw.psram) >= LIVE_QUEUE_MIN_FREE =>
                    {
                        self.pool.slots[data_idx].data_ch.receive().await
                    }
                    _ => core::future::pending().await,
                }
            };
            match select(done.as_mut(), output).await {
                Either::First(res) => return res,
                Either::Second(DataPoll::Chunk(bytes)) => {
                    self.live_queue.push(&mut self.hw.psram, &bytes);
                }
                Either::Second(DataPoll::Closed) => self.live_queue_closed = true,
                Either::Second(DataPoll::None | DataPoll::Lost) => {}
            }
        }
    }

    async fn next_data_chunk(&mut self, wait: bool) -> Result<DataPoll, ()> {
        let Some(idx) = self.active_data_slot else {
            if wait {
                Timer::after(pause(Duration::from_millis(4))).await;
            }
            return Ok(DataPoll::None);
        };
        let slot = &self.pool.slots[idx];
        if slot.data_lost.get() {
            // The new snapshot will have what this leads to.
            self.live_queue.clear();
        }
        if let Some(chunk) = self.live_queue.pop(&mut self.hw.psram, 2048) {
            self.hw.last_activity = Instant::now();
            return Ok(DataPoll::Chunk(chunk));
        }
        if self.live_queue_closed {
            self.live_queue_closed = false;
            self.active_data_slot = None;
            return Ok(DataPoll::Closed);
        }
        if let Ok(item) = slot.data_ch.try_receive() {
            if matches!(item, DataPoll::Closed) {
                self.active_data_slot = None;
            } else {
                self.hw.last_activity = Instant::now();
            }
            return Ok(item);
        }
        if slot.status.borrow().conn_state != ServerConnState::Connected {
            self.active_data_slot = None;
            return Ok(DataPoll::Closed);
        }
        if slot.data_lost.get() {
            if wait {
                Timer::after(Duration::from_millis(3)).await;
            }
            return Ok(DataPoll::Lost);
        }
        if !wait {
            return Ok(DataPoll::None);
        }
        match with_timeout(pause(Duration::from_millis(3)), slot.data_ch.receive()).await {
            Ok(item) => {
                if matches!(item, DataPoll::Closed) {
                    self.active_data_slot = None;
                } else {
                    self.hw.last_activity = Instant::now();
                }
                Ok(item)
            }
            Err(_) => Ok(DataPoll::None),
        }
    }
}

#[expect(clippy::unused_async_trait_impl, reason = "the trait is async for those that do wait")]
impl PlatformHal for MultiServerHal<'_> {
    type Display = PicoCalcDisplay;
    type Psram = SharedPsram;

    fn display_mut(&mut self) -> &mut Self::Display {
        &mut self.hw.display
    }

    #[expect(unsafe_code, reason = "Core 1 borrows what the future does")]
    async fn draw<R: Send>(&mut self, work: impl FnOnce(&mut PicoCalcDisplay) -> R + Send) -> R {
        let display = &mut self.hw.display;
        // Certificates take Core 1 longer than this takes here.
        // SAFETY: the app only awaits this, and nobody forgets the app's futures.
        unsafe { core1::run_or_do(move || work(display)) }.await
    }

    fn psram_mut(&mut self) -> &mut Self::Psram {
        &mut self.hw.psram
    }

    fn servers(&self) -> Vec<HalServerInfo> {
        let mut out = Vec::new();
        for (i, prof) in self.hw.cfg.servers.iter().enumerate() {
            if !prof.is_valid() {
                continue;
            }
            let sid = prof.server_id();
            let state = match self.pool.find_slot_by_id(&sid) {
                Some(idx) => self.pool.slots[idx].status.borrow().conn_state.clone(),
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

    fn now_us(&self) -> u64 {
        Instant::now().as_micros()
    }

    async fn poll_key(&mut self) -> Option<Key> {
        self.connect_next();
        self.hw.poll_key().await
    }

    async fn idle(&mut self) {
        Timer::after(pause(Duration::from_millis(10))).await;
    }

    async fn battery(&mut self) -> Option<Battery> {
        keyboard::cached_battery()
    }

    async fn wifi_rssi(&mut self) -> Option<i16> {
        self.hw.wifi_rssi().await
    }

    fn caps_lock(&self) -> bool {
        keyboard::caps_lock()
    }

    fn is_standby(&self) -> bool {
        keyboard::is_standby()
    }

    fn beep(&mut self) {
        audio::trigger_beep();
    }

    fn notify_sound(&mut self) {
        audio::trigger_notify();
    }

    async fn control_rpc_raw(
        &mut self,
        server_id: &str,
        method: &str,
        payload: &Value,
    ) -> Result<Value, ()> {
        match self.rpc(server_id, method, payload).await? {
            RpcReply::Value(value) => Ok(value),
            RpcReply::Json(_) => Err(()),
        }
    }

    async fn json_rpc(
        &mut self,
        server_id: &str,
        method: &str,
        params: &Value,
    ) -> Result<Vec<u8>, ()> {
        match self.rpc(server_id, method, params).await? {
            RpcReply::Json(message) => Ok(message),
            RpcReply::Value(_) => Err(()),
        }
    }

    async fn poll_control_events(&mut self) -> Vec<String> {
        let collect = || {
            let mut out = Vec::new();
            for slot in &self.pool.slots {
                if slot.take_event_flag() {
                    let sid = slot.status.borrow().server_id.clone();
                    if !sid.is_empty() {
                        out.push(sid);
                    }
                }
            }
            out
        };

        let first = collect();
        if !first.is_empty() {
            self.hw.mark_active().await;
            return first;
        }
        Timer::after(pause(Duration::from_millis(4))).await;
        let second = collect();
        if second.is_empty() {
            self.hw.maybe_enter_power_save().await;
        } else {
            self.hw.mark_active().await;
        }
        second
    }

    fn poll_notifications(&mut self) -> Vec<RexNotification> {
        let mut out = Vec::new();
        for slot in &self.pool.slots {
            out.extend(slot.take_notifications());
        }
        out
    }

    fn poll_statuses(&mut self) -> Vec<StatusChange> {
        self.pool.slots.iter().flat_map(ServerSlot::take_statuses).collect()
    }

    fn poll_sizes(&mut self) -> Vec<SizeChange> {
        self.pool.slots.iter().flat_map(ServerSlot::take_sizes).collect()
    }

    async fn open_data_stream(&mut self, server_id: &str, request: &str) -> Result<(), ()> {
        self.hw.mark_active().await;
        self.close_data_stream().await;
        let idx = self.pool.find_slot_by_id(server_id).ok_or(())?;
        self.pool.touch_slot(idx);
        let slot = &self.pool.slots[idx];
        if slot.status.borrow().conn_state != ServerConnState::Connected {
            return Err(());
        }
        slot.open_data_resp.reset();
        slot.drain_data_channel();
        if with_timeout(
            Duration::from_secs(2),
            slot.cmd_ch.send(WorkerCmd::OpenData { request: request.to_string() }),
        )
        .await
        .is_err()
        {
            return Err(());
        }
        let res = with_timeout(Duration::from_secs(20), slot.open_data_resp.wait())
            .await
            .map_err(|_| ())?;
        if res.is_ok() {
            self.active_data_slot = Some(idx);
        }
        res
    }

    async fn close_data_stream(&mut self) {
        self.live_queue.clear();
        self.live_queue_closed = false;
        if let Some(idx) = self.active_data_slot.take() {
            let slot = &self.pool.slots[idx];
            slot.close_data_done.reset();
            let _ =
                with_timeout(Duration::from_secs(1), slot.cmd_ch.send(WorkerCmd::CloseData)).await;
            let _ = with_timeout(Duration::from_secs(3), slot.close_data_done.wait()).await;
            slot.drain_data_channel();
        }
    }

    fn dropped_history(&mut self) -> usize {
        let slot = self.active_data_slot.map(|idx| &self.pool.slots[idx]);
        let dropped = slot.map_or(0, |slot| slot.dropped_history.get());
        if dropped != self.dropped_history {
            self.dropped_history = dropped;
            // So that the radio does not go to sleep meanwhile.
            self.hw.last_activity = Instant::now();
        }
        dropped
    }

    async fn write_data_stream(&mut self, input: &[u8]) -> Result<(), ()> {
        self.hw.mark_active().await;
        let slot = &self.pool.slots[self.active_data_slot.ok_or(())?];
        let cmd = WorkerCmd::Write(input.to_vec());
        with_timeout(Duration::from_secs(2), slot.cmd_ch.send(cmd)).await.map_err(|_| ())
    }

    async fn poll_data_chunk(&mut self, wait: bool) -> Result<DataPoll, ()> {
        let polled = self.next_data_chunk(wait).await;
        if let Ok(DataPoll::Chunk(chunk)) = &polled {
            self.pool.consume_live(chunk.len());
        }
        polled
    }

    async fn connect_server(&mut self, config_idx: usize) -> Result<(), String> {
        self.hw.mark_active().await;
        let Some(prof) = self.hw.cfg.servers.get(config_idx).cloned() else {
            return Err(text::SERVER_GONE.into());
        };
        if !prof.is_valid() {
            return Err(text::SERVER_NO_ADDRESS.into());
        }
        self.start_connect(prof);
        Ok(())
    }

    fn save_userdb(&mut self, bytes: &[u8]) -> bool {
        self.hw.save_userdb(bytes)
    }

    fn load_config(&mut self) -> PicoConfig {
        self.hw.cfg.clone()
    }

    fn save_config(&mut self, cfg: &PicoConfig) -> bool {
        self.sync_pool_with_config(cfg);
        self.hw.save_config(cfg)
    }

    fn joined_wifi(&self) -> Option<String> {
        self.hw.joined_wifi()
    }

    fn about(&self) -> Vec<(Text, String)> {
        let mut about = self.hw.about();
        if let Some(net) = self.stack.config_v4() {
            about.insert(0, (text::ADDRESS, format!("{}", net.address.address())));
        }
        about
    }

    fn set_lights(&mut self, screen: u8, keys: u8) {
        keyboard::set_lights(screen, keys);
    }

    async fn scan_wifi(&mut self) -> Vec<WifiAp> {
        self.hw.scan_wifi().await
    }

    fn is_network_lost(&mut self) -> bool {
        if self.stack.is_link_up() && self.stack.is_config_up() {
            self.link_down_since = None;
            return false;
        }
        let now = Instant::now();
        let since = *self.link_down_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= Duration::from_secs(2) {
            self.hw.joined_ssid.clear();
            return true;
        }
        false
    }

    fn join_wifi(&mut self, cfg: &PicoConfig) {
        self.hw.cfg = cfg.clone();
        self.hw.joined_ssid.clear();
    }

    fn tailscale_revision(&self) -> u32 {
        self.hw.tailscale.revision()
    }

    fn tailscale_view(&self) -> TailscaleView {
        self.hw.tailscale.view()
    }

    fn tailscale_request(&mut self, request: TailscaleRequest) {
        self.hw.tailscale.request(request);
    }

    fn update_firmware(&mut self) {
        self.hw.update = true;
    }
}
