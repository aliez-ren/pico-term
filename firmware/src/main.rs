//! pico-rex RP2350 (Raspberry Pi Pico 2 W + ClockworkPi PicoCalc) firmware.
//!
//! Zero compile-time credentials: Wi-Fi SSID/password and Rex SSH host/user/pass
//! are configured interactively on the PicoCalc (press `W` / `C` on the tree list,
//! or automatically on first boot) and persisted to `/PICO-REX/CONFIG.JSN` on the
//! SPI0 TF card (with optional OpenSSH Ed25519 key at `/PICO-REX/SSH.KEY`).

#![no_std]
#![no_main]

extern crate alloc;

mod display;
mod keyboard;
mod psram;
mod sdcard;
mod ssh;
mod ws_client;

use alloc::collections::VecDeque;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;
use core::mem::MaybeUninit;

use cyw43::aligned_bytes;
use cyw43_pio::{PioSpi, RM2_CLOCK_DIVIDER};
use embassy_executor::Spawner;
use embassy_futures::select::{Either, select};
use embassy_net::tcp::TcpSocket;
use embassy_net::{Config as NetConfig, IpEndpoint, Stack, StackResources};
use embassy_rp::block::ImageDef;
use embassy_rp::gpio::{Level, Output};
use embassy_rp::i2c::I2c;
use embassy_rp::peripherals::{DMA_CH0, I2C1, PIO0, PIO1};
use embassy_rp::pio::{InterruptHandler as PioInterruptHandler, Pio};
use embassy_rp::{bind_interrupts, dma};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_alloc::LlffHeap as Heap;
use embedded_io_async::{Read, Write};
use panic_halt as _;
use serde_json::Value;
use static_cell::StaticCell;
use sunset_async::ChanInOut;

use pico_rex_core::app::{AppConfig, DataPoll, PicoRexApp, PlatformHal};
use pico_rex_core::config::{PicoConfig, WifiAp};
use pico_rex_core::ime::{
    BUILTIN_DICT_BYTES, DictSource, PinyinIme, PrdbDict, PsramCachedDict, SliceDictSource, UserDb,
};
use pico_rex_core::key::Key;
use pico_rex_core::protocol::{
    CONTROL_PATH, CONTROL_SUBPROTOCOL, ControlIncoming, DATA_PATH, DATA_SUBPROTOCOL,
    decode_control_incoming, decode_data_welcome, encode_control_hello, encode_control_request,
    encode_data_hello,
};
use pico_rex_core::psram::PsramStore;
use pico_rex_core::renderer::StripRenderer;
use pico_rex_core::ws::WsMessage;

use crate::display::PicoCalcDisplay;
use crate::keyboard::PicoCalcKeyboard;
use crate::psram::PioPsram;
use crate::sdcard::{SdCardStorage, SdRimeSource};
use crate::ssh::{DEFAULT_DIAL_STDIO_CMD, SshConfig, SshFailReason, SshTunnel, run_ssh_tunnel};
use crate::ws_client::{NetError, WsClient, parse_ipv4_endpoint_with_default_port};

#[unsafe(link_section = ".start_block")]
#[used]
pub static IMAGE_DEF: ImageDef = ImageDef::secure_exe();

#[unsafe(link_section = ".bi_entries")]
#[used]
pub static PICOTOOL_ENTRIES: [embassy_rp::binary_info::EntryAddr; 4] = [
    embassy_rp::binary_info::rp_program_name!(c"pico-rex"),
    embassy_rp::binary_info::rp_program_description!(
        c"Rex terminal client for PicoCalc (RP2350 + libghostty-vt + SSH)"
    ),
    embassy_rp::binary_info::rp_cargo_version!(),
    embassy_rp::binary_info::rp_program_build_attribute!(),
];

#[global_allocator]
static HEAP: Heap = Heap::empty();

/// 368 KiB heap in on-chip SRAM for libghostty-vt (primary + alt screen) + IME/JSON/WS
/// buffers, leaving ~88 KiB free SRAM for stack + `sunset` SSH crypto.
const HEAP_SIZE: usize = 368 * 1024;
static mut HEAP_MEM: [MaybeUninit<u8>; HEAP_SIZE] = [MaybeUninit::uninit(); HEAP_SIZE];

/// Shared handle to PicoCalc's 8 MB PIO PSRAM (lower 3 MB snapshots, 1 MB scrollback, upper 4 MB IME cache).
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
    let mut scanner = control.scan(Default::default()).await;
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

#[allow(async_fn_in_trait)]
trait DataOpener {
    type Stream: Read + Write;
    async fn open_data_ws(&mut self) -> Result<WsClient<Self::Stream>, NetError>;
    async fn close_data_ws(&mut self, ws: WsClient<Self::Stream>);
}

