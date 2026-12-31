//! Tailscale: servers at its addresses (100.64.0.0/10) are reached through WireGuard, directly or
//! over one of Tailscale's relays.
//!
//! What it needs all the time is in a room of its own (`room.rs`). The connections to relays are on the
//! stage (`stage.rs`), as is logging in and reading the list of devices. After that the control server is
//! not needed to reach a device, so the connection to it ends, and this device looks offline to others.

mod web;

use core::cell::Cell;
use core::convert::Infallible;
use core::net::Ipv4Addr;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

use embassy_futures::join::join;
use embassy_futures::select::{Either, Either3, select, select3};
use embassy_net::Stack;
use embassy_net::dns::DnsQueryType;
use embassy_net::tcp::FarMemory;
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_rp::clocks::RoscRng;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use static_cell::StaticCell;
use tailfeather::netmap::Listed;
use tailfeather::node::PersistState;
use tailfeather::state::{SLOT_SIZE, SlotStorage, TwoSlot};
use tailfeather_reactor::embassy::EmbassyNetwork;
use tailfeather_reactor::exec::{Clock, Reactor};
use tailfeather_reactor::runtime::{self, Config, Phase, State};
use tailfeather_reactor::tcp::{Deque, NetStack, Packet, SocketStorage};
use tailfeather_reactor::tcp_async::{self, Tcp};

use pico_term_core::apart;
use pico_term_core::apart::apart;
use pico_term_core::config::{MAX_SERVERS, PicoConfig, RexServerProfile};
use pico_term_core::fixed::{Line, cut};
use pico_term_core::i18n::Text;
use pico_term_core::tailscale::{
    Link, MAX_DEVICES, TailscaleDevice, TailscaleRequest, TailscaleState, TailscaleView,
    is_tailscale_address,
};
use pico_term_core::{text, words};

use crate::core1;
use crate::net::{KEEP_ALIVE, TIMEOUT};
use crate::random::Rng;
use crate::room;
use crate::sdcard::{EMPTY, SharedCard, empty_file, save_parts};
use crate::server_pool::MAX_CONCURRENT_SERVERS;
use crate::shared::{Lent, Shared, SharedCell, SharedRawMutex};
use crate::stage::SharedStage;

/// Devices that can be reached: those of the saved servers, and some more while there is room.
const PEERS: usize = 8;
/// Actions and packets that wait for their turn.
const QUEUE: usize = 4;
/// One per server, and one more for the terminal of a `ws://` server.
const SOCKETS: usize = MAX_CONCURRENT_SERVERS + 1;
const DATAGRAM: usize = tailfeather::tunnel::MAX_DATAGRAM_LEN;

const CONTROL_URL: &str = match option_env!("CONTROL") {
    Some(url) => url,
    None => "https://controlplane.tailscale.com",
};
#[cfg(test_ca)]
const CONTROL_CA: &[u8] = include_bytes!(env!("CA_DER"));
#[cfg(not(test_ca))]
const CONTROL_CA: &[u8] = &[];

type Queue = Deque<Packet, QUEUE>;
type TcpStack = Tcp<'static, SOCKETS, QUEUE, Queue>;
pub type TailscaleStream = tcp_async::Stream<'static, 'static, SOCKETS, QUEUE, Queue>;
type Net<'a> = EmbassyNetwork<'a, fn() -> Rng, WallClock>;
type Node = tailfeather::Node<PEERS>;
type Runtime<'a> = runtime::Runtime<'a, Net<'a>, Identity, PEERS, QUEUE>;

/// Shared by the pages, the connections to servers and [`tailscale_task`].
pub struct Tailscale {
    on: SharedCell<bool>,
    /// See [`web`].
    on_web: SharedCell<bool>,
    /// Addresses of saved servers.
    wanted: Shared<heapless::Vec<Ipv4Addr, MAX_SERVERS>>,
    request: SharedCell<Option<TailscaleRequest>>,
    /// `on` or `request` changed.
    changed: Signal<SharedRawMutex, ()>,
    pub view: Lent<TailscaleView>,
    revision: SharedCell<u32>,
    /// Addresses that can be reached now.
    peers: Shared<heapless::Vec<Ipv4Addr, PEERS>>,
    /// How many times the devices were read, or could not be, and when that was.
    syncs: SharedCell<u32>,
    synced_at: SharedCell<Option<Instant>>,
    syncing: SharedCell<bool>,
    tcp: &'static TcpStack,
    /// Where connections put what they receive.
    far: &'static dyn FarMemory,
}

