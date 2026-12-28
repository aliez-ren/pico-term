//! The memory that the connections to servers, the relays of Tailscale and its login share, see
//! [`pico_term_core::stage`].

use pico_term_core::psram::STAGE_PSRAM_AREA;
use pico_term_core::rex_output::{self, INFLATER_BYTES, StagedMemory};
use pico_term_core::stage;
use static_cell::ConstStaticCell;
use tailfeather_reactor::runtime;

use crate::core1;
use crate::hw::SharedPsram;
use crate::server_pool::MAX_CONCURRENT_SERVERS;

const SYNC: usize = 0;
const RELAYS: usize = 1;
const INFLATER: usize = 3;
const SERVERS: usize = 4;
const USERS: usize = SERVERS + MAX_CONCURRENT_SERVERS;

// A server, its relay, and what decompresses its output are there at the same time, so that nothing has
// to move while they are busy. The other servers take the place of the first one when they have something
// to do, the second relay that of the first, and a sync, which is short, that of all of them.
const RELAY_BYTES: usize = 34 * 1024;
const INFLATER_AT: usize = RELAY_BYTES;
const SERVER_AT: usize = INFLATER_AT + INFLATER_BYTES.next_multiple_of(16);
const SERVER_BYTES: usize = 71 * 256;
const SIZE: usize = SERVER_AT + SERVER_BYTES;

// `Stage::new` would only say so on the device.
const _: () = {
    let relays = (INFLATER - RELAYS) * RELAY_BYTES;
    let servers = MAX_CONCURRENT_SERVERS * SERVER_BYTES;
    let all = SIZE + relays + (SERVER_AT - INFLATER_AT) + servers;
    assert!(all <= STAGE_PSRAM_AREA.end - STAGE_PSRAM_AREA.start, "too much for the PSRAM");
};

type Stage = stage::Stage<'static, SharedPsram, USERS>;
type Space = stage::Space<'static, SharedPsram, USERS>;
pub type InflaterMemory = StagedMemory<'static, SharedPsram, USERS>;
pub type Inflater = rex_output::Inflater<InflaterMemory>;

/// Belongs to Core 0.
#[derive(Clone, Copy)]
pub struct SharedStage(&'static Stage);

impl SharedStage {
    /// To be called once.
    pub fn new(psram: SharedPsram) -> Self {
        static MEMORY: ConstStaticCell<stage::Memory<SIZE>> =
            ConstStaticCell::new(stage::Memory::new());
        static WAKES: [stage::Wake; USERS] = [const { stage::Wake::new() }; USERS];
        static STAGE: static_cell::StaticCell<Stage> = static_cell::StaticCell::new();
        let places = core::array::from_fn(|user| match user {
            SYNC => 0..SIZE,
            INFLATER => INFLATER_AT..SERVER_AT,
            RELAYS..INFLATER => 0..RELAY_BYTES,
            _ => SERVER_AT..SIZE,
        });
        let memory = MEMORY.take();
        Self(STAGE.init_with(|| {
            Stage::new(memory, psram, STAGE_PSRAM_AREA, places, &WAKES, core1::is_working)
        }))
    }

    /// For the connection to a server. `None` if it is taken, or there is no PSRAM.
    pub fn server(self, slot: usize) -> Option<ServerSpace> {
        self.0.space(SERVERS + slot).map(ServerSpace)
    }

    /// `None` while something else decompresses, or without a PSRAM.
    pub fn inflater(self) -> Option<Inflater> {
        Inflater::new(self.0.space(INFLATER)?)
    }
}

pub struct ServerSpace(Space);

impl ServerSpace {
    /// Runs the connection there, which has to fit.
    pub async fn run<F: Future>(&self, make: impl FnOnce() -> F) -> F::Output {
        const { assert!(size_of::<F>() <= SERVER_BYTES, "a server needs more") };
        self.0.place(make).expect("nothing else is there").await
    }
}

pub struct TailscaleSpace(Space);

impl runtime::Space for TailscaleSpace {
    #[expect(unsafe_code, reason = "the library only uses it in what runs there")]
    fn place<T>(&self, make: impl FnOnce() -> T) -> Option<&mut T> {
        // SAFETY: the library promises that.
        unsafe { self.0.keep(make) }
    }

    async fn run<F: Future>(&self, make: impl FnOnce() -> F) -> Option<F::Output> {
        Some(self.0.place(make)?.await)
    }
}

impl runtime::Room for SharedStage {
    type Space<'r> = TailscaleSpace;

    fn relay(&self, which: usize) -> Option<TailscaleSpace> {
        self.0.space(RELAYS + which).map(TailscaleSpace)
    }

    fn sync(&self) -> Option<TailscaleSpace> {
        self.0.space(SYNC).map(TailscaleSpace)
    }
}
