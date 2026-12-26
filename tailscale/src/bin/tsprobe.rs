//! Logs in with a key, loads the same bytes three times from a peer, once after a pause, and
//! reports the time and memory it took. For test/run.sh, in the emulator only.
#![no_std]
#![no_main]
extern crate alloc;
use core::fmt::Write as _;
use cyw43::{JoinOptions, aligned_bytes};
use cyw43_pio::{PioSpi, RM2_CLOCK_DIVIDER};
use embassy_executor::Spawner;
use embassy_net::{Stack, StackResources};
use embassy_rp::{
    bind_interrupts,
    block::ImageDef,
    dma,
    gpio::{Level, Output},
    peripherals::{DMA_CH0, PIO0},
    pio::{InterruptHandler, Pio},
    uart,
};
use static_cell::StaticCell;
#[unsafe(link_section = ".start_block")]
#[used]
pub static IMAGE_DEF: ImageDef = ImageDef::secure_exe();
bind_interrupts!(struct Irqs { PIO0_IRQ_0 => InterruptHandler<PIO0>; DMA_IRQ_0 => dma::InterruptHandler<DMA_CH0>; });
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
#[panic_handler]
fn panic(i: &core::panic::PanicInfo) -> ! {
    let _ = writeln!(Out, "PANIC {i}");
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
    let p = embassy_rp::init(Default::default());
    unsafe {
        UART = Some(uart::Uart::new_blocking(
            p.UART0,
            p.PIN_0,
            p.PIN_1,
            uart::Config::default(),
        ));
    }
    heap_init();
    log!("boot");
    paint();
    let fw = aligned_bytes!(concat!(env!("CYW43_FIRMWARE"), "/43439A0.bin"));
    let clm = aligned_bytes!(concat!(env!("CYW43_FIRMWARE"), "/43439A0_clm.bin"));
    let nv = aligned_bytes!(concat!(env!("OUT_DIR"), "/nvram_rp2040.bin"));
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
    static ST: StaticCell<cyw43::State> = StaticCell::new();
    static RES: StaticCell<StackResources<8>> = StaticCell::new();
    let (d, mut c, r) = cyw43::new(
        ST.init_with(cyw43::State::new),
        Output::new(p.PIN_23, Level::Low),
        spi,
        fw,
        nv,
    )
    .await;
    sp.spawn(radio(r).unwrap());
    c.init(clm).await;
    let (stack, runner): (Stack<'static>, _) = embassy_net::new(
        d,
        embassy_net::Config::dhcpv4(Default::default()),
        RES.init(StackResources::new()),
        77,
    );
    sp.spawn(net(runner).unwrap());
    while c
        .join("PicoCalc-Sim", JoinOptions::new(b"picocalc"))
        .await
        .is_err()
    {}
    stack.wait_config_up().await;
    log!("wifi up stack: wifi {}", deep());
    paint();
    sp.spawn(client(stack).unwrap());
    core::future::pending::<()>().await
}

