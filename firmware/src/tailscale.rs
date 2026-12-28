//! Tailscale: servers at its addresses (100.64.0.0/10) are reached through WireGuard, directly or
//! over one of Tailscale's relays.
//!
//! All of it is on the heap, about 85 KiB, and only while Tailscale is on. A device whose relay
//! is not ours takes about 25 KiB more. Logging in and reading the list of devices takes 75 KiB more
//! for a few seconds. After that the control server is not needed to reach a device, so the
//! connection to it ends, and this device looks offline to others.

mod web;

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::convert::Infallible;
use core::net::Ipv4Addr;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use critical_section::Mutex;
use embassy_futures::select::{Either, select};
use embassy_net::Stack;
use embassy_net::dns::DnsQueryType;
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_rp::Peri;
use embassy_rp::clocks::RoscRng;
use embassy_rp::peripherals::TRNG;
use embassy_rp::trng::Trng;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use static_cell::StaticCell;
use tailfeather::node::PersistState;
use tailfeather::state::{SLOT_SIZE, SlotStorage, TwoSlot};
use tailfeather::tunnel::crypto::hash;
use tailfeather_reactor::embassy::EmbassyNetwork;
use tailfeather_reactor::exec::{Clock, Reactor};
use tailfeather_reactor::runtime::{self, Config, ControlBuffers, LinkBuffers, Phase, State};
use tailfeather_reactor::tcp::{NetStack, Packet};
use tailfeather_reactor::tcp_async::{self, Tcp};

use pico_term_core::config::PicoConfig;
use pico_term_core::i18n::Text;
use pico_term_core::tailscale::{
    TailscaleDevice, TailscaleRequest, TailscaleState, TailscaleView, is_tailscale_address,
};
use pico_term_core::text;

use crate::core1;
use crate::net::{KEEP_ALIVE, TIMEOUT, try_boxed};
use crate::sdcard::SdCardStorage;

/// Devices that can be reached: those of the saved servers, and some more while there is room.
const PEERS: usize = 8;
/// Actions and packets that wait for their turn.
const QUEUE: usize = 4;
/// One per server, and one more for the terminal of a `ws://` server.
const SOCKETS: usize = 8;
const TCP_RX_BUF: usize = 8 * 1024;
const TCP_TX_BUF: usize = 1024;
const DATAGRAM: usize = tailfeather::tunnel::MAX_DATAGRAM_LEN;

/// In one piece each, so that what else is on the heap is not left without any.
const ROOM_TO_RUN: usize = 48 * 1024;
const ROOM_TO_SYNC: usize = 32 * 1024;

const CONTROL_URL: &str = match option_env!("CONTROL") {
    Some(url) => url,
    None => "https://controlplane.tailscale.com",
};
#[cfg(test_ca)]
const CONTROL_CA: &[u8] = include_bytes!(env!("CA_DER"));
#[cfg(not(test_ca))]
const CONTROL_CA: &[u8] = &[];

type Queue = VecDeque<Packet>;
type TcpStack = Tcp<'static, SOCKETS, QUEUE, Queue>;
pub type TailscaleStream = tcp_async::Stream<'static, 'static, SOCKETS, QUEUE, Queue>;
type Net<'a> = EmbassyNetwork<'a, fn() -> Rng, WallClock>;
type Node = tailfeather::Node<PEERS>;
type Runtime<'a> = runtime::Runtime<'a, Net<'a>, Identity, PEERS, QUEUE>;

/// Shared by the pages, the connections to servers and [`tailscale_task`].
pub struct Tailscale {
    on: Cell<bool>,
    /// See [`web`].
    on_web: Cell<bool>,
    /// Addresses of saved servers.
    wanted: RefCell<Vec<Ipv4Addr>>,
    request: Cell<Option<TailscaleRequest>>,
    /// `on` or `request` changed.
    changed: Signal<NoopRawMutex, ()>,
    view: RefCell<TailscaleView>,
    revision: Cell<u32>,
    /// Addresses that can be reached now.
    peers: RefCell<Vec<Ipv4Addr>>,
    /// How many times the devices were read, or could not be, and when that was.
    syncs: Cell<u32>,
    synced_at: Cell<Instant>,
    tcp: &'static TcpStack,
}

/// Connections, whose buffers are on the heap. It is here also while Tailscale is off.
static TCP: StaticCell<TcpStack> = StaticCell::new();

