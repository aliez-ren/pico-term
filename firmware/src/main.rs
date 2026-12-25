//! pico-rex RP2350 (Raspberry Pi Pico 2 W + ClockworkPi PicoCalc) firmware.
//!
//! Connects over Wi-Fi (CYW43439, no Tailscale) to a Rex host using either:
//! 1. **Encrypted SSH tunnel (recommended, no `--allow-anonymous` needed)**:
//!    Set `PICO_REX_SSH_HOST="192.168.1.50"` (or `host:port`), `PICO_REX_SSH_USER="you"`,
//!    and `PICO_REX_SSH_KEY_FILE="$HOME/.ssh/id_ed25519"` (or `PICO_REX_SSH_PASS="..."`).
//!    Each WebSocket channel runs `rex __internal dial-stdio` inside the SSH connection.
//! 2. **Plain LAN WebSocket fallback**:
//!    Set `PICO_REX_SERVER="192.168.1.50:7297"` (requires `rex server --allow-anonymous`).

#![no_std]
#![no_main]

extern crate alloc;

mod display;
mod keyboard;
mod psram;
mod ssh;
mod ws_client;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::mem::MaybeUninit;

use cyw43::aligned_bytes;
use cyw43_pio::{PioSpi, RM2_CLOCK_DIVIDER};
use embassy_executor::Spawner;
use embassy_net::tcp::TcpSocket;
use embassy_net::{Config as NetConfig, IpEndpoint, Stack, StackResources};
use embassy_rp::block::ImageDef;
use embassy_rp::gpio::{Level, Output};
use embassy_rp::i2c::I2c;
use embassy_rp::peripherals::{DMA_CH0, I2C1, PIO0, PIO1};
use embassy_rp::pio::{InterruptHandler as PioInterruptHandler, Pio};
use embassy_rp::{bind_interrupts, dma};
use embassy_time::{Duration, Instant, Timer};
use embedded_alloc::LlffHeap as Heap;
use embedded_io_async::{Read, Write};
use panic_halt as _;
use serde_json::Value;
use static_cell::StaticCell;
use sunset_async::ChanInOut;

use pico_rex_core::key::Key;
use pico_rex_core::protocol::{
    BootstrapPayload, CONTROL_PATH, CONTROL_SUBPROTOCOL, ControlIncoming, DATA_PATH,
    DATA_SUBPROTOCOL, DataConnectPayload, DataConnectResponse, EmptyPayload, PaneEntry,
    SessionAttachPayload, SessionDisownBlockPayload, SessionOwnBlockPayload, TERMINAL_DATA_REF,
    TerminalResizeArgs, TerminalResizePayload, TerminalWriteArgs, TerminalWritePayload,
    decode_control_incoming, decode_data_welcome, encode_control_hello, encode_control_request,
    encode_data_hello, extract_panes_from_view, parse_session_list, session_create_shell_payload,
};
use pico_rex_core::psram::{PsramSnapshotCache, PsramStore};
use pico_rex_core::renderer::{CELL_H, CELL_W, StripRenderer, TERM_COLS, TERM_ROWS};
use pico_rex_core::snapshot_stream::SnapshotAssembler;
use pico_rex_core::ws::WsMessage;
use pico_rex_vt::{DirtyState, RenderState, Terminal, memory_stats};

use crate::display::PicoCalcDisplay;
use crate::keyboard::PicoCalcKeyboard;
use crate::psram::PioPsram;
use crate::ssh::{DEFAULT_DIAL_STDIO_CMD, SshConfig, SshTunnel, run_ssh_tunnel};
use crate::ws_client::{NetError, WsClient, parse_ipv4_endpoint_with_default_port};

const WIFI_SSID: &str = match option_env!("PICO_REX_WIFI_SSID") {
    Some(v) => v,
    None => "",
};
const WIFI_PASS: &str = match option_env!("PICO_REX_WIFI_PASS") {
    Some(v) => v,
    None => "",
};