/// Connections, whose buffers are in the room for those of all connections. It is here also while Tailscale is off.
static TCP: StaticCell<TcpStack> = StaticCell::new();

impl Tailscale {
    /// To be called once.
    pub fn new(far: &'static dyn FarMemory) -> Self {
        static STORAGE: StaticCell<[SocketStorage<'static>; SOCKETS]> = StaticCell::new();
        let storage = STORAGE.init_with(|| [const { SocketStorage::EMPTY }; SOCKETS]);
        Self {
            tcp: TCP.init_with(|| Tcp::new(NetStack::with_lender(1, storage, room::lender(far)))),
            far,
            on: SharedCell::new(false),
            on_web: SharedCell::new(false),
            wanted: Shared::new(heapless::Vec::new()),
            request: SharedCell::new(None),
            changed: Signal::new(),
            view: Lent::new(TailscaleView::default()),
            revision: SharedCell::new(0),
            peers: Shared::new(heapless::Vec::new()),
            syncs: SharedCell::new(0),
            synced_at: SharedCell::new(None),
            syncing: SharedCell::new(false),
        }
    }

    pub fn configure(&self, cfg: &PicoConfig) {
        *self.wanted.borrow_mut() =
            cfg.servers.iter().filter_map(RexServerProfile::tailscale_address).collect();
        self.on_web.set(cfg.web);
        if self.on.replace(cfg.tailscale) != cfg.tailscale {
            self.changed.signal(());
        }
    }

    /// Has it give its memory back, until it is configured again.
    pub fn stop(&self) {
        if self.on.replace(false) {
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

    fn change(&self, change: impl FnOnce(&mut TailscaleView)) {
        change(&mut self.view.borrow_mut());
        self.revision.update(|revision| revision.wrapping_add(1));
    }

    fn show(&self, state: TailscaleState) {
        if self.view.borrow().state != state {
            self.change(|view| view.state = state);
        }
    }

    fn note(&self, note: &str) {
        if self.view.borrow().note != note {
            self.change(|view| view.note = cut(note));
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
    ) -> Result<TailscaleStream, Failure> {
        /// How long a device may take that is where it was. The certificates of a relay alone can take
        /// four seconds, and would take longer next to those of the control server.
        const PATIENCE: Duration = Duration::from_secs(8);
        let reactor = Reactor::with_clock(SystemClock);
        if matches!(self.view.borrow().state, TailscaleState::Failed(_)) {
            self.sync().await?;
        }
        loop {
            self.until_ready().await?;
            let (is_fresh, syncs) = (self.is_fresh(), self.syncs.get());
            if !self.peers.borrow().contains(&address) {
                if is_fresh {
                    return Err(Failure::last(text::TS_NOT_IN_NETWORK));
                }
                self.sync().await?;
                continue;
            }
            let from = 49152 + (RoscRng.next_u32() % 16384) as u16;
            let tcp = self.tcp.connect(&reactor, address, port, from);
            // It may have a new key, or another relay. It may also only be slow, so go on meanwhile.
            let read_again = async {
                if is_fresh {
                    Timer::after_secs(15).await;
                    return Err(Failure::now(text::TS_NO_ANSWER));
                }
                // It may be noticed earlier that the devices have to be read again.
                if with_timeout(PATIENCE, self.next_sync(syncs)).await.is_err() {
                    self.sync().await?;
                }
                self.until_ready().await
            };
            match select(tcp, read_again).await {
                Either::First(Ok(stream)) => {
                    stream.set_liveness(KEEP_ALIVE.into(), TIMEOUT.into());
                    return Ok(stream);
                }
                Either::First(Err(tcp_async::Error::Unavailable)) => {
                    return Err(Failure::now(text::NOT_ENOUGH_MEMORY));
                }
                Either::First(Err(tcp_async::Error::Reset)) => {
                    return Err(Failure::now(text::TS_REFUSED));
                }
                Either::First(Err(tcp_async::Error::TimedOut)) => {
                    return Err(Failure::now(text::TS_NO_ANSWER));
                }
                Either::Second(result) => result?,
            }
        }
    }

    /// Whether the devices were read so short ago that it would not help to do it again.
    fn is_fresh(&self) -> bool {
        self.synced_at.get().is_some_and(|at| at.elapsed() < Duration::from_secs(60))
    }

    async fn until_ready(&self) -> Result<(), Failure> {
        let ready = async {
            loop {
                match &self.view.borrow().state {
                    TailscaleState::Ready(_) => return Ok(()),
                    TailscaleState::Login(_) => return Err(Failure::last(text::TS_LOG_IN_FIRST)),
                    TailscaleState::Approval => return Err(Failure::last(text::TS_NOT_APPROVED)),
                    TailscaleState::Failed(error) => return Err(Failure::now(error)),
                    TailscaleState::Off | TailscaleState::Starting(_) => {}
                }
                Timer::after_millis(50).await;
            }
        };
        match with_timeout(Duration::from_secs(40), ready).await {
            Ok(result) => result,
            Err(_) => Err(Failure::now(text::TS_NO_CONTROL)),
        }
    }

    /// Has the devices read again, unless that goes on already, and waits for it.
    async fn sync(&self) -> Result<(), Failure> {
        let before = self.syncs.get();
        if !self.syncing.get() {
            self.request(TailscaleRequest::Refresh);
        }
        let done = with_timeout(Duration::from_secs(30), self.next_sync(before)).await;
        self.until_ready().await?;
        done.map_err(|_| Failure::now(text::TS_NO_CONTROL))
    }

    /// Waits until there were more than `before`.
    async fn next_sync(&self, before: u32) {
        while self.syncs.get() == before {
            Timer::after_millis(50).await;
        }
    }

    /// The devices were read, or could not be.
    fn synced(&self) {
        self.synced_at.set(Some(Instant::now()));
        self.syncs.set(self.syncs.get().wrapping_add(1));
    }
}

/// Why there is no connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub error: Line,
    /// Whether it may work later without the user.
    pub may_pass: bool,
}

impl Failure {
    fn now(error: impl core::fmt::Display) -> Self {
        Self { error: words!("Tailscale: {error}"), may_pass: true }
    }

    fn last(error: Text) -> Self {
        Self { may_pass: false, ..Self::now(error) }
    }
}

#[embassy_executor::task]
pub async fn tailscale_task(
    this: &'static Tailscale,
    stack: Stack<'static>,
    card: Option<SharedCard>,
    stage: SharedStage,
) -> ! {
    loop {
        if !this.on.get() {
            this.change(|view| *view = TailscaleView::default());
            this.changed.wait().await;
            continue;
        }
        if this.request.take() == Some(TailscaleRequest::NewLogin)
            && let Some(card) = card
        {
            forget(card);
        }
        let off = async {
            while this.on.get() {
                Timer::after_millis(100).await;
            }
        };
        let result = if this.on_web.get() {
            select(async { apart!(web::session(this, stack)) }, off).await
        } else {
            select(async { apart!(session(this, stack, card, stage)) }, off).await
        };
        this.peers.borrow_mut().clear();
        this.synced_at.set(None);
        this.syncing.set(false);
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

/// Runs Tailscale until something breaks, a new login is asked for, or this is dropped.
async fn session(
    this: &'static Tailscale,
    stack: Stack<'static>,
    card: Option<SharedCard>,
    stage: SharedStage,
) -> Result<(), Line> {
    let starting = |doing: Text| this.show(TailscaleState::Starting(doing));
    starting(text::TS_WAITING_FOR_WIFI);
    stack.wait_config_up().await;
    if <WallClock as embedded_tls::TlsClock>::now().is_none() {
        starting(text::TS_SETTING_CLOCK);
        set_clock(stack).await?;
    }
    starting(text::TS_CONNECTING);
    let mut space = room::alone().await;
    let (mut udp_buffers, mut space) = space.place(UdpBuffers::new);
    let network = udp_buffers.open(stack, this.far)?;
    let identity = Identity { card, this };
    let config = config();
    let (mut node, mut space) = space.place(|| runtime::fresh(&config, &network));
    let node: &mut Node = &mut node;
    runtime::restore_into(node, &config, &identity).map_err(|error| match error {
        DAMAGED => text::TS_LOGIN_DAMAGED.into(),
        error => text::ts_failed(error),
    })?;
    let map = SavedMap { card, mark: Cell::new(0) };
    map.load(node);
    let (runtime, mut space) =
        space.place(|| Runtime::unprepared(config, node, &network, &identity));
    let runtime = &*runtime;
    runtime.prepare().map_err(text::ts_failed)?;
    let (mut run, _) = space.place(|| runtime.run_in(this.tcp, &stage));
    let follow = async { apart!(follow(this, stack, runtime, stage, &map)) };
    match select(apart(run.as_mut()), follow).await {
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
    stage: SharedStage,
    map: &SavedMap,
) -> Result<(), Line> {
    // The control server is far away, and the devices are most likely where they were. So connect first.
    if let Some(own) = runtime.status().address {
        /// Until the servers are connected. If one does not answer, it asks for the devices itself.
        const FIRST_SYNC: Duration = Duration::from_secs(15);
        this.synced_at.set(None);
        *this.peers.borrow_mut() = runtime.peer_addresses();
        this.show(TailscaleState::Ready(own));
        // `changed` may be from before this.
        let asked = async {
            while this.request.get().is_none() {
                this.changed.wait().await;
            }
        };
        let _ = with_timeout(FIRST_SYNC, select(asked, doubt(this, runtime))).await;
        if this.request.get() == Some(TailscaleRequest::NewLogin) {
            return Ok(());
        }
        this.request.set(None);
    }
    loop {
        this.syncing.set(true);
        runtime.set_wanted(&this.wanted.borrow());
        let sync = async { apart!(runtime.sync_in(&stage)) };
        let Either::First(result) = select(sync, show_progress(this, runtime)).await;
        this.syncing.set(false);
        let own = runtime.status().address;
        if let Err(error) = result {
            let refusal = runtime.refusal.borrow();
            let error = if refusal.is_empty() { error } else { refusal.as_str() };
            if own.is_none() || !refusal.is_empty() {
                return Err(text::ts_failed(error));
            }
            this.note(&text::ts_cannot_refresh(error));
        } else {
            *this.peers.borrow_mut() = runtime.peer_addresses();
            map.save(runtime);
        }
        if let Some(own) = own {
            this.show(TailscaleState::Ready(own));
        }
        this.synced();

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
            if let Either3::Second(()) | Either3::Third(()) =
                select3(this.changed.wait(), moved, doubt(this, runtime)).await
            {
                break;
            }
        }
    }
}

/// Waits until the devices should be read again, as one does not answer.
async fn doubt(this: &Tailscale, runtime: &Runtime<'_>) {
    while this.is_fresh() || !runtime.is_map_doubtful() {
        Timer::after_millis(200).await;
    }
}

async fn show_progress(this: &Tailscale, runtime: &Runtime<'_>) -> Infallible {
    let known = runtime.status().address.is_some();
    let maps = runtime.maps.get();
    let mut is_new = false;
    loop {
        // Measuring the relays and telling the control server about it goes on, but the devices are
        // there already.
        if known && !is_new && runtime.maps.get() != maps {
            is_new = true;
            *this.peers.borrow_mut() = runtime.peer_addresses();
            this.synced();
        }
        let url: Link = runtime.login_url.borrow().clone();
        match runtime.phase.get() {
            Phase::Login if !url.is_empty() => this.show(TailscaleState::Login(url)),
            Phase::Approval => this.show(TailscaleState::Approval),
            _ if known => {}
            Phase::Map => this.show(TailscaleState::Starting(text::TS_READING_DEVICES)),
            // It asks again every now and then whether the device is approved.
            _ if !matches!(this.view.borrow().state, TailscaleState::Login(_)) => {
                this.show(TailscaleState::Starting(text::TS_CONNECTING));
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
    /// Packets come in bursts, and what does not fit is lost.
    rx: [u8; 8 * DATAGRAM],
    tx: [u8; DATAGRAM],
    rx_meta: [PacketMetadata; 8],
    tx_meta: [PacketMetadata; 2],
}

impl UdpBuffers {
    const fn new() -> Self {
        Self {
            rx: [0; 8 * DATAGRAM],
            tx: [0; DATAGRAM],
            rx_meta: [PacketMetadata::EMPTY; 8],
            tx_meta: [PacketMetadata::EMPTY; 2],
        }
    }

    fn open<'a>(
        &'a mut self,
        stack: Stack<'a>,
        far: &'static dyn FarMemory,
    ) -> Result<Net<'a>, Text> {
        let mut udp =
            UdpSocket::new(stack, &mut self.rx_meta, &mut self.rx, &mut self.tx_meta, &mut self.tx);
        udp.bind(41641).map_err(|_| text::TS_PORT_IN_USE)?;
        Ok(EmbassyNetwork::new(stack, udp, || Rng, room::tailscale_lender(far)))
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
pub async fn need_clock(stack: Stack<'static>) -> Result<(), Text> {
    if <WallClock as embedded_tls::TlsClock>::now().is_some() {
        return Ok(());
    }
    set_clock(stack).await
}

/// Asks the time servers, two at a time, until one answers.
async fn set_clock(stack: Stack<'static>) -> Result<(), Text> {
    let (mut rx_meta, mut tx_meta) = ([PacketMetadata::EMPTY; 1], [PacketMetadata::EMPTY; 1]);
    let (mut rx, mut tx) = ([0; 128], [0; 64]);
    let mut socket = UdpSocket::new(stack, &mut rx_meta, &mut rx, &mut tx_meta, &mut tx);
    socket.bind(0).map_err(|_| text::TS_NO_CLOCK_PORT)?;
    let mut nonce = [0; 8];
    rand_core::RngCore::fill_bytes(&mut Rng, &mut nonce);
    let sent = Cell::new(false);
    let ask = async |hosts: &[&str]| {
        for host in hosts {
            let query = stack.dns_query(host, DnsQueryType::A);
            let addresses = with_timeout(Duration::from_secs(3), query).await;
            let Some(address) =
                addresses.ok().and_then(Result::ok).and_then(|all| all.first().copied())
            else {
                continue;
            };
            // Packets get lost.
            for _ in 0..2 {
                let request = tailfeather::time::request(nonce);
                sent.set(socket.send_to(&request, (address, 123)).await.is_ok() || sent.get());
                Timer::after_millis(800).await;
            }
        }
    };
    let asked = join(ask(&["time.cloudflare.com", "pool.ntp.org", "ntp.nict.jp"]), async {
        Timer::after_millis(200).await;
        ask(&["time.google.com", "time.apple.com"]).await;
        // For the last answer.
        Timer::after_secs(1).await;
    });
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
    match select(answer, asked).await {
        Either::First(now) => {
            let booted = now.saturating_sub(Instant::now().as_secs());
            BOOT_TIME.store(booted.try_into().unwrap_or(0), Relaxed);
            Ok(())
        }
        Either::Second(_) if sent.get() => Err(text::TS_NO_TIME_ANSWER),
        Either::Second(_) => Err(text::TS_NO_TIME_ADDRESS),
    }
}

/// The identity in two files, of which at least one is whole whenever the power fails.
struct Files(SharedCard);

const FILE_NAMES: [&str; 2] = ["TS0.KEY", "TS1.KEY"];

impl Files {
    fn store<'a>(
        &self,
        slot: usize,
        parts: impl IntoIterator<Item = (usize, &'a [u8])>,
    ) -> Result<(), &'static str> {
        if save_parts(self.0, FILE_NAMES[slot], SLOT_SIZE, parts) {
            Ok(())
        } else {
            Err(text::TS_CANNOT_WRITE.get())
        }
    }
}

impl SlotStorage for Files {
    type Error = &'static str;

    fn read(&mut self, slot: usize, offset: usize, out: &mut [u8]) -> Result<(), Self::Error> {
        self.0.borrow().load_part(FILE_NAMES[slot], offset, out);
        Ok(())
    }

    fn erase(&mut self, slot: usize) -> Result<(), Self::Error> {
        self.store(slot, (0..SLOT_SIZE).step_by(EMPTY.len()).map(|at| (at, &EMPTY[..])))
    }

    fn write(&mut self, slot: usize, offset: usize, bytes: &[u8]) -> Result<(), Self::Error> {
        self.store(slot, [(offset, bytes)])
    }
}

const DAMAGED: &str = "damaged";

/// Where the devices are, to connect at once at the next start.
struct SavedMap {
    card: Option<SharedCard>,
    /// The end of what is on the card, as it often stays the same.
    mark: Cell<u32>,
}

impl SavedMap {
    const NAME: &str = "TSMAP.BIN";
    /// 211 bytes for a device at most, and about 100 for a region with three relays.
    const BYTES: usize = 4096 - Self::LEN;
    /// How many of the bytes there are, in the last ones of the file.
    const LEN: usize = 2;

    /// It ends with a digest.
    fn mark(bytes: &[u8]) -> u32 {
        bytes.last_chunk().map_or(0, |end| u32::from_le_bytes(*end))
    }

    // Not a part of the task, which has these bytes all the time.
    #[inline(never)]
    fn load(&self, node: &mut Node) {
        let Some(card) = self.card else { return };
        let mut bytes = [0; Self::BYTES + Self::LEN];
        card.borrow().load_part(Self::NAME, 0, &mut bytes);
        let (map, len) = bytes.split_at(Self::BYTES);
        let len = len.iter().rfold(0, |len, byte| len << 8 | usize::from(*byte));
        if let Some(map) = map.get(..len)
            && node.restore_map(map).is_ok()
        {
            self.mark.set(Self::mark(map));
        }
    }

    #[inline(never)]
    fn save(&self, runtime: &Runtime<'_>) {
        let Some(card) = self.card else { return };
        let mut bytes = [0; Self::BYTES];
        let Some(len) = runtime.save_map(&mut bytes) else { return };
        let mark = Self::mark(&bytes[..len]);
        if mark == self.mark.get() {
            return;
        }
        let size = Self::BYTES + Self::LEN;
        let parts =
            [(0, &bytes[..len]), (Self::BYTES, &u16::try_from(len).unwrap_or(0).to_le_bytes())];
        if save_parts(card, Self::NAME, size, parts) {
            self.mark.set(mark);
        }
    }
}

fn forget(card: SharedCard) {
    for name in [FILE_NAMES[0], FILE_NAMES[1], SavedMap::NAME] {
        empty_file(card, name);
    }
}

/// Who this device is: its private keys. Without an SD card nothing is kept.
struct Identity {
    card: Option<SharedCard>,
    this: &'static Tailscale,
}

impl State for Identity {
    fn load(&self, out: &mut [u8]) -> Result<Option<usize>, &'static str> {
        let Some(card) = self.card else { return Ok(None) };
        let Some(state) = TwoSlot::new(Files(card)).load().map_err(|_| DAMAGED)? else {
            return Ok(None);
        };
        let bytes = state.as_bytes();
        out[..bytes.len()].copy_from_slice(bytes);
        Ok(Some(bytes.len()))
    }

    fn save(&self, bytes: &[u8]) -> Result<(), &'static str> {
        let Some(card) = self.card else { return Ok(()) };
        let state = PersistState::from_bytes(bytes).map_err(|_| "identity format")?;
        TwoSlot::new(Files(card)).save(&state).map_err(|_| text::TS_CANNOT_SAVE.get())
    }

    // Handshake timestamps come from the time servers, so they grow across restarts by themselves.
    fn load_timestamp(&self, _: &mut [u8; 12]) -> Result<bool, &'static str> {
        Ok(false)
    }

    fn save_timestamp(&self, _: &[u8; 12]) -> Result<(), &'static str> {
        Ok(())
    }

    fn listed(&self, own: Option<Ipv4Addr>, devices: &mut [Listed]) {
        devices.sort_unstable_by(|a, b| (!a.online, &a.name).cmp(&(!b.online, &b.name)));
        self.this.change(|view| {
            view.devices = devices
                .iter()
                .filter(|device| Some(device.address) != own)
                .take(MAX_DEVICES)
                .map(|device| TailscaleDevice {
                    name: cut(&device.name),
                    address: device.address,
                    online: device.online,
                })
                .collect();
            view.note = if self.card.is_some() { Line::new() } else { text::TS_NO_CARD.into() };
        });
    }
}
