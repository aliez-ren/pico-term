//! Core 1 runs one piece of work at a time: it draws the terminal and the history for the app, moves
//! the start screen, and verifies the certificates of servers. Core 0 goes on with everything else
//! meanwhile, as those only await the result: the app and the keyboard, and below them (see
//! [`front`](crate::front)) Wi-Fi, TCP, SSH and Tailscale.
//!
//! Feeding the terminal stays on Core 0, as that can take 23 KiB of stack.

#![expect(
    unsafe_code,
    reason = "the work and its result go from one core to the other through a pointer"
)]

use core::cell::UnsafeCell;
use core::future::poll_fn;
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use core::task::Poll;

use embassy_rp::Peri;
use embassy_rp::multicore::{Stack, spawn_core1};
use embassy_rp::peripherals::CORE1;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_sync::waitqueue::AtomicWaker;

use crate::shared::is_task;
use crate::usb_ram;

/// The upper 8 KiB are SRAM8 and SRAM9. By the frames of all functions that they call, drawing takes at
/// most 6 KiB, and certificates 8.6 KiB. The board faults if it is too little, and the emulator tells
/// `scripts/test.sh` and `scripts/test-tailscale/run.sh`.
const STACK_SIZE: usize = 10 * 1024;
#[unsafe(link_section = ".core1_stack")]
static mut CORE1_STACK: Stack<STACK_SIZE> = Stack::new();

const IDLE: u8 = 0;
const POSTED: u8 = 1;
const DONE: u8 = 2;

type Work = (unsafe fn(*mut ()), *mut ());

struct Job {
    state: AtomicU8,
    /// Core 0 writes it before [`POSTED`], and Core 1 reads it after.
    work: UnsafeCell<Option<Work>>,
    done: AtomicWaker,
}

// SAFETY: `state` says which core may use `work`.
unsafe impl Sync for Job {}

static JOB: Job =
    Job { state: AtomicU8::new(IDLE), work: UnsafeCell::new(None), done: AtomicWaker::new() };

/// To be called once, before any [`run`].
pub fn start(core1: Peri<'static, CORE1>) {
    // SAFETY: only this uses it, and only once, as there is only one `CORE1`.
    let stack = unsafe { &mut *addr_of_mut!(CORE1_STACK) };
    spawn_core1(core1, stack, || {
        usb_ram::map();
        loop {
            if JOB.state.load(Ordering::Acquire) != POSTED {
                cortex_m::asm::wfe();
                continue;
            }
            // SAFETY: it is `POSTED`, so Core 0 has written it and leaves it alone.
            if let Some((call, data)) = unsafe { *JOB.work.get() } {
                // SAFETY: `hand_over` made both for each other, and waits until this is `DONE`.
                unsafe { call(data) };
            }
            JOB.state.store(DONE, Ordering::Release);
            JOB.done.wake();
        }
    });
}

/// Whether it still works with what a task gave to [`run`]. What the app does there has nothing that belongs
/// to a task.
pub fn is_working() -> bool {
    JOB.state.load(Ordering::Acquire) == POSTED
        && IS_OF_TASK.load(Ordering::Relaxed)
        && !IS_ASIDE.load(Ordering::Relaxed)
}

/// Whether [`run`] starts at once, if it is called before anything else runs on this core.
pub fn is_free() -> bool {
    WAITING.load(Ordering::Relaxed) == 0 && TURN.try_lock().is_ok()
}

/// So many [`run`]s wait for their turn.
static WAITING: AtomicU8 = AtomicU8::new(0);
/// Nobody wants the result of the work any more.
static IS_DROPPED: AtomicBool = AtomicBool::new(false);
/// A task gave the work, and not the app.
static IS_OF_TASK: AtomicBool = AtomicBool::new(false);
/// The work is that of [`run_aside`].
static IS_ASIDE: AtomicBool = AtomicBool::new(false);

/// Whether what [`run_aside`] got should end.
pub fn is_wanted() -> bool {
    WAITING.load(Ordering::Relaxed) != 0 || IS_DROPPED.load(Ordering::Relaxed)
}

/// Waits until Core 1 is done with what belongs to [`run`], also if that is dropped halfway.
struct Posted;

impl Drop for Posted {
    fn drop(&mut self) {
        IS_DROPPED.store(true, Ordering::Relaxed);
        while JOB.state.load(Ordering::Acquire) != DONE {
            core::hint::spin_loop();
        }
        IS_DROPPED.store(false, Ordering::Relaxed);
        JOB.state.store(IDLE, Ordering::Relaxed);
    }
}

/// Belongs to whoever has work for Core 1.
static TURN: Mutex<CriticalSectionRawMutex, ()> = Mutex::new(());

