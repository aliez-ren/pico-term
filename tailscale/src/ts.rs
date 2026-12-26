//! Tailscale: login, the list of devices, and a test connection to one of them.
use crate::{
    display::PicoCalcDisplay,
    keyboard,
    sys::{Identity, Rng, Wall},
    ui::{self, Canvas, Qr},
};
use alloc::{
    boxed::Box,
    format,
    string::{String, ToString},
};
use core::{
    cell::{Cell, RefCell},
    future::Future,
    net::Ipv4Addr,
    pin::Pin,
};
use embassy_futures::select::{Either, select};
use embassy_net::{
    Stack,
    udp::{PacketMetadata, UdpSocket},
};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embedded_io_async::Read;
use pico_rex_core::key::Key;
use static_cell::StaticCell;
use tailfeather_reactor::{
    embassy::EmbassyNetwork,
    runtime::{self, Config, ControlBuffers, LinkBuffers, Phase, Runtime},
    tcp::{NetStack, Storage},
    tcp_async::Tcp,
};

const PEERS: usize = 8;
/// The emulator's test server cannot use port 22.
const SSH: u16 = match option_env!("SSH_PORT") {
    Some(port) => crate::sys::number(port) as u16,
    None => 22,
};
const D: usize = tailfeather::tunnel::MAX_DATAGRAM_LEN;
const CONTROL: &str = match option_env!("CONTROL") {
    Some(url) => url,
    None => "https://controlplane.tailscale.com",
};
#[cfg(test_ca)]
const CA: &[u8] = include_bytes!(env!("CA_DER"));
#[cfg(not(test_ca))]
const CA: &[u8] = &[];
type Q = heapless::Deque<tailfeather_reactor::tcp::Packet, 4>;
pub type Net = EmbassyNetwork<'static, fn() -> Rng, Wall>;
type R = Runtime<'static, Net, Identity, PEERS, 4>;
type T = Tcp<'static, 2, 4, Q>;

#[inline(never)]
fn network(stack: Stack<'static>) -> &'static Net {
    static URX: StaticCell<[u8; 2 * D]> = StaticCell::new();
    static UTX: StaticCell<[u8; 2 * D]> = StaticCell::new();
    static URM: StaticCell<[PacketMetadata; 4]> = StaticCell::new();
    static UTM: StaticCell<[PacketMetadata; 2]> = StaticCell::new();
    static NET: StaticCell<Net> = StaticCell::new();
    let mut udp = UdpSocket::new(
        stack,
        URM.init([PacketMetadata::EMPTY; 4]),
        URX.init([0; 2 * D]),
        UTM.init([PacketMetadata::EMPTY; 2]),
        UTX.init([0; 2 * D]),
    );
    udp.bind(41641).unwrap();
    NET.init(EmbassyNetwork::new(stack, udp, (|| Rng) as fn() -> Rng))
}
fn config() -> Config<'static> {
    Config {
        control_url: CONTROL,
        hostname: "picocalc",
        auth_key: "",
        control_ca_der: CA,
        relay_only: false,
        ephemeral: false,
        os: "embedded",
        peer_api_port: None,
        peer_api_ipv6: false,
    }
}
#[inline(never)]
pub fn make(
    stack: Stack<'static>,
    identity: Identity,
) -> Result<
    (
        &'static R,
        &'static T,
        &'static mut LinkBuffers,
        &'static Net,
    ),
    &'static str,
> {
    static ID: StaticCell<Identity> = StaticCell::new();
    static NODE: StaticCell<tailfeather::Node<PEERS>> = StaticCell::new();
    static RT: StaticCell<R> = StaticCell::new();
    static STORAGE: StaticCell<Storage<'static, 2, 4096>> = StaticCell::new();
    static TCP: StaticCell<T> = StaticCell::new();
    static BUFFERS: StaticCell<LinkBuffers> = StaticCell::new();
    let (network, identity) = (network(stack), &*ID.init(identity));
    let node = restore(&NODE, network, identity)?;
    let rt = RT.init(Runtime::new(config(), node, network, identity)?);
    Ok((
        rt,
        TCP.init_with(|| Tcp::new(NetStack::with_storage(1, STORAGE.init_with(Storage::new)))),
        BUFFERS.init_with(LinkBuffers::new),
        network,
    ))
}
#[inline(never)]
fn restore(
    cell: &'static StaticCell<tailfeather::Node<PEERS>>,
    network: &'static Net,
    identity: &'static Identity,
) -> Result<&'static mut tailfeather::Node<PEERS>, &'static str> {
    Ok(cell.init(runtime::restore(&config(), network, identity)?))
}
#[inline(never)]
fn sync<'a>(
    rt: &'static R,
    buffers: &'a mut ControlBuffers<PEERS>,
) -> Pin<Box<dyn Future<Output = Result<(), &'static str>> + 'a>> {
    Box::pin(rt.sync(buffers))
}