impl Tailscale {
    /// To be called once.
    pub fn new() -> Self {
        let tcp = Tcp::new(NetStack::with_buffer_sizes(1, TCP_RX_BUF, TCP_TX_BUF));
        Self {
            tcp: TCP.init(tcp),
            on: Cell::new(false),
            on_web: Cell::new(false),
            wanted: RefCell::new(Vec::new()),
            request: Cell::new(None),
            changed: Signal::new(),
            view: RefCell::new(TailscaleView::default()),
            revision: Cell::new(0),
            peers: RefCell::new(Vec::new()),
            syncs: Cell::new(0),
            synced_at: Cell::new(Instant::MIN),
        }
    }

    pub fn configure(&self, cfg: &PicoConfig) {
        *self.wanted.borrow_mut() = cfg
            .servers
            .iter()
            .filter_map(pico_term_core::config::RexServerProfile::tailscale_address)
            .collect();
        self.on_web.set(cfg.web);
        if self.on.replace(cfg.tailscale) != cfg.tailscale {
            self.changed.signal(());
        }
    }

    pub fn request(&self, request: TailscaleRequest) {
        self.request.set(Some(request));
        self.changed.signal(());
    }

    pub fn revision(&self) -> u32 {
        self.revision.get()
    }

    pub fn view(&self) -> TailscaleView {
        self.view.borrow().clone()
    }

    fn change(&self, change: impl FnOnce(&mut TailscaleView)) {
        change(&mut self.view.borrow_mut());
        self.revision.set(self.revision.get().wrapping_add(1));
    }

    fn show(&self, state: TailscaleState) {
        if self.view.borrow().state != state {
            self.change(|view| view.state = state);
        }
    }

    fn note(&self, note: &str) {
        if self.view.borrow().note != note {
            self.change(|view| view.note = note.to_string());
        }
    }

    /// Whether connections to `address` go through Tailscale.
    pub fn reaches(&self, address: Ipv4Addr) -> bool {
        !self.on_web.get() && self.on.get() && is_tailscale_address(address)
    }

    pub async fn connect(
        &'static self,
        address: Ipv4Addr,
        port: u16,
    ) -> Result<TailscaleStream, String> {
        let error = |text: Text| Err(format!("Tailscale: {text}"));
        let reactor = Reactor::with_clock(SystemClock);
        for attempt in 0..2 {
            if attempt == 0 && matches!(self.view.borrow().state, TailscaleState::Failed(_)) {
                self.sync().await?;
            }
            self.until_ready().await?;
            if attempt == 1 || !self.peers.borrow().contains(&address) {
                // It may be new, or have a new key.
                self.sync().await?;
                if !self.peers.borrow().contains(&address) {
                    return error(text::TS_NOT_IN_NETWORK);
                }
            }
            let tcp = self.tcp.connect(
                &reactor,
                address,
                port,
                49152 + (RoscRng.next_u32() % 16384) as u16,
            );
            match with_timeout(Duration::from_secs(15), tcp).await {
                Ok(Ok(stream)) => {
                    stream.set_liveness(KEEP_ALIVE.into(), TIMEOUT.into());
                    return Ok(stream);
                }
                Ok(Err(tcp_async::Error::Unavailable)) => return error(text::NOT_ENOUGH_MEMORY),
                Ok(Err(tcp_async::Error::Reset)) => return error(text::TS_REFUSED),
                Ok(Err(tcp_async::Error::TimedOut)) | Err(_) => {}
            }
            if self.synced_at.get().elapsed() < Duration::from_secs(60) {
                break;
            }
        }
        error(text::TS_NO_ANSWER)
    }

    async fn until_ready(&self) -> Result<(), String> {
        let ready = async {
            loop {
                match &self.view.borrow().state {
                    TailscaleState::Ready(_) => return Ok(()),
                    TailscaleState::Login(_) => return Err(text::TS_LOG_IN_FIRST.into()),
                    TailscaleState::Approval => return Err(text::TS_NOT_APPROVED.into()),
                    TailscaleState::Failed(error) => return Err(error.clone()),
                    TailscaleState::Off | TailscaleState::Starting(_) => {}
                }
                Timer::after_millis(50).await;
            }
        };
        match with_timeout(Duration::from_secs(40), ready).await {
            Ok(result) => result,
            Err(_) => Err(text::TS_NO_CONTROL.into()),
        }
        .map_err(|error| format!("Tailscale: {error}"))
    }

