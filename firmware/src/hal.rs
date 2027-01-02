//! What the app sees of the hardware and of the servers.

use core::fmt::Display;
use core::ops::Range;
use core::pin::pin;

use embassy_futures::select::{Either, Either3, select, select3};
use embassy_futures::yield_now;
use embassy_time::{Duration, Instant, Timer, with_deadline, with_timeout};
use heapless::{Deque, Vec};
use pico_term_core::app::{
    DataPoll, GiveUp, HalServerInfo, InputPath, LiveFrame, MAX_SCANNED, PlatformHal, frame_end,
};
use pico_term_core::config::{MAX_SERVERS, PicoConfig, ServerId, Typed, WifiAp};
use pico_term_core::events::{RexNotification, SizeChange, StatusChange};
use pico_term_core::fixed::cut;
use pico_term_core::i18n::Text;
use pico_term_core::ime::{DictFile, UserDb};
use pico_term_core::key::Key;
use pico_term_core::pages::About;
use pico_term_core::psram::{LIVE_DATA_PSRAM_AREA, PsramQueue};
use pico_term_core::tailscale::{TailscaleRequest, TailscaleView};
use pico_term_core::text;
use pico_term_core::theme::{CardThemes, Colors};
use pico_term_core::tree::ServerConnState;
use pico_term_core::ui::Battery;

use crate::display::PicoCalcDisplay;
use crate::hw::{Download, HwCtx, SharedPsram};
use crate::live::Live;
use crate::server_pool::{MAX_CONCURRENT_SERVERS, ServerPool, ServerSlot, WorkerCmd};
use crate::{audio, core1, front, keyboard};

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

/// How much output the terminal takes at a time while it is drawn, which should not delay the next
/// frame.
const LIVE_CHUNK: usize = 256;

/// How long keys may wait while the terminal is drawn.
const KEY_PAUSE: Duration = Duration::from_millis(1);

/// How much output moves to the PSRAM at a time.
const STORE: usize = 512;

/// How long a server has to answer a call.
const ANSWER_WITHIN: Duration = Duration::from_secs(14);

/// How long to wait for the answer to a [`PlatformHal::tell`]. The worker is busy that long, unless it has
/// to wait for something else, and then the next call matters more.
const TOLD_WITHIN: Duration = Duration::from_secs(1);

/// To connect, in this order.
pub(crate) type ToConnect = Deque<ServerId, MAX_SERVERS>;

/// Multi-server RP2350 Embassy HAL routing `PicoTermApp` across up to 4 live worker slots. The Wi-Fi
/// page without a network has it, too, but nothing to connect: a HAL of its own would have the
/// compiler make all of the app twice.
pub(crate) struct MultiServerHal<'a> {
    pub(crate) hw: &'a mut HwCtx,
    /// Ids of the servers to connect once those before them are done.
    pub(crate) to_connect: ToConnect,
    pub(crate) last_connect: Instant,
    pub(crate) pool: &'static ServerPool,
    /// The app may have changed the servers in the configuration.
    has_new_config: bool,
    pub(crate) active_data_slot: Option<usize>,
    /// Terminal output that arrived while the app was waiting for an RPC response.
    pub(crate) live_queue: PsramQueue,
    /// What `dropped_history` returned last.
    pub(crate) dropped_history: usize,
    pub(crate) link_down_since: Option<Instant>,
    posted: Option<Posted>,
    /// The slot whose terminal stream is being closed, and whether its worker was told to.
    closing: Option<(usize, bool)>,
    way_out: Option<WayOut>,
    /// It was taken.
    gave_up: bool,
}

/// An [`InputPath::post`] whose answer did not come yet.
#[derive(Clone, Copy)]
struct Posted {
    slot: usize,
    /// How long to wait for that.
    until: Instant,
    /// It was a [`PlatformHal::tell`].
    is_told: bool,
}

/// See [`PlatformHal::give_up`].
#[derive(Clone, Copy)]
enum WayOut {
    OnKey(fn(Key) -> bool),
    At(Instant),
}

