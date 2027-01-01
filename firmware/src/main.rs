//! pico-term RP2350 (Raspberry Pi Pico 2 W + ClockworkPi PicoCalc) firmware.
//!
//! Zero compile-time credentials: Wi-Fi SSID/password and Rex SSH/WS servers are
//! configured interactively on the PicoCalc (press `S` in the list of panes, or
//! automatically on first boot) and persisted to `/PICOTERM/CONFIG.JSN` on the SPI0
//! SD card (with optional OpenSSH Ed25519 key at `/PICOTERM/SSH.KEY`).
//!
//! Keeps up to 4 Rex servers simultaneously connected via independent Embassy SSH/WS
//! worker tasks so their trees expand together and `F3..F10` switches panes across
//! servers without re-handshaking SSH.

#![no_std]
#![no_main]

mod audio;
mod card;
mod clear;
mod core1;
mod crash;
mod display;
mod flash;
mod front;
mod hal;
mod herdr_client;
mod hw;
mod keyboard;
mod live;
mod net;
mod psram;
mod radio;
mod random;
mod room;
mod screens;
mod sdcard;
mod server_pool;
mod shared;
mod ssh;
mod stage;
mod tailscale;
mod update;
mod usb_ram;
mod wifi_firmware;
mod ws_client;

use core::pin::{Pin, pin};

use cyw43::aligned_bytes;
use cyw43_pio::{PioSpi, RM2_CLOCK_DIVIDER};
use embassy_executor::Spawner;
use embassy_futures::join::join;
use embassy_futures::select::select3;
use embassy_net::tcp::FarMemory;
use embassy_net::{Config as NetConfig, StackResources};
use embassy_rp::block::ImageDef;
use embassy_rp::flash::Flash;
use embassy_rp::gpio::{Level, Output};
use embassy_rp::i2c::I2c;
use embassy_rp::peripherals::{DMA_CH0, DMA_CH2, I2C1, PIO0, PIO1, TRNG};
use embassy_rp::pio::{InterruptHandler as PioInterruptHandler, Pio};
use embassy_rp::{bind_interrupts, dma};
use embassy_time::{Duration, Instant, Timer};
use pico_term_core::app::PicoTermApp;
use pico_term_core::config::{PicoConfig, RexServerProfile, Typed};
use pico_term_core::ime::{Ime, PsramCachedDict, UserDb, WordMemory};
use pico_term_core::psram::DICTIONARY_PSRAM_AREA;
use pico_term_core::text;
use static_cell::StaticCell;

use crate::card::CardSlot;
use crate::display::PicoCalcDisplay;
use crate::hal::ToConnect;
use crate::hw::{FirmwareDictSource, HwCtx, SharedPsram};
use crate::keyboard::PicoCalcKeyboard;
use crate::net::Dialer;
use crate::psram::PioPsram;
use crate::radio::{Chip, Radio};
use crate::screens::{
    draw_boot_splash, now_ms, run_app, run_download, run_wifi_page, show_crash, while_waving,
};
use crate::sdcard::{SdCardStorage, SdDictSource, SharedCard, USERDB_ENTRIES};
use crate::server_pool::{MAX_CONCURRENT_SERVERS, ServerPool, server_worker_task};
use crate::shared::Shared;
use crate::stage::SharedStage;
use crate::tailscale::{Tailscale, tailscale_task};
use crate::wifi_firmware::WifiFirmware;

#[expect(unsafe_code, reason = "the linker has to put it there")]
#[unsafe(link_section = ".start_block")]
#[used]
pub static IMAGE_DEF: ImageDef = ImageDef::secure_exe();

#[expect(unsafe_code, reason = "the linker has to put it there")]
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

bind_interrupts!(struct Irqs {
    PIO0_IRQ_0 => PioInterruptHandler<PIO0>;
    PIO1_IRQ_0 => PioInterruptHandler<PIO1>;
    I2C1_IRQ => embassy_rp::i2c::InterruptHandler<I2C1>;
    DMA_IRQ_0 => dma::InterruptHandler<DMA_CH0>, dma::InterruptHandler<DMA_CH2>;
    TRNG_IRQ => embassy_rp::trng::InterruptHandler<TRNG>;
});