    /// Has the devices read again, and waits for it.
    async fn sync(&self) -> Result<(), String> {
        let before = self.syncs.get();
        self.request(TailscaleRequest::Refresh);
        let done = async {
            while self.syncs.get() == before {
                Timer::after_millis(50).await;
            }
        };
        let _ = with_timeout(Duration::from_secs(30), done).await;
        self.until_ready().await
    }
}

#[embassy_executor::task]
pub async fn tailscale_task(
    this: &'static Tailscale,
    stack: Stack<'static>,
    card: Option<Rc<RefCell<SdCardStorage>>>,
    trng: Peri<'static, TRNG>,
) -> ! {
    // Also for updates, which need no Tailscale.
    seed(trng).await;
    loop {
        if !this.on.get() {
            this.change(|view| *view = TailscaleView::default());
            this.changed.wait().await;
            continue;
        }
        if this.request.take() == Some(TailscaleRequest::NewLogin)
            && let Some(card) = &card
        {
            forget(card);
        }
        let off = async {
            while this.on.get() {
                Timer::after_millis(100).await;
            }
        };
        let no_memory = Either::First(Err(text::TS_NO_MEMORY.into()));
        let result = if this.on_web.get() {
            match try_boxed(|| web::session(this, stack)) {
                Some(session) => select(session, off).await,
                None => no_memory,
            }
        } else {
            match try_boxed(|| session(this, stack, card.as_ref())) {
                Some(session) => select(session, off).await,
                None => no_memory,
            }
        };
        this.peers.borrow_mut().clear();
        if let Either::First(Err(error)) = result {
            this.change(|view| {
                view.state = TailscaleState::Failed(error);
                view.devices.clear();
            });
            this.syncs.set(this.syncs.get().wrapping_add(1));
            this.changed.reset();
            // Until something is asked for, or the network may be better. The page asks the user, though,
            // who said no.
            if this.on_web.get() {
                this.changed.wait().await;
            } else {
                let _ = with_timeout(Duration::from_secs(60), this.changed.wait()).await;
            }
        }
    }
}

/// Whether the heap has a free piece of this size.
fn has_room(bytes: usize) -> bool {
    core::hint::black_box(Vec::<u8>::new()).try_reserve_exact(core::hint::black_box(bytes)).is_ok()
}

/// Runs Tailscale until something breaks, a new login is asked for, or this is dropped.
async fn session(
    this: &'static Tailscale,
    stack: Stack<'static>,
    card: Option<&Rc<RefCell<SdCardStorage>>>,
) -> Result<(), String> {
    let starting = |doing: Text| this.show(TailscaleState::Starting(doing.into()));
    starting(text::TS_WAITING_FOR_WIFI);
    stack.wait_config_up().await;
    if <WallClock as embedded_tls::TlsClock>::now().is_none() {
        starting(text::TS_SETTING_CLOCK);
        set_clock(stack).await?;
    }
    starting(text::TS_CONNECTING);
    if !has_room(ROOM_TO_RUN) {
        return Err(text::TS_NO_MEMORY.into());
    }
    let mut udp_buffers = UdpBuffers::new();
    let network = udp_buffers.open(stack)?;
    let identity = Identity(card.cloned());
    let config = config();
    let mut node: Box<Node> =
        runtime::restore(&config, &network, &identity).map_err(|error| match error {
            DAMAGED => text::TS_LOGIN_DAMAGED.into(),
            error => text::ts_failed(error),
        })?;
    let runtime = try_boxed(|| Runtime::new(config, &mut node, &network, &identity));
    let runtime = runtime.ok_or(text::TS_NO_MEMORY.get())?;
    let runtime = runtime.as_ref().get_ref().as_ref().map_err(|error| text::ts_failed(error))?;
    let mut buffers = try_boxed(LinkBuffers::new).ok_or(text::TS_NO_MEMORY.get())?;
    let run = try_boxed(|| runtime.run(this.tcp, &mut buffers)).ok_or(text::TS_NO_MEMORY.get())?;
    match select(run, follow(this, stack, runtime, card.is_some())).await {
        Either::First(Err(error)) => Err(text::ts_failed(error)),
        Either::First(Ok(())) => Err(text::TS_STOPPED.into()),
        Either::Second(result) => result,
    }
}

