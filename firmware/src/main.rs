//! pico-rex RP2350 (Raspberry Pi Pico 2 W + ClockworkPi PicoCalc) firmware.
//!
//! Zero compile-time credentials: Wi-Fi SSID/password and Rex SSH/WS servers are
//! configured interactively on the PicoCalc (press `W` / `C` on the tree list, or
//! automatically on first boot) and persisted to `/PICO-REX/CONFIG.JSN` on the SPI0
//! TF card (with optional OpenSSH Ed25519 key at `/PICO-REX/SSH.KEY`).
//!
//! Keeps up to 5 Rex servers simultaneously connected via independent Embassy SSH/WS
//! worker tasks so their trees expand together and `F2..F10` switches panes across
//! servers without re-handshaking SSH.

#![no_std]
#![no_main]

extern crate alloc;

mod audio;
mod display;
mod crash;
mod heap;
mod herdr_client;
mod keyboard;
mod net;
mod psram;
mod sdcard;
mod server_pool;
mod ssh;
mod tailscale;
mod ws_client;

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;
use core::mem::MaybeUninit;

use cyw43::aligned_bytes;
use cyw43_pio::{PioSpi, RM2_CLOCK_DIVIDER};
use embassy_executor::Spawner;
use embassy_net::{Config as NetConfig, Stack, StackResources};
use embassy_rp::block::ImageDef;
use embassy_rp::gpio::{Level, Output};
use embassy_rp::i2c::I2c;
use embassy_rp::peripherals::{DMA_CH0, I2C1, PIO0, PIO1, TRNG};
use embassy_rp::pio::{InterruptHandler as PioInterruptHandler, Pio};
use embassy_rp::{bind_interrupts, dma};
use embassy_futures::select::{Either3, select3};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use serde_json::Value;
use static_cell::StaticCell;

use pico_rex_core::app::{
    AppConfig, DataPoll, HalServerInfo, HistoryPoll, LIVE_DATA_PSRAM_AREA, PicoRexApp, PlatformHal,
};
use pico_rex_core::config::{PicoConfig, WifiAp};
use pico_rex_core::ime::{
    BUILTIN_DICT_BYTES, DictSource, PinyinIme, PrdbDict, PsramCachedDict, SliceDictSource, UserDb,
};
use pico_rex_core::key::Key;
use pico_rex_core::protocol::{RexNotification, ServerConnState};
use pico_rex_core::psram::{PsramQueue, PsramStore};
use pico_rex_core::renderer::StripRenderer;
use pico_rex_core::tailscale::{TailscaleRequest, TailscaleView};

use crate::display::{PicoCalcDisplay, PicoCalcDisplayHw};
use crate::keyboard::PicoCalcKeyboard;
use crate::net::Dialer;
use crate::psram::PioPsram;
use crate::sdcard::{SdCardStorage, SdRimeSource};
use crate::server_pool::{
    HistoryItem, MAX_CONCURRENT_SERVERS, RpcReply, ServerPool, WorkerCmd, server_worker_task,
};
use crate::tailscale::{Tailscale, tailscale_task};

#[unsafe(link_section = ".start_block")]
#[used]
pub static IMAGE_DEF: ImageDef = ImageDef::secure_exe();

#[unsafe(link_section = ".bi_entries")]
#[used]
pub static PICOTOOL_ENTRIES: [embassy_rp::binary_info::EntryAddr; 4] = [
    embassy_rp::binary_info::rp_program_name!(c"pico-rex"),
    embassy_rp::binary_info::rp_program_description!(
        c"Rex terminal client for PicoCalc (RP2350 + libghostty-vt + multi-SSH)"
    ),
    embassy_rp::binary_info::rp_cargo_version!(),
    embassy_rp::binary_info::rp_program_build_attribute!(),
];