impl WayOut {
    /// Waits until it is time to give up.
    async fn taken(way_out: Option<Self>) {
        match way_out {
            Some(Self::OnKey(is_it)) => keyboard::pressed(is_it).await,
            Some(Self::At(end)) => Timer::at(end).await,
            None => core::future::pending().await,
        }
    }
}

impl<'a> MultiServerHal<'a> {
    pub(crate) fn new(hw: &'a mut HwCtx, pool: &'static ServerPool, to_connect: ToConnect) -> Self {
        Self {
            hw,
            to_connect,
            last_connect: Instant::now(),
            pool,
            has_new_config: true,
            active_data_slot: None,
            live_queue: PsramQueue::new(LIVE_DATA_PSRAM_AREA),
            dropped_history: 0,
            link_down_since: None,
            posted: None,
            closing: None,
            way_out: None,
            gave_up: false,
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
        let is_free = self.pool.find_slot_by_id(id).is_none()
            && self.pool.slots.iter().any(|slot| is_in(slot, ServerConnState::Disconnected));
        let mut servers = self.hw.cfg.servers.iter();
        let profile = servers.position(|p| p.is_valid() && p.server_id() == id);
        if let (true, Some(index)) = (is_free, profile) {
            self.start_connect(index);
        }
    }

    fn start_connect(&mut self, config_idx: usize) {
        self.pool.load_ssh_key(self.hw);
        self.pool.start_connect(&self.hw.cfg.servers[config_idx]);
        self.last_connect = Instant::now();
    }

    fn sync_pool_with_config(&self) {
        let cfg = &*self.hw.cfg;
        // Disconnect any slot whose profile was removed from `cfg.servers`, and update aliases in-place.
        for idx in 0..MAX_CONCURRENT_SERVERS {
            let Some(sid) = self.pool.slots[idx].status.borrow().server_id else {
                continue;
            };
            if let Some(prof) = cfg.servers.iter().find(|p| p.is_valid() && p.server_id() == sid) {
                self.pool.update_label(sid, prof.tree_label());
            } else {
                self.pool.disconnect_slot(idx);
            }
        }
    }

    /// Has the worker of `server_id` do what `cmd` makes of the number of the call, with `params`. Returns
    /// its number.
    async fn ask(
        &mut self,
        server_id: ServerId,
        params: &dyn Display,
        cmd: impl FnOnce(u32) -> WorkerCmd,
    ) -> Result<usize, ()> {
        // There is room for one call. The app hears of this one if the next fails, too.
        let _ = self.finish_post().await;
        self.hw.mark_active();
        self.wait_for(ask(self.pool, server_id, params, cmd)).await?
    }

    /// Waits for the answer to the last [`InputPath::post`].
    async fn finish_post(&mut self) -> Result<Range<usize>, ()> {
        let Some(Posted { slot, until, is_told }) = self.posted.take() else {
            return Ok(0..0);
        };
        let slot = &self.pool.slots[slot];
        let answer = with_deadline(until, self.wait_for(slot.rpc_resp.wait())).await;
        slot.stop_asking();
        if is_told { Ok(0..0) } else { answer.map_err(|_| ())?? }
    }

    /// Tells the worker to close the terminal stream, if there is room for that.
    fn send_close(&mut self) {
        if let Some((idx, is_told)) = &mut self.closing
            && !*is_told
        {
            *is_told = self.pool.slots[*idx].cmd_ch.try_send(WorkerCmd::CloseData).is_ok();
        }
    }

    /// Waits until the terminal stream is closed that [`PlatformHal::close_data_stream`] was for.
    async fn finish_close(&mut self) {
        let Some((idx, is_told)) = self.closing.take() else {
            return;
        };
        let slot = &self.pool.slots[idx];
        let closed = async {
            if !is_told {
                let close = slot.cmd_ch.send(WorkerCmd::CloseData);
                let _ = with_timeout(Duration::from_secs(1), close).await;
            }
            let _ = with_timeout(Duration::from_secs(3), slot.close_data_done.wait()).await;
        };
        let _ = self.wait_for(closed).await;
        self.pool.live.close();
    }

    /// Waits for `done`, unless it is time to [give up](PlatformHal::give_up). Keeps the terminal's
    /// output flowing meanwhile: over SSH it shares the connection with what the app waits for, and the
    /// worker has little room for it.
    async fn wait_for<T>(&mut self, done: impl Future<Output = T>) -> Result<T, ()> {
        if self.gave_up {
            return Err(());
        }
        let mut given_up = pin!(WayOut::taken(self.way_out));
        let mut done = pin!(done);
        let mut buf = [0; STORE];
        loop {
            let has_room = self.live_queue.free(&self.hw.psram) >= STORE;
            let output = async {
                if self.active_data_slot.is_some() && has_room {
                    self.pool.live.read(&mut buf).await
                } else {
                    core::future::pending().await
                }
            };
            match select3(done.as_mut(), output, given_up.as_mut()).await {
                Either3::First(res) => return Ok(res),
                Either3::Second(len) => {
                    self.live_queue.push(&mut self.hw.psram, &buf[..len]);
                }
                Either3::Third(()) => {
                    self.gave_up = true;
                    return Err(());
                }
            }
        }
    }

    async fn next_data_chunk(&mut self, wait: bool, out: &mut [u8]) -> DataPoll {
        let Some(idx) = self.active_data_slot else {
            if wait {
                Timer::after(pause(Duration::from_millis(4))).await;
            }
            return DataPoll::None;
        };
        front::turn(TURN_BETWEEN_FRAMES).await;
        let live = &self.pool.live;
        if live.is_lost() {
            // The new snapshot will have what this leads to.
            self.live_queue.clear();
        }
        if self.posted.is_some() {
            make_way(live, &mut self.live_queue, &mut self.hw.psram);
        }
        let mut len = self.live_queue.pop(&mut self.hw.psram, out);
        if len == 0 {
            len = live.take(out);
        }
        if len == 0 {
            let state = &self.pool.slots[idx].status;
            if live.slot() != Some(idx)
                || live.has_ended()
                || state.borrow().conn_state != ServerConnState::Connected
            {
                self.active_data_slot = None;
                return DataPoll::Closed;
            }
            if live.is_lost() {
                if wait {
                    Timer::after(Duration::from_millis(3)).await;
                }
                return DataPoll::Lost;
            }
            if !wait {
                return DataPoll::None;
            }
            match with_timeout(pause(Duration::from_millis(3)), live.read(out)).await {
                Ok(read) => len = read,
                Err(_) => return DataPoll::None,
            }
        }
        let len = keep_next_frame(&mut self.live_queue, &mut self.hw.psram, &out[..len]);
        self.hw.last_activity = Instant::now();
        live.consume(len);
        DataPoll::Chunk(len)
    }
}

/// Has the worker of `server_id` do what `cmd` makes of the number of the call, with `params`. Returns
/// the number of its slot, which must not have another call.
async fn ask(
    pool: &ServerPool,
    server_id: ServerId,
    params: &dyn Display,
    cmd: impl FnOnce(u32) -> WorkerCmd,
) -> Result<usize, ()> {
    let idx = pool.find_slot_by_id(server_id).ok_or(())?;
    pool.touch_slot(idx);
    let slot = &pool.slots[idx];
    if slot.status.borrow().conn_state != ServerConnState::Connected {
        return Err(());
    }
    pool.write_request(params).await?;
    let cmd = cmd(slot.ask(pool));
    with_timeout(Duration::from_secs(2), slot.cmd_ch.send(cmd)).await.map_err(|_| ())?;
    Ok(idx)
}

/// See [`InputPath::write_data_stream`].
async fn write_data_stream(pool: &ServerPool, slot: Option<usize>, input: &[u8]) -> Result<(), ()> {
    let slot = &pool.slots[slot.ok_or(())?];
    let send = async {
        for part in input.chunks(STORE) {
            pool.live.input.write_all(part).await;
            slot.cmd_ch.send(WorkerCmd::Write).await;
        }
    };
    with_timeout(Duration::from_secs(2), send).await.map_err(|_| ())
}

/// What of the HAL is not in use while the display and the terminal are.
struct OpenPath<'a> {
    pool: &'static ServerPool,
    posted: &'a mut Option<Posted>,
    data_slot: Option<usize>,
    /// The Wi-Fi does not have to wake up first.
    is_awake: bool,
}