/// Has Core 1 do the work, once it is done with that of others, and lets the other tasks of this core
/// run meanwhile.
///
/// # Safety
/// The future may be dropped at any time, but not forgotten: Core 1 uses what is in it.
pub async unsafe fn run<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    let waiting = Raised::new(&WAITING);
    let _turn = TURN.lock().await;
    drop(waiting);
    // SAFETY: the caller promises the same.
    unsafe { hand_over(work) }.await
}

/// One more, as long as this is there.
struct Raised(&'static AtomicU8);

impl Raised {
    fn new(count: &'static AtomicU8) -> Self {
        count.fetch_add(1, Ordering::Relaxed);
        Self(count)
    }
}

impl Drop for Raised {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Like [`run`], for work that lasts, but ends as soon as it sees that this [`is_wanted`]. It may not
/// use anything that belongs to a task, see [`is_working`].
///
/// # Safety
/// As for [`run`].
pub async unsafe fn run_aside<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    struct Aside;

    impl Drop for Aside {
        fn drop(&mut self) {
            IS_ASIDE.store(false, Ordering::Relaxed);
        }
    }

    let _turn = TURN.lock().await;
    IS_ASIDE.store(true, Ordering::Relaxed);
    let _aside = Aside;
    // SAFETY: the caller promises the same.
    unsafe { hand_over(work) }.await
}

/// Like [`run`], but does the work here if Core 1 is busy.
///
/// # Safety
/// As for [`run`].
pub async unsafe fn run_or_do<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    match TURN.try_lock() {
        // SAFETY: the caller promises the same.
        Ok(_turn) => unsafe { hand_over(work) }.await,
        Err(_) => work(),
    }
}

/// That nobody else gets a turn any more.
pub struct LastTurn(());

/// Waits until Core 1 is done with the work of all others. No [`run`] may follow, as it would wait
/// forever.
pub async fn last_turn() -> LastTurn {
    core::mem::forget(TURN.lock().await);
    LastTurn(())
}

/// Has Core 1 do `work` with `data` from now on.
///
/// This does not reset Core 1 for that: starting it again with `spawn_core1` hangs if its boot ROM
/// empties the FIFO only after the first word is there.
///
/// # Safety
/// `work` has to do with the `data`, which nobody else may use any more.
pub unsafe fn give_to(_turn: LastTurn, work: unsafe fn(*mut ()) -> !, data: *mut ()) {
    struct Given(unsafe fn(*mut ()) -> !, *mut ());

    /// # Safety
    /// `given` has to be a [`Given`] that stays.
    unsafe fn call(given: *mut ()) {
        // SAFETY: the caller promises it, and that of `give_to` the rest.
        unsafe {
            let Given(work, data) = &*given.cast::<Given>();
            work(*data)
        }
    }

    static GIVEN: SyncCell = SyncCell(UnsafeCell::new(None));
    struct SyncCell(UnsafeCell<Option<Given>>);
    // SAFETY: only the one who has the turn uses it, and nobody has it again.
    unsafe impl Sync for SyncCell {}

    // SAFETY: it is the last turn, so Core 1 is `IDLE`, and leaves both alone.
    unsafe {
        let given = (*GIVEN.0.get()).insert(Given(work, data));
        *JOB.work.get() = Some((call, (&raw mut *given).cast()));
    }
    JOB.state.store(POSTED, Ordering::Release);
    cortex_m::asm::sev();
}

/// # Safety
/// As for [`run`].
async unsafe fn hand_over<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    /// # Safety
    /// `slot` has to be from `erased` with the same types, and used by nobody else.
    unsafe fn call<F: FnOnce() -> R, R>(slot: *mut ()) {
        // SAFETY: the caller promises it.
        let (work, result) = unsafe { &mut *slot.cast::<(Option<F>, Option<R>)>() };
        *result = work.take().map(|work| work());
    }
    fn erased<F: FnOnce() -> R, R>(slot: &UnsafeCell<(Option<F>, Option<R>)>) -> Work {
        (call::<F, R>, slot.get().cast())
    }

    assert_eq!(JOB.state.load(Ordering::Relaxed), IDLE, "Core 1 is busy");
    // Core 0 does not look at this again before Core 1 is done.
    let slot = UnsafeCell::new((Some(work), None));
    let posted = {
        // SAFETY: it is `IDLE`, so Core 1 leaves it alone.
        unsafe { *JOB.work.get() = Some(erased(&slot)) };
        IS_OF_TASK.store(is_task(), Ordering::Relaxed);
        JOB.state.store(POSTED, Ordering::Release);
        cortex_m::asm::sev();
        Posted
    };
    poll_fn(|cx| {
        JOB.done.register(cx.waker());
        if JOB.state.load(Ordering::Acquire) == DONE { Poll::Ready(()) } else { Poll::Pending }
    })
    .await;
    drop(posted);
    slot.into_inner().1.expect("Core 1 did the work")
}