#[embassy_executor::task]
async fn cyw43_task(
    runner: cyw43::Runner<'static, cyw43::SpiBus<Output<'static>, PioSpi<'static, PIO0, 0>>>,
) -> ! {
    runner.run().await
}

#[embassy_executor::task]
async fn net_task(mut runner: embassy_net::Runner<'static, cyw43::NetDriver<'static>>) -> ! {
    runner.run().await
}

#[inline(never)]
fn init_cyw43_state() -> &'static mut cyw43::State {
    static CYW43_STATE: StaticCell<cyw43::State> = StaticCell::new();
    CYW43_STATE.init(cyw43::State::new())
}

/// Sockets: DNS, DHCP, one per server and one more for the terminal of a `ws://` server; for
/// Tailscale also a UDP socket, its server and two relays.
#[inline(never)]
fn init_net_resources() -> &'static mut StackResources<16> {
    static NET_RES: StaticCell<StackResources<16>> = StaticCell::new();
    NET_RES.init(StackResources::new())
}

#[inline(never)]
fn init_server_pool() -> &'static ServerPool {
    static SERVER_POOL: StaticCell<ServerPool> = StaticCell::new();
    SERVER_POOL.init_with(ServerPool::new)
}

#[inline(never)]
fn init_tailscale(far: &'static dyn FarMemory) -> &'static Tailscale {
    static TAILSCALE: StaticCell<Tailscale> = StaticCell::new();
    TAILSCALE.init_with(|| Tailscale::new(far))
}

#[inline(never)]
fn init_config(sd: Option<SharedCard>) -> &'static mut PicoConfig {
    static CONFIG: StaticCell<PicoConfig> = StaticCell::new();
    CONFIG.init_with(|| sd.map_or_default(|sd| sd.borrow_mut().load_config()))
}

/// Constructs `PicoTermApp` in-place inside a static slot so its ~7.2 KiB struct never sits on `main`'s
/// async stack frame during terminal snapshot decoding.
#[inline(never)]
fn init_ime_and_app(
    sd: Option<SharedCard>,
    psram: SharedPsram,
    words: &'static dyn WordMemory,
    cfg: &PicoConfig,
) -> &'static mut PicoTermApp<FirmwareDictSource> {
    static APP: StaticCell<PicoTermApp<FirmwareDictSource>> = StaticCell::new();

    let userdb = sd.map_or_else(
        || UserDb::new(words, USERDB_ENTRIES),
        |sd| sd.borrow_mut().load_userdb(words),
    );

    // A cache in the PSRAM, of 2528 pages with 1 KiB each. It reads the SD card about once in 25 keys, and
    // once in five for words that did not come before. With half the memory it would be up to twice as often.
    let dictionaries = PsramCachedDict::new(SdDictSource(sd), psram, DICTIONARY_PSRAM_AREA.start);

    let app = APP.init_with(|| PicoTermApp::new(Ime::new(dictionaries, userdb)));
    app.apply_config(cfg);
    app
}

/// Runs the app above all tasks, and does what it asks of the Wi-Fi chip meanwhile.
#[expect(unsafe_code, reason = "the app runs in an interrupt")]
async fn in_front(app: Pin<&mut dyn Future<Output = ()>>, chip: &mut Chip) {
    // SAFETY: what the app shares with tasks is in `shared`, atomic, or behind a critical section. `serve`
    // never ends, and `main` is never dropped.
    let run = unsafe { front::run(app) };
    select3(run, chip.serve(), front::take_turns()).await;
}