/// Logs in, and reads the devices whenever they are asked for.
async fn follow(
    this: &Tailscale,
    stack: Stack<'static>,
    runtime: &Runtime<'_>,
    has_card: bool,
) -> Result<(), String> {
    loop {
        runtime.set_wanted(&this.wanted.borrow());
        let result = if has_room(ROOM_TO_SYNC) {
            select(sync(runtime), show_progress(this, runtime)).await
        } else {
            Either::First(Err(text::TS_NO_MEMORY.get()))
        };
        let Either::First(result) = result;
        let own = runtime.status().address;
        if let Err(error) = result {
            let refusal = runtime.refusal.borrow();
            let error = if refusal.is_empty() { error } else { refusal.as_str() };
            if own.is_none() || !refusal.is_empty() {
                // What the library says is in English.
                let is_ours = error == text::TS_NO_MEMORY.get();
                return Err(if is_ours { error.to_string() } else { text::ts_failed(error) });
            }
            this.note(&text::ts_cannot_refresh(error));
        } else {
            let mut devices: Vec<_> = runtime.directory.take();
            devices.retain(|device| Some(device.address) != own);
            devices.sort_by(|a, b| (!a.online, &a.name).cmp(&(!b.online, &b.name)));
            *this.peers.borrow_mut() = runtime.peer_addresses().iter().copied().collect();
            this.change(|view| {
                view.devices = devices
                    .iter()
                    .map(|device| TailscaleDevice {
                        name: device.name.to_string(),
                        address: device.address,
                        online: device.online,
                    })
                    .collect();
                view.note = if has_card { String::new() } else { text::TS_NO_CARD.into() };
            });
        }
        if let Some(own) = own {
            this.show(TailscaleState::Ready(own.to_string()));
        }
        this.synced_at.set(Instant::now());
        this.syncs.set(this.syncs.get().wrapping_add(1));

        loop {
            match this.request.take() {
                Some(TailscaleRequest::NewLogin) => {
                    this.request.set(Some(TailscaleRequest::NewLogin));
                    return Ok(());
                }
                Some(TailscaleRequest::Refresh) => break,
                None => {}
            }
            let address = stack.config_v4().map(|config| config.address);
            let moved = async {
                while stack.config_v4().is_none_or(|config| Some(config.address) == address) {
                    Timer::after_secs(2).await;
                }
            };
            // Others have to know the new address to reach this device directly.
            if let Either::Second(()) = select(this.changed.wait(), moved).await {
                break;
            }
        }
    }
}

async fn show_progress(this: &Tailscale, runtime: &Runtime<'_>) -> Infallible {
    let known = runtime.status().address.is_some();
    loop {
        let url = runtime.login_url.borrow().to_string();
        match runtime.phase.get() {
            Phase::Login if !url.is_empty() => this.show(TailscaleState::Login(url)),
            Phase::Approval => this.show(TailscaleState::Approval),
            _ if known => {}
            Phase::Map => this.show(TailscaleState::Starting(text::TS_READING_DEVICES.into())),
            // It asks again every now and then whether the device is approved.
            _ if !matches!(this.view.borrow().state, TailscaleState::Login(_)) => {
                this.show(TailscaleState::Starting(text::TS_CONNECTING.into()));
            }
            _ => {}
        }
        let error = runtime.control_error.replace("");
        if !error.is_empty() {
            this.note(&text::ts_trying_again(error));
        }
        Timer::after_millis(100).await;
    }
}

async fn sync(runtime: &Runtime<'_>) -> Result<(), &'static str> {
    let mut buffers = ControlBuffers::new();
    try_boxed(|| runtime.sync(&mut buffers)).ok_or(text::TS_NO_MEMORY.get())?.await
}

fn config() -> Config<'static> {
    Config {
        control_url: CONTROL_URL,
        hostname: "picocalc",
        auth_key: "",
        control_ca_der: CONTROL_CA,
        relay_only: option_env!("RELAY").is_some(),
        ephemeral: false,
        os: "embedded",
        peer_api_port: None,
        peer_api_ipv6: false,
    }
}

struct UdpBuffers {
    rx: Vec<u8>,
    tx: Vec<u8>,
    rx_meta: [PacketMetadata; 4],
    tx_meta: [PacketMetadata; 2],
}

impl UdpBuffers {
    fn new() -> Self {
        Self {
            rx: vec![0; 2 * DATAGRAM],
            tx: vec![0; DATAGRAM],
            rx_meta: [PacketMetadata::EMPTY; 4],
            tx_meta: [PacketMetadata::EMPTY; 2],
        }
    }