async fn login(rt: &'static R) -> Result<(), String> {
    crate::paint();
    let started = Instant::now();
    let mut buffers = Box::new(ControlBuffers::new());
    let result = sync(rt, &mut buffers).await;
    drop(buffers);
    crate::log!(
        "SYNC {:?} ms {} stack {} heap peak {} left {}",
        result,
        started.elapsed().as_millis(),
        crate::deep(),
        crate::peak(),
        crate::used()
    );
    result.map_err(|error| {
        let refusal = rt.refusal.borrow();
        if refusal.is_empty() {
            format!("Failed: {error}")
        } else {
            format!("Refused: {refusal}")
        }
    })
}

/// Connects to the SSH port and returns what the server calls itself.
async fn probe(rt: &'static R, tcp: &'static T, address: Ipv4Addr) -> Result<String, String> {
    static PORT: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(0);
    if !rt.peer_addresses().contains(&address) {
        rt.set_wanted(&[address]);
        login(rt).await?;
        if !rt.peer_addresses().contains(&address) {
            return Err("Tailscale does not list this device any more".into());
        }
    }
    let local = 50000 + PORT.fetch_add(1, core::sync::atomic::Ordering::Relaxed) % 10000;
    let started = Instant::now();
    let stream = match with_timeout(
        Duration::from_secs(15),
        rt.connect(tcp, address, SSH, local),
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(_)) => return Err("Reached the device, but its port 22 refused".into()),
        Err(_) => return Err("No answer in 15 seconds".into()),
    };
    let connected = started.elapsed().as_millis();
    let mut line = String::new();
    let _ = with_timeout(Duration::from_secs(5), async {
        let mut bytes = [0; 64];
        while !line.contains('\n') && line.len() < 128 {
            match (&stream).read(&mut bytes).await {
                Ok(len @ 1..) => line.push_str(core::str::from_utf8(&bytes[..len]).unwrap_or("?")),
                _ => break,
            }
        }
    })
    .await;
    let path = if rt.is_direct(address) {
        "direct"
    } else {
        "through a relay"
    };
    Ok(format!(
        "Connected in {connected} ms, {path}: {}",
        line.lines().next().unwrap_or("(no greeting)").trim()
    ))
}

struct Screen {
    qr: Option<(String, Qr)>,
    selected: usize,
    since: Instant,
}

/// What the list shows below it, and whether that is an error.
type Note = (String, bool);

async fn show_login(
    rt: &'static R,
    display: &RefCell<PicoCalcDisplay>,
    canvas: &RefCell<Canvas>,
    screen: &RefCell<Screen>,
    title: &str,
) {
    let mut last = "";
    loop {
        {
            let mut screen = screen.borrow_mut();
            let url = rt.login_url.borrow().to_string();
            if screen.qr.as_ref().map(|(shown, _)| shown.as_str()) != Some(&url) {
                screen.qr = Qr::new(&url)
                    .filter(|_| !url.is_empty())
                    .map(|qr| (url.clone(), qr));
                screen.since = Instant::now();
                if !url.is_empty() {
                    crate::log!("LOGIN {url}")
                }
            }
            let error = rt.control_error.replace("");
            if !error.is_empty() {
                crate::log!("control: {error}");
                last = error
            }
            let phase = rt.phase.get();
            let battery =
                keyboard::cached_battery_pct().map_or(String::new(), |pct| format!("{pct}%"));
            let seconds = screen.since.elapsed().as_secs();
            canvas.borrow_mut().draw(&mut *display.borrow_mut(), |c| {
                match (phase, &screen.qr) {
                    (Phase::Login | Phase::Connecting, Some((url, qr))) => {
                        c.header("Scan to log in", &battery);
                        let below = c.qr(qr, 32, 228);
                        let below = c.wrapped(6, below + 6, 1, ui::DIM, url);
                        c.text(6, below + 2, 1, ui::FG, &format!("Waiting for you to approve this device... {}:{:02}", seconds / 60, seconds % 60));
                    }
                    _ => {
                        c.header(title, &battery);
                        let status = match phase {
                            Phase::Approval => "Logged in. Now an administrator has to approve this device in the Tailscale admin console.",
                            Phase::Map => "Reading the list of devices...",
                            _ => "Connecting to Tailscale...",
                        };
                        let below = c.wrapped(6, 40, 2, ui::FG, status);
                        if !last.is_empty() { c.wrapped(6, below + 8, 1, ui::BAD, &format!("Trying again: {last}")); }
                    }
                }
            });
        }
        Timer::after_millis(100).await;
    }
}

