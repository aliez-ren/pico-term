//! Memory of a fixed size for what comes and goes: the buffers of connections, and Tailscale or an update.

use embassy_time::Timer;
use pico_term_core::config::PicoConfig;
use pico_term_core::room::{Held, Room, Space};
use tailfeather_reactor::tcp::{Lender, Lent, MTU};

use crate::server_pool::MAX_CONCURRENT_SERVERS;

/// The most that can arrive per round trip: four full packets of Tailscale, as more of them would not fit
/// into its queue.
const RECEIVE: usize = 4 * (MTU - 40);
const SEND: usize = 1024;
/// One connection per server, and one more for the terminal of a `ws://` server.
const CONNECTIONS: usize = MAX_CONCURRENT_SERVERS + 1;
const ALL_BUFFERS: usize = (RECEIVE + SEND) * CONNECTIONS;
/// For an update, as much as fits into the memory of all of them.
const RECEIVE_ALONE: usize = ALL_BUFFERS - SEND;
static BUFFERS: Room<{ RECEIVE + SEND }, CONNECTIONS> = Room::new();

/// The buffers of a TCP connection.
pub enum TcpBuffers {
    One(Held<'static, [u8; RECEIVE], [u8; SEND]>),
    Alone(Held<'static, [u8; RECEIVE_ALONE], [u8; SEND]>),
}

impl TcpBuffers {
    /// `None` while there are as many connections as there may be.
    pub fn one() -> Option<Self> {
        BUFFERS.any().map(|space| Self::One(space.hold(|| [0; RECEIVE], || [0; SEND])))
    }

    /// Larger ones, unless there is any other connection.
    #[expect(clippy::large_stack_arrays, reason = "it is made where it stays")]
    pub fn alone() -> Option<Self> {
        let all = BUFFERS.all::<ALL_BUFFERS>()?;
        Some(Self::Alone(all.hold(|| [0; RECEIVE_ALONE], || [0; SEND])))
    }

    /// To receive, and to send.
    pub fn both(&mut self) -> (&mut [u8], &mut [u8]) {
        match self {
            Self::One(held) => {
                let (receive, send) = held.both();
                (receive, send)
            }
            Self::Alone(held) => {
                let (receive, send) = held.both();
                (receive, send)
            }
        }
    }
}

/// Where a connection to a server puts what it reads.
pub const READ: usize = 1536;
/// For the control stream of a server, and that of a terminal.
pub type ReadBuffers = Room<READ, 2>;
pub type ReadBuffer<'r> = Held<'r, (), [u8; READ]>;

/// [`TcpBuffers`] for a connection through Tailscale, which gives them back when it is gone.
#[expect(unsafe_code, reason = "the connection knows how long it needs them")]
pub const LENDER: Lender = Lender {
    lend: || lend::<RECEIVE, SEND, _, _>(&BUFFERS),
    // SAFETY: the library does this when the connection with the buffers is gone.
    give_back: |which| unsafe { BUFFERS.free(which) },
};

/// As much as a relay may send at once.
const RELAY_RECEIVE: usize = 4096;
const RELAY_SEND: usize = 2048;
/// Two relays and the control server.
const TAILSCALE_CONNECTIONS: usize = 3;
static TAILSCALE_BUFFERS: Room<{ RELAY_RECEIVE + RELAY_SEND }, TAILSCALE_CONNECTIONS> = Room::new();

/// The same for Tailscale's own connections.
#[expect(unsafe_code, reason = "the connection knows how long it needs them")]
pub const TAILSCALE_LENDER: Lender = Lender {
    lend: || lend::<RELAY_RECEIVE, RELAY_SEND, _, _>(&TAILSCALE_BUFFERS),
    // SAFETY: the library does this when the connection with the buffers is gone.
    give_back: |which| unsafe { TAILSCALE_BUFFERS.free(which) },
};

/// They are not free again before [`Room::free`].
#[expect(unsafe_code, reason = "the connection knows how long it needs them")]
fn lend<const RX: usize, const TX: usize, const PART: usize, const PARTS: usize>(
    room: &'static Room<PART, PARTS>,
) -> Option<Lent> {
    let mut held = room.any()?.hold(|| [0; RX], || [0; TX]);
    let (receive, send) = held.both();
    // SAFETY: they stay where they are, and as `held` is forgotten nobody else gets them until they
    // are given back.
    let (receive, send): (&'static mut [u8], &'static mut [u8]) = unsafe {
        (
            core::slice::from_raw_parts_mut(receive.as_mut_ptr(), RX),
            core::slice::from_raw_parts_mut(send.as_mut_ptr(), TX),
        )
    };
    let which = held.part();
    core::mem::forget(held);
    Some(Lent { receive, send, which })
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
