//! Core 1 runs one piece of work at a time: it draws the terminal and the history for the app, and
//! verifies the certificates of Tailscale's servers. Core 0 goes on with everything else meanwhile, as
//! those only await the result: Wi-Fi, TCP, SSH, Tailscale and the keyboard.
//!
//! Feeding the terminal stays on Core 0, as that can take 23 KiB of stack.

use core::cell::UnsafeCell;
use core::future::poll_fn;
use core::ptr::{addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{AtomicU8, Ordering};
use core::task::Poll;

use embassy_rp::Peri;
use embassy_rp::multicore::{Stack, spawn_core1};
use embassy_rp::peripherals::CORE1;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_sync::waitqueue::AtomicWaker;

/// The upper 8 KiB are SRAM8 and SRAM9. By the frames of all functions that they call, drawing takes at
/// most 6 KiB, and certificates 8.6 KiB. The board faults if it is too little, and the emulator tells
/// `scripts/test.sh` and `scripts/test-tailscale/run.sh`.
const STACK_SIZE: usize = 10 * 1024;
#[unsafe(link_section = ".core1_stack")]
pub static mut CORE1_STACK: Stack<STACK_SIZE> = Stack::new();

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

// Safety: `state` says which core may use `work`.
unsafe impl Sync for Job {}

static JOB: Job = Job {
    state: AtomicU8::new(IDLE),
    work: UnsafeCell::new(None),
    done: AtomicWaker::new(),
};

/// To be called once, before any [`run`].
pub fn start(core1: Peri<'static, CORE1>) {
    spawn_core1(core1, unsafe { &mut *addr_of_mut!(CORE1_STACK) }, || {
        loop {
            if JOB.state.load(Ordering::Acquire) != POSTED {
                cortex_m::asm::wfe();
                continue;
            }
            if let Some((call, data)) = unsafe { *JOB.work.get() } {
                unsafe { call(data) };
            }
            JOB.state.store(DONE, Ordering::Release);
            JOB.done.wake();
        }
    });
}

/// Resets Core 1, which then waits in the boot ROM. No [`run`] may follow.
pub fn stop() {
    const PSM_FRCE_OFF: *mut u32 = 0x4001_8004 as *mut u32;
    const PROC1: u32 = 1 << 24;
    unsafe {
        write_volatile(PSM_FRCE_OFF, read_volatile(PSM_FRCE_OFF) | PROC1);
        while read_volatile(PSM_FRCE_OFF) & PROC1 == 0 {}
        // This outlives a restart by the watchdog, and the boot ROM of the RP2350 A2 hangs if it
        // is not 0 then (erratum RP2350-E19).
        write_volatile(PSM_FRCE_OFF, read_volatile(PSM_FRCE_OFF) & !PROC1);
    }
}

/// Waits until Core 1 is done with what belongs to [`run`], also if that is dropped halfway.
struct Posted;

impl Drop for Posted {
    fn drop(&mut self) {
        while JOB.state.load(Ordering::Acquire) != DONE {
            core::hint::spin_loop();
        }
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
    let _turn = TURN.lock().await;
    unsafe { hand_over(work) }.await
}

/// Like [`run`], but does the work here if Core 1 is busy.
///
/// # Safety
/// As for [`run`].
pub async unsafe fn run_or_do<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    match TURN.try_lock() {
        Ok(_turn) => unsafe { hand_over(work) }.await,
        Err(_) => work(),
    }
}

async unsafe fn hand_over<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    unsafe fn call<F: FnOnce() -> R, R>(slot: *mut ()) {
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
        unsafe { *JOB.work.get() = Some(erased(&slot)) };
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
