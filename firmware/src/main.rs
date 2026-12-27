//! pico-term RP2350 (Raspberry Pi Pico 2 W + ClockworkPi PicoCalc) firmware.
//!
//! Zero compile-time credentials: Wi-Fi SSID/password and Rex SSH/WS servers are
//! configured interactively on the PicoCalc (press `S` in the list of panes, or
//! automatically on first boot) and persisted to `/PICOTERM/CONFIG.JSN` on the SPI0
//! SD card (with optional OpenSSH Ed25519 key at `/PICOTERM/SSH.KEY`).
//!
//! Keeps up to 5 Rex servers simultaneously connected via independent Embassy SSH/WS
//! worker tasks so their trees expand together and `F2..F10` switches panes across
//! servers without re-handshaking SSH.

#![no_std]
#![no_main]

extern crate alloc;

mod audio;
mod core1;
mod crash;
mod display;
mod flash;
mod heap;
mod herdr_client;
mod keyboard;
mod net;
mod psram;
mod sdcard;
mod server_pool;
mod ssh;
mod tailscale;
mod update;
mod wifi_firmware;
mod ws_client;

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;
use core::mem::MaybeUninit;
use core::pin::{Pin, pin};
use core::sync::atomic::{AtomicU32, Ordering};

use cyw43::aligned_bytes;
use cyw43_pio::{PioSpi, RM2_CLOCK_DIVIDER};
use embassy_executor::Spawner;
use embassy_net::{Config as NetConfig, Stack, StackResources};
use embassy_rp::block::ImageDef;
use embassy_rp::clocks::RoscRng;
use embassy_rp::gpio::{Level, Output};
use embassy_rp::i2c::I2c;
use embassy_rp::peripherals::{DMA_CH0, DMA_CH2, I2C1, PIO0, PIO1, TRNG};
use embassy_rp::pio::{InterruptHandler as PioInterruptHandler, Pio};
use embassy_rp::{bind_interrupts, dma};
use embassy_futures::select::{Either, Either3, select, select3};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use serde_json::Value;
use static_cell::StaticCell;

use pico_term_core::app::{
    AppConfig, DataPoll, HalServerInfo, HistoryPoll, LIVE_DATA_PSRAM_AREA, PicoTermApp, PlatformHal,
};
use pico_term_core::config::{PicoConfig, RexServerProfile, WifiAp};
use pico_term_core::ime::{
    BUILTIN_DICT_BYTES, DictSource, PinyinIme, PrdbDict, PsramCachedDict, SliceDictSource, UserDb,
};
use pico_term_core::key::Key;
use pico_term_core::protocol::{RexNotification, ServerConnState, StatusChange};
use pico_term_core::psram::{PsramQueue, PsramStore};
use pico_term_core::renderer::StripRenderer;
use pico_term_core::splash;
use pico_term_core::tailscale::{TailscaleRequest, TailscaleView};
use pico_term_core::update::{Firmware, SECTOR, Sector};
use pico_term_core::i18n::Text;
use pico_term_core::text;

use crate::display::PicoCalcDisplay;
use crate::keyboard::PicoCalcKeyboard;
use crate::net::Dialer;
use crate::psram::PioPsram;
use crate::sdcard::{SdCardStorage, SdRimeSource};
use crate::server_pool::{
    HistoryItem, MAX_CONCURRENT_SERVERS, RpcReply, ServerPool, ServerSlot, WorkerCmd,
    server_worker_task,
};
use crate::tailscale::{Tailscale, tailscale_task};

#[unsafe(link_section = ".start_block")]
#[used]
pub static IMAGE_DEF: ImageDef = ImageDef::secure_exe();

#[unsafe(link_section = ".bi_entries")]
#[used]
pub static PICOTOOL_ENTRIES: [embassy_rp::binary_info::EntryAddr; 4] = [
    embassy_rp::binary_info::rp_program_name!(c"pico-term"),
    embassy_rp::binary_info::rp_program_description!(
        c"Rex terminal client for PicoCalc (RP2350 + libghostty-vt + multi-SSH)"
    ),
    embassy_rp::binary_info::rp_cargo_version!(),
    embassy_rp::binary_info::rp_program_build_attribute!(),
];