/// Shared handle to PicoCalc's 8 MB PIO PSRAM (see `pico_rex_core::app` for its layout).
#[derive(Clone)]
struct SharedPsram(Rc<RefCell<PioPsram<'static>>>);

impl PsramStore for SharedPsram {
    fn capacity(&self) -> usize {
        self.0.borrow().capacity()
    }

    fn read(&mut self, addr: usize, dst: &mut [u8]) -> bool {
        self.0.borrow_mut().read(addr, dst)
    }

    fn write(&mut self, addr: usize, src: &[u8]) -> bool {
        self.0.borrow_mut().write(addr, src)
    }
}

/// Tier B (TF-card `RIME.BIN` + upper 4 MB PSRAM page cache) with Tier A Flash fallback.
enum FirmwareDictSource {
    SdCached(PsramCachedDict<SdRimeSource, SharedPsram>),
    Builtin(SliceDictSource),
}

impl DictSource for FirmwareDictSource {
    fn len(&self) -> usize {
        match self {
            Self::SdCached(c) => c.len(),
            Self::Builtin(s) => s.len(),
        }
    }

    fn read_at(&mut self, offset: usize, out: &mut [u8]) -> bool {
        match self {
            Self::SdCached(c) => c.read_at(offset, out),
            Self::Builtin(s) => s.read_at(offset, out),
        }
    }
}

bind_interrupts!(struct Irqs {
    PIO0_IRQ_0 => PioInterruptHandler<PIO0>;
    PIO1_IRQ_0 => PioInterruptHandler<PIO1>;
    I2C1_IRQ => embassy_rp::i2c::InterruptHandler<I2C1>;
    DMA_IRQ_0 => dma::InterruptHandler<DMA_CH0>;
    TRNG_IRQ => embassy_rp::trng::InterruptHandler<TRNG>;
});

#[embassy_executor::task]
async fn cyw43_task(
    runner: cyw43::Runner<
        'static,
        cyw43::SpiBus<Output<'static>, PioSpi<'static, PIO0, 0>>,
    >,
) -> ! {
    runner.run().await
}

#[embassy_executor::task]
async fn net_task(mut runner: embassy_net::Runner<'static, cyw43::NetDriver<'static>>) -> ! {
    runner.run().await
}

async fn scan_cyw43_aps(control: &mut cyw43::Control<'_>) -> Vec<WifiAp> {
    let mut aps = Vec::new();
    let mut scanner = control.scan(cyw43::ScanOptions::default()).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while aps.len() < 32 {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match with_timeout(deadline - now, scanner.next()).await {
            Ok(Some(bss)) => {
                let len = (bss.ssid_len as usize).min(bss.ssid.len());
                if let Ok(ssid) = core::str::from_utf8(&bss.ssid[..len]) {
                    let s = ssid.trim();
                    if !s.is_empty() {
                        aps.push(WifiAp {
                            ssid: s.to_string(),
                            rssi: bss.rssi,
                        });
                    }
                }
            }
            _ => break,
        }
    }
    aps
}

/// Idle duration on the Picker before switching CYW43439 Wi-Fi from `Performance`
/// to `PowerSave` (wakes back to `Performance` immediately on any key, data, or RPC).
const WIFI_IDLE_POWERSAVE_SECS: u64 = 45;

/// Hardware peripherals shared between offline config pages and online multi-server Rex sessions.
struct HwCtx<'a> {
    display: &'a mut PicoCalcDisplay,
    psram: &'a mut SharedPsram,
    sd: Option<&'a Rc<RefCell<SdCardStorage>>>,
    wifi_ctrl: &'a mut cyw43::Control<'static>,
    cfg: &'a mut PicoConfig,
    net_status: &'a mut String,
    tailscale: &'static Tailscale,
    wifi_reconnect_requested: bool,
    server_reconnect_requested: bool,
    last_activity: Instant,
    wifi_power_save: bool,
}

impl HwCtx<'_> {
    fn save_config(&mut self, cfg: &PicoConfig) -> bool {
        *self.cfg = cfg.clone();
        self.tailscale.configure(cfg);
        self.sd.is_some_and(|sd| sd.borrow_mut().save_config(cfg))
    }

    fn load_ssh_key(&self) -> String {
        self.sd.map_or_default(|sd| sd.borrow_mut().load_ssh_key())
    }

    async fn poll_key(&mut self) -> Option<Key> {
        let key = keyboard::try_poll_key();
        if key.is_some() {
            self.mark_active().await;
        }
        key
    }

    /// Marks user/network activity and wakes CYW43439 back to `Performance` if sleeping.
    async fn mark_active(&mut self) {
        self.last_activity = Instant::now();
        if self.wifi_power_save {
            self.wifi_ctrl
                .set_power_management(cyw43::PowerManagementMode::Performance)
                .await;
            self.wifi_power_save = false;
        }
    }

    /// Drops CYW43439 into `PowerSave` after `WIFI_IDLE_POWERSAVE_SECS` of inactivity
    /// to cut radio power and heat while keeping TCP keep-alive connections online.
    async fn maybe_enter_power_save(&mut self) {
        if !self.wifi_power_save
            && self.last_activity.elapsed() >= Duration::from_secs(WIFI_IDLE_POWERSAVE_SECS)
        {
            self.wifi_ctrl
                .set_power_management(cyw43::PowerManagementMode::PowerSave)
                .await;
            self.wifi_power_save = true;
        }
    }
}

/// Offline HAL used when Wi-Fi is not configured yet or no server could connect on boot.
struct OfflineConfigHal<'a, 'b> {
    hw: &'a mut HwCtx<'b>,
}

#[expect(clippy::unused_async_trait_impl, reason = "the trait is async for those that do wait")]
impl PlatformHal for OfflineConfigHal<'_, '_> {
    type Display = PicoCalcDisplay;
    type Psram = SharedPsram;

    fn display_mut(&mut self) -> &mut Self::Display {
        self.hw.display
    }

    fn psram_mut(&mut self) -> &mut Self::Psram {
        self.hw.psram
    }

    fn servers(&self) -> Vec<HalServerInfo> {
        Vec::new()
    }

    fn now_us(&self) -> u64 {
        Instant::now().as_micros()
    }

    async fn poll_key(&mut self) -> Option<Key> {
        self.hw.poll_key().await
    }

    async fn idle(&mut self) {
        Timer::after(Duration::from_millis(10)).await;
    }

    async fn battery_pct(&mut self) -> Option<u8> {
        keyboard::cached_battery_pct()
    }

    fn beep(&mut self) {
        audio::trigger_beep();
    }

    fn notify_sound(&mut self) {
        audio::trigger_notify();
    }

    async fn control_rpc_raw(
        &mut self,
        _server_id: &str,
        _method: &str,
        _payload: &Value,
    ) -> Result<Value, ()> {
        Err(())
    }

    async fn poll_control_events(&mut self) -> Vec<String> {
        Vec::new()
    }

    async fn open_data_stream(&mut self, _server_id: &str, _ticket: &str) -> Result<(), ()> {
        Err(())
    }

    async fn close_data_stream(&mut self) {}