fn draw_list(
    rt: &'static R,
    display: &RefCell<PicoCalcDisplay>,
    canvas: &RefCell<Canvas>,
    selected: usize,
    note: &Note,
) {
    let directory = rt.directory.borrow();
    let own = rt
        .status()
        .address
        .map_or(String::new(), |address| address.to_string());
    const ROWS: usize = 15;
    let first = selected.saturating_sub(ROWS - 1);
    canvas.borrow_mut().draw(&mut *display.borrow_mut(), |c| {
        c.header("Tailscale", &format!("{own}  {} devices", directory.len()));
        for (row, listed) in directory.iter().skip(first).take(ROWS).enumerate() {
            let y = 30 + row * 16;
            if first + row == selected {
                c.rect(0, y - 2, 320, 15, ui::SELECTED)
            }
            c.rect(
                8,
                y + 2,
                5,
                5,
                if listed.online { ui::GOOD } else { 0x4208 },
            );
            c.text(
                20,
                y + 1,
                1,
                if listed.online { ui::FG } else { ui::DIM },
                &listed.name,
            );
            c.text(220, y + 1, 1, ui::DIM, &listed.address.to_string());
        }
        if directory.is_empty() {
            c.wrapped(6, 40, 1, ui::DIM, "No other devices");
        }
        c.wrapped(6, 276, 1, if note.1 { ui::BAD } else { ui::GOOD }, &note.0);
        c.footer("Enter: try its SSH port   R: refresh");
    });
}

pub async fn show_message(
    display: &RefCell<PicoCalcDisplay>,
    canvas: &RefCell<Canvas>,
    title: &str,
    text: &str,
    footer: &str,
    color: u16,
) {
    canvas.borrow_mut().draw(&mut *display.borrow_mut(), |c| {
        c.header(title, "");
        c.wrapped(6, 40, 2, color, text);
        c.footer(footer)
    });
}

pub async fn wait_enter() {
    while keyboard::try_poll_key() != Some(Key::Enter) {
        Timer::after_millis(30).await
    }
}

/// Test only: the TLS handshake with real relays.
pub async fn relays(network: &'static Net, buffers: &mut LinkBuffers) {
    use tailfeather_reactor::runtime::Network;
    for host in [
        "derp1f.tailscale.com",
        "derp7b.tailscale.com",
        "derp20b.tailscale.com",
        "derp10b.tailscale.com",
    ] {
        crate::paint();
        let started = Instant::now();
        let result = network
            .connect(host, 443, host, &[], buffers)
            .await
            .map(|_| ());
        crate::log!(
            "RELAY {host} {result:?} ms {} stack {}",
            started.elapsed().as_millis(),
            crate::deep()
        );
    }
}

pub async fn run(
    rt: &'static R,
    tcp: &'static T,
    buffers: &'static mut LinkBuffers,
    display: &RefCell<PicoCalcDisplay>,
    canvas: &RefCell<Canvas>,
) -> &'static str {
    let screen = RefCell::new(Screen {
        qr: None,
        selected: 0,
        since: Instant::now(),
    });
    let app = async {
        loop {
            let result = select(
                login(rt),
                show_login(rt, display, canvas, &screen, "Tailscale"),
            )
            .await;
            if let Either::First(Err(error)) = result {
                show_message(
                    display,
                    canvas,
                    "Tailscale",
                    &error,
                    "Enter: try again",
                    ui::BAD,
                )
                .await;
                wait_enter().await;
                continue;
            }
            let own = rt.status().address;
            rt.directory
                .borrow_mut()
                .retain(|listed| Some(listed.address) != own);
            rt.directory
                .borrow_mut()
                .sort_by(|a, b| (!a.online, &a.name).cmp(&(!b.online, &b.name)));
            let note: Cell<Option<Note>> = Cell::new(Some((String::from("Logged in"), false)));
            loop {
                let count = rt.directory.borrow().len();
                let mut selected = screen.borrow().selected.min(count.saturating_sub(1));
                let current = note.take().unwrap_or_default();
                draw_list(rt, display, canvas, selected, &current);
                note.set(Some(current));
                let key = loop {
                    if let Some(key) = keyboard::try_poll_key() {
                        break key;
                    }
                    Timer::after_millis(20).await
                };
                match key {
                    Key::Up => selected = selected.saturating_sub(1),
                    Key::Down => selected = (selected + 1).min(count.saturating_sub(1)),
                    Key::Char('r' | 'R') => break,
                    Key::Enter if count > 0 => {
                        let listed = rt.directory.borrow()[selected].clone();
                        draw_list(
                            rt,
                            display,
                            canvas,
                            selected,
                            &(format!("Connecting to {}...", listed.name), false),
                        );
                        let result = probe(rt, tcp, listed.address).await;
                        crate::log!("PROBE {} {:?} stack {}", listed.name, result, crate::deep());
                        note.set(Some(match result {
                            Ok(text) => (text, false),
                            Err(text) => (text, true),
                        }));
                    }
                    _ => {}
                }
                screen.borrow_mut().selected = selected;
            }
        }
    };
    match select(rt.run(tcp, buffers), app).await {
        Either::First(result) => result.err().unwrap_or("stopped"),
        Either::Second(never) => never,
    }
}
