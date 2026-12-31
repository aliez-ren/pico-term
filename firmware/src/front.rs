//! Runs the app and the keyboard above all other tasks of Core 0. A handshake or the certificates of one
//! connection can take half a second in one piece. The app is in an interrupt, which comes in between,
//! so that keys and the screen do not wait for that.
//!
//! Both have the same stack. The app starts only once there is enough of it left, for which it has to
//! wait a moment while a task is deep in its work.
//!
//! Much output would keep it busy for long, while nobody takes the packets that come in. So it lets the
//! tasks have a [`turn`] now and then.

#![expect(unsafe_code, reason = "the app runs in an interrupt")]

use core::future::poll_fn;
use core::pin::Pin;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering::Relaxed};
use core::task::Poll;

use embassy_executor::SendSpawner;
use embassy_futures::yield_now;
use embassy_rp::executor::InterruptExecutor;
use embassy_rp::interrupt;
use embassy_rp::interrupt::{InterruptExt, SWI_IRQ_0, TIMER0_IRQ_1};
use embassy_rp::pac;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_sync::waitqueue::AtomicWaker;
use embassy_time::{Duration, with_timeout};

use crate::crash::STACK_END;
use crate::shared::FRONT_PRIORITY;

/// By the frames of all functions that it calls, the app takes at most 20 KiB, and 31 KiB to decode the
/// snapshot of a terminal. Those of other interrupts come on top.
const STACK: usize = 21 * 1024;
const STACK_TO_DECODE: usize = 32 * 1024;
/// How much has to be left.
static NEEDS: AtomicUsize = AtomicUsize::new(STACK);

static EXECUTOR: InterruptExecutor = InterruptExecutor::new();

#[interrupt]
fn SWI_IRQ_0() {
    let left = cortex_m::register::msp::read() as usize - STACK_END;
    if left < NEEDS.load(Relaxed) {
        look_again();
        return;
    }
    // SAFETY: this is the interrupt, which `start` enables once the executor is there.
    unsafe { EXECUTOR.on_interrupt() };
}

/// Which one of the timer has the app look again. That of `embassy_time` is the first.
const ALARM: usize = 1;

/// Has the interrupt come again in half a millisecond.
fn look_again() {
    const PAUSE_US: u32 = 500;
    let now = pac::TIMER0.timerawl().read();
    pac::TIMER0.alarm(ALARM).write_value(now.wrapping_add(PAUSE_US));
}

#[interrupt]
fn TIMER0_IRQ_1() {
    pac::TIMER0.intr().write(|alarms| alarms.set_alarm(ALARM, true));
    SWI_IRQ_0.pend();
}

/// What the app has to decode next needs more of the stack, or not any more. Waits until there is enough.
pub async fn decodes(on: bool) {
    let needs = if on { STACK_TO_DECODE } else { STACK };
    if NEEDS.swap(needs, Relaxed) < needs {
        // The interrupt looks at it.
        yield_now().await;
    }
}

/// How long the app waits for a turn of the tasks at most, as a handshake would take longer.
const TURN_WITHIN: Duration = Duration::from_millis(4);

/// When the last turn ended, in microseconds.
static LAST_TURN: AtomicU32 = AtomicU32::new(0);
/// A packet takes some tasks several steps, so all of them can go on so many times in a turn. While they
/// have nothing to do that takes microseconds.
const ROUNDS_PER_TURN: u8 = 16;
/// How often the task of [`take_turns`] still has to come by until the turn is over.
static ROUNDS: AtomicU8 = AtomicU8::new(0);
static TASKS: AtomicWaker = AtomicWaker::new();
static APP: AtomicWaker = AtomicWaker::new();

/// For the app, between two parts of something that is not urgent. Lets the tasks go on with what they have
/// to do, if the last time was so long ago.
pub async fn turn(every: Duration) {
    let now = || pac::TIMER0.timerawl().read();
    if u64::from(now().wrapping_sub(LAST_TURN.load(Relaxed))) < every.as_micros() {
        return;
    }
    ROUNDS.store(ROUNDS_PER_TURN, Relaxed);
    TASKS.wake();
    let ended = poll_fn(|cx| {
        APP.register(cx.waker());
        if ROUNDS.load(Relaxed) == 0 { Poll::Ready(()) } else { Poll::Pending }
    });
    let _ = with_timeout(TURN_WITHIN, ended).await;
    LAST_TURN.store(now(), Relaxed);
}

/// To be run once, by a task.
pub async fn take_turns() -> ! {
    poll_fn(|cx| {
        TASKS.register(cx.waker());
        // The app may start the next turn at any point.
        match ROUNDS.try_update(Relaxed, Relaxed, |rounds| rounds.checked_sub(1)) {
            Ok(1) => APP.wake(),
            Ok(_) => cx.waker().wake_by_ref(),
            Err(_) => {}
        }
        Poll::Pending
    })
    .await
}

/// Work for the app's interrupt.
struct Work(NonNull<dyn Future<Output = ()>>);

// SAFETY: `run` sees to it that nobody else uses the future meanwhile.
unsafe impl Send for Work {}

static WORK: Signal<CriticalSectionRawMutex, Work> = Signal::new();
static DONE: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// To be called once. What it returns is for tasks that run there, too.
pub fn start() -> SendSpawner {
    critical_section::with(|_| pac::TIMER0.inte().modify(|alarms| alarms.set_alarm(ALARM, true)));
    // SAFETY: what they do is above, and fits their priorities.
    unsafe { TIMER0_IRQ_1.enable() };
    SWI_IRQ_0.set_priority(FRONT_PRIORITY);
    let spawner = EXECUTOR.start(SWI_IRQ_0);
    spawner.spawn(front_task().expect("there is one"));
    spawner
}

#[embassy_executor::task]
async fn front_task() -> ! {
    loop {
        let Work(mut work) = WORK.wait().await;
        // SAFETY: `run` keeps the future where it is until this is `DONE`.
        unsafe { Pin::new_unchecked(work.as_mut()) }.await;
        DONE.signal(());
    }
}

/// Does the work there, while the tasks go on.
///
/// # Safety
/// All that the work has in common with a task has to be [`crate::shared`], or fit for interrupts. The
/// future of this may not be dropped before it is done.
pub async unsafe fn run(work: Pin<&mut dyn Future<Output = ()>>) {
    // SAFETY: it stays where it is.
    let work: *mut dyn Future<Output = ()> = unsafe { work.get_unchecked_mut() };
    #[expect(clippy::transmute_ptr_to_ptr, reason = "a cast cannot change the lifetime")]
    // SAFETY: only that changes, and this waits until nobody uses it any more.
    let work: *mut (dyn Future<Output = ()> + 'static) = unsafe { core::mem::transmute(work) };
    DONE.reset();
    WORK.signal(Work(NonNull::new(work).expect("it was a reference")));
    DONE.wait().await;
}