struct SshDataOpener<'t, 'c, 'buf> {
    tunnel: &'t SshTunnel<'c, 'buf>,
}

impl<'c, 'buf> DataOpener for SshDataOpener<'_, 'c, 'buf> {
    type Stream = ChanInOut<'c>;

    async fn open_data_ws(&mut self) -> Result<WsClient<Self::Stream>, NetError> {
        let io = self.tunnel.open_dial_stdio().await?;
        WsClient::connect_stream(
            io,
            "localhost",
            DATA_PATH,
            DATA_SUBPROTOCOL,
            96 * 1024,
            (Instant::now().as_ticks() as u32) ^ 0x1357_9BDF,
        )
        .await
    }

    async fn close_data_ws(&mut self, ws: WsClient<Self::Stream>) {
        let _ = with_timeout(Duration::from_secs(2), ws.into_inner().close_channel()).await;
    }
}

/// Hardware peripherals shared between offline config pages and online Rex sessions.
struct HwCtx<'a> {
    display: &'a mut PicoCalcDisplay<'static>,
    kbd: &'a mut PicoCalcKeyboard<'static>,
    psram: &'a mut SharedPsram,
    sd: Option<&'a Rc<RefCell<SdCardStorage>>>,
    wifi_ctrl: &'a mut cyw43::Control<'static>,
    cfg: &'a mut PicoConfig,
    net_status: &'a mut String,
    wifi_reconnect_requested: bool,
    server_reconnect_requested: bool,
}

/// Offline HAL used when Wi-Fi is not configured yet or connection failed,
/// running the exact same `PicoRexApp` Wi-Fi configuration screen.
struct OfflineConfigHal<'a, 'b> {
    hw: &'a mut HwCtx<'b>,
}

impl<'a, 'b> PlatformHal for OfflineConfigHal<'a, 'b> {
    type Display = PicoCalcDisplay<'static>;
    type Psram = SharedPsram;

    fn display_mut(&mut self) -> &mut Self::Display {
        self.hw.display
    }

    fn psram_mut(&mut self) -> &mut Self::Psram {
        self.hw.psram
    }

    fn header_label(&self) -> &str {
        "Offline"
    }

    async fn poll_key(&mut self) -> Option<Key> {
        if let Some(k) = self.hw.kbd.poll_key().await {
            Some(k)
        } else {
            Timer::after(Duration::from_millis(15)).await;
            None
        }
    }

    async fn battery_pct(&mut self) -> Option<u8> {
        self.hw.kbd.battery_pct().await
    }

    async fn control_rpc_raw(&mut self, _method: &str, _payload: &Value) -> Result<Value, ()> {
        Err(())
    }

    async fn poll_control_event(&mut self) -> Result<bool, ()> {
        Ok(false)
    }

    async fn open_data_stream(&mut self, _ticket: &str) -> Result<(), ()> {
        Err(())
    }

    async fn close_data_stream(&mut self) {}

    async fn poll_data_chunk(&mut self) -> Result<DataPoll, ()> {
        Ok(DataPoll::None)
    }

    fn save_userdb(&mut self, bytes: &[u8]) -> bool {
        self.hw
            .sd
            .map(|sd| sd.borrow_mut().save_userdb(bytes))
            .unwrap_or(false)
    }

    fn load_config(&mut self) -> PicoConfig {
        self.hw.cfg.clone()
    }

    fn save_config(&mut self, cfg: &PicoConfig) -> bool {
        *self.hw.cfg = cfg.clone();
        self.hw
            .sd
            .map(|sd| sd.borrow_mut().save_config(cfg))
            .unwrap_or(false)
    }

    fn net_status_label(&self) -> String {
        self.hw.net_status.clone()
    }

    fn storage_tag(&self) -> &str {
        if self.hw.sd.is_some() { "SD" } else { "RAM" }
    }

    async fn scan_wifi(&mut self) -> Vec<WifiAp> {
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
}

/// Thin RP2350 Embassy HAL implementing [`PlatformHal`] over the shared [`PicoRexApp`] core.
struct FirmwareHal<'a, 'b, C, D: DataOpener> {
    hw: &'a mut HwCtx<'b>,
    server_label: String,
    active_endpoint_key: String,
    ctrl_ws: WsClient<C>,
    next_id: u64,
    opener: &'a mut D,
    data_ws: Option<WsClient<D::Stream>>,
    pending_data_chunks: VecDeque<Vec<u8>>,
    pending_data_closed: bool,
}

impl<'a, 'b, C: Read + Write, D: DataOpener> PlatformHal for FirmwareHal<'a, 'b, C, D> {
    type Display = PicoCalcDisplay<'static>;
    type Psram = SharedPsram;

