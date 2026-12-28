//! Memory that the relays of Tailscale, its login, and what decompresses take turns with, as there is
//! not enough for all of them at once.

use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use embassy_time::Timer;
use pico_term_core::rex_output::Inflater;
use pico_term_core::room::{Placed, Room, Space};
use tailfeather_reactor::runtime;

/// Two relays with 38 KiB each, or a sync, or an [`Inflater`].
pub const SIZE: usize = 78 * 1024;
static ROOM: Room<SIZE> = Room::new();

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
                && let Some(space) = ROOM.half(which)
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
