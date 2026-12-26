//! Logs a PicoCalc in to Tailscale with a QR code, and tries a connection.
#![no_std]
#![no_main]
extern crate alloc;
#[path = "../../firmware/src/display.rs"]
#[allow(dead_code)]
mod display;
#[path = "../../firmware/src/keyboard.rs"]
#[allow(dead_code)]
mod keyboard;
#[path = "../../firmware/src/sdcard.rs"]
#[allow(dead_code)]
mod sdcard;
mod sys;
mod ts;
mod ui;
use alloc::{format, rc::Rc};
use core::{
    alloc::{GlobalAlloc, Layout},
    cell::RefCell,
    fmt::Write as _,
    mem::MaybeUninit,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};
use cyw43::{JoinOptions, aligned_bytes};
use cyw43_pio::{PioSpi, RM2_CLOCK_DIVIDER};
use display::{PicoCalcDisplay, PicoCalcDisplayHw};
use embassy_executor::Spawner;
use embassy_net::{Stack, StackResources};
use embassy_rp::{
    bind_interrupts,
    block::ImageDef,
    dma,
    gpio::{Level, Output},
    i2c::I2c,
    peripherals::{DMA_CH0, I2C1, PIO0, TRNG},
    pio::{InterruptHandler, Pio},
    trng::Trng,
    uart,
};
use embassy_time::{Duration, Timer, with_timeout};
use static_cell::StaticCell;

#[unsafe(link_section = ".start_block")]
#[used]
pub static IMAGE_DEF: ImageDef = ImageDef::secure_exe();
bind_interrupts!(struct Irqs { PIO0_IRQ_0 => InterruptHandler<PIO0>; I2C1_IRQ => embassy_rp::i2c::InterruptHandler<I2C1>; DMA_IRQ_0 => dma::InterruptHandler<DMA_CH0>; TRNG_IRQ => embassy_rp::trng::InterruptHandler<TRNG>; });

static mut UART: Option<uart::Uart<'static, uart::Blocking>> = None;
pub struct Out;
impl core::fmt::Write for Out {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        unsafe {
            if let Some(u) = (*core::ptr::addr_of_mut!(UART)).as_mut() {
                let _ = u.blocking_write(s.as_bytes());
            }
        }
        Ok(())
    }
}
#[macro_export]
macro_rules! log { ($($a:tt)*) => {{ use core::fmt::Write as _; let _ = write!($crate::Out, "[{}] ", embassy_time::Instant::now().as_millis()); let _ = writeln!($crate::Out, $($a)*); }} }

/// Counts what is in use.
struct Counted(embedded_alloc::LlffHeap);
static USED: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { self.0.alloc(l) };
        if !p.is_null() {
            let used = USED.fetch_add(l.size(), Relaxed) + l.size();
            PEAK.fetch_max(used, Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        USED.fetch_sub(l.size(), Relaxed);
        unsafe { self.0.dealloc(p, l) }
    }
}
#[global_allocator]
static HEAP: Counted = Counted(embedded_alloc::LlffHeap::empty());
const HEAP_SIZE: usize = 200 * 1024;
static mut HEAP_MEM: [MaybeUninit<u8>; HEAP_SIZE] = [MaybeUninit::uninit(); HEAP_SIZE];
pub fn used() -> usize {
    USED.load(Relaxed)
}
pub fn peak() -> usize {
    PEAK.swap(used(), Relaxed)
}

/// Fills the unused stack with a pattern.
#[inline(never)]
pub fn paint() {
    let sp = cortex_m::register::msp::read() as usize - 512;
    let mut a = 0x2000_0000usize;
    while a < sp {
        unsafe { (a as *mut u32).write_volatile(0xA5A5_A5A5) }
        a += 4
    }
}
/// Deepest stack use since the last `paint`.
#[inline(never)]
pub fn deep() -> usize {
    let mut a = 0x2000_0000usize;
    while unsafe { (a as *const u32).read_volatile() } == 0xA5A5_A5A5 {
        a += 4
    }
    unsafe extern "C" {
        static _stack_start: u32;
    }
    core::ptr::addr_of!(_stack_start) as usize - a
}