/// Shared handle to PicoCalc's 8 MB PIO PSRAM (see `pico_term_core::app` for its layout).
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

/// Tier B (SD-card `RIME.BIN` + upper 4 MB PSRAM page cache) with Tier A Flash fallback.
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
    DMA_IRQ_0 => dma::InterruptHandler<DMA_CH0>, dma::InterruptHandler<DMA_CH2>;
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

/// Without a key for this long, the network that could not be joined is tried again.
const WIFI_RETRY: Duration = Duration::from_secs(20);

/// Servers connect one after another, as that takes most of the processor, but do not wait longer
/// than this for one that does not answer.
const CONNECT_STAGGER: Duration = Duration::from_secs(4);

/// What the Wi-Fi page without a network and the app with its servers both use.
struct HwCtx {
    display: PicoCalcDisplay,
    psram: SharedPsram,
    sd: Option<Rc<RefCell<SdCardStorage>>>,
    wifi_ctrl: cyw43::Control<'static>,
    cfg: PicoConfig,
    /// Empty while there is none.
    joined_ssid: String,
    tailscale: &'static Tailscale,
    last_activity: Instant,
    wifi_power_save: bool,
    /// The server and the file on it to update from.
    update: Option<(RexServerProfile, String)>,
}

impl HwCtx {
    fn save_config(&mut self, cfg: &PicoConfig) -> bool {
        self.cfg = cfg.clone();
        keyboard::set_lights(cfg.screen_light, cfg.key_light);
        self.tailscale.configure(cfg);
        self.sd.as_ref().is_some_and(|sd| sd.borrow_mut().save_config(cfg))
    }

    fn save_userdb(&self, bytes: &[u8]) -> bool {
        self.sd.as_ref().is_some_and(|sd| sd.borrow_mut().save_userdb(bytes))
    }

    fn load_ssh_key(&self) -> String {
        self.sd.as_ref().map_or_default(|sd| sd.borrow_mut().load_ssh_key())
    }

    fn joined_wifi(&self) -> Option<String> {
        (!self.joined_ssid.is_empty()).then(|| self.joined_ssid.clone())
    }

    fn about(&self) -> Vec<(Text, String)> {
        let psram_mb = self.psram.capacity() / (1024 * 1024);
        alloc::vec![
            (text::VERSION, String::from(update::VERSION)),
            (text::SD_CARD, if self.sd.is_some() { text::SD_CARD_YES } else { text::SD_CARD_NONE }.into()),
            (text::PSRAM, format!("{psram_mb} MB")),
        ]
    }

    async fn scan_wifi(&mut self) -> Vec<WifiAp> {
        self.mark_active().await;
        scan_cyw43_aps(&mut self.wifi_ctrl).await
    }