use alloc::boxed::Box;
use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_rp::clocks::RoscRng;
use embedded_io_async::Read;
use tailfeather_reactor::{
    embassy::EmbassyNetwork,
    runtime::{self, Config, ControlBuffers, LinkBuffers, Runtime, State},
    tcp::{NetStack, Storage},
    tcp_async::Tcp,
};
/// Fill the unused stack with a pattern.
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
pub struct Rng;
impl rand_core::RngCore for Rng {
    fn next_u32(&mut self) -> u32 {
        RoscRng.next_u32()
    }
    fn next_u64(&mut self) -> u64 {
        RoscRng.next_u64()
    }
    fn fill_bytes(&mut self, b: &mut [u8]) {
        RoscRng.fill_bytes(b)
    }
    fn try_fill_bytes(&mut self, b: &mut [u8]) -> Result<(), rand_core::Error> {
        RoscRng.fill_bytes(b);
        Ok(())
    }
}
impl rand_core::CryptoRng for Rng {}
pub struct Wall;
impl embedded_tls::TlsClock for Wall {
    fn now() -> Option<u64> {
        Some(EPOCH + embassy_time::Instant::now().as_secs())
    }
}
const EPOCH: u64 = parse(env!("BUILD_EPOCH"));
const fn parse(s: &str) -> u64 {
    let b = s.as_bytes();
    let (mut i, mut v) = (0, 0);
    while i < b.len() {
        v = v * 10 + (b[i] - b'0') as u64;
        i += 1
    }
    v
}
struct Mem;
impl State for Mem {
    fn load(&self, _: &mut [u8]) -> Result<Option<usize>, &'static str> {
        Ok(None)
    }
    fn save(&self, _: &[u8]) -> Result<(), &'static str> {
        Ok(())
    }
    fn load_timestamp(&self, _: &mut [u8; 12]) -> Result<bool, &'static str> {
        Ok(false)
    }
    fn save_timestamp(&self, _: &[u8; 12]) -> Result<(), &'static str> {
        Ok(())
    }
}
const PEERS: usize = 8;
const D: usize = tailfeather::tunnel::MAX_DATAGRAM_LEN;
static TCP: StaticCell<Storage<'static, 2, 4096>> = StaticCell::new();
static NODE: StaticCell<tailfeather::Node<PEERS>> = StaticCell::new();
static BUFFERS: StaticCell<LinkBuffers> = StaticCell::new();
type Q = heapless::Deque<tailfeather_reactor::tcp::Packet, 4>;
type Net = EmbassyNetwork<'static, fn() -> Rng, Wall>;
static NET: StaticCell<Net> = StaticCell::new();
static RT: StaticCell<Runtime<'static, Net, Mem, PEERS, 4>> = StaticCell::new();
static TCPS: StaticCell<Tcp<'static, 2, 4, Q>> = StaticCell::new();
static URX: StaticCell<[u8; 2 * D]> = StaticCell::new();
static UTX: StaticCell<[u8; 2 * D]> = StaticCell::new();
static URM: StaticCell<[PacketMetadata; 4]> = StaticCell::new();
static UTM: StaticCell<[PacketMetadata; 2]> = StaticCell::new();
type Made = (
    &'static Runtime<'static, Net, Mem, PEERS, 4>,
    &'static Tcp<'static, 2, 4, Q>,
);
#[inline(never)]
fn make(stack: Stack<'static>) -> Made {
    let mut udp = UdpSocket::new(
        stack,
        URM.init([PacketMetadata::EMPTY; 4]),
        URX.init([0; 2 * D]),
        UTM.init([PacketMetadata::EMPTY; 2]),
        UTX.init([0; 2 * D]),
    );
    udp.bind(41641).unwrap();
    let network: &'static Net = NET.init(EmbassyNetwork::new(stack, udp, (|| Rng) as fn() -> Rng));
    let config = Config {
        control_url: env!("CONTROL"),
        hostname: "probe",
        auth_key: env!("AUTHKEY"),
        control_ca_der: include_bytes!(env!("CA_DER")),
        relay_only: option_env!("RELAY").is_some(),
        ephemeral: false,
        os: "embedded",
        peer_api_port: None,
        peer_api_ipv6: false,
    };
    let node = node(&config, network);
    (rt(config, node, network), tcp())
}
#[inline(never)]
fn node(config: &Config<'static>, network: &'static Net) -> &'static mut tailfeather::Node<PEERS> {
    NODE.init_with(|| runtime::restore(config, network, &Mem).unwrap())
}
#[inline(never)]
fn rt(
    config: Config<'static>,
    node: &'static mut tailfeather::Node<PEERS>,
    network: &'static Net,
) -> &'static Runtime<'static, Net, Mem, PEERS, 4> {
    RT.init_with(|| Runtime::new(config, node, network, &Mem).unwrap())
}
#[inline(never)]
fn tcp() -> &'static Tcp<'static, 2, 4, Q> {
    TCPS.init_with(|| Tcp::new(NetStack::with_storage(1, TCP.init_with(Storage::new))))
}