    async fn poll_data_chunk(&mut self, _wait: bool) -> Result<DataPoll, ()> {
        Ok(DataPoll::None)
    }

    fn save_userdb(&mut self, bytes: &[u8]) -> bool {
        self.hw
            .sd
            .is_some_and(|sd| sd.borrow_mut().save_userdb(bytes))
    }

    fn load_config(&mut self) -> PicoConfig {
        self.hw.cfg.clone()
    }

    fn save_config(&mut self, cfg: &PicoConfig) -> bool {
        self.hw.save_config(cfg)
    }

    fn net_status_label(&self) -> String {
        self.hw.net_status.clone()
    }

    fn storage_tag(&self) -> &'static str {
        if self.hw.sd.is_some() { "SD" } else { "RAM" }
    }

    async fn scan_wifi(&mut self) -> Vec<WifiAp> {
        self.hw.mark_active().await;
        scan_cyw43_aps(self.hw.wifi_ctrl).await
    }

    async fn apply_wifi_config(&mut self, cfg: &PicoConfig) -> Result<bool, String> {
        if !cfg.has_wifi() {
            return Err(String::from("Wi-Fi SSID cannot be empty"));
        }
        *self.hw.cfg = cfg.clone();
        self.hw.wifi_reconnect_requested = true;
        Ok(true)
    }

    async fn apply_server_config(&mut self, cfg: &PicoConfig) -> Result<bool, String> {
        if !cfg.has_rex_target() {
            return Err(String::from("Host cannot be empty"));
        }
        *self.hw.cfg = cfg.clone();
        self.hw.server_reconnect_requested = true;
        Ok(true)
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
}

/// Room kept in the PSRAM queue for the next chunk, which is at most one WebSocket read.
const LIVE_QUEUE_MIN_FREE: usize = 8 * 1024;

/// History on its way from `ServerPool::history_ch` to PSRAM.
#[derive(Default)]
struct HistoryDownload {
    generation: u8,
    area: core::ops::Range<usize>,
    len: usize,
    /// Whether all of it came, once no more is coming.
    ended: Option<bool>,
}

/// Multi-server RP2350 Embassy HAL routing `PicoRexApp` across up to 5 live worker slots.
struct MultiServerHal<'a, 'b> {
    hw: &'a mut HwCtx<'b>,
    stack: Stack<'static>,
    pool: &'static ServerPool,
    active_data_slot: Option<usize>,
    /// Terminal output that arrived while the app was waiting for an RPC response.
    live_queue: PsramQueue,
    /// The data stream closed after what is in `live_queue`.
    live_queue_closed: bool,
    history: HistoryDownload,
    link_down_since: Option<Instant>,
}

impl MultiServerHal<'_, '_> {
    fn sync_pool_with_config(&self, cfg: &PicoConfig) {
        // Disconnect any slot whose profile was removed from `cfg.servers`, and update aliases in-place.
        for idx in 0..MAX_CONCURRENT_SERVERS {
            let sid = self.pool.slots[idx].status.borrow().server_id.clone();
            if sid.is_empty() {
                continue;
            }
            if let Some(prof) = cfg
                .servers
                .iter()
                .find(|p| p.is_valid() && p.server_id() == sid)
            {
                self.pool.update_label(&sid, prof.tree_label());
            } else {
                self.pool.disconnect_slot(idx);
            }
        }
    }

    async fn rpc(&mut self, server_id: &str, method: &str, params: &Value) -> Result<RpcReply, ()> {
        let cmd = WorkerCmd::Rpc {
            method: method.to_string(),
            payload: params.clone(),
        };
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
        let mut done = core::pin::pin!(done);
        loop {
            let output = async {
                match self.active_data_slot {
                    Some(data_idx)
                        if !self.live_queue_closed
                            && self.live_queue.free(self.hw.psram) >= LIVE_QUEUE_MIN_FREE =>
                    {
                        self.pool.slots[data_idx].data_ch.receive().await
                    }
                    _ => core::future::pending().await,
                }
            };
            let history = self.pool.history_ch.receive();
            match select3(done.as_mut(), output, history).await {
                Either3::First(res) => return res,
                Either3::Second(DataPoll::Chunk(bytes)) => {
                    self.live_queue.push(self.hw.psram, &bytes);
                }
                Either3::Second(DataPoll::Closed) => self.live_queue_closed = true,
                Either3::Second(DataPoll::None | DataPoll::Lost) => {}
                Either3::Third(item) => self.store_history(item),
            }
        }
    }

    fn store_history(&mut self, item: HistoryItem) {
        let download = &mut self.history;
        match item {
            _ if download.ended.is_some() => {}
            HistoryItem::Text(generation, text) if generation == download.generation => {
                let at = download.area.start + download.len;
                if at + text.len() <= download.area.end && self.hw.psram.write(at, &text) {
                    download.len += text.len();
                } else {
                    download.ended = Some(false);
                }
            }
            HistoryItem::End(generation, complete) if generation == download.generation => {
                download.ended = Some(complete);
            }
            _ => {}
        }
    }

