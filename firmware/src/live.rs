//! The one stream of terminal output that is open, on its way from the server to the app, and what the
//! user types on its way back.

use embassy_sync::pipe::Pipe;
use embassy_sync::signal::Signal;
use pico_term_vt::num::to_u32;

use crate::shared::{SharedCell, SharedRawMutex, at_once};

/// Terminal output held in SRAM. Little builds up until the app's queue in PSRAM is full: the app
/// empties this into it faster than output arrives.
const OUTPUT: usize = 8 * 1024;
/// More than the app sends at a time.
const INPUT: usize = 1024;

/// herdr-core sends at most 256 KiB of a stream that we did not say to have consumed. It hears of
/// it in steps of this size.
pub const CREDIT_STEP: u32 = 32 * 1024;

pub struct Live {
    /// Whose stream it is.
    slot: SharedCell<Option<usize>>,
    output: Pipe<SharedRawMutex, OUTPUT>,
    /// The app took some of it.
    taken: Signal<SharedRawMutex, ()>,
    /// No more follows.
    ended: SharedCell<bool>,
    /// Some was dropped. All of it is until the stream is closed, as a new snapshot has to replace it.
    lost: SharedCell<bool>,
    /// Bytes of history that were dropped on arrival.
    dropped_history: SharedCell<usize>,
    /// Bytes that the app took and herdr-core does not know of yet.
    consumed: SharedCell<u32>,
    /// Set when they reach [`CREDIT_STEP`].
    pub credit: Signal<SharedRawMutex, ()>,
    pub input: Pipe<SharedRawMutex, INPUT>,
}

/// What the app does with it.
impl Live {
    pub const fn new() -> Self {
        Self {
            slot: SharedCell::new(None),
            output: Pipe::new(),
            taken: Signal::new(),
            ended: SharedCell::new(false),
            lost: SharedCell::new(false),
            dropped_history: SharedCell::new(0),
            consumed: SharedCell::new(0),
            credit: Signal::new(),
            input: Pipe::new(),
        }
    }

    pub fn slot(&self) -> Option<usize> {
        self.slot.get()
    }

    /// Moves output to `out`, if there is any. Returns how much.
    pub fn take(&self, out: &mut [u8]) -> usize {
        let len = self.output.try_read(out).unwrap_or(0);
        self.taken.signal(());
        len
    }

    /// Waits for output. Dropping this future loses nothing.
    pub async fn read(&self, out: &mut [u8]) -> usize {
        let len = self.output.read(out).await;
        self.taken.signal(());
        len
    }

    /// Whether there is no output any more, and there will be none.
    pub fn has_ended(&self) -> bool {
        self.ended.get() && self.output.is_empty()
    }

    pub fn is_lost(&self) -> bool {
        self.lost.get()
    }

    pub fn dropped_history(&self) -> usize {
        self.dropped_history.get()
    }

    /// Notes that the app took so many bytes.
    pub fn consume(&self, bytes: usize) {
        let before = self.consumed.update(|consumed| consumed.saturating_add(to_u32(bytes)));
        if before.saturating_add(to_u32(bytes)) >= CREDIT_STEP {
            self.credit.signal(());
        }
    }

    /// What herdr-core has to hear of, if it is enough.
    pub fn take_credit(&self) -> Option<u32> {
        (self.consumed.get() >= CREDIT_STEP).then(|| self.consumed.take())
    }

    /// Drops all of it. What the worker still sends of the stream goes nowhere.
    pub fn close(&self) {
        self.open(None);
    }

    fn open(&self, slot: Option<usize>) {
        at_once(|| {
            self.slot.set(slot);
            self.output.clear();
            self.input.clear();
            self.ended.set(false);
            self.lost.set(false);
            self.dropped_history.set(0);
            self.consumed.set(0);
            self.taken.signal(());
        });
    }
}

/// What the worker of a slot does with it. That is nothing if the stream is of another one by now.
#[derive(Clone, Copy)]
pub struct Output<'a> {
    pub live: &'a Live,
    pub slot: usize,
}

impl Output<'_> {
    pub fn is_open(self) -> bool {
        self.live.slot.get() == Some(self.slot)
    }

    pub fn open(self) {
        self.live.open(Some(self.slot));
    }

    pub fn close(self) {
        self.if_open(Live::close);
    }

    /// How much fits. There is always room for what is dropped.
    pub fn room(self) -> usize {
        if self.is_open() && !self.live.lost.get() {
            self.live.output.free_capacity()
        } else {
            usize::MAX
        }
    }

    /// Waits until so much fits.
    pub async fn has_room(self, bytes: usize) {
        while self.room() < bytes {
            self.live.taken.wait().await;
        }
    }

    pub fn push(self, mut bytes: &[u8]) {
        self.if_open(|live| {
            if live.lost.get() {
                return;
            }
            if bytes.len() > live.output.free_capacity() {
                self.lose();
                return;
            }
            // In two parts where the memory of it ends.
            while let Ok(len) = live.output.try_write(bytes) {
                bytes = &bytes[len..];
                if bytes.is_empty() {
                    return;
                }
            }
        });
    }

    /// Nor may the app close it meanwhile.
    fn if_open(self, work: impl FnOnce(&Live)) {
        at_once(|| {
            if self.is_open() {
                work(self.live);
            }
        });
    }

    pub fn set_dropped_history(self, bytes: usize) {
        self.if_open(|live| live.dropped_history.set(bytes));
    }

    /// Drops the output that the app did not take in time.
    pub fn lose(self) {
        self.if_open(|live| {
            live.output.clear();
            live.lost.set(true);
        });
    }

    /// Tells the app, after all the output, that there is no more.
    pub fn end(self) {
        self.if_open(|live| live.ended.set(true));
    }
}