    /// Leaves the network that we are in, and joins the one in `cfg`. Otherwise returns why that
    /// failed, and whether it may work later.
    async fn join_wifi(
        &mut self,
        stack: Stack<'static>,
        app: &mut PicoTermApp<FirmwareDictSource>,
    ) -> Result<(), (String, bool)> {
        self.wifi_ctrl
            .set_power_management(cyw43::PowerManagementMode::Performance)
            .await;
        self.wifi_power_save = false;
        if !self.joined_ssid.is_empty() {
            let _ = with_timeout(Duration::from_secs(3), self.wifi_ctrl.leave()).await;
            self.joined_ssid.clear();
        }
        let ssid = self.cfg.wifi_ssid.clone();
        app.draw_splash(&mut self.display, &text::joining(&ssid), now_ms());
        app.draw_status_bar(&mut self.display, "", "");

        let mut join_opts = if self.cfg.wifi_pass.is_empty() {
            cyw43::JoinOptions::new_open()
        } else {
            cyw43::JoinOptions::new(self.cfg.wifi_pass.as_bytes())
        };
        let mut problem = None;
        for attempt in 0..2 {
            if attempt > 0 {
                app.draw_status_bar(&mut self.display, text::TRYING_ONCE_MORE.get(), "");
            }
            let join = self.wifi_ctrl.join(&ssid, join_opts.clone());
            let wave = |line, ms| app.draw_splash_line(&mut self.display, line, ms);
            let joined =
                while_waving(pin!(with_timeout(Duration::from_secs(12), join)), wave).await;
            problem = match joined {
                Ok(Ok(())) => None,
                Ok(Err(cyw43::JoinError::NetworkNotFound)) => {
                    Some((text::not_in_reach(&ssid), true))
                }
                Ok(Err(cyw43::JoinError::AuthenticationFailure)) => {
                    if join_opts.auth == cyw43::JoinAuth::Wpa2Wpa3 {
                        join_opts.auth = cyw43::JoinAuth::Wpa2;
                    }
                    Some((text::password_refused(&ssid), false))
                }
                Ok(Err(cyw43::JoinError::JoinFailure(_))) => {
                    Some((text::join_refused(&ssid), true))
                }
                Err(_) => Some((text::join_timeout(&ssid), true)),
            };
            if problem.is_none() {
                break;
            }
            // The chip may still be in the network, and then takes the next attempt badly: it refuses
            // some settings, and TCP is slow and stalls.
            let _ = with_timeout(Duration::from_secs(2), self.wifi_ctrl.leave()).await;
            Timer::after(Duration::from_millis(300)).await;
        }
        if let Some(problem) = problem {
            return Err(problem);
        }

        app.draw_status_bar(&mut self.display, text::GETTING_AN_ADDRESS.get(), "");
        let wave = |line, ms| app.draw_splash_line(&mut self.display, line, ms);
        let address = with_timeout(Duration::from_secs(12), stack.wait_config_up());
        if while_waving(pin!(address), wave).await.is_err() {
            let _ = with_timeout(Duration::from_secs(2), self.wifi_ctrl.leave()).await;
            return Err((text::no_address(&ssid), true));
        }
        self.joined_ssid = ssid;
        // Only a network that works is worth keeping.
        let mut cfg = self.cfg.clone();
        cfg.remember_wifi();
        self.save_config(&cfg);
        Ok(())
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

/// Multi-server RP2350 Embassy HAL routing `PicoTermApp` across up to 5 live worker slots. The Wi-Fi
/// page without a network has it, too, but nothing to connect: a HAL of its own would have the
/// compiler make all of the app twice.
struct MultiServerHal<'a> {
    hw: &'a mut HwCtx,
    /// Ids of the servers to connect once those before them are done.
    to_connect: VecDeque<String>,
    last_connect: Instant,
    stack: Stack<'static>,
    pool: &'static ServerPool,
    active_data_slot: Option<usize>,
    /// Terminal output that arrived while the app was waiting for an RPC response.
    live_queue: PsramQueue,
    /// The data stream closed after what is in `live_queue`.
    live_queue_closed: bool,
    /// What `dropped_history` returned last.
    dropped_history: usize,
    history: HistoryDownload,
    link_down_since: Option<Instant>,
}

impl<'a> MultiServerHal<'a> {
    fn new(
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
            history: HistoryDownload::default(),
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
            let history = self.pool.history_ch.receive();
            match select3(done.as_mut(), output, history).await {
                Either3::First(res) => return res,
                Either3::Second(DataPoll::Chunk(bytes)) => {
                    self.live_queue.push(&mut self.hw.psram, &bytes);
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
impl PlatformHal for MultiServerHal<'_> {
    type Display = PicoCalcDisplay;
    type Psram = SharedPsram;

    fn display_mut(&mut self) -> &mut Self::Display {
        &mut self.hw.display
    }

    async fn draw<R: Send>(
        &mut self,
        work: impl FnOnce(&mut PicoCalcDisplay) -> R + Send,
    ) -> R {
        let display = &mut self.hw.display;
        // Certificates take Core 1 longer than this takes here.
        // Safety: the app only awaits this, and nobody forgets the app's futures.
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
        Timer::after(Duration::from_millis(10)).await;
    }

    async fn battery_pct(&mut self) -> Option<u8> {
        keyboard::cached_battery_pct()
    }

    fn caps_lock(&self) -> bool {
        keyboard::caps_lock()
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

    fn poll_statuses(&mut self) -> Vec<StatusChange> {
        self.pool.slots.iter().flat_map(ServerSlot::take_statuses).collect()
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

    fn update_firmware(&mut self, config_idx: usize, file: &str) {
        let server = self.hw.cfg.servers.get(config_idx);
        self.hw.update = server.map(|server| (server.clone(), String::from(file)));
    }
}

/// Runs the Wi-Fi page until there is a network to join, or it is time to try the last one again.
async fn run_wifi_page(
    app: &mut PicoTermApp<FirmwareDictSource>,
    hw: &mut HwCtx,
    (stack, pool): (Stack<'static>, &'static ServerPool),
    message: &str,
    retry: bool,
) {
    let opened = Instant::now();
    let mut hal = MultiServerHal::new(hw, stack, pool, VecDeque::new());
    let wrong_password = !retry && hal.hw.cfg.has_wifi();
    app.init_wifi_config(&mut hal, message, wrong_password);
    while app.step(&mut hal).await {
        if retry && hal.hw.last_activity.max(opened).elapsed() >= WIFI_RETRY {
            break;
        }
    }
}

/// Less may not last until the end of an update.
const UPDATE_MIN_BATTERY: u8 = 20;

/// Gets a new firmware and installs it, which does not return, or says why not.
async fn run_update(
    app: &mut PicoTermApp<FirmwareDictSource>,
    hw: &mut HwCtx,
    dialer: Dialer,
    (server, file): (RexServerProfile, String),
) {
    hw.mark_active().await;
    let message = match get_update(app, hw, dialer, &server, &file).await {
        Ok(Some((firmware, sectors))) => {
            app.draw_splash(&mut hw.display, &text::installing(&firmware.version), splash::STILL);
            app.draw_status_bar(&mut hw.display, text::DO_NOT_SWITCH_OFF.get(), "");
            let _ = with_timeout(Duration::from_secs(2), hw.wifi_ctrl.leave()).await;
            hw.display.finish();
            core1::stop();
            unsafe { update::install(&firmware, sectors) }
        }
        Ok(None) => return,
        Err(message) => message,
    };
    app.draw_splash(&mut hw.display, &message, splash::STILL);
    app.draw_status_bar(&mut hw.display, text::ANY_KEY.get(), "");
    next_key().await;
}

/// The key that is pressed next.
async fn next_key() -> Key {
    while keyboard::try_poll_key().is_some() {}
    loop {
        if let Some(key) = keyboard::try_poll_key() {
            return key;
        }
        Timer::after(Duration::from_millis(10)).await;
    }
}

/// Returns the firmware that is in the PSRAM and what of it is new, unless the user does not want
/// it.
async fn get_update(
    app: &mut PicoTermApp<FirmwareDictSource>,
    hw: &mut HwCtx,
    dialer: Dialer,
    server: &RexServerProfile,
    file: &str,
) -> Result<Option<(Firmware, Vec<Sector>)>, String> {
    let ssh_key = hw.load_ssh_key();
    let message = text::getting(file, server.display_name());
    app.draw_splash(&mut hw.display, &message, now_ms());
    app.draw_status_bar(&mut hw.display, text::CONNECTING.get(), "");
    let mut shown = 0;
    // For the progress and the name, which take turns.
    let screen = RefCell::new((&mut *app, &mut hw.display));
    let psram = &mut hw.psram;
    let progress = |done: usize, total: usize| {
        // Not for each packet.
        if done >= shown + 64 * 1024 || done == total {
            shown = done;
            let text = text::progress(done / 1024, total / 1024);
            let (app, display) = &mut *screen.borrow_mut();
            app.draw_status_bar(*display, &text, text::ESC_STOP.get());
        }
    };
    let sd_mounted = hw.sd.is_some();
    let wave = |line, ms| {
        let (app, display) = &mut *screen.borrow_mut();
        app.draw_splash_line(*display, line, ms);
    };
    let firmware = while_waving(
        pin!(update::download(dialer, server, &ssh_key, sd_mounted, file, psram, progress)),
        wave,
    )
    .await?;
    let sectors = update::changes(&firmware);
    if sectors.is_empty() {
        return Err(text::runs_already(&firmware.version));
    }
    let kb = sectors.len() * SECTOR / 1024;
    let message = text::ask_install(&firmware.version, update::VERSION);
    app.draw_splash(&mut hw.display, &message, splash::STILL);
    app.draw_status_bar(&mut hw.display, &text::enter_installs(kb), text::ESC_NOT_NOW.get());
    loop {
        match next_key().await {
            Key::Enter if keyboard::battery_lasts(UPDATE_MIN_BATTERY) => {
                return Ok(Some((firmware, sectors)));
            }
            Key::Enter => {
                app.draw_status_bar(&mut hw.display, text::PLUG_IT_IN.get(), text::ESC_NOT_NOW.get());
            }
            Key::Esc | Key::F(1) => return Ok(None),
            _ => {}
        }
    }
}

/// Where the time for the name on the start screen starts, which is random.
static WAVE_START: AtomicU32 = AtomicU32::new(0);

/// The time for the name on the start screen.
fn now_ms() -> u64 {
    u64::from(WAVE_START.load(Ordering::Relaxed)) + Instant::now().as_millis()
}

/// Does `work` while drops fall on the name on the start screen, of which `draw` draws a line
/// as it is at a time. By reference, as each future would be in the static memory twice otherwise.
async fn while_waving<T>(
    mut work: Pin<&mut impl Future<Output = T>>,
    mut draw: impl FnMut(usize, u64),
) -> T {
    // One line at a time: the display has it before the next one, so that nothing waits for that.
    const LINE: Duration = Duration::from_micros(1_000_000 / (splash::FPS * splash::ROWS as u64));
    let mut next = Instant::now();
    let mut line = 0;
    loop {
        // Does not catch up after something else took long.
        next = (next + LINE).max(Instant::now());
        match select(work.as_mut(), Timer::at(next)).await {
            Either::First(done) => return done,
            Either::Second(()) => draw(line, now_ms()),
        }
        line = (line + 1) % splash::ROWS;
    }
}

/// Draws the initial hardware boot splash using a temporary `StripRenderer` in its own
/// non-inlined stack frame so those 6.4 KiB are popped immediately and never bloat `main`'s
/// async `poll()` stack during terminal snapshot decoding.
#[inline(never)]
fn draw_boot_splash(display: &mut PicoCalcDisplay) {
    let mut boot_renderer = StripRenderer::new();
    boot_renderer.draw_splash(display, "Starting…", splash::STILL);
    boot_renderer.draw_status_bar(display, "", "");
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
    renderer.draw_status_screen(display, "PICO TERM crashed and started again", report);
    renderer.draw_status_bar(display, text::ANY_KEY.get(), "");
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

/// Initializes the IME dictionary (SD-card + PSRAM cache or built-in ROM) and constructs
/// `PicoTermApp` in-place inside a static slot so its ~7.2 KiB struct never sits on `main`'s
/// async stack frame during terminal snapshot decoding.
#[inline(never)]
fn init_ime_and_app(
    sd_storage: Option<&Rc<RefCell<SdCardStorage>>>,
    psram: &SharedPsram,
    cfg: &PicoConfig,
) -> &'static mut PicoTermApp<FirmwareDictSource> {
    use core::sync::atomic::AtomicBool;
    static APP_TAKEN: AtomicBool = AtomicBool::new(false);
    static mut APP_SLOT: MaybeUninit<PicoTermApp<FirmwareDictSource>> = MaybeUninit::uninit();
    assert!(!APP_TAKEN.swap(true, Ordering::AcqRel));

    let userdb = sd_storage.map_or_else(
        || UserDb::new(256),
        |sd| {
            let bytes = sd.borrow_mut().load_userdb();
            UserDb::from_bytes(&bytes, 256)
        },
    );

    // Upper PSRAM (4 MB..8 MB): 4 KiB page cache (1024 slots, 2 KiB of SRAM for their tags).
    // With half the slots, familiar words need about twice as many SD card reads.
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

    let mut app = PicoTermApp::new(ime, AppConfig::rp2350());
    app.apply_config(cfg);
    unsafe { (&mut *core::ptr::addr_of_mut!(APP_SLOT)).write(app) }
}

#[embassy_executor::main(executor = "embassy_rp::executor::Executor", entry = "cortex_m_rt::entry")]
async fn main(spawner: Spawner) {
    crash::guard_stack();
    flash::speed_up();
    heap::init();
    let p = embassy_rp::init(embassy_rp::config::Config::default());

    // 1. Initialize 320x320 SPI1 LCD, and start Core 1, which draws the terminal on it
    let mut display = PicoCalcDisplay::new(
        p.SPI1, p.DMA_CH1, p.PIN_10, p.PIN_11, p.PIN_13, p.PIN_14, p.PIN_15,
    );
    display.init().await;
    core1::start(p.CORE1);

    draw_boot_splash(&mut display);
    WAVE_START.store(RoscRng.next_u32(), Ordering::Relaxed);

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
    let psram = SharedPsram(Rc::new(RefCell::new(psram_raw)));

    // 3b. Mount optional SPI0 SD card (GP16-GP19, GP22) + load runtime config & IME
    let sd_storage = SdCardStorage::try_mount(
        p.SPI0, p.PIN_16, p.PIN_17, p.PIN_18, p.PIN_19, p.PIN_22,
    )
    .map(|s| Rc::new(RefCell::new(s)));

    let cfg = sd_storage
        .as_ref()
        .map_or_default(|sd| sd.borrow_mut().load_config());

    keyboard::set_lights(cfg.screen_light, cfg.key_light);
    let app = init_ime_and_app(sd_storage.as_ref(), &psram, &cfg);
    // In the language, the colors and the font of the user from here on.
    app.draw_splash(&mut display, text::STARTING_WIFI.get(), now_ms());
    app.draw_status_bar(&mut display, "", "");

    // 4. Initialize CYW43439 Wi-Fi on PIO0
    let fw = wifi_firmware::unpack();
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
        dma::Channel::new(p.DMA_CH2, Irqs),
    );

    let mut wave = |line, ms| app.draw_splash_line(&mut display, line, ms);
    let (net_device, mut control, runner) = while_waving(
        pin!(cyw43::new(init_cyw43_state(), pwr, spi, fw.as_aligned(), nvram)),
        &mut wave,
    )
    .await;
    drop(fw);
    // That was the most for a while, but says nothing about what comes now.
    heap::reset_peak();
    spawner.spawn(cyw43_task(runner).unwrap());

    let set_up = async {
        control.init(clm).await;
        control
            .set_power_management(cyw43::PowerManagementMode::Performance)
            .await;
        // Let CYW43439 radio & background runner settle after `up()` + `SetPm` so the
        // very first cold-boot `control.join()` succeeds on attempt 1/2 instead of failing.
        Timer::after(Duration::from_millis(500)).await;
    };
    while_waving(pin!(set_up), &mut wave).await;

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

    let mut hw = HwCtx {
        display,
        psram,
        sd: sd_storage,
        wifi_ctrl: control,
        cfg,
        joined_ssid: String::new(),
        tailscale,
        last_activity: Instant::now(),
        wifi_power_save: false,
        update: None,
    };

    // Each round is one network: joining it, then the app with all its servers.
    loop {
        if !hw.cfg.has_wifi() {
            run_wifi_page(app, &mut hw, (stack, pool), text::CHOOSE_THE_NETWORK.get(), false).await;
            continue;
        }
        if hw.joined_ssid != hw.cfg.wifi_ssid || !stack.is_config_up() {
            pool.disconnect_all();
            if let Err((problem, retry)) = hw.join_wifi(stack, app).await {
                run_wifi_page(app, &mut hw, (stack, pool), &problem, retry).await;
                continue;
            }
        }

        // The one used last comes first.
        let servers = || hw.cfg.servers.iter().filter(|p| p.is_valid());
        let mut to_connect: VecDeque<String> = servers().map(RexServerProfile::server_id).collect();
        if let Some(first) = hw.cfg.active_profile().map(RexServerProfile::server_id) {
            to_connect.retain(|id| *id != first);
            to_connect.push_front(first);
        }
        to_connect.truncate(MAX_CONCURRENT_SERVERS);

        let mut hal = MultiServerHal::new(&mut hw, stack, pool, to_connect);
        app.init(&mut hal);
        while app.step(&mut hal).await {}
        if hal.link_down_since.is_some() {
            // Nobody answers any more, so do not wait for that.
            pool.disconnect_all();
        }
        app.shutdown(&mut hal).await;
        pool.disconnect_all();
        Timer::after(Duration::from_millis(100)).await;
        if let Some(from) = hw.update.take() {
            // The servers take a moment to give their memory back.
            Timer::after(Duration::from_secs(1)).await;
            Box::pin(run_update(app, &mut hw, dialer, from)).await;
        }
    }
}