    async fn next_data_chunk(&mut self, wait: bool) -> Result<DataPoll, ()> {
        let Some(idx) = self.active_data_slot else {
            if wait {
                Timer::after(Duration::from_millis(4)).await;
            }
            return Ok(DataPoll::None);
        };
        let slot = &self.pool.slots[idx];
        if slot.data_lost.get() {
            // The new snapshot will have what this leads to.
            self.live_queue.clear();
        }
        if let Some(chunk) = self.live_queue.pop(self.hw.psram, 2048) {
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
        match with_timeout(Duration::from_millis(3), slot.data_ch.receive()).await {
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
impl PlatformHal for MultiServerHal<'_, '_> {
    type Display = PicoCalcDisplay;
    type Psram = SharedPsram;

    fn display_mut(&mut self) -> &mut Self::Display {
        self.hw.display
    }

    fn psram_mut(&mut self) -> &mut Self::Psram {
        self.hw.psram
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
        self.hw.poll_key().await
    }

    async fn idle(&mut self) {
        Timer::after(Duration::from_millis(10)).await;
    }

    async fn battery_pct(&mut self) -> Option<u8> {
        keyboard::cached_battery_pct()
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
        Timer::after(Duration::from_millis(4)).await;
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
            slot.cmd_ch.send(WorkerCmd::OpenData {
                request: request.to_string(),
            }),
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
            let _ = with_timeout(Duration::from_secs(1), slot.cmd_ch.send(WorkerCmd::CloseData))
                .await;
            let _ = with_timeout(Duration::from_secs(3), slot.close_data_done.wait()).await;
            slot.drain_data_channel();
        }
    }

    async fn write_data_stream(&mut self, input: &[u8]) -> Result<(), ()> {
        self.hw.mark_active().await;
        let slot = &self.pool.slots[self.active_data_slot.ok_or(())?];
        let cmd = WorkerCmd::Write(input.to_vec());
        with_timeout(Duration::from_secs(2), slot.cmd_ch.send(cmd)).await.map_err(|_| ())
    }

    async fn start_history(
        &mut self,
        server_id: &str,
        request: &str,
        area: core::ops::Range<usize>,
    ) -> Result<(), ()> {
        let generation = self.history.generation.wrapping_add(1);
        self.history = HistoryDownload {
            generation,
            area,
            len: 0,
            ended: None,
        };
        let cmd = WorkerCmd::OpenHistory {
            request: request.to_string(),
            generation,
        };
        self.call(server_id, cmd).await.map(|_| ())
    }

    async fn poll_history(&mut self, wait: bool) -> HistoryPoll {
        if wait && self.history.ended.is_none() {
            self.store_output_until(Timer::after(Duration::from_millis(5))).await;
        }
        match self.history.ended {
            None => HistoryPoll::Pending,
            Some(true) => HistoryPoll::Done(self.history.len),
            Some(false) => HistoryPoll::Failed,
        }
    }

    async fn poll_data_chunk(&mut self, wait: bool) -> Result<DataPoll, ()> {
        while let Ok(item) = self.pool.history_ch.try_receive() {
            self.store_history(item);
        }
        let polled = self.next_data_chunk(wait).await;
        if let Ok(DataPoll::Chunk(chunk)) = &polled {
            self.pool.consume_live(chunk.len());
        }
        polled
    }

    async fn connect_server(&mut self, config_idx: usize) -> Result<(), String> {
        self.hw.mark_active().await;
        let Some(prof) = self.hw.cfg.servers.get(config_idx).cloned() else {
            return Err(String::from("Invalid server index"));
        };
        if !prof.is_valid() {
            return Err(String::from("Host cannot be empty"));
        }
        let ssh_key = self.hw.load_ssh_key();
        self.pool
            .start_connect(prof, ssh_key, self.hw.sd.is_some());
        Ok(())
    }

    fn save_userdb(&mut self, bytes: &[u8]) -> bool {
        self.hw
            .sd
            .is_some_and(|sd| sd.borrow_mut().save_userdb(bytes))
    }

    fn load_config(&mut self) -> PicoConfig {
        self.hw.cfg.clone()
    }

    fn save_config(&mut self, cfg: &PicoConfig) -> bool {
        self.sync_pool_with_config(cfg);
        self.hw.save_config(cfg)
    }

    fn net_status_label(&self) -> String {
        self.hw.net_status.clone()
    }

    fn storage_tag(&self) -> &'static str {
        if self.hw.sd.is_some() { "SD" } else { "RAM" }
    }

    async fn scan_wifi(&mut self) -> Vec<WifiAp> {
        self.hw.mark_active().await;
        scan_cyw43_aps(self.hw.wifi_ctrl).await
    }

    fn is_network_lost(&mut self) -> bool {
        if self.stack.is_link_up() && self.stack.is_config_up() {
            self.link_down_since = None;
            return false;
        }
        let now = Instant::now();
        let since = *self.link_down_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= Duration::from_secs(2) {
            self.hw.wifi_reconnect_requested = true;
            return true;
        }
        false
    }

    async fn apply_wifi_config(&mut self, cfg: &PicoConfig) -> Result<bool, String> {
        if !cfg.has_wifi() {
            return Err(String::from("Wi-Fi SSID cannot be empty"));
        }
        *self.hw.cfg = cfg.clone();
        self.hw.wifi_reconnect_requested = true;
        Ok(true)
    }

    async fn apply_server_config(&mut self, cfg: &PicoConfig) -> Result<bool, String> {
        let Some(prof) = cfg.active_profile().cloned() else {
            return Err(String::from("Host cannot be empty"));
        };
        *self.hw.cfg = cfg.clone();
        self.sync_pool_with_config(cfg);
        let ssh_key = self.hw.load_ssh_key();
        self.pool
            .start_connect(prof, ssh_key, self.hw.sd.is_some());
        // Handled live in the multi-server pool without tearing down other servers!
        Ok(false)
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
}

/// Runs the shared `PicoRexApp` Wi-Fi configuration page (`W`) offline until saved.
async fn run_offline_wifi_config(
    app: &mut PicoRexApp<FirmwareDictSource>,
    hw: &mut HwCtx<'_>,
    msg: &str,
) {
    hw.wifi_reconnect_requested = false;
    hw.server_reconnect_requested = false;
    let mut hal = OfflineConfigHal { hw };
    app.init_wifi_config(&mut hal, msg, true);
    while app.step(&mut hal).await {}
}

/// Runs the shared `PicoRexApp` Rex Server configuration page (`C`) offline until saved.
async fn run_offline_server_config(
    app: &mut PicoRexApp<FirmwareDictSource>,
    hw: &mut HwCtx<'_>,
    msg: &str,
) {
    hw.wifi_reconnect_requested = false;
    hw.server_reconnect_requested = false;
    let mut hal = OfflineConfigHal { hw };
    app.init_server_config(&mut hal, msg, true);
    while app.step(&mut hal).await {}
}

/// Draws the initial hardware boot splash using a temporary `StripRenderer` in its own
/// non-inlined stack frame so those 6.4 KiB are popped immediately and never bloat `main`'s
/// async `poll()` stack during terminal snapshot decoding.
#[inline(never)]
fn draw_boot_splash(display: &mut PicoCalcDisplay) {
    let mut boot_renderer = StripRenderer::new();
    boot_renderer.draw_status_screen(display, "PICO-REX (RP2350)", "Booting hardware...");
    boot_renderer.draw_status_bar(display, "Init I2C + PSRAM + SD...", "Core1 SPI");
}

/// Shows why the last run ended, if it crashed, until a key is pressed.
async fn show_crash(display: &mut PicoCalcDisplay, kbd: &mut PicoCalcKeyboard<'_>) {
    let Some(report) = crash::unread() else {
        return;
    };
    draw_crash(display, report);
    // Keys from before the restart do not count.
    let start = Instant::now();
    while kbd.poll_key().await.is_none() || start.elapsed() < Duration::from_secs(1) {
        Timer::after(Duration::from_millis(10)).await;
    }
    crash::mark_read();
    draw_boot_splash(display);
}

#[inline(never)]
fn draw_crash(display: &mut PicoCalcDisplay, report: &str) {
    let mut renderer = StripRenderer::new();
    renderer.draw_status_screen(display, "PICO-REX crashed and started again", report);
    renderer.draw_status_bar(display, "Any key: go on", "");
}

#[inline(never)]
fn init_cyw43_state() -> &'static mut cyw43::State {
    static CYW43_STATE: StaticCell<cyw43::State> = StaticCell::new();
    CYW43_STATE.init(cyw43::State::new())
}

/// Sockets: DNS, DHCP, one per server and one more for the terminal of a `ws://` server; for
/// Tailscale also a UDP socket, its server and two relays.
#[inline(never)]
fn init_net_resources() -> &'static mut StackResources<12> {
    static NET_RES: StaticCell<StackResources<12>> = StaticCell::new();
    NET_RES.init(StackResources::new())
}

#[inline(never)]
fn init_server_pool() -> &'static ServerPool {
    static SERVER_POOL: StaticCell<ServerPool> = StaticCell::new();
    SERVER_POOL.init(ServerPool::new())
}