    fn display_mut(&mut self) -> &mut Self::Display {
        self.hw.display
    }

    fn psram_mut(&mut self) -> &mut Self::Psram {
        self.hw.psram
    }

    fn header_label(&self) -> &str {
        &self.server_label
    }

    async fn poll_key(&mut self) -> Option<Key> {
        self.hw.kbd.poll_key().await
    }

    async fn battery_pct(&mut self) -> Option<u8> {
        self.hw.kbd.battery_pct().await
    }

    async fn control_rpc_raw(&mut self, method: &str, payload: &Value) -> Result<Value, ()> {
        let id = self.next_id;
        self.next_id += 1;
        let (id_str, text) = encode_control_request(id, method, payload).map_err(|_| ())?;
        self.ctrl_ws.send_text(&text).await.map_err(|_| ())?;

        let deadline = Instant::now() + Duration::from_secs(12);
        let mut queued_bytes: usize = self.pending_data_chunks.iter().map(|c| c.len()).sum();

        loop {
            loop {
                match self.ctrl_ws.try_pop_message().map_err(|_| ())? {
                    Some(WsMessage::Ping(p)) => self.ctrl_ws.send_pong(&p).await,
                    Some(WsMessage::Text(txt)) => match decode_control_incoming(&txt) {
                        Ok(ControlIncoming::Response {
                            id: resp_id,
                            payload,
                            error,
                            ..
                        }) if resp_id == id_str => {
                            if error.is_some() {
                                return Err(());
                            }
                            return Ok(payload.unwrap_or(Value::Null));
                        }
                        _ => {}
                    },
                    Some(WsMessage::Close(_)) => return Err(()),
                    Some(_) => {}
                    None => break,
                }
            }

            let now = Instant::now();
            if now >= deadline {
                return Err(());
            }
            let remaining = deadline - now;

            if !self.pending_data_closed
                && let Some(data_ws) = self.data_ws.as_mut()
            {
                // Concurrently drain Channel 1 (`/api/data`) while awaiting Channel 0 RPC reply
                // so a busy terminal stream never head-of-line blocks `sunset`'s shared `traf_in`.
                match with_timeout(
                    remaining,
                    select(
                        self.ctrl_ws.read_raw_into_decoder(),
                        data_ws.read_raw_into_decoder(),
                    ),
                )
                .await
                {
                    Ok(Either::First(Ok(_))) => {}
                    Ok(Either::First(Err(_))) => return Err(()),
                    Ok(Either::Second(Ok(_))) => {
                        while let Ok(Some(msg)) = data_ws.try_pop_stream_event() {
                            match msg {
                                WsMessage::Ping(p) => data_ws.send_pong(&p).await,
                                WsMessage::Binary(chunk) => {
                                    if queued_bytes.saturating_add(chunk.len()) <= 64 * 1024 {
                                        queued_bytes += chunk.len();
                                        self.pending_data_chunks.push_back(chunk);
                                    }
                                }
                                WsMessage::Close(_) => {
                                    self.pending_data_closed = true;
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                    Ok(Either::Second(Err(_))) => {
                        self.pending_data_closed = true;
                    }
                    Err(_) => return Err(()),
                }
            } else {
                with_timeout(remaining, self.ctrl_ws.read_raw_into_decoder())
                    .await
                    .map_err(|_| ())?
                    .map_err(|_| ())?;
            }
        }
    }

    async fn poll_control_event(&mut self) -> Result<bool, ()> {
        match self.ctrl_ws.recv_timeout(Duration::from_millis(4)).await {
            Ok(Some(WsMessage::Text(txt))) => Ok(matches!(
                decode_control_incoming(&txt),
                Ok(ControlIncoming::Event { .. })
            )),
            Ok(Some(WsMessage::Close(_))) | Err(_) => Err(()),
            Ok(_) => Ok(false),
        }
    }

    async fn open_data_stream(&mut self, ticket: &str) -> Result<(), ()> {
        self.close_data_stream().await;
        self.pending_data_chunks.clear();
        self.pending_data_closed = false;

        let opener = &mut self.opener;
        let ctrl_ws = &mut self.ctrl_ws;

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

        // Drain Channel 0 (`/api/control`) concurrently so Rex control events
        // (`block_owner_changed`, `session_view_changed`) cannot stall `sunset`'s
        // shared `traf_in` buffer while Channel 1 (`/api/data`) is handshaking.
        let ctrl_pump = async {
            loop {
                match ctrl_ws.read_raw_into_decoder().await {
                    Ok(_) => {
                        while let Ok(Some(msg)) = ctrl_ws.try_pop_message() {
                            match msg {
                                WsMessage::Ping(p) => ctrl_ws.send_pong(&p).await,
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
            Either::First(Ok(ws)) => {
                self.data_ws = Some(ws);
                Ok(())
            }
            _ => Err(()),
        }
    }

    async fn close_data_stream(&mut self) {
        self.pending_data_chunks.clear();
        self.pending_data_closed = false;
        if let Some(mut ws) = self.data_ws.take() {
            ws.send_close().await;
            self.opener.close_data_ws(ws).await;
        }
    }

    async fn poll_data_chunk(&mut self) -> Result<DataPoll, ()> {
        if let Some(chunk) = self.pending_data_chunks.pop_front() {
            return Ok(DataPoll::Chunk(chunk));
        }
        if self.pending_data_closed {
            self.pending_data_closed = false;
            return Ok(DataPoll::Closed);
        }
        let Some(data_ws) = self.data_ws.as_mut() else {
            return Ok(DataPoll::None);
        };
        let ctrl_ws = &mut self.ctrl_ws;

        match data_ws.try_pop_stream_event() {
            Ok(Some(WsMessage::Ping(p))) => {
                data_ws.send_pong(&p).await;
                return Ok(DataPoll::None);
            }
            Ok(Some(WsMessage::Binary(bytes))) => return Ok(DataPoll::Chunk(bytes)),
            Ok(Some(WsMessage::Close(_))) | Err(_) => return Ok(DataPoll::Closed),
            Ok(Some(_)) => return Ok(DataPoll::None),
            Ok(None) => {}
        }

        // Poll Channel 1 (`/api/data`) and Channel 0 (`/api/control`) concurrently so
        // unread control events never head-of-line block `sunset`'s shared `traf_in` buffer!
        let deadline = Instant::now() + Duration::from_millis(4);
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Ok(DataPoll::None);
            }
            match with_timeout(
                deadline - now,
                select(
                    data_ws.read_raw_into_decoder(),
                    ctrl_ws.read_raw_into_decoder(),
                ),
            )
            .await
            {
                Ok(Either::First(Ok(_))) => match data_ws.try_pop_stream_event() {
                    Ok(Some(WsMessage::Ping(p))) => data_ws.send_pong(&p).await,
                    Ok(Some(WsMessage::Binary(bytes))) => return Ok(DataPoll::Chunk(bytes)),
                    Ok(Some(WsMessage::Close(_))) | Err(_) => return Ok(DataPoll::Closed),
                    Ok(Some(_)) | Ok(None) => {}
                },
                Ok(Either::First(Err(_))) => return Ok(DataPoll::Closed),
                Ok(Either::Second(Ok(_))) => {
                    while let Ok(Some(msg)) = ctrl_ws.try_pop_message() {
                        match msg {
                            WsMessage::Ping(p) => ctrl_ws.send_pong(&p).await,
                            WsMessage::Close(_) => return Err(()),
                            _ => {}
                        }
                    }
                }
                Ok(Either::Second(Err(_))) => return Err(()),
                Err(_) => return Ok(DataPoll::None),
            }
        }
    }

    fn save_userdb(&mut self, bytes: &[u8]) -> bool {
        self.hw
            .sd
            .map(|sd| sd.borrow_mut().save_userdb(bytes))
            .unwrap_or(false)
    }

    fn load_config(&mut self) -> PicoConfig {
        self.hw.cfg.clone()
    }

    fn save_config(&mut self, cfg: &PicoConfig) -> bool {
        *self.hw.cfg = cfg.clone();
        self.hw
            .sd
            .map(|sd| sd.borrow_mut().save_config(cfg))
            .unwrap_or(false)
    }

    fn net_status_label(&self) -> String {
        self.hw.net_status.clone()
    }

    fn storage_tag(&self) -> &str {
        if self.hw.sd.is_some() { "SD" } else { "RAM" }
    }

    async fn scan_wifi(&mut self) -> Vec<WifiAp> {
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
        let Some(prof) = cfg.active_profile() else {
            return Err(String::from("Host cannot be empty"));
        };
        *self.hw.cfg = cfg.clone();
        let new_key = format!("{}|{}|{}", prof.host.trim(), prof.user.trim(), prof.pass);
        self.server_label = prof.tree_label();
        if new_key == self.active_endpoint_key {
            // Only alias changed — update tree label in-place without dropping SSH!
            return Ok(false);
        }
        self.hw.server_reconnect_requested = true;
        Ok(true)
    }
}

/// Runs the shared [`PicoRexApp`] over any already-connected control `WsClient` and `DataOpener`.
/// Sets `*connected_once = true` only after Rex `HELLO/WELCOME` and `app.init` succeed.
async fn run_rex_session<C, D>(
    app: &mut PicoRexApp<FirmwareDictSource>,
    hw: &mut HwCtx<'_>,
    server_label: String,
    active_endpoint_key: String,
    mut ctrl_ws: WsClient<C>,
    opener: &mut D,
    connected_once: &mut bool,
) -> Result<(), SshFailReason>
where
    C: Read + Write,
    D: DataOpener,
{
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

    let mut hal = FirmwareHal {
        hw,
        server_label,
        active_endpoint_key,
        ctrl_ws,
        next_id: 1,
        opener,
        data_ws: None,
        pending_data_chunks: VecDeque::new(),
        pending_data_closed: false,
    };

    if app.init(&mut hal).await.is_err() {
        return Err(SshFailReason::RexBootstrapFailed);
    }
    *connected_once = true;
    while app.step(&mut hal).await {}
    app.shutdown(&mut hal).await;
    Ok(())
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

#[embassy_executor::main(executor = "embassy_rp::executor::Executor", entry = "cortex_m_rt::entry")]
async fn main(spawner: Spawner) {
    unsafe {
        let heap_ptr = core::ptr::addr_of_mut!(HEAP_MEM) as *mut MaybeUninit<u8>;
        HEAP.init(heap_ptr as usize, HEAP_SIZE);
    }

    let p = embassy_rp::init(Default::default());

    // 1. Initialize 320x320 SPI1 LCD + zero-framebuffer StripRenderer
    let mut display = PicoCalcDisplay::new(
        p.SPI1, p.PIN_10, p.PIN_11, p.PIN_13, p.PIN_14, p.PIN_15,
    );
    display.init().await;

    let mut renderer = StripRenderer::new();
    renderer.draw_status_screen(&mut display, "PICO-REX (RP2350)", "Booting hardware...");
    renderer.draw_status_bar(&mut display, "Init I2C + PSRAM + SD...", "libghostty-vt");

    // 2. Initialize STM32 I2C1 keyboard & backlight
    let i2c = I2c::new_async(p.I2C1, p.PIN_7, p.PIN_6, Irqs, PicoCalcKeyboard::i2c_config());
    let mut kbd = PicoCalcKeyboard::new(i2c);
    kbd.set_lcd_backlight(180).await;
    kbd.set_kbd_backlight(40).await;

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
        .map(|sd| sd.borrow_mut().load_config())
        .unwrap_or_default();

    let userdb = sd_storage
        .as_ref()
        .map(|sd| {
            let bytes = sd.borrow_mut().load_userdb();
            UserDb::from_bytes(&bytes, 256)
        })
        .unwrap_or_else(|| UserDb::new(256));

    // Upper 4 MB of PSRAM (4 MB..8 MB): 4 KiB page cache (1024 slots) for TF card RIME.BIN
    let ime = if let Some(sd_src) =
        sd_storage.as_ref().and_then(|sd| SdRimeSource::new(Rc::clone(sd)))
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

    renderer.draw_status_screen(
        &mut display,
        &format!("PICO-REX  PSRAM {}MB  IME:{}", psram_mb, ime.dict_tag()),
        "Starting CYW43439 Wi-Fi...",
    );
    renderer.draw_status_bar(&mut display, "Initializing Wi-Fi...", "CYW43439");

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

    static CYW43_STATE: StaticCell<cyw43::State> = StaticCell::new();
    let (net_device, mut control, runner) =
        cyw43::new(CYW43_STATE.init(cyw43::State::new()), pwr, spi, fw, nvram).await;
    spawner.spawn(cyw43_task(runner).unwrap());

    control.init(clm).await;
    control
        .set_power_management(cyw43::PowerManagementMode::Performance)
        .await;
    // Let CYW43439 radio & background runner settle after `up()` + `SetPm` so the
    // very first cold-boot `control.join()` succeeds on attempt 1/2 instead of failing.
    Timer::after(Duration::from_millis(500)).await;

    static NET_RES: StaticCell<StackResources<4>> = StaticCell::new();
    let seed = Instant::now().as_ticks() ^ 0x51A7_9023_u64;
    let (stack, net_runner) = embassy_net::new(
        net_device,
        NetConfig::dhcpv4(Default::default()),
        NET_RES.init(StackResources::new()),
        seed,
    );
    spawner.spawn(net_task(net_runner).unwrap());

    let mut app = PicoRexApp::new(ime, AppConfig::rp2350()).unwrap();
    let mut joined_ssid = String::new();
    let mut net_status = String::from("Not connected");

    let mut tcp_rx = [0u8; 4096];
    let mut tcp_tx = [0u8; 4096];
    let mut ssh_in = [0u8; 8192];
    let mut ssh_out = [0u8; 4096];

    // Outer runtime Wi-Fi (`W`) + Rex Server (`C`) connection loop
    loop {
        // 1. Ensure Wi-Fi SSID is configured
        if !cfg.has_wifi() {
            let mut hw = HwCtx {
                display: &mut display,
                kbd: &mut kbd,
                psram: &mut psram,
                sd: sd_storage.as_ref(),
                wifi_ctrl: &mut control,
                cfg: &mut cfg,
                net_status: &mut net_status,
                wifi_reconnect_requested: false,
                server_reconnect_requested: false,
            };
            run_offline_wifi_config(&mut app, &mut hw, "Select Scan or enter Wi-Fi").await;
            continue;
        }

        // 2. Join (or switch) Wi-Fi network if not yet joined to `cfg.wifi_ssid`
        if joined_ssid != cfg.wifi_ssid || !stack.is_config_up() {
            if !joined_ssid.is_empty() {
                let _ = with_timeout(Duration::from_secs(3), control.leave()).await;
                joined_ssid.clear();
            }
            renderer.draw_status_screen(
                &mut display,
                "PICO-REX  WIFI",
                &format!("Joining {}...", cfg.wifi_ssid),
            );
            renderer.draw_status_bar(&mut display, &cfg.wifi_ssid, "Joining 1/2...");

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
                    renderer.draw_status_bar(&mut display, &cfg.wifi_ssid, &msg);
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
                        // Some WPA2-only APs reject initial WPA3 SAE (`Wpa2Wpa3`); fall back to WPA2.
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
                    kbd: &mut kbd,
                    psram: &mut psram,
                    sd: sd_storage.as_ref(),
                    wifi_ctrl: &mut control,
                    cfg: &mut cfg,
                    net_status: &mut net_status,
                    wifi_reconnect_requested: false,
                    server_reconnect_requested: false,
                };
                run_offline_wifi_config(&mut app, &mut hw, err_msg).await;
                continue;
            }
            joined_ssid = cfg.wifi_ssid.clone();

            renderer.draw_status_bar(&mut display, "Waiting DHCP IPv4...", &cfg.wifi_ssid);
            if with_timeout(Duration::from_secs(12), stack.wait_config_up())
                .await
                .is_err()
            {
                let _ = with_timeout(Duration::from_secs(2), control.leave()).await;
                joined_ssid.clear();
                net_status = String::from("DHCP timeout");
                let mut hw = HwCtx {
                    display: &mut display,
                    kbd: &mut kbd,
                    psram: &mut psram,
                    sd: sd_storage.as_ref(),
                    wifi_ctrl: &mut control,
                    cfg: &mut cfg,
                    net_status: &mut net_status,
                    wifi_reconnect_requested: false,
                    server_reconnect_requested: false,
                };
                run_offline_wifi_config(&mut app, &mut hw, "DHCP timeout! Check router/2.4GHz")
                    .await;
                continue;
            }

            // Persist verified Wi-Fi credentials to TF card immediately after DHCP succeeds
            // (so Wi-Fi is remembered even before any Rex server / SSH connection is configured).
            if let Some(sd) = sd_storage.as_ref() {
                let _ = sd.borrow_mut().save_config(&cfg);
            }
        }

        let ip_str = stack
            .config_v4()
            .map(|c| format!("{}", c.address.address()))
            .unwrap_or_else(|| String::from("0.0.0.0"));
        net_status = format!("{} ({})", cfg.wifi_ssid, ip_str);

        // 3. Ensure an active Rex server profile is configured
        let Some(profile) = cfg.active_profile().cloned() else {
            let mut hw = HwCtx {
                display: &mut display,
                kbd: &mut kbd,
                psram: &mut psram,
                sd: sd_storage.as_ref(),
                wifi_ctrl: &mut control,
                cfg: &mut cfg,
                net_status: &mut net_status,
                wifi_reconnect_requested: false,
                server_reconnect_requested: false,
            };
            run_offline_server_config(&mut app, &mut hw, "Add a Rex Server to connect").await;
            if hw.wifi_reconnect_requested {
                joined_ssid.clear();
            }
            continue;
        };

        let server_label = profile.tree_label();
        let active_key = format!(
            "{}|{}|{}",
            profile.host.trim(),
            profile.user.trim(),
            profile.pass
        );

        if let Some(ws_addr) = profile.ws_addr() {
            let ws_target = String::from(ws_addr);
            let Ok(endpoint) = parse_ipv4_endpoint_with_default_port(&ws_target, 7297) else {
                let mut hw = HwCtx {
                    display: &mut display,
                    kbd: &mut kbd,
                    psram: &mut psram,
                    sd: sd_storage.as_ref(),
                    wifi_ctrl: &mut control,
                    cfg: &mut cfg,
                    net_status: &mut net_status,
                    wifi_reconnect_requested: false,
                    server_reconnect_requested: false,
                };
                run_offline_server_config(&mut app, &mut hw, "Bad WS Host (use ws://IP:port)")
                    .await;
                if hw.wifi_reconnect_requested {
                    joined_ssid.clear();
                }
                continue;
            };

            renderer.draw_status_screen(
                &mut display,
                &format!("PICO-REX  {ip_str}"),
                &format!("Connecting {server_label}..."),
            );
            renderer.draw_status_bar(&mut display, &server_label, "WS handshake...");

            let ctrl_sock = TcpSocket::new(stack, &mut tcp_rx, &mut tcp_tx);
            let ctrl_ws = match WsClient::connect_tcp(
                ctrl_sock,
                endpoint,
                &ws_target,
                CONTROL_PATH,
                CONTROL_SUBPROTOCOL,
                64 * 1024,
                Instant::now().as_ticks() as u32,
            )
            .await
            {
                Ok(ws) => ws,
                Err(err) => {
                    let mut hw = HwCtx {
                        display: &mut display,
                        kbd: &mut kbd,
                        psram: &mut psram,
                        sd: sd_storage.as_ref(),
                        wifi_ctrl: &mut control,
                        cfg: &mut cfg,
                        net_status: &mut net_status,
                        wifi_reconnect_requested: false,
                        server_reconnect_requested: false,
                    };
                    run_offline_server_config(&mut app, &mut hw, err.describe()).await;
                    if hw.wifi_reconnect_requested {
                        joined_ssid.clear();
                    }
                    continue;
                }
            };

            renderer.draw_status_bar(&mut display, &server_label, "Rex bootstrap...");
            let mut hw = HwCtx {
                display: &mut display,
                kbd: &mut kbd,
                psram: &mut psram,
                sd: sd_storage.as_ref(),
                wifi_ctrl: &mut control,
                cfg: &mut cfg,
                net_status: &mut net_status,
                wifi_reconnect_requested: false,
                server_reconnect_requested: false,
            };
            let mut opener = HeapTcpDataOpener {
                stack,
                endpoint,
                host_header: ws_target,
            };
            let mut connected_once = false;
            let ws_res = run_rex_session(
                &mut app,
                &mut hw,
                server_label,
                active_key,
                ctrl_ws,
                &mut opener,
                &mut connected_once,
            )
            .await;

            if hw.wifi_reconnect_requested {
                joined_ssid.clear();
                continue;
            }
            if hw.server_reconnect_requested {
                continue;
            }
            if !connected_once {
                let err_msg = match ws_res {
                    Err(SshFailReason::RexHelloFailed) => "WS: rex control hello failed",
                    Err(SshFailReason::RexBootstrapFailed) => "WS: rex session bootstrap failed",
                    _ => "WS: rex session closed early",
                };
                run_offline_server_config(&mut app, &mut hw, err_msg).await;
                if hw.wifi_reconnect_requested {
                    joined_ssid.clear();
                }
                continue;
            }
        } else {
            let Ok(endpoint) = parse_ipv4_endpoint_with_default_port(profile.host.trim(), 22)
            else {
                let mut hw = HwCtx {
                    display: &mut display,
                    kbd: &mut kbd,
                    psram: &mut psram,
                    sd: sd_storage.as_ref(),
                    wifi_ctrl: &mut control,
                    cfg: &mut cfg,
                    net_status: &mut net_status,
                    wifi_reconnect_requested: false,
                    server_reconnect_requested: false,
                };
                run_offline_server_config(&mut app, &mut hw, "Bad SSH Host (use IP or IP:port)")
                    .await;
                if hw.wifi_reconnect_requested {
                    joined_ssid.clear();
                }
                continue;
            };

            let ssh_key = sd_storage
                .as_ref()
                .map(|sd| sd.borrow_mut().load_ssh_key())
                .unwrap_or_default();

            renderer.draw_status_screen(
                &mut display,
                &format!("PICO-REX  {ip_str}"),
                &format!("SSH {server_label}..."),
            );
            renderer.draw_status_bar(&mut display, &server_label, "SSH TCP/Auth...");

            let mut hw = HwCtx {
                display: &mut display,
                kbd: &mut kbd,
                psram: &mut psram,
                sd: sd_storage.as_ref(),
                wifi_ctrl: &mut control,
                cfg: &mut cfg,
                net_status: &mut net_status,
                wifi_reconnect_requested: false,
                server_reconnect_requested: false,
            };

            let ssh_cfg = SshConfig {
                user: profile.user.trim(),
                pass: &profile.pass,
                key: &ssh_key,
                sd_mounted: sd_storage.is_some(),
                cmd: DEFAULT_DIAL_STDIO_CMD,
            };

            let mut connected_once = false;
            let ssh_res = run_ssh_tunnel(
                stack,
                endpoint,
                ssh_cfg,
                &mut tcp_rx,
                &mut tcp_tx,
                &mut ssh_in,
                &mut ssh_out,
                async |tunnel| {
                    renderer.draw_status_bar(hw.display, &server_label, "Opening Rex...");
                    let ctrl_io = match tunnel.open_dial_stdio().await {
                        Ok(io) => io,
                        Err(NetError::Timeout) => return Err(SshFailReason::ChannelTimeout),
                        Err(_) => return Err(SshFailReason::ChannelFailed),
                    };
                    let ctrl_ws = match WsClient::connect_stream(
                        ctrl_io,
                        "localhost",
                        CONTROL_PATH,
                        CONTROL_SUBPROTOCOL,
                        64 * 1024,
                        Instant::now().as_ticks() as u32,
                    )
                    .await
                    {
                        Ok(ws) => ws,
                        Err(NetError::HandshakeTimeout | NetError::Timeout) => {
                            return Err(SshFailReason::WsHandshakeTimeout);
                        }
                        Err(_) => return Err(SshFailReason::WsHandshakeFailed),
                    };
                    renderer.draw_status_bar(hw.display, &server_label, "Rex bootstrap...");
                    let mut opener = SshDataOpener { tunnel: &tunnel };
                    run_rex_session(
                        &mut app,
                        &mut hw,
                        server_label.clone(),
                        active_key.clone(),
                        ctrl_ws,
                        &mut opener,
                        &mut connected_once,
                    )
                    .await
                },
            )
            .await;

            if hw.wifi_reconnect_requested {
                joined_ssid.clear();
                continue;
            }
            if hw.server_reconnect_requested {
                continue;
            }
            if !connected_once {
                let err_msg = match ssh_res {
                    Err(reason) => reason.message(),
                    Ok(()) => String::from("SSH: session closed before ready"),
                };
                run_offline_server_config(&mut app, &mut hw, &err_msg).await;
                if hw.wifi_reconnect_requested {
                    joined_ssid.clear();
                }
                continue;
            }
        }

        Timer::after(Duration::from_secs(2)).await;
    }
}

/// Plain TCP fallback data opener (only used when `ws_server` is configured and `ssh_host` is empty).
struct HeapTcpDataOpener {
    stack: Stack<'static>,
    endpoint: IpEndpoint,
    host_header: String,
}

impl DataOpener for HeapTcpDataOpener {
    type Stream = OwnedTcpSocket;

    async fn open_data_ws(&mut self) -> Result<WsClient<Self::Stream>, NetError> {
        let mut owned = OwnedTcpSocket::try_new(self.stack)?;
        owned.connect(self.endpoint).await?;
        WsClient::connect_stream(
            owned,
            &self.host_header,
            DATA_PATH,
            DATA_SUBPROTOCOL,
            96 * 1024,
            (Instant::now().as_ticks() as u32) ^ 0x1357_9BDF,
        )
        .await
    }

    async fn close_data_ws(&mut self, ws: WsClient<Self::Stream>) {
        drop(ws);
    }
}

/// Self-contained TCP socket with heap-backed RX/TX buffers for plain TCP fallback.
struct OwnedTcpSocket {
    sock: TcpSocket<'static>,
    _rx: alloc::boxed::Box<[u8]>,
    _tx: alloc::boxed::Box<[u8]>,
}

impl OwnedTcpSocket {
    fn try_new(stack: Stack<'static>) -> Result<Self, NetError> {
        let mut rx_vec = Vec::new();
        rx_vec.try_reserve_exact(8192).map_err(|_| NetError::Io)?;
        rx_vec.resize(8192, 0);
        let mut tx_vec = Vec::new();
        tx_vec.try_reserve_exact(1024).map_err(|_| NetError::Io)?;
        tx_vec.resize(1024, 0);
        let mut rx = rx_vec.into_boxed_slice();
        let mut tx = tx_vec.into_boxed_slice();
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
        self.sock.set_timeout(Some(Duration::from_secs(15)));
        embassy_time::with_timeout(Duration::from_secs(8), self.sock.connect(endpoint))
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
