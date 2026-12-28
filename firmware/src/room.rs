//! Memory that the relays of Tailscale, its login, and what decompresses take turns with, as there is
//! not enough for all of them at once.

use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use embassy_time::Timer;
use pico_term_core::rex_output::Inflater;
use pico_term_core::room::{Held, Placed, Room, Space};
use tailfeather_reactor::runtime;
use tailfeather_reactor::tcp::{Lender, Lent, MTU};

use crate::server_pool::MAX_CONCURRENT_SERVERS;

/// Two relays with 38 KiB each, or a sync, or an [`Inflater`].
pub const SIZE: usize = 78 * 1024;
static ROOM: Room<SIZE, 2> = Room::new();

/// The most that can arrive per round trip: four full packets of Tailscale, as more of them would not fit
/// into its queue.
const RECEIVE: usize = 4 * (MTU - 40);
const SEND: usize = 1024;
/// One connection per server, and one more for the terminal of a `ws://` server.
const CONNECTIONS: usize = MAX_CONCURRENT_SERVERS + 1;
const ALL_BUFFERS: usize = (RECEIVE + SEND) * CONNECTIONS;
/// For an update, as much as fits into the memory of all of them.
const RECEIVE_ALONE: usize = ALL_BUFFERS - SEND;
static BUFFERS: Room<ALL_BUFFERS, CONNECTIONS> = Room::new();

/// The buffers of a TCP connection.
pub enum TcpBuffers {
    One(Held<'static, [u8; RECEIVE], [u8; SEND]>),
    Alone(Held<'static, [u8; RECEIVE_ALONE], [u8; SEND]>),
}

impl TcpBuffers {
    /// `None` while there are as many connections as there may be.
    pub fn one() -> Option<Self> {
        BUFFERS.any()?.hold(|| [0; RECEIVE], || [0; SEND]).map(Self::One)
    }

    /// Larger ones, unless there is any other connection.
    #[expect(clippy::large_stack_arrays, reason = "it is made where it stays")]
    pub fn alone() -> Option<Self> {
        BUFFERS.all()?.hold(|| [0; RECEIVE_ALONE], || [0; SEND]).map(Self::Alone)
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

/// [`TcpBuffers`] for a connection through Tailscale, which gives them back when it is gone.
#[expect(unsafe_code, reason = "the connection knows how long it needs them")]
pub const LENDER: Lender = Lender {
    lend: || {
        let mut held = BUFFERS.any()?.hold(|| [0; RECEIVE], || [0; SEND])?;
        let (receive, send) = held.both();
        // SAFETY: they stay where they are, and as `held` is forgotten nobody else gets them until
        // they are given back.
        let (receive, send): (&'static mut [u8], &'static mut [u8]) = unsafe {
            (
                core::slice::from_raw_parts_mut(receive.as_mut_ptr(), RECEIVE),
                core::slice::from_raw_parts_mut(send.as_mut_ptr(), SEND),
            )
        };
        let which = held.part();
        core::mem::forget(held);
        Some(Lent { receive, send, which })
    },
    // SAFETY: the library does this when the connection with the buffers is gone.
    give_back: |which| unsafe { BUFFERS.free(which) },
};

/// Tailscale is on, so nobody else gets it.
static FOR_TAILSCALE: AtomicBool = AtomicBool::new(false);
/// A sync waits until the relays are out.
static FOR_SYNC: AtomicBool = AtomicBool::new(false);

pub fn give_to_tailscale(on: bool) {
    FOR_TAILSCALE.store(on, Relaxed);
}

/// Waits until Tailscale has stopped.
pub async fn without_tailscale() {
    while FOR_TAILSCALE.load(Relaxed) {
        Timer::after_millis(20).await;
    }
}

/// `None` while Tailscale is on, or something else decompresses.
pub fn inflater() -> Option<Inflater> {
    if FOR_TAILSCALE.load(Relaxed) { None } else { Inflater::new(ROOM.all()?) }
}

/// The room for Tailscale.
pub struct Shared;

pub struct Part(Space<'static>);

impl runtime::Space for Part {
    type Placed<'s, T: 's> = Placed<'s, T>;

    fn place<T>(&self, make: impl FnOnce() -> T) -> Option<Pin<Placed<'_, T>>> {
        self.0.place(make)
    }
}

impl runtime::Room for Shared {
    type Space<'r> = Part;

    async fn relay(&self, which: usize) -> Part {
        loop {
            if !FOR_SYNC.load(Relaxed)
                && let Some(space) = ROOM.part(which)
            {
                return Part(space);
            }
            Timer::after_millis(20).await;
        }
    }

    async fn wanted(&self) {
        while !FOR_SYNC.load(Relaxed) {
            Timer::after_millis(50).await;
        }
    }

    async fn sync(&self) -> Part {
        /// Also when the sync is given up.
        struct Asking;
        impl Drop for Asking {
            fn drop(&mut self) {
                FOR_SYNC.store(false, Relaxed);
            }
        }
        FOR_SYNC.store(true, Relaxed);
        let _asking = Asking;
        loop {
            if let Some(space) = ROOM.all() {
                return Part(space);
            }
            Timer::after_millis(5).await;
        }
    }
}