#[inline(never)]
fn init_tailscale() -> &'static Tailscale {
    static TAILSCALE: StaticCell<Tailscale> = StaticCell::new();
    TAILSCALE.init_with(Tailscale::new)
}

/// Initializes the IME dictionary (TF-card + PSRAM cache or built-in ROM) and constructs
/// `PicoRexApp` in-place inside a static slot so its ~7.2 KiB struct never sits on `main`'s
/// async stack frame during terminal snapshot decoding.
#[inline(never)]
fn init_ime_and_app(
    sd_storage: Option<&Rc<RefCell<SdCardStorage>>>,
    psram: &SharedPsram,
    cfg: &PicoConfig,
) -> (&'static mut PicoRexApp<FirmwareDictSource>, &'static str) {
    use core::sync::atomic::{AtomicBool, Ordering};
    static APP_TAKEN: AtomicBool = AtomicBool::new(false);
    static mut APP_SLOT: MaybeUninit<PicoRexApp<FirmwareDictSource>> = MaybeUninit::uninit();
    assert!(!APP_TAKEN.swap(true, Ordering::AcqRel));

    let userdb = sd_storage.map_or_else(
        || UserDb::new(256),
        |sd| {
            let bytes = sd.borrow_mut().load_userdb();
            UserDb::from_bytes(&bytes, 256)
        },
    );

    // Upper PSRAM (4 MB..8 MB): 4 KiB page cache (1024 slots, 2 KiB of SRAM for their tags).
    // With half the slots, familiar words need about twice as many TF card reads.
    let ime = if let Some(sd_src) =
        sd_storage.and_then(|sd| SdRimeSource::new(Rc::clone(sd)))
    {
        let cached = PsramCachedDict::new(sd_src, psram.clone(), 4 * 1024 * 1024, 1024);
        if let Some(dict) = PrdbDict::open(FirmwareDictSource::SdCached(cached)) {
            PinyinIme::new(dict, userdb, "SD")
        } else {
            let dict =
                PrdbDict::open(FirmwareDictSource::Builtin(SliceDictSource(BUILTIN_DICT_BYTES)))
                    .expect("built-in PRDB");
            PinyinIme::new(dict, UserDb::new(256), "ROM")
        }
    } else {
        let dict = PrdbDict::open(FirmwareDictSource::Builtin(SliceDictSource(BUILTIN_DICT_BYTES)))
            .expect("built-in PRDB");
        PinyinIme::new(dict, userdb, "ROM")
    };

    let dict_tag = ime.dict_tag();
    let mut app = PicoRexApp::new(ime, AppConfig::rp2350());
    app.set_theme(cfg.theme);
    app.set_font(cfg.font);
    let app_ref = unsafe { (&mut *core::ptr::addr_of_mut!(APP_SLOT)).write(app) };
    (app_ref, dict_tag)
}