impl InputPath for OpenPath<'_> {
    async fn post(
        &mut self,
        server_id: ServerId,
        method: &'static str,
        params: &dyn Display,
    ) -> Result<(), ()> {
        if self.posted.is_some() {
            return Err(());
        }
        let slot =
            ask(self.pool, server_id, params, |call| WorkerCmd::Rpc { call, method }).await?;
        let until = Instant::now() + ANSWER_WITHIN;
        *self.posted = Some(Posted { slot, until, is_told: false });
        Ok(())
    }

    fn posted(&mut self) -> Option<Result<Range<usize>, ()>> {
        let Some(Posted { slot, until, is_told }) = *self.posted else {
            return Some(Ok(0..0));
        };
        let slot = &self.pool.slots[slot];
        let is_connected = slot.status.borrow().conn_state == ServerConnState::Connected;
        let answer = match slot.rpc_resp.try_take() {
            Some(answer) => answer,
            None if is_connected && Instant::now() < until => return None,
            None => Err(()),
        };
        slot.stop_asking();
        *self.posted = None;
        Some(if is_told { Ok(0..0) } else { answer })
    }

    async fn write_data_stream(&mut self, input: &[u8]) -> Result<(), ()> {
        write_data_stream(self.pool, self.data_slot, input).await
    }

    fn take_key(&mut self, wanted: impl FnOnce(Key) -> bool) -> Option<Key> {
        if self.is_awake { keyboard::take_key(wanted) } else { None }
    }
}