// Recommended SSH dial-stdio configuration (no `--allow-anonymous` needed on Rex host)
const SSH_HOST: &str = match option_env!("PICO_REX_SSH_HOST") {
    Some(v) => v,
    None => "",
};
const SSH_USER: &str = match option_env!("PICO_REX_SSH_USER") {
    Some(v) => v,
    None => "",
};
const SSH_PASS: &str = match option_env!("PICO_REX_SSH_PASS") {
    Some(v) => v,
    None => "",
};
const SSH_KEY_INLINE: &str = match option_env!("PICO_REX_SSH_KEY") {
    Some(v) => v,
    None => "",
};
const SSH_KEY_FROM_FILE: &str = include_str!(concat!(env!("OUT_DIR"), "/ssh_key.txt"));
const SSH_CMD: &str = match option_env!("PICO_REX_SSH_CMD") {
    Some(v) => v,
    None => DEFAULT_DIAL_STDIO_CMD,
};

// Plain TCP WebSocket fallback (when PICO_REX_SSH_HOST is empty)
const REX_SERVER: &str = match option_env!("PICO_REX_SERVER") {
    Some(v) => v,
    None => "192.168.1.50:7297",
};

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

/// 272 KiB heap in on-chip SRAM for 80x39 libghostty-vt (~217 KiB) + JSON/WS buffers,
/// leaving generous stack headroom for `sunset` SSH Curve25519 + Ed25519 crypto.
const HEAP_SIZE: usize = 272 * 1024;
static mut HEAP_MEM: [MaybeUninit<u8>; HEAP_SIZE] = [MaybeUninit::uninit(); HEAP_SIZE];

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

async fn control_rpc<S: Read + Write, P: serde::Serialize>(
    ws: &mut WsClient<S>,
    next_id: &mut u64,
    method: &str,
    payload: &P,
) -> Result<Value, &'static str> {
    let id = *next_id;
    *next_id += 1;
    let (id_str, text) = encode_control_request(id, method, payload).map_err(|_| "encode rpc")?;
    ws.send_text(&text).await.map_err(|_| "send rpc")?;

    loop {
        match ws.recv().await.map_err(|_| "recv rpc")? {
            WsMessage::Text(txt) => match decode_control_incoming(&txt) {
                Ok(ControlIncoming::Response {
                    id: resp_id,
                    payload,
                    error,
                    ..
                }) if resp_id == id_str => {
                    if error.is_some() {
                        return Err("rpc error");
                    }
                    return Ok(payload.unwrap_or(Value::Null));
                }
                _ => {}
            },
            WsMessage::Close(_) => return Err("ws closed"),
            _ => {}
        }
    }
}

async fn create_shell_pane<S: Read + Write>(
    ws: &mut WsClient<S>,
    next_id: &mut u64,
) -> Result<PaneEntry, &'static str> {
    let created = control_rpc(ws, next_id, "session.create", &session_create_shell_payload()).await?;
    let session_id = created
        .get("session_id")
        .and_then(|v| v.as_str())
        .ok_or("missing session_id")?;
    let view = control_rpc(
        ws,
        next_id,
        "session.attach",
        &SessionAttachPayload { session_id },
    )
    .await?;
    let mut new_panes = Vec::new();
    extract_panes_from_view(&view, &mut new_panes);
    new_panes.into_iter().next().ok_or("no pane in new session")
}

async fn fetch_panes<S: Read + Write>(
    ws: &mut WsClient<S>,
    next_id: &mut u64,
) -> Result<Vec<PaneEntry>, &'static str> {
    let resp = control_rpc(ws, next_id, "session.list", &EmptyPayload {}).await?;
    let sessions = parse_session_list(&resp);
    let mut panes = Vec::new();
    for s in sessions {
        if let Ok(view) = control_rpc(
            ws,
            next_id,
            "session.attach",
            &SessionAttachPayload {
                session_id: &s.session_id,
            },
        )
        .await
        {
            extract_panes_from_view(&view, &mut panes);
        }
    }
    Ok(panes)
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
        let _ = ws.into_inner().close_channel().await;
    }
}