#[embassy_executor::main(executor = "embassy_rp::executor::Executor", entry = "cortex_m_rt::entry")]
async fn main(spawner: Spawner) {
    crash::guard_stack();
    heap::init();
    let p = embassy_rp::init(embassy_rp::config::Config::default());

    // 1. Initialize 320x320 SPI1 LCD and offload 75 MHz SPI1 blitting to RP2350 Core 1
    let mut display_hw = PicoCalcDisplayHw::new(
        p.SPI1, p.PIN_10, p.PIN_11, p.PIN_13, p.PIN_14, p.PIN_15,
    );
    display_hw.init().await;
    let mut display = PicoCalcDisplay::spawn_on_core1(p.CORE1, display_hw);

    draw_boot_splash(&mut display);

    // 2. Initialize STM32 I2C1 keyboard & backlight + PWM speaker task
    //    (defer spawning `kbd_task` until after CYW43 init so I2C never delays Wi-Fi boot)
    let i2c = I2c::new_async(p.I2C1, p.PIN_7, p.PIN_6, Irqs, PicoCalcKeyboard::i2c_config());
    let mut kbd = PicoCalcKeyboard::new(i2c);
    kbd.set_lcd_backlight(180).await;
    kbd.set_kbd_backlight(40).await;
    show_crash(&mut display, &mut kbd).await;
    spawner
        .spawn(audio::audio_task(p.PWM_SLICE5, p.PIN_26, p.PIN_27).unwrap());

    // 3. Initialize PicoCalc 8 MB PIO1 PSRAM (APS6404L)
    let pio1 = Pio::new(p.PIO1, Irqs);
    let psram_raw = PioPsram::init(pio1, p.PIN_21, p.PIN_2, p.PIN_3, p.PIN_20);
    let psram_mb = psram_raw.capacity() / (1024 * 1024);
    let mut psram = SharedPsram(Rc::new(RefCell::new(psram_raw)));

    // 3b. Mount optional SPI0 TF card (GP16-GP19, GP22) + load runtime config & IME
    let sd_storage = SdCardStorage::try_mount(
        p.SPI0, p.PIN_16, p.PIN_17, p.PIN_18, p.PIN_19, p.PIN_22,
    )
    .map(|s| Rc::new(RefCell::new(s)));

    let mut cfg = sd_storage
        .as_ref()
        .map_or_default(|sd| sd.borrow_mut().load_config());

    let (app, dict_tag) = init_ime_and_app(sd_storage.as_ref(), &psram, &cfg);

    app.draw_status_screen(
        &mut display,
        &format!("PICO-REX  PSRAM {psram_mb}MB  IME:{dict_tag}"),
        "Starting CYW43439 Wi-Fi...",
    );
    app.draw_status_bar(&mut display, "Initializing Wi-Fi...", "CYW43439");

    // 4. Initialize CYW43439 Wi-Fi on PIO0
    let fw = aligned_bytes!("../../poc/cyw43-firmware/43439A0.bin");
    let clm = aligned_bytes!("../../poc/cyw43-firmware/43439A0_clm.bin");
    let nvram = aligned_bytes!(concat!(env!("OUT_DIR"), "/nvram_rp2040.bin"));

    let pwr = Output::new(p.PIN_23, Level::Low);
    let cs = Output::new(p.PIN_25, Level::High);
    let mut pio0 = Pio::new(p.PIO0, Irqs);
    let spi = PioSpi::new(
        &mut pio0.common,
        pio0.sm0,
        RM2_CLOCK_DIVIDER,
        pio0.irq0,
        cs,
        p.PIN_24,
        p.PIN_29,
        dma::Channel::new(p.DMA_CH0, Irqs),
    );

    let (net_device, mut control, runner) =
        cyw43::new(init_cyw43_state(), pwr, spi, fw, nvram).await;
    spawner.spawn(cyw43_task(runner).unwrap());

    control.init(clm).await;
    control
        .set_power_management(cyw43::PowerManagementMode::Performance)
        .await;
    // Let CYW43439 radio & background runner settle after `up()` + `SetPm` so the
    // very first cold-boot `control.join()` succeeds on attempt 1/2 instead of failing.
    Timer::after(Duration::from_millis(500)).await;

    let seed = Instant::now().as_ticks() ^ 0x51A7_9023_u64;
    let (stack, net_runner) = embassy_net::new(
        net_device,
        NetConfig::dhcpv4(embassy_net::DhcpConfig::default()),
        init_net_resources(),
        seed,
    );
    spawner.spawn(net_task(net_runner).unwrap());

    // Spawn the 5 persistent multi-server worker tasks once.
    let pool: &'static ServerPool = init_server_pool();
    let tailscale = init_tailscale();
    tailscale.configure(&cfg);
    spawner.spawn(tailscale_task(tailscale, stack, sd_storage.clone(), p.TRNG).unwrap());
    let dialer = Dialer { stack, tailscale };
    for slot_idx in 0..MAX_CONCURRENT_SERVERS {
        spawner.spawn(server_worker_task(pool, slot_idx, dialer).unwrap());
    }
    spawner.spawn(keyboard::kbd_task(kbd).unwrap());

    let mut joined_ssid = String::new();
    let mut net_status = String::from("Not connected");

    // Outer runtime Wi-Fi (`W`) + Multi-Server Rex (`C`) loop
    loop {
        // 1. Ensure Wi-Fi SSID is configured
        if !cfg.has_wifi() {
            pool.disconnect_all();
            let mut hw = HwCtx {
                display: &mut display,
                psram: &mut psram,
                sd: sd_storage.as_ref(),
                wifi_ctrl: &mut control,
                cfg: &mut cfg,
                net_status: &mut net_status,
                tailscale,
                wifi_reconnect_requested: false,
                server_reconnect_requested: false,
                last_activity: Instant::now(),
                wifi_power_save: false,
            };
            run_offline_wifi_config(app, &mut hw, "Select Scan or enter Wi-Fi").await;
            continue;
        }

        // 2. Join (or switch) Wi-Fi network if not yet joined to `cfg.wifi_ssid`
        if joined_ssid != cfg.wifi_ssid || !stack.is_config_up() {
            pool.disconnect_all();
            if !joined_ssid.is_empty() {
                control
                    .set_power_management(cyw43::PowerManagementMode::Performance)
                    .await;
                let _ = with_timeout(Duration::from_secs(3), control.leave()).await;
                joined_ssid.clear();
            }
            app.draw_status_screen(
                &mut display,
                "PICO-REX  WIFI",
                &format!("Joining {}...", cfg.wifi_ssid),
            );
            app.draw_status_bar(&mut display, &cfg.wifi_ssid, "Joining 1/2...");

            let mut join_opts = if cfg.wifi_pass.is_empty() {
                cyw43::JoinOptions::new_open()
            } else {
                cyw43::JoinOptions::new(cfg.wifi_pass.as_bytes())
            };

            let mut joined = false;
            let mut join_timed_out = false;
            let mut retry_tag: &str = "";
            for attempt in 0..2 {
                if attempt > 0 {
                    let msg = if retry_tag.is_empty() {
                        String::from("Joining 2/2...")
                    } else {
                        format!("Joining 2/2 ({retry_tag})...")
                    };
                    app.draw_status_bar(&mut display, &cfg.wifi_ssid, &msg);
                }
                match with_timeout(
                    Duration::from_secs(12),
                    control.join(&cfg.wifi_ssid, join_opts.clone()),
                )
                .await
                {
                    Ok(Ok(())) => {
                        joined = true;
                        break;
                    }
                    Ok(Err(err)) => {
                        join_timed_out = false;
                        retry_tag = match err {
                            cyw43::JoinError::NetworkNotFound => "NF",
                            cyw43::JoinError::AuthenticationFailure => "Auth",
                            cyw43::JoinError::JoinFailure(_) => "Fail",
                        };
                        if matches!(err, cyw43::JoinError::AuthenticationFailure)
                            && join_opts.auth == cyw43::JoinAuth::Wpa2Wpa3
                        {
                            join_opts.auth = cyw43::JoinAuth::Wpa2;
                        }
                    }
                    Err(_) => {
                        join_timed_out = true;
                        retry_tag = "Tmo";
                        let _ = with_timeout(Duration::from_secs(2), control.leave()).await;
                    }
                }
                Timer::after(Duration::from_millis(300)).await;
            }
            if !joined {
                let (status, err_msg) = if join_timed_out {
                    ("Wi-Fi join timeout", "Wi-Fi join timeout! Check 2.4GHz/signal")
                } else {
                    ("Wi-Fi join failed", "Wi-Fi join failed! Check SSID/Pass")
                };
                net_status = String::from(status);
                let mut hw = HwCtx {
                    display: &mut display,
                    psram: &mut psram,
                    sd: sd_storage.as_ref(),
                    wifi_ctrl: &mut control,
                    cfg: &mut cfg,
                    net_status: &mut net_status,
                    tailscale,
                    wifi_reconnect_requested: false,
                    server_reconnect_requested: false,
                    last_activity: Instant::now(),
                    wifi_power_save: false,
                };
                run_offline_wifi_config(app, &mut hw, err_msg).await;
                continue;
            }
            joined_ssid = cfg.wifi_ssid.clone();

            app.draw_status_bar(&mut display, "Waiting DHCP IPv4...", &cfg.wifi_ssid);
            if with_timeout(Duration::from_secs(12), stack.wait_config_up())
                .await
                .is_err()
            {
                let _ = with_timeout(Duration::from_secs(2), control.leave()).await;
                joined_ssid.clear();
                net_status = String::from("DHCP timeout");
                let mut hw = HwCtx {
                    display: &mut display,
                    psram: &mut psram,
                    sd: sd_storage.as_ref(),
                    wifi_ctrl: &mut control,
                    cfg: &mut cfg,
                    net_status: &mut net_status,
                    tailscale,
                    wifi_reconnect_requested: false,
                    server_reconnect_requested: false,
                    last_activity: Instant::now(),
                    wifi_power_save: false,
                };
                run_offline_wifi_config(app, &mut hw, "DHCP timeout! Check router/2.4GHz")
                    .await;
                continue;
            }

            // Persist verified Wi-Fi credentials to TF card immediately after DHCP succeeds.
            if let Some(sd) = sd_storage.as_ref() {
                let _ = sd.borrow_mut().save_config(&cfg);
            }
        }

        let ip_str = stack.config_v4().map_or_else(
            || String::from("0.0.0.0"),
            |c| format!("{}", c.address.address()),
        );
        net_status = format!("{} ({})", cfg.wifi_ssid, ip_str);

        // 3. Ensure at least one Rex server profile is configured
        let Some(primary_profile) = cfg.active_profile().cloned() else {
            let mut hw = HwCtx {
                display: &mut display,
                psram: &mut psram,
                sd: sd_storage.as_ref(),
                wifi_ctrl: &mut control,
                cfg: &mut cfg,
                net_status: &mut net_status,
                tailscale,
                wifi_reconnect_requested: false,
                server_reconnect_requested: false,
                last_activity: Instant::now(),
                wifi_power_save: false,
            };
            run_offline_server_config(app, &mut hw, "Add a Rex Server to connect").await;
            if hw.wifi_reconnect_requested {
                joined_ssid.clear();
            }
            continue;
        };

        // 4. Connect primary server first (full CPU for fast SSH KEX), then launch other saved
        //    servers (up to MAX_CONCURRENT_SERVERS = 3) in the background as soon as it connects.
        let primary_label = primary_profile.tree_label();
        let through_tailscale = cfg.tailscale && primary_profile.tailscale_address().is_some();
        let primary_sid = primary_profile.server_id();
        let ssh_key = sd_storage
            .as_ref()
            .map_or_default(|sd| sd.borrow_mut().load_ssh_key());
        let sd_mounted = sd_storage.is_some();

        app.draw_status_screen(
            &mut display,
            &format!("PICO-REX  {ip_str}"),
            &format!("Connecting {primary_label}..."),
        );
        app.draw_status_bar(&mut display, &primary_label, "SSH/WS Handshake...");

        let primary_slot = pool.start_connect(primary_profile, ssh_key.clone(), sd_mounted);
        // Tailscale has to start first.
        let wait = if through_tailscale { 60 } else { 25 };
        let wait_deadline = Instant::now() + Duration::from_secs(wait);
        let mut primary_err: Option<String> = None;

        loop {
            let st = pool.slots[primary_slot].snapshot();
            match st.conn_state {
                ServerConnState::Connected => break,
                ServerConnState::Error(msg) => {
                    primary_err = Some(msg);
                    break;
                }
                ServerConnState::Disconnected => {
                    primary_err = Some(String::from("Server disconnected before ready"));
                    break;
                }
                ServerConnState::Connecting => {
                    if Instant::now() >= wait_deadline {
                        primary_err = Some(String::from("Connect timeout"));
                        pool.disconnect_slot(primary_slot);
                        break;
                    }
                    Timer::after(Duration::from_millis(30)).await;
                }
            }
        }

        if let Some(err_msg) = primary_err {
            let mut hw = HwCtx {
                display: &mut display,
                psram: &mut psram,
                sd: sd_storage.as_ref(),
                wifi_ctrl: &mut control,
                cfg: &mut cfg,
                net_status: &mut net_status,
                tailscale,
                wifi_reconnect_requested: false,
                server_reconnect_requested: false,
                last_activity: Instant::now(),
                wifi_power_save: false,
            };
            run_offline_server_config(app, &mut hw, &err_msg).await;
            if hw.wifi_reconnect_requested {
                joined_ssid.clear();
            }
            continue;
        }

        // Kick off background connections for remaining saved servers (up to MAX_CONCURRENT_SERVERS).
        let mut started = 1usize;
        for prof in &cfg.servers {
            if started >= MAX_CONCURRENT_SERVERS {
                break;
            }
            if !prof.is_valid() || prof.server_id() == primary_sid {
                continue;
            }
            pool.start_connect(prof.clone(), ssh_key.clone(), sd_mounted);
            started += 1;
        }

        // 5. Run the unified multi-server `PicoRexApp` session loop.
        let mut hw = HwCtx {
            display: &mut display,
            psram: &mut psram,
            sd: sd_storage.as_ref(),
            wifi_ctrl: &mut control,
            cfg: &mut cfg,
            net_status: &mut net_status,
            tailscale,
            wifi_reconnect_requested: false,
            server_reconnect_requested: false,
            last_activity: Instant::now(),
            wifi_power_save: false,
        };
        let mut hal = MultiServerHal {
            hw: &mut hw,
            stack,
            pool,
            active_data_slot: None,
            live_queue: PsramQueue::new(LIVE_DATA_PSRAM_AREA),
            live_queue_closed: false,
            history: HistoryDownload::default(),
            link_down_since: None,
        };

        if app.init(&mut hal).await.is_ok() {
            while app.step(&mut hal).await {}
            app.shutdown(&mut hal).await;
        } else {
            run_offline_server_config(app, &mut hw, "Rex session bootstrap failed").await;
        }

        if hw.wifi_reconnect_requested {
            pool.disconnect_all();
            Timer::after(Duration::from_millis(100)).await;
            joined_ssid.clear();
            continue;
        }
        if hw.server_reconnect_requested {
            continue;
        }

        Timer::after(Duration::from_secs(1)).await;
    }
}