impl MultiServerHal<'_> {
    fn open_path(&mut self) -> OpenPath<'_> {
        OpenPath {
            pool: self.pool,
            posted: &mut self.posted,
            data_slot: self.active_data_slot,
            is_awake: !self.hw.radio.saves_power(),
        }
    }
}

impl InputPath for MultiServerHal<'_> {
    async fn post(
        &mut self,
        server_id: ServerId,
        method: &'static str,
        params: &dyn Display,
    ) -> Result<(), ()> {
        self.finish_post().await?;
        let slot = self.ask(server_id, params, |call| WorkerCmd::Rpc { call, method }).await?;
        let until = Instant::now() + ANSWER_WITHIN;
        self.posted = Some(Posted { slot, until, is_told: false });
        Ok(())
    }

    fn posted(&mut self) -> Option<Result<Range<usize>, ()>> {
        self.open_path().posted()
    }

    async fn write_data_stream(&mut self, input: &[u8]) -> Result<(), ()> {
        self.hw.mark_active();
        let (pool, data_slot) = (self.pool, self.active_data_slot);
        self.wait_for(write_data_stream(pool, data_slot, input)).await?
    }

    fn take_key(&mut self, wanted: impl FnOnce(Key) -> bool) -> Option<Key> {
        self.open_path().take_key(wanted)
    }
}

/// How long the app goes on with output before it is the tasks' turn. That is mostly while Core 1 draws, as
/// the next frame would come late otherwise.
const TURN_WHILE_DRAWING: Duration = Duration::from_millis(4);
const TURN_BETWEEN_FRAMES: Duration = Duration::from_millis(20);

/// Has what is behind the end of a frame come again after that. Returns how much of the output is left.
fn keep_next_frame(queue: &mut PsramQueue, psram: &mut SharedPsram, output: &[u8]) -> usize {
    match frame_end(output) {
        Some(end) if queue.push_front(psram, &output[end..]) => end,
        _ => output.len(),
    }
}