/// Heap that knows its peak.
struct H(embedded_alloc::LlffHeap);
static USED: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for H {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { self.0.alloc(l) };
        if !p.is_null() {
            let u = USED.load(Relaxed) + l.size();
            USED.store(u, Relaxed);
            PEAK.fetch_max(u, Relaxed);
            if l.size() > 8000 {
                crate::log!("  alloc {}", l.size())
            }
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        USED.store(USED.load(Relaxed) - l.size(), Relaxed);
        unsafe { self.0.dealloc(p, l) }
    }
}
#[global_allocator]
static HEAP: H = H(embedded_alloc::LlffHeap::empty());
const HEAP_SIZE: usize = 160 * 1024;
static mut MEM: [u8; HEAP_SIZE] = [0; HEAP_SIZE];
pub fn heap_init() {
    unsafe {
        HEAP.0
            .init(core::ptr::addr_of_mut!(MEM) as usize, HEAP_SIZE)
    }
}
#[inline(never)]
fn sync(
    rt: &'static R,
    b: &'static mut ControlBuffers<PEERS>,
) -> core::pin::Pin<Box<dyn Future<Output = Result<(), &'static str>>>> {
    Box::pin(rt.sync(b))
}
type R = Runtime<'static, Net, Mem, PEERS, 4>;
type T = Tcp<'static, 2, 4, Q>;
async fn once(rt: &'static R) {
    PEAK.store(USED.load(Relaxed), Relaxed);
    paint();
    let t = embassy_time::Instant::now();
    let b = Box::into_raw(Box::new(ControlBuffers::<PEERS>::new()));
    let r = match embassy_futures::select::select(sync(rt, unsafe { &mut *b }), async {
        loop {
            embassy_time::Timer::after_millis(200).await;
            let e = rt.control_error.replace("");
            if !e.is_empty() {
                crate::log!("  control: {e}")
            }
        }
    })
    .await
    {
        embassy_futures::select::Either::First(r) => r,
        _ => unreachable!(),
    };
    drop(unsafe { Box::from_raw(b) });
    crate::log!(
        "SYNC {:?} ms {} heap peak {} left {} stack: {}",
        r,
        t.elapsed().as_millis(),
        PEAK.load(Relaxed),
        USED.load(Relaxed),
        deep()
    );
    paint();
}
async fn get(rt: &'static R, tcp: &'static T, port: u16) -> bool {
    let peer: core::net::Ipv4Addr = env!("PEER").parse().unwrap();
    let remote: u16 = parse(env!("PORT")) as u16;
    for i in 0..4u16 {
        let t = embassy_time::Instant::now();
        match embassy_time::with_timeout(
            embassy_time::Duration::from_secs(12),
            rt.connect(tcp, peer, remote, port + i),
        )
        .await
        {
            Ok(Ok(s)) => {
                let c = t.elapsed().as_millis();
                let t = embassy_time::Instant::now();
                let mut b = [0u8; 1024];
                let mut n = 0usize;
                loop {
                    match (&s).read(&mut b).await {
                        Ok(0) => break,
                        Ok(k) => n += k,
                        Err(_) => {
                            crate::log!("read error");
                            break;
                        }
                    }
                }
                crate::log!(
                    "GET connect ms {} bytes {} ms {} stack: {}",
                    c,
                    n,
                    t.elapsed().as_millis(),
                    deep()
                );
                paint();
                return true;
            }
            Ok(Err(e)) => {
                crate::log!("connect: {e}");
                embassy_time::Timer::after_secs(1).await
            }
            Err(_) => crate::log!("connect timeout"),
        }
    }
    false
}
#[embassy_executor::task]
pub async fn client(stack: Stack<'static>) {
    let (rt, tcp) = make(stack);
    let buffers = BUFFERS.init_with(LinkBuffers::new);
    crate::log!("stack: init {}", deep());
    paint();
    let r = embassy_futures::select::select(rt.run(tcp, buffers), async {
        if option_env!("DROP").is_some() {
            for ms in [300, 900, 2000, 4500] {
                let b = Box::into_raw(Box::new(ControlBuffers::<PEERS>::new()));
                let r = embassy_time::with_timeout(
                    embassy_time::Duration::from_millis(ms),
                    sync(rt, unsafe { &mut *b }),
                )
                .await;
                drop(unsafe { Box::from_raw(b) });
                crate::log!(
                    "DROPPED after {ms}: done {} left {} control {:?}",
                    r.is_ok(),
                    USED.load(Relaxed),
                    rt.control_error.replace("")
                );
            }
        }
        once(rt).await;
        crate::log!("address {:?}", rt.status().address);
        get(rt, tcp, 50000).await;
        embassy_time::Timer::after_secs(option_env!("IDLE").map_or(12, parse)).await;
        crate::log!("IDLE left {}", USED.load(Relaxed));
        get(rt, tcp, 50010).await;
        once(rt).await;
        get(rt, tcp, 50020).await;
        crate::log!("FINISHED");
        core::future::pending::<()>().await
    })
    .await;
    if let embassy_futures::select::Either::First(e) = r {
        crate::log!("runtime ended {:?}", e.err());
    }
}