    fn open<'a>(&'a mut self, stack: Stack<'a>) -> Result<Net<'a>, &'static str> {
        let mut udp =
            UdpSocket::new(stack, &mut self.rx_meta, &mut self.rx, &mut self.tx_meta, &mut self.tx);
        udp.bind(41641).map_err(|_| text::TS_PORT_IN_USE.get())?;
        Ok(EmbassyNetwork::new(stack, udp, || Rng))
    }
}

struct SystemClock;

impl Clock for SystemClock {
    fn now_millis(&self) -> u64 {
        Instant::now().as_millis()
    }

    async fn sleep_until(&self, deadline_ms: u64) {
        Timer::at(Instant::from_millis(deadline_ms)).await;
    }
}

/// BLAKE2s in counter mode, seeded from the TRNG and the ring oscillator. Either is enough alone.
pub struct Rng;

static SEED: Mutex<Cell<[u8; 32]>> = Mutex::new(Cell::new([0; 32]));

async fn seed(trng: Peri<'static, TRNG>) {
    let mut entropy = [0; 64];
    // picocalc-sim has no TRNG.
    let _ = with_timeout(
        Duration::from_millis(500),
        Trng::new(trng, crate::Irqs, embassy_rp::trng::Config::default()).fill_bytes(&mut entropy),
    )
    .await;
    let mut noise = [0; 1024];
    RoscRng.fill_bytes(&mut noise);
    // Different on every chip, in case both sources fail.
    let chip = embassy_rp::otp::get_private_random_number().unwrap_or_default().to_le_bytes();
    let time = Instant::now().as_ticks().to_le_bytes();
    critical_section::with(|cs| SEED.borrow(cs).set(hash(&[&entropy, &noise, &chip, &time])));
}

impl rand_core::RngCore for Rng {
    fn next_u32(&mut self) -> u32 {
        let mut bytes = [0; 4];
        self.fill_bytes(&mut bytes);
        u32::from_le_bytes(bytes)
    }

    fn next_u64(&mut self) -> u64 {
        let mut bytes = [0; 8];
        self.fill_bytes(&mut bytes);
        u64::from_le_bytes(bytes)
    }

    fn fill_bytes(&mut self, out: &mut [u8]) {
        for chunk in out.chunks_mut(32) {
            let mut noise = [0; 8];
            RoscRng.fill_bytes(&mut noise);
            let block = critical_section::with(|cs| {
                let seed = SEED.borrow(cs).get();
                SEED.borrow(cs).set(hash(&[b"next", &seed, &noise]));
                hash(&[b"output", &seed, &noise])
            });
            chunk.copy_from_slice(&block[..chunk.len()]);
        }
    }

    fn try_fill_bytes(&mut self, out: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(out);
        Ok(())
    }
}

impl rand_core::CryptoRng for Rng {}

/// Unix time at boot, or 0 while unknown.
static BOOT_TIME: AtomicU32 = AtomicU32::new(0);

pub struct WallClock;

impl embedded_tls::TlsClock for WallClock {
    fn now() -> Option<u64> {
        match BOOT_TIME.load(Relaxed) {
            0 => None,
            boot => Some(u64::from(boot) + Instant::now().as_secs()),
        }
    }

    /// A chain of certificates can take three quarters of a second.
    #[expect(unsafe_code, reason = "Core 1 borrows what the future does")]
    async fn compute(work: &mut (dyn FnMut() + Send)) {
        // SAFETY: the connection only awaits this, and nobody forgets the future of a task.
        unsafe { core1::run(work) }.await;
    }
}

const fn number(text: &str) -> u64 {
    let bytes = text.as_bytes();
    let (mut i, mut number) = (0, 0);
    while i < bytes.len() {
        number = number * 10 + (bytes[i] - b'0') as u64;
        i += 1;
    }
    number
}