/// Moves the output that arrived to the PSRAM. Over SSH the answer to what was posted is behind the output,
/// and the worker drops all of that if there is no room for it soon.
fn make_way(live: &Live, queue: &mut PsramQueue, psram: &mut SharedPsram) {
    let mut buf = [0; STORE];
    while queue.free(psram) >= STORE {
        let len = live.take(&mut buf);
        if len == 0 {
            return;
        }
        queue.push(psram, &buf[..len]);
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

    #[expect(unsafe_code, reason = "Core 1 borrows what the future does")]
    async fn draw_while(
        &mut self,
        mut draw: impl FnMut(&mut PicoCalcDisplay, bool) + Send,
        frame: &mut impl LiveFrame<SharedPsram>,
    ) {
        /// Has Core 1 get all that it waits for, also if this is dropped halfway.
        struct Prepared<'a, F: LiveFrame<SharedPsram>>(&'a mut F);

        impl<F: LiveFrame<SharedPsram>> Drop for Prepared<'_, F> {
            fn drop(&mut self) {
                while self.0.prepare() {}
            }
        }

        let HwCtx { display, psram, last_activity, radio, .. } = &mut *self.hw;
        if !core1::is_free() {
            loop {
                let is_more = frame.prepare();
                draw(display, false);
                if !is_more {
                    return;
                }
            }
        }
        let (live, queue) = (&self.pool.live, &mut self.live_queue);
        let mut path = OpenPath {
            pool: self.pool,
            posted: &mut self.posted,
            data_slot: self.active_data_slot,
            is_awake: !radio.saves_power(),
        };
        // SAFETY: the app only awaits this, and nobody forgets the app's futures.
        let mut work = pin!(unsafe { core1::run(move || draw(display, true)) });
        let frame = Prepared(frame);
        let mut buf = [0; LIVE_CHUNK];
        let mut is_more = true;
        loop {
            let output = async {
                if is_more {
                    yield_now().await;
                    return 0;
                }
                if path.data_slot.is_none() || !frame.0.takes_output() || live.is_lost() {
                    Timer::after(KEY_PAUSE).await;
                    return 0;
                }
                front::turn(TURN_WHILE_DRAWING).await;
                if path.posted.is_some() {
                    make_way(live, queue, psram);
                }
                let len = match queue.pop(psram, &mut buf) {
                    0 => with_timeout(KEY_PAUSE, live.read(&mut buf)).await.unwrap_or(0),
                    len => len,
                };
                keep_next_frame(queue, psram, &buf[..len])
            };
            // This starts the work first.
            let Either::Second(len) = select(work.as_mut(), output).await else {
                break;
            };
            if is_more {
                is_more = frame.0.prepare();
                continue;
            }
            let now = Instant::now();
            if len > 0 {
                *last_activity = now;
                live.consume(len);
                frame.0.take(psram, &buf[..len], now.as_micros());
            }
            // Not at the same time as `work`, whose end would cancel it.
            frame.0.send_keys(&mut path, now.as_micros()).await;
        }
    }

    fn psram_mut(&mut self) -> &mut Self::Psram {
        &mut self.hw.psram
    }

    fn servers(&self) -> impl Iterator<Item = HalServerInfo> {
        let servers = self.hw.cfg.servers.iter().enumerate().filter(|(_, prof)| prof.is_valid());
        servers.map(|(i, prof)| {
            let server_id = prof.server_id();
            let state = match self.pool.find_slot_by_id(server_id) {
                Some(idx) => self.pool.slots[idx].status.borrow().conn_state.clone(),
                None => ServerConnState::Disconnected,
            };
            HalServerInfo { server_id, label: prof.tree_label(), config_idx: Some(i), state }
        })
    }

    fn servers_changed(&mut self) -> bool {
        let mut has_changed = core::mem::take(&mut self.has_new_config);
        for slot in &self.pool.slots {
            has_changed |= core::mem::take(&mut slot.status.borrow_mut().has_new_state);
        }
        has_changed
    }

    fn now_us(&self) -> u64 {
        Instant::now().as_micros()
    }

    async fn poll_key(&mut self) -> Option<Key> {
        self.connect_next();
        self.hw.poll_key()
    }

    async fn decodes(&mut self, on: bool) {
        front::decodes(on).await;
    }

    async fn idle(&mut self) {
        Timer::after(pause(Duration::from_millis(10))).await;
    }

    async fn battery(&mut self) -> Option<Battery> {
        keyboard::cached_battery()
    }

    async fn wifi_rssi(&mut self) -> Option<i16> {
        self.hw.radio.rssi()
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

    async fn rpc(
        &mut self,
        server_id: ServerId,
        method: &'static str,
        params: &dyn Display,
    ) -> Result<Range<usize>, ()> {
        self.post(server_id, method, params).await?;
        self.finish_post().await
    }

    async fn answered(&mut self) -> Result<Range<usize>, ()> {
        self.finish_post().await
    }

    fn drop_post(&mut self) {
        if let Some(posted) = self.posted.take() {
            self.pool.slots[posted.slot].stop_asking();
        }
    }

    async fn tell(&mut self, server_id: ServerId, method: &'static str, params: &dyn Display) {
        // The app is done with that pane.
        let _ = self.finish_post().await;
        let slot = self.pool.find_slot_by_id(server_id).map(|idx| &self.pool.slots[idx]);
        if slot.is_none_or(|slot| slot.cmd_ch.is_full()) {
            // It did not do yet what it was told before.
            return;
        }
        if self.post(server_id, method, params).await.is_ok()
            && let Some(posted) = &mut self.posted
        {
            (posted.until, posted.is_told) = (Instant::now() + TOLD_WITHIN, true);
        }
    }

    fn give_up(&mut self, when: Option<GiveUp>) -> Option<Key> {
        let key = match self.way_out.take() {
            Some(WayOut::OnKey(is_it)) if self.gave_up => keyboard::take_through(is_it),
            _ => None,
        };
        self.gave_up = false;
        self.way_out = when.map(|when| match when {
            GiveUp::OnKey(is_it) => WayOut::OnKey(is_it),
            GiveUp::AfterUs(us) => WayOut::At(Instant::now() + Duration::from_micros(us)),
        });
        key
    }

    async fn settle(&mut self) {
        self.finish_close().await;
        let _ = self.finish_post().await;
    }

    async fn poll_control_events(&mut self) -> Vec<ServerId, MAX_SERVERS> {
        self.send_close();
        let collect = || {
            let mut out = Vec::new();
            for slot in &self.pool.slots {
                if slot.take_event_flag() {
                    out.extend(slot.status.borrow().server_id);
                }
            }
            out
        };

        let first = collect();
        if !first.is_empty() {
            self.hw.mark_active();
            return first;
        }
        // The app may have something to ask after the next answer. To look for that all the time would take
        // much from the tasks that get it.
        let answered = async {
            match self.posted.as_ref().map(|posted| &self.pool.slots[posted.slot].rpc_resp) {
                // Nobody may take one that is there already.
                Some(answer) if !answer.signaled() => answer.signal(answer.wait().await),
                _ => core::future::pending().await,
            }
        };
        select(answered, Timer::after(pause(Duration::from_millis(4)))).await;
        let second = collect();
        if second.is_empty() {
            self.hw.maybe_enter_power_save();
        } else {
            self.hw.mark_active();
        }
        second
    }

    fn next_notification(&mut self) -> Option<RexNotification> {
        self.pool.news.borrow_mut().next_notification()
    }

    fn next_status(&mut self) -> Option<StatusChange> {
        self.pool.news.borrow_mut().next_status()
    }

    fn next_size(&mut self) -> Option<SizeChange> {
        self.pool.news.borrow_mut().next_size()
    }

    async fn open_data_stream(
        &mut self,
        server_id: ServerId,
        request: &dyn Display,
    ) -> Result<(), ()> {
        self.close_data_stream().await;
        self.finish_close().await;
        let idx = self.ask(server_id, request, |call| WorkerCmd::OpenData { call }).await?;
        let slot = &self.pool.slots[idx];
        let opened = self.wait_for(slot.open_data_resp.wait());
        let opened = with_timeout(Duration::from_secs(20), opened).await;
        // If it opens after all, the worker closes it.
        slot.stop_asking();
        opened.map_err(|_| ())???;
        self.active_data_slot = Some(idx);
        Ok(())
    }

    async fn close_data_stream(&mut self) {
        self.live_queue.clear();
        if let Some(idx) = self.active_data_slot.take() {
            self.pool.slots[idx].close_data_done.reset();
            self.closing = Some((idx, false));
            self.send_close();
        }
    }

    fn dropped_history(&mut self) -> usize {
        let dropped = self.active_data_slot.map_or(0, |_| self.pool.live.dropped_history());
        if dropped != self.dropped_history {
            self.dropped_history = dropped;
            // So that the radio does not go to sleep meanwhile.
            self.hw.last_activity = Instant::now();
        }
        dropped
    }

    async fn poll_data_chunk(&mut self, wait: bool, out: &mut [u8]) -> Result<DataPoll, ()> {
        Ok(self.next_data_chunk(wait, out).await)
    }

    async fn connect_server(&mut self, config_idx: usize) -> Result<(), Text> {
        self.hw.mark_active();
        let profile = self.hw.cfg.servers.get(config_idx).ok_or(text::SERVER_GONE)?;
        if !profile.is_valid() {
            return Err(text::SERVER_NO_ADDRESS);
        }
        self.start_connect(config_idx);
        Ok(())
    }

    fn save_userdb(&mut self, userdb: &UserDb) -> bool {
        self.hw.save_userdb(userdb)
    }

    fn config(&self) -> &PicoConfig {
        self.hw.cfg
    }

    fn config_mut(&mut self) -> &mut PicoConfig {
        self.has_new_config = true;
        self.hw.cfg
    }

    fn card_themes(&mut self) -> CardThemes {
        self.hw.sd.map_or_default(|sd| sd.borrow().themes())
    }

    fn card_theme(&mut self, name: &str) -> Option<Colors> {
        self.hw.sd?.borrow().load_theme(name)
    }

    fn save_config(&mut self) -> bool {
        self.sync_pool_with_config();
        self.hw.save_config()
    }

    fn joined_wifi(&self) -> Option<Typed> {
        self.hw.joined_wifi()
    }

    fn about(&self) -> About {
        let mut about = self.hw.about();
        if let Some(address) = self.hw.radio.address() {
            let _ = about.insert(0, (text::ADDRESS, cut(address)));
        }
        about
    }

    fn set_lights(&mut self, screen: u8, keys: u8) {
        keyboard::set_lights(screen, keys);
    }

    fn set_standby_after(&mut self, minutes: u8) {
        keyboard::set_standby_after(minutes);
    }

    async fn scan_wifi(&mut self) -> Vec<WifiAp, MAX_SCANNED> {
        self.hw.mark_active();
        self.hw.radio.scan().await
    }

    fn is_network_lost(&mut self) -> bool {
        if self.hw.radio.address().is_some() {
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

    fn join_wifi(&mut self) {
        self.hw.joined_ssid.clear();
    }

    fn tailscale_revision(&self) -> u32 {
        self.hw.tailscale.revision()
    }

    fn with_tailscale<R>(&self, look: impl FnOnce(&TailscaleView) -> R) -> R {
        look(&self.hw.tailscale.view.borrow())
    }

    #[expect(unsafe_code, reason = "Core 1 borrows what the future does")]
    async fn show<R: Send>(
        &mut self,
        draw: impl FnOnce(&mut PicoCalcDisplay, &PicoConfig, &TailscaleView) -> R + Send,
    ) -> R {
        let (display, cfg) = (&mut self.hw.display, &*self.hw.cfg);
        let tailscale = self.hw.tailscale.view.lend();
        // SAFETY: as for `draw`.
        unsafe { core1::run_or_do(move || draw(display, cfg, &tailscale)) }.await
    }

    fn tailscale_request(&mut self, request: TailscaleRequest) {
        self.hw.tailscale.request(request);
    }

    fn update_firmware(&mut self) {
        self.hw.download = Some(Download::Firmware);
    }

    fn has_card(&self) -> bool {
        self.hw.sd.is_some()
    }

    fn download_dictionary(&mut self, file: DictFile) {
        self.hw.download = Some(Download::Dictionary(file));
    }
}
