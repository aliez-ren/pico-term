//! Memory of a fixed size for what comes and goes: the buffers of connections, and Tailscale or an update.

use embassy_time::Timer;
use pico_term_core::config::PicoConfig;
use pico_term_core::psram::RECEIVE_PSRAM_AREA;
use pico_term_core::room::{Held, Room, Space};
use tailfeather_reactor::tcp::{FarBuffer, FarMemory, Lender, Lent, MTU};

use crate::server_pool::MAX_CONCURRENT_SERVERS;

/// What a server may send before it is read, so this much per round trip.
const RECEIVE: usize = 64 * 1024;
/// The same through Tailscale: four full packets, as more of them would not fit into its queue.
const TAILNET_RECEIVE: usize = 4 * (MTU - 40);
const SEND: usize = 1024;
/// One connection per server, and one more for the terminal of a `ws://` server.
const CONNECTIONS: usize = MAX_CONCURRENT_SERVERS + 1;
/// To send. What is received goes to the PSRAM.
static BUFFERS: Room<SEND, CONNECTIONS> = Room::new();
const RECEIVE_ALL: usize = CONNECTIONS * RECEIVE;
/// For an update. With more, packets come faster than the Wi-Fi chip hands them over, and it loses some.
const RECEIVE_ALONE: usize = 2 * RECEIVE;
const _: () = assert!(
    RECEIVE_ALL + TAILSCALE_CONNECTIONS * RELAY_RECEIVE
        <= RECEIVE_PSRAM_AREA.end - RECEIVE_PSRAM_AREA.start,
    "too much for the PSRAM"
);

/// The buffers of a TCP connection.
pub enum TcpBuffers {
    One(Held<'static, (), [u8; SEND]>),
    /// With the PSRAM of two.
    Alone(Held<'static, (), [u8; SEND]>),
}

impl TcpBuffers {
    /// `None` while there are as many connections as there may be.
    pub fn one() -> Option<Self> {
        BUFFERS.any().map(|space| Self::One(space.hold(|| (), || [0; SEND])))
    }

    /// Larger ones, unless there is any other connection.
    pub fn alone() -> Option<Self> {
        let all = BUFFERS.all::<{ SEND * CONNECTIONS }>()?;
        Some(Self::Alone(all.hold(|| (), || [0; SEND])))
    }

    /// To receive, in `far`.
    pub fn receive(&self, far: &'static dyn FarMemory) -> FarBuffer<'static> {
        match self {
            Self::One(held) => {
                FarBuffer::new(far, RECEIVE_PSRAM_AREA.start + held.part() * RECEIVE, RECEIVE)
            }
            Self::Alone(_) => FarBuffer::new(far, RECEIVE_PSRAM_AREA.start, RECEIVE_ALONE),
        }
    }

    pub fn send(&mut self) -> &mut [u8] {
        let (Self::One(held) | Self::Alone(held)) = self;
        held.both().1
    }
}

/// Where a connection to a server puts what it reads.
pub const READ: usize = 1536;
/// For the control stream of a server, and that of a terminal.
pub type ReadBuffers = Room<READ, 2>;
pub type ReadBuffer<'r> = Held<'r, (), [u8; READ]>;

/// [`TcpBuffers`] for the connections through Tailscale, which give them back when they are gone.
#[expect(unsafe_code, reason = "the connection knows how long it needs them")]
pub fn lender(far: &'static dyn FarMemory) -> Lender {
    Lender {
        far,
        lend: |far| {
            lend(&BUFFERS, |part| {
                FarBuffer::new(far, RECEIVE_PSRAM_AREA.start + part * RECEIVE, TAILNET_RECEIVE)
            })
        },
        // SAFETY: the library does this when the connection with the buffers is gone.
        give_back: |which| unsafe { BUFFERS.free(which) },
    }
}

const RELAY_RECEIVE: usize = 64 * 1024;
const RELAY_SEND: usize = 2048;
/// Two relays and the control server.
const TAILSCALE_CONNECTIONS: usize = 3;
static TAILSCALE_BUFFERS: Room<RELAY_SEND, TAILSCALE_CONNECTIONS> = Room::new();

/// The same for Tailscale's own connections.
#[expect(unsafe_code, reason = "the connection knows how long it needs them")]
pub fn tailscale_lender(far: &'static dyn FarMemory) -> Lender {
    const AT: usize = RECEIVE_PSRAM_AREA.start + RECEIVE_ALL;
    Lender {
        far,
        lend: |far| {
            lend(&TAILSCALE_BUFFERS, |part| {
                FarBuffer::new(far, AT + part * RELAY_RECEIVE, RELAY_RECEIVE)
            })
        },
        // SAFETY: the library does this when the connection with the buffers is gone.
        give_back: |which| unsafe { TAILSCALE_BUFFERS.free(which) },
    }
}

/// They are not free again before [`Room::free`].
#[expect(unsafe_code, reason = "the connection knows how long it needs them")]
fn lend<const SEND: usize, const PARTS: usize>(
    room: &'static Room<SEND, PARTS>,
    receive: impl FnOnce(usize) -> FarBuffer<'static>,
) -> Option<Lent> {
    let mut held = room.any()?.hold(|| (), || [0; SEND]);
    let send = held.both().1;
    // SAFETY: it stays where it is, and as `held` is forgotten nobody else gets it until it is given
    // back.
    let send: &'static mut [u8] =
        unsafe { core::slice::from_raw_parts_mut(send.as_mut_ptr(), SEND) };
    let which = held.part();
    core::mem::forget(held);
    Some(Lent { receive: receive(which).into(), send, which })
}

/// What Tailscale keeps while it is on, 54.4 KiB. It is off during an update.
const ALONE_BYTES: usize = 109 * 512;
pub static ALONE: Room<ALONE_BYTES, 1> = Room::new();

/// Waits until nobody else has it.
pub async fn alone() -> Space<'static, ALONE_BYTES> {
    loop {
        if let Some(space) = ALONE.any() {
            return space;
        }
        Timer::after_millis(20).await;
    }
}

/// The file with the configuration, to read it before anything else needs the room.
pub fn config_file() -> Option<Held<'static, (), [u8; PicoConfig::MAX_FILE]>> {
    ALONE.any().map(|space| space.hold(|| (), || [0; PicoConfig::MAX_FILE]))
}