/// Hardware context passed into the shared Rex UI session loop.
struct UiCtx<'a> {
    display: &'a mut PicoCalcDisplay<'static>,
    renderer: &'a mut StripRenderer,
    kbd: &'a mut PicoCalcKeyboard<'static>,
    psram: &'a mut PioPsram<'static>,
    snap_cache: &'a mut PsramSnapshotCache,
    rs: &'a mut RenderState,
}

/// Shared Picker + Terminal loop over any already-connected control `WsClient`
/// and a `DataOpener` (either SSH exec channels or plain TCP sockets).
async fn run_rex_session<C, D>(
    ui: &mut UiCtx<'_>,
    header_label: &str,
    mut ctrl_ws: WsClient<C>,
    opener: &mut D,
) where
    C: Read + Write,
    D: DataOpener,
{
    let hello = encode_control_hello("other", Some("picocalc"), None);
    if ctrl_ws.send_text(&hello).await.is_err() {
        return;
    }
    let welcome_ok = matches!(
        ctrl_ws.recv().await,
        Ok(WsMessage::Text(t)) if matches!(decode_control_incoming(&t), Ok(ControlIncoming::Welcome(_)))
    );
    if !welcome_ok {
        return;
    }

    let mut next_id = 1u64;
    if control_rpc(
        &mut ctrl_ws,
        &mut next_id,
        "session.bootstrap",
        &BootstrapPayload {
            event_scope: "session",
            attach_session_ids: None,
        },
    )
    .await
    .is_err()
    {
        return;
    }

    let mut selected: usize = 0;

    'session: loop {
        let mut panes = match fetch_panes(&mut ctrl_ws, &mut next_id).await {
            Ok(p) => p,
            Err(_) => break 'session,
        };
        selected = selected.min(panes.len());

        ui.renderer.draw_picker(
            ui.display,
            header_label,
            "Press Enter to create shell",
            &panes,
            selected,
        );
        let bat = ui.kbd.battery_pct().await.unwrap_or(0);
        ui.renderer.draw_status_bar(
            ui.display,
            "Ent:Open/New N:New R:Ref",
            &format!("{}p {}%", panes.len(), bat),
        );

        let chosen_pane = loop {
            if let Some(key) = ui.kbd.poll_key().await {
                match key {
                    Key::Up if selected > 0 => {
                        selected -= 1;
                        ui.renderer.draw_picker(
                            ui.display,
                            header_label,
                            "Press Enter to create shell",
                            &panes,
                            selected,
                        );
                    }
                    Key::Down if selected < panes.len() => {
                        selected += 1;
                        ui.renderer.draw_picker(
                            ui.display,
                            header_label,
                            "Press Enter to create shell",
                            &panes,
                            selected,
                        );
                    }
                    Key::Char('r') | Key::Char('R') => {
                        match fetch_panes(&mut ctrl_ws, &mut next_id).await {
                            Ok(p) => {
                                panes = p;
                                selected = selected.min(panes.len());
                            }
                            Err(_) => break 'session,
                        }
                        ui.renderer.draw_picker(
                            ui.display,
                            header_label,
                            "Press Enter to create shell",
                            &panes,
                            selected,
                        );
                    }
                    Key::Char('n') | Key::Char('N') => {
                        match create_shell_pane(&mut ctrl_ws, &mut next_id).await {
                            Ok(p) => {
                                panes.push(p.clone());
                                break p;
                            }
                            Err(_) => break 'session,
                        }
                    }
                    Key::Enter => {
                        if let Some(p) = panes.get(selected).cloned() {
                            break p;
                        }
                        match create_shell_pane(&mut ctrl_ws, &mut next_id).await {
                            Ok(p) => {
                                panes.push(p.clone());
                                break p;
                            }
                            Err(_) => break 'session,
                        }
                    }
                    _ => {}
                }
            }
            match ctrl_ws.recv_timeout(Duration::from_millis(15)).await {
                Ok(Some(WsMessage::Text(txt))) => {
                    if matches!(decode_control_incoming(&txt), Ok(ControlIncoming::Event { .. })) {
                        match fetch_panes(&mut ctrl_ws, &mut next_id).await {
                            Ok(p) => {
                                panes = p;
                                selected = selected.min(panes.len());
                                ui.renderer.draw_picker(
                                    ui.display,
                                    header_label,
                                    "Press Enter to create shell",
                                    &panes,
                                    selected,
                                );
                                ui.renderer.draw_status_bar(
                                    ui.display,
                                    "Ent:Open/New N:New R:Ref",
                                    &format!("{}p {}%", panes.len(), bat),
                                );
                            }
                            Err(_) => break 'session,
                        }
                    }
                }
                Ok(Some(WsMessage::Close(_))) | Err(_) => break 'session,
                Ok(_) => {}
            }
        };

        // Take block ownership first so Rex applies our 80x39 resize immediately on the PTY.
        let _ = control_rpc(
            &mut ctrl_ws,
            &mut next_id,
            "session.own_block",
            &SessionOwnBlockPayload {
                session_id: &chosen_pane.session_id,
                block_ids: [&chosen_pane.block_id],
                mode: "take",
            },
        )
        .await;

        let _ = control_rpc(
            &mut ctrl_ws,
            &mut next_id,
            "com.superlogical.terminal.resize",
            &TerminalResizePayload {
                session_id: &chosen_pane.session_id,
                block_id: &chosen_pane.block_id,
                args: TerminalResizeArgs {
                    columns: TERM_COLS,
                    rows: TERM_ROWS,
                    cell_width_px: CELL_W as u16,
                    cell_height_px: CELL_H as u16,
                },
            },
        )
        .await;

        let ticket_resp = match control_rpc(
            &mut ctrl_ws,
            &mut next_id,
            "data.connect",
            &DataConnectPayload {
                session_id: &chosen_pane.session_id,
                block_id: &chosen_pane.block_id,
                data_ref_id: TERMINAL_DATA_REF,
                subprotocol: DATA_SUBPROTOCOL,
            },
        )
        .await
        {
            Ok(v) => v,
            Err(_) => break 'session,
        };

        let Ok(ticket) = serde_json::from_value::<DataConnectResponse>(ticket_resp) else {
            continue;
        };

        let Ok(mut data_ws) = opener.open_data_ws().await else {
            continue;
        };

        let Ok(data_hello) = encode_data_hello(&ticket.ticket) else {
            opener.close_data_ws(data_ws).await;
            continue;
        };
        if data_ws.send_binary(&data_hello).await.is_err() {
            opener.close_data_ws(data_ws).await;
            continue;
        }
        let data_ok = matches!(
            data_ws.recv().await,
            Ok(WsMessage::Binary(b)) if decode_data_welcome(&b).is_ok()
        );
        if !data_ok {
            opener.close_data_ws(data_ws).await;
            continue;
        }

        // Cap snapshot assembly & decode viewport-only (Some(0)) for tight 520 KB SRAM
        let mut assembler: Option<SnapshotAssembler> =
            Some(SnapshotAssembler::new(96 * 1024, Some(0)));
        let mut term: Option<Terminal> = None;
        let mut need_full = true;

        // Active terminal loop (F1 returns to pane picker)
        loop {
            if let Some(key) = ui.kbd.poll_key().await {
                if key == Key::F(1) {
                    break;
                }
                if let Some(seq) = key.to_vt_string() {
                    if control_rpc(
                        &mut ctrl_ws,
                        &mut next_id,
                        "com.superlogical.terminal.write",
                        &TerminalWritePayload {
                            session_id: &chosen_pane.session_id,
                            block_id: &chosen_pane.block_id,
                            args: TerminalWriteArgs { data: &seq },
                        },
                    )
                    .await
                    .is_err()
                    {
                        opener.close_data_ws(data_ws).await;
                        break 'session;
                    }
                }
            }

            match data_ws.recv_timeout(Duration::from_millis(12)).await {
                Ok(Some(WsMessage::Binary(bytes))) => {
                    if let Some(asm) = assembler.as_mut() {
                        match asm.push(&bytes) {
                            Ok(Some(res)) => {
                                if ui.psram.capacity() > 0 {
                                    let _ = ui.snap_cache.put(
                                        ui.psram,
                                        &chosen_pane.block_id,
                                        &res.snapshot_bytes,
                                    );
                                }
                                let mut t = res.terminal;
                                if !res.tail_vt.is_empty() {
                                    t.vt_write(&res.tail_vt);
                                }
                                term = Some(t);
                                assembler = None;
                                need_full = true;
                            }
                            Ok(None) => {}
                            Err(_) => break,
                        }
                    } else if let Some(t) = term.as_mut() {
                        t.vt_write(&bytes);
                    }
                }
                Ok(Some(WsMessage::Close(_))) | Err(_) => break,
                Ok(_) => {}
            }

            if let Some(t) = term.as_ref() {
                if let Ok(dirty) = ui.rs.update(t) {
                    if need_full || dirty != DirtyState::Clean {
                        let full = need_full || dirty == DirtyState::Full;
                        let _ = ui.renderer.draw_terminal(ui.display, ui.rs, full);
                        let (live, _) = memory_stats();
                        ui.renderer.draw_status_bar(
                            ui.display,
                            &format!(
                                "F1:List {}/{}",
                                chosen_pane.session_label, chosen_pane.title
                            ),
                            &format!("{}KB", live / 1024),
                        );
                        need_full = false;
                    }
                }
            }
        }

        data_ws.send_close().await;
        opener.close_data_ws(data_ws).await;
        let _ = control_rpc(
            &mut ctrl_ws,
            &mut next_id,
            "session.disown_block",
            &SessionDisownBlockPayload {
                session_id: &chosen_pane.session_id,
                block_ids: [&chosen_pane.block_id],
            },
        )
        .await;
    }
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
    renderer.draw_picker(&mut display, "PICO-REX (RP2350)", "Booting hardware...", &[], 0);
    renderer.draw_status_bar(&mut display, "Init I2C + PSRAM...", "libghostty-vt");

    // 2. Initialize STM32 I2C1 keyboard & backlight
    let i2c = I2c::new_async(p.I2C1, p.PIN_7, p.PIN_6, Irqs, PicoCalcKeyboard::i2c_config());
    let mut kbd = PicoCalcKeyboard::new(i2c);
    kbd.set_lcd_backlight(180).await;
    kbd.set_kbd_backlight(40).await;

    // 3. Initialize PicoCalc 8 MB PIO1 PSRAM (APS6404L)
    let pio1 = Pio::new(p.PIO1, Irqs);
    let mut psram = PioPsram::init(pio1, p.PIN_21, p.PIN_2, p.PIN_3, p.PIN_20);
    let psram_mb = psram.capacity() / (1024 * 1024);
    let mut snap_cache = PsramSnapshotCache::new(0, 256 * 1024, 16);

    renderer.draw_picker(
        &mut display,
        &format!("PICO-REX  PSRAM {}MB", psram_mb),
        "Starting CYW43439 Wi-Fi...",
        &[],
        0,
    );
    renderer.draw_status_bar(&mut display, WIFI_SSID, "Wi-Fi init");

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

    static NET_RES: StaticCell<StackResources<4>> = StaticCell::new();
    let seed = Instant::now().as_ticks() ^ 0x51A7_9023_u64;
    let (stack, net_runner) = embassy_net::new(
        net_device,
        NetConfig::dhcpv4(Default::default()),
        NET_RES.init(StackResources::new()),
        seed,
    );
    spawner.spawn(net_task(net_runner).unwrap());

    if WIFI_SSID.is_empty() {
        renderer.draw_picker(
            &mut display,
            "PICO-REX  NO WIFI CONFIG",
            "Set PICO_REX_WIFI_SSID & PICO_REX_WIFI_PASS",
            &[],
            0,
        );
        renderer.draw_status_bar(&mut display, "Set env vars & reflash", "SSH or WS");
        loop {
            Timer::after(Duration::from_secs(1)).await;
        }
    }

    // Join Wi-Fi network
    loop {
        renderer.draw_status_bar(&mut display, &format!("Join {WIFI_SSID}..."), "Wi-Fi");
        if control
            .join(WIFI_SSID, cyw43::JoinOptions::new(WIFI_PASS.as_bytes()))
            .await
            .is_ok()
        {
            break;
        }
        Timer::after(Duration::from_secs(2)).await;
    }

    renderer.draw_status_bar(&mut display, "Waiting DHCP IPv4...", "Wi-Fi");
    stack.wait_config_up().await;
    let ip_str = stack
        .config_v4()
        .map(|c| format!("{}", c.address.address()))
        .unwrap_or_else(|| String::from("0.0.0.0"));

    let mut rs = RenderState::new().unwrap();

    let use_ssh = !SSH_HOST.is_empty();

    if use_ssh {
        let endpoint = match parse_ipv4_endpoint_with_default_port(SSH_HOST, 22) {
            Ok(ep) => ep,
            Err(_) => {
                renderer.draw_picker(&mut display, "BAD PICO_REX_SSH_HOST", SSH_HOST, &[], 0);
                loop {
                    Timer::after(Duration::from_secs(1)).await;
                }
            }
        };

        let ssh_key = if !SSH_KEY_INLINE.trim().is_empty() {
            SSH_KEY_INLINE
        } else {
            SSH_KEY_FROM_FILE
        };

        let ssh_cfg = SshConfig {
            user: SSH_USER,
            pass: SSH_PASS,
            key: ssh_key,
            cmd: SSH_CMD,
        };

        let mut tcp_rx = [0u8; 4096];
        let mut tcp_tx = [0u8; 4096];
        let mut ssh_in = [0u8; 4096];
        let mut ssh_out = [0u8; 4096];
        let header = format!("SSH {SSH_USER}@{SSH_HOST}");

        loop {
            renderer.draw_picker(
                &mut display,
                &format!("PICO-REX  {ip_str}"),
                &format!("SSH {SSH_USER}@{SSH_HOST}..."),
                &[],
                0,
            );
            renderer.draw_status_bar(&mut display, SSH_HOST, &format!("PSRAM {psram_mb}M"));

            let mut ui = UiCtx {
                display: &mut display,
                renderer: &mut renderer,
                kbd: &mut kbd,
                psram: &mut psram,
                snap_cache: &mut snap_cache,
                rs: &mut rs,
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
                    let Ok(ctrl_io) = tunnel.open_dial_stdio().await else {
                        return;
                    };
                    let Ok(ctrl_ws) = WsClient::connect_stream(
                        ctrl_io,
                        "localhost",
                        CONTROL_PATH,
                        CONTROL_SUBPROTOCOL,
                        64 * 1024,
                        Instant::now().as_ticks() as u32,
                    )
                    .await
                    else {
                        return;
                    };
                    let mut opener = SshDataOpener { tunnel: &tunnel };
                    run_rex_session(&mut ui, &header, ctrl_ws, &mut opener).await;
                },
            )
            .await;

            Timer::after(Duration::from_secs(2)).await;
        }
    } else {
        let endpoint = match parse_ipv4_endpoint_with_default_port(REX_SERVER, 7297) {
            Ok(ep) => ep,
            Err(_) => {
                renderer.draw_picker(&mut display, "BAD REX_SERVER", REX_SERVER, &[], 0);
                loop {
                    Timer::after(Duration::from_secs(1)).await;
                }
            }
        };

        let mut ctrl_rx = [0u8; 4096];
        let mut ctrl_tx = [0u8; 2048];
        let header = format!("REX {REX_SERVER}");

        loop {
            renderer.draw_picker(
                &mut display,
                &format!("PICO-REX  {ip_str}"),
                &format!("Connecting {REX_SERVER}..."),
                &[],
                0,
            );
            renderer.draw_status_bar(&mut display, REX_SERVER, &format!("PSRAM {psram_mb}M"));

            let ctrl_sock = TcpSocket::new(stack, &mut ctrl_rx, &mut ctrl_tx);
            let Ok(ctrl_ws) = WsClient::connect_tcp(
                ctrl_sock,
                endpoint,
                REX_SERVER,
                CONTROL_PATH,
                CONTROL_SUBPROTOCOL,
                64 * 1024,
                Instant::now().as_ticks() as u32,
            )
            .await
            else {
                Timer::after(Duration::from_secs(2)).await;
                continue;
            };

            // Note: Heap-allocated temporary TCP buffers for the fallback WS mode
            // so opening/closing multiple panes in plain TCP mode reuses buffers cleanly.
            let mut ui = UiCtx {
                display: &mut display,
                renderer: &mut renderer,
                kbd: &mut kbd,
                psram: &mut psram,
                snap_cache: &mut snap_cache,
                rs: &mut rs,
            };
            let mut opener = HeapTcpDataOpener {
                stack,
                endpoint,
                host_header: REX_SERVER,
            };
            run_rex_session(&mut ui, &header, ctrl_ws, &mut opener).await;
            Timer::after(Duration::from_secs(2)).await;
        }
    }
}