static SCREEN: critical_section::Mutex<core::cell::Cell<Option<usize>>> =
    critical_section::Mutex::new(core::cell::Cell::new(None));
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let _ = writeln!(Out, "PANIC {info}");
    if let Some(display) = critical_section::with(|cs| SCREEN.borrow(cs).take()) {
        // Nothing runs any more, so nobody else uses the display.
        let display = unsafe { &mut *(*(display as *const RefCell<PicoCalcDisplay>)).as_ptr() };
        let mut text = heapless::String::<256>::new();
        let _ = write!(text, "{info}");
        ui::Canvas::new().draw(display, |c| {
            c.header("Crashed", "");
            c.wrapped(6, 40, 1, ui::BAD, &text);
        });
    }
    loop {
        cortex_m::asm::wfe()
    }
}

type Dev = cyw43::NetDriver<'static>;
#[embassy_executor::task]
async fn net(mut r: embassy_net::Runner<'static, Dev>) -> ! {
    r.run().await
}
#[embassy_executor::task]
async fn radio(
    r: cyw43::Runner<'static, cyw43::SpiBus<Output<'static>, PioSpi<'static, PIO0, 0>>>,
) -> ! {
    r.run().await
}

#[embassy_executor::main(
    executor = "embassy_rp::executor::Executor",
    entry = "cortex_m_rt::entry"
)]
async fn main(sp: Spawner) {
    unsafe {
        HEAP.0
            .init(core::ptr::addr_of_mut!(HEAP_MEM) as usize, HEAP_SIZE)
    }
    let p = embassy_rp::init(Default::default());
    unsafe {
        UART = Some(uart::Uart::new_blocking(
            p.UART0,
            p.PIN_0,
            p.PIN_1,
            uart::Config::default(),
        ));
    }
    log!("boot");
    let mut hw = PicoCalcDisplayHw::new(p.SPI1, p.PIN_10, p.PIN_11, p.PIN_13, p.PIN_14, p.PIN_15);
    hw.init().await;
    static DISPLAY: StaticCell<RefCell<PicoCalcDisplay>> = StaticCell::new();
    let display = &*DISPLAY.init(RefCell::new(PicoCalcDisplay::spawn_on_core1(p.CORE1, hw)));
    critical_section::with(|cs| SCREEN.borrow(cs).set(Some(display as *const _ as usize)));
    let canvas = RefCell::new(ui::Canvas::new());
    ts::show_message(display, &canvas, "Tailscale", "Starting...", "", ui::FG).await;

    let mut kbd = keyboard::PicoCalcKeyboard::new(I2c::new_async(
        p.I2C1,
        p.PIN_7,
        p.PIN_6,
        Irqs,
        keyboard::PicoCalcKeyboard::i2c_config(),
    ));
    kbd.set_lcd_backlight(180).await;
    let mut entropy = [0; 64];
    let trng = with_timeout(
        Duration::from_millis(500),
        Trng::new(p.TRNG, Irqs, Default::default()).fill_bytes(&mut entropy),
    )
    .await;
    log!("trng {}", trng.is_ok());
    sys::seed(&entropy);
    let card =
        sdcard::SdCardStorage::try_mount(p.SPI0, p.PIN_16, p.PIN_17, p.PIN_18, p.PIN_19, p.PIN_22)
            .map(|card| Rc::new(RefCell::new(card)));
    let settings = card
        .as_ref()
        .map(|card| card.borrow_mut().load_config())
        .unwrap_or_default();

    let fw = aligned_bytes!(concat!(env!("CYW43_FIRMWARE"), "/43439A0.bin"));
    let clm = aligned_bytes!(concat!(env!("CYW43_FIRMWARE"), "/43439A0_clm.bin"));
    let nvram = aligned_bytes!(concat!(env!("OUT_DIR"), "/nvram_rp2040.bin"));
    let mut pio = Pio::new(p.PIO0, Irqs);
    let spi = PioSpi::new(
        &mut pio.common,
        pio.sm0,
        RM2_CLOCK_DIVIDER,
        pio.irq0,
        Output::new(p.PIN_25, Level::High),
        p.PIN_24,
        p.PIN_29,
        dma::Channel::new(p.DMA_CH0, Irqs),
    );
    static STATE: StaticCell<cyw43::State> = StaticCell::new();
    static RESOURCES: StaticCell<StackResources<8>> = StaticCell::new();
    let (device, mut control, runner) = cyw43::new(
        STATE.init_with(cyw43::State::new),
        Output::new(p.PIN_23, Level::Low),
        spi,
        fw,
        nvram,
    )
    .await;
    sp.spawn(radio(runner).unwrap());
    control.init(clm).await;
    control
        .set_power_management(cyw43::PowerManagementMode::Performance)
        .await;
    Timer::after_millis(500).await;
    let seed = rand_core::RngCore::next_u64(&mut sys::Rng);
    let (stack, runner): (Stack<'static>, _) = embassy_net::new(
        device,
        embassy_net::Config::dhcpv4(Default::default()),
        RESOURCES.init_with(StackResources::new),
        seed,
    );
    sp.spawn(net(runner).unwrap());
    sp.spawn(keyboard::kbd_task(kbd).unwrap());

    if !settings.has_wifi() {
        ts::show_message(display, &canvas, "Tailscale", "There are no Wi-Fi settings on the SD card. Set up Wi-Fi in pico-rex first, then start this again.", "", ui::BAD).await;
        core::future::pending::<()>().await
    }
    let mut attempt = 0;
    loop {
        attempt += 1;
        ts::show_message(
            display,
            &canvas,
            "Tailscale",
            &format!(
                "Joining {}... {}",
                settings.wifi_ssid,
                if attempt > 1 {
                    format!("({attempt})")
                } else {
                    Default::default()
                }
            ),
            "",
            ui::FG,
        )
        .await;
        let mut options = if settings.wifi_pass.is_empty() {
            JoinOptions::new_open()
        } else {
            JoinOptions::new(settings.wifi_pass.as_bytes())
        };
        if attempt % 2 == 0 && !settings.wifi_pass.is_empty() {
            options.auth = cyw43::JoinAuth::Wpa2
        }
        match with_timeout(
            Duration::from_secs(12),
            control.join(&settings.wifi_ssid, options),
        )
        .await
        {
            Ok(Ok(()))
                if with_timeout(Duration::from_secs(12), stack.wait_config_up())
                    .await
                    .is_ok() =>
            {
                break;
            }
            _ => {
                let _ = with_timeout(Duration::from_secs(2), control.leave()).await;
                Timer::after_millis(300).await
            }
        }
    }
    log!("wifi up");
    ts::show_message(
        display,
        &canvas,
        "Tailscale",
        "Setting the clock...",
        "",
        ui::FG,
    )
    .await;
    while let Err(error) = sys::set_clock(stack).await {
        ts::show_message(
            display,
            &canvas,
            "Tailscale",
            &format!("Cannot set the clock: {error}"),
            "Enter: try again",
            ui::BAD,
        )
        .await;
        ts::wait_enter().await;
        ts::show_message(
            display,
            &canvas,
            "Tailscale",
            "Setting the clock...",
            "",
            ui::FG,
        )
        .await;
    }
    log!("clock set");
    if card.is_none() {
        ts::show_message(
            display,
            &canvas,
            "Tailscale",
            "No SD card: this login will be forgotten at power off.",
            "Enter: go on",
            ui::BAD,
        )
        .await;
        ts::wait_enter().await;
    }
    if let Some(card) = card.as_ref().filter(|card| sys::is_damaged(card)) {
        ts::show_message(
            display,
            &canvas,
            "Tailscale",
            "The saved login is damaged. You have to log in again, as a new device.",
            "Enter: go on",
            ui::BAD,
        )
        .await;
        ts::wait_enter().await;
        sys::forget(card);
    }
    let error = match ts::make(stack, sys::Identity(card)) {
        Ok((runtime, tcp, buffers, network)) => {
            if option_env!("RELAYS").is_some() {
                ts::relays(network, buffers).await
            }
            ts::run(runtime, tcp, buffers, display, &canvas).await
        }
        Err(error) => error,
    };
    log!("ended {error}");
    ts::show_message(
        display,
        &canvas,
        "Tailscale",
        &format!("Stopped: {error}"),
        "",
        ui::BAD,
    )
    .await;
    core::future::pending::<()>().await
}