#[embassy_executor::main(executor = "embassy_rp::executor::Executor", entry = "cortex_m_rt::entry")]
async fn main(spawner: Spawner) {
    flash::speed_up();
    let p = embassy_rp::init(embassy_rp::config::Config::default());
    usb_ram::start();

    // 1. Initialize 320x320 SPI1 LCD, and start Core 1, which draws the terminal on it
    let mut display =
        PicoCalcDisplay::new(p.SPI1, p.DMA_CH1, p.PIN_10, p.PIN_11, p.PIN_13, p.PIN_14, p.PIN_15);
    display.init().await;
    core1::start(p.CORE1);

    draw_boot_splash(&mut display);

    // 2. Initialize STM32 I2C1 keyboard & backlight + PWM speaker task
    //    (defer spawning `kbd_task` until after CYW43 init so I2C never delays Wi-Fi boot)
    let i2c = I2c::new_async(p.I2C1, p.PIN_7, p.PIN_6, Irqs, PicoCalcKeyboard::i2c_config());
    let mut kbd = PicoCalcKeyboard::new(i2c);
    // Before the card is read, which may be why it crashed.
    show_crash(&mut display, &mut kbd).await;

    // 2b. Mount optional SPI0 SD card (GP16-GP19) + load runtime config, so that the display is as bright
    //     as the user wants from the first picture on
    let mut slot = CardSlot::new(p.SPI0, p.PIN_16, p.PIN_17, p.PIN_18, p.PIN_19);
    if !slot.answers().await {
        // Nobody should look at a dark screen while this goes on trying.
        kbd.light_up().await;
        display.turn_on();
    }
    let sd_storage = SdCardStorage::try_mount(slot).map(|sd| {
        static CARD: StaticCell<Shared<SdCardStorage>> = StaticCell::new();
        &*CARD.init(Shared::new(sd))
    });
    let cfg = init_config(sd_storage);
    keyboard::set_lights(cfg.screen_light, cfg.key_light);
    keyboard::set_standby_after(cfg.standby_after);
    kbd.light_up().await;
    display.turn_on();
    spawner.spawn(audio::audio_task(p.PWM_SLICE5, p.PIN_26, p.PIN_27).unwrap());

    // 3. Initialize PicoCalc 8 MB PIO1 PSRAM (APS6404L)
    let pio1 = Pio::new(p.PIO1, Irqs);
    let psram = {
        static PSRAM: StaticCell<Shared<PioPsram>> = StaticCell::new();
        let sio = (p.PIN_2, p.PIN_3, p.PIN_4, p.PIN_5);
        let psram = PioPsram::init(pio1, p.DMA_CH3, p.PIN_21, p.PIN_20, sio);
        SharedPsram(PSRAM.init(Shared::new(psram)))
    };

    // 3b. Load the IME
    let shared_psram: &'static SharedPsram = {
        static SHARED: StaticCell<SharedPsram> = StaticCell::new();
        SHARED.init(psram)
    };
    let app = init_ime_and_app(sd_storage, psram, shared_psram, cfg);
    // In the language, the colors and the font of the user from here on.
    app.draw_splash(&mut display, text::STARTING_WIFI.get(), now_ms());
    app.draw_status_bar(&mut display, "", "");

    // 4. Initialize CYW43439 Wi-Fi on PIO0
    let stage = SharedStage::new(psram);
    let clm = aligned_bytes!("../vendor/cyw43-firmware/43439A0_clm.bin");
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

    // In a block, as `main` would keep the memory of it otherwise.
    let (net_device, mut control, runner) = {
        let mut fw = WifiFirmware::new(stage);
        let chip = cyw43::new(init_cyw43_state(), pwr, spi, &mut fw, nvram);
        while_waving(pin!(chip), app.renderer(), &mut display).await
    };
    spawner.spawn(cyw43_task(runner).unwrap());

    let set_up = async {
        control.init(clm).await;
        control.set_power_management(cyw43::PowerManagementMode::Performance).await;
        // Let CYW43439 radio & background runner settle after `up()` + `SetPm` so the
        // very first cold-boot `control.join()` succeeds on attempt 1/2 instead of failing.
        Timer::after(Duration::from_millis(500)).await;
    };
    // Before anything needs a key. In the room, as `main` is in the static memory.
    {
        let mut room = room::alone().await;
        let (seed, _) = room.place(|| random::seed(p.TRNG));
        while_waving(pin!(join(seed, set_up)), app.renderer(), &mut display).await;
    }

    let seed = Instant::now().as_ticks() ^ 0x51A7_9023_u64;
    let (stack, net_runner) = embassy_net::new(
        net_device,
        NetConfig::dhcpv4(embassy_net::DhcpConfig::default()),
        init_net_resources(),
        seed,
    );
    spawner.spawn(net_task(net_runner).unwrap());

    // Spawn the persistent multi-server worker tasks once.
    let pool: &'static ServerPool = init_server_pool();
    let far: &'static dyn FarMemory = shared_psram;
    let tailscale = init_tailscale(far);
    tailscale.configure(cfg);
    spawner.spawn(tailscale_task(tailscale, stack, sd_storage, stage).unwrap());
    let dialer = Dialer { stack, tailscale, stage, far };
    for slot_idx in 0..MAX_CONCURRENT_SERVERS {
        spawner.spawn(server_worker_task(pool, slot_idx, psram, dialer).unwrap());
    }
    front::start().spawn(keyboard::kbd_task(kbd).unwrap());

    let radio: &'static Radio = {
        static RADIO: StaticCell<Radio> = StaticCell::new();
        RADIO.init_with(Radio::new)
    };
    let mut chip = Chip::new(control, stack, radio);

    let mut hw = HwCtx {
        display,
        psram,
        flash: Flash::new_blocking(p.FLASH),
        sd: sd_storage,
        radio,
        cfg,
        joined_ssid: Typed::new(),
        tailscale,
        last_activity: Instant::now(),
        standby: false,
        download: None,
    };

    // Each round is one network: joining it, then the app with all its servers.
    loop {
        if !hw.cfg.has_wifi() {
            let message = text::CHOOSE_THE_NETWORK.get();
            in_front(pin!(run_wifi_page(app, &mut hw, pool, message, false)), &mut chip).await;
            continue;
        }
        if hw.joined_ssid != hw.cfg.wifi_ssid || !stack.is_config_up() {
            pool.disconnect_all();
            if let Err((problem, retry)) = hw.join_wifi(&mut chip, app).await {
                in_front(pin!(run_wifi_page(app, &mut hw, pool, &problem, retry)), &mut chip).await;
                continue;
            }
        }

        // The one used last comes first.
        let first = hw.cfg.active_profile().map(RexServerProfile::server_id);
        let valid = hw.cfg.servers.iter().filter(|p| p.is_valid()).map(RexServerProfile::server_id);
        let others = valid.filter(|id| Some(*id) != first);
        let mut to_connect = ToConnect::new();
        for id in first.into_iter().chain(others).take(MAX_CONCURRENT_SERVERS) {
            let _ = to_connect.push_back(id);
        }

        // The app would stand still for that. It does not take long again.
        pool.load_ssh_key(&hw);
        // Not in a variable, as it would be in the static memory twice then.
        in_front(pin!(run_app(app, &mut hw, pool, to_connect)), &mut chip).await;
        pool.disconnect_all();
        Timer::after(Duration::from_millis(100)).await;
        if let Some(what) = hw.download.take() {
            // The servers take a moment to give their memory back.
            Timer::after(Duration::from_secs(1)).await;
            tailscale.stop();
            {
                let mut room = room::alone().await;
                let (mut buffers, mut room) = room.place(update::Buffers::new);
                let (mut run, _) = room
                    .place(|| run_download(what, app, &mut hw, &mut chip, dialer, &mut buffers));
                // Otherwise the compiler makes it a part of the frame that `main` always has.
                let run: Pin<&mut dyn Future<Output = ()>> = run.as_mut();
                run.await;
            }
            tailscale.configure(hw.cfg);
        }
    }
}