/// Plain TCP fallback data opener that allocates its 9 KiB socket buffers per data
/// connection and returns them on drop (only used when `PICO_REX_SSH_HOST` is unset).
struct HeapTcpDataOpener {
    stack: Stack<'static>,
    endpoint: IpEndpoint,
    host_header: &'static str,
}

impl DataOpener for HeapTcpDataOpener {
    type Stream = OwnedTcpSocket;

    async fn open_data_ws(&mut self) -> Result<WsClient<Self::Stream>, NetError> {
        let mut owned = OwnedTcpSocket::new(self.stack);
        owned.connect(self.endpoint).await?;
        WsClient::connect_stream(
            owned,
            self.host_header,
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
    // Safety: `sock` borrows `rx` and `tx` which live at stable heap addresses
    // in `Box`es dropped AFTER `sock` (struct fields drop in declaration order).
    sock: TcpSocket<'static>,
    _rx: alloc::boxed::Box<[u8; 8192]>,
    _tx: alloc::boxed::Box<[u8; 1024]>,
}

impl OwnedTcpSocket {
    fn new(stack: Stack<'static>) -> Self {
        let mut rx = alloc::boxed::Box::new([0u8; 8192]);
        let mut tx = alloc::boxed::Box::new([0u8; 1024]);
        let rx_slice: &'static mut [u8] =
            unsafe { core::slice::from_raw_parts_mut(rx.as_mut_ptr(), rx.len()) };
        let tx_slice: &'static mut [u8] =
            unsafe { core::slice::from_raw_parts_mut(tx.as_mut_ptr(), tx.len()) };
        let sock = TcpSocket::new(stack, rx_slice, tx_slice);
        Self {
            sock,
            _rx: rx,
            _tx: tx,
        }
    }

    async fn connect(&mut self, endpoint: IpEndpoint) -> Result<(), NetError> {
        self.sock.set_timeout(Some(Duration::from_secs(15)));
        embassy_time::with_timeout(Duration::from_secs(8), self.sock.connect(endpoint))
            .await
            .map_err(|_| NetError::Timeout)?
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