/// Certificates need the time.
pub async fn need_clock(stack: Stack<'static>) -> Result<(), &'static str> {
    if <WallClock as embedded_tls::TlsClock>::now().is_some() {
        return Ok(());
    }
    set_clock(stack).await
}

/// Asks one time server after another until one answers.
async fn set_clock(stack: Stack<'static>) -> Result<(), &'static str> {
    let (mut rx_meta, mut tx_meta) = ([PacketMetadata::EMPTY; 1], [PacketMetadata::EMPTY; 1]);
    let (mut rx, mut tx) = ([0; 128], [0; 64]);
    let mut socket = UdpSocket::new(stack, &mut rx_meta, &mut rx, &mut tx_meta, &mut tx);
    socket.bind(0).map_err(|_| text::TS_NO_CLOCK_PORT.get())?;
    let mut error = text::TS_NO_TIME_ADDRESS.get();
    for host in
        ["time.cloudflare.com", "time.google.com", "pool.ntp.org", "ntp.nict.jp", "time.apple.com"]
    {
        let query = stack.dns_query(host, DnsQueryType::A);
        let Ok(Ok(addresses)) = with_timeout(Duration::from_secs(5), query).await else {
            continue;
        };
        let Some(address) = addresses.first() else {
            continue;
        };
        error = text::TS_NO_TIME_ANSWER.get();
        let mut nonce = [0; 8];
        rand_core::RngCore::fill_bytes(&mut Rng, &mut nonce);
        if socket.send_to(&tailfeather::time::request(nonce), (*address, 123)).await.is_err() {
            continue;
        }
        let mut packet = [0; 128];
        let answer = async {
            loop {
                // No server may set the clock back to before the firmware was built.
                const BUILT: u64 = number(env!("BUILD_EPOCH"));
                if let Ok((len, _)) = socket.recv_from(&mut packet).await
                    && let Ok(now) = tailfeather::time::response(&packet[..len], nonce, BUILT)
                {
                    return now;
                }
            }
        };
        if let Ok(now) = with_timeout(Duration::from_secs(2), answer).await {
            let booted = now.saturating_sub(Instant::now().as_secs());
            BOOT_TIME.store(booted.try_into().unwrap_or(0), Relaxed);
            return Ok(());
        }
    }
    Err(error)
}

/// The identity in two files, of which at least one is whole whenever the power fails.
struct Files(Rc<RefCell<SdCardStorage>>);

const FILE_NAMES: [&str; 2] = ["TS0.KEY", "TS1.KEY"];

impl Files {
    fn slot(&self, slot: usize) -> Vec<u8> {
        let mut bytes = self.0.borrow_mut().load_file(FILE_NAMES[slot], SLOT_SIZE);
        bytes.resize(SLOT_SIZE, 0xFF);
        bytes
    }

    fn store(&self, slot: usize, bytes: &[u8]) -> Result<(), &'static str> {
        if self.0.borrow_mut().save_file(FILE_NAMES[slot], bytes) {
            Ok(())
        } else {
            Err(text::TS_CANNOT_WRITE.get())
        }
    }
}

impl SlotStorage for Files {
    type Error = &'static str;

    fn read(&mut self, slot: usize, offset: usize, out: &mut [u8]) -> Result<(), Self::Error> {
        out.copy_from_slice(&self.slot(slot)[offset..][..out.len()]);
        Ok(())
    }

    fn erase(&mut self, slot: usize) -> Result<(), Self::Error> {
        self.store(slot, &vec![0xFF; SLOT_SIZE])
    }

    fn write(&mut self, slot: usize, offset: usize, bytes: &[u8]) -> Result<(), Self::Error> {
        let mut all = self.slot(slot);
        all[offset..][..bytes.len()].copy_from_slice(bytes);
        self.store(slot, &all)
    }
}

const DAMAGED: &str = "damaged";

fn forget(card: &RefCell<SdCardStorage>) {
    for name in FILE_NAMES {
        card.borrow_mut().save_file(name, &[]);
    }
}

/// Who this device is: its private keys. Without an SD card nothing is kept.
struct Identity(Option<Rc<RefCell<SdCardStorage>>>);

impl State for Identity {
    fn load(&self, out: &mut [u8]) -> Result<Option<usize>, &'static str> {
        let Some(card) = &self.0 else { return Ok(None) };
        let Some(state) = TwoSlot::new(Files(card.clone())).load().map_err(|_| DAMAGED)? else {
            return Ok(None);
        };
        let bytes = state.as_bytes();
        out[..bytes.len()].copy_from_slice(bytes);
        Ok(Some(bytes.len()))
    }

    fn save(&self, bytes: &[u8]) -> Result<(), &'static str> {
        let Some(card) = &self.0 else { return Ok(()) };
        let state = PersistState::from_bytes(bytes).map_err(|_| "identity format")?;
        TwoSlot::new(Files(card.clone())).save(&state).map_err(|_| text::TS_CANNOT_SAVE.get())
    }

    // Handshake timestamps come from the time servers, so they grow across restarts by themselves.
    fn load_timestamp(&self, _: &mut [u8; 12]) -> Result<bool, &'static str> {
        Ok(false)
    }

    fn save_timestamp(&self, _: &[u8; 12]) -> Result<(), &'static str> {
        Ok(())
    }
}
