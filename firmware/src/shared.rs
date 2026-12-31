//! What both the app and the tasks below it use. The app runs in an interrupt (see [`crate::front`]), so it
//! may start while a task is in the middle of anything, but not the other way round. So a task holds the
//! app back while it has one of these, for which it must not take long, and the app just goes on.

#![expect(unsafe_code, reason = "it changes which interrupts may come")]

use core::cell::{Cell, Ref, RefCell, RefMut};
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicU8, Ordering::Relaxed};

use cortex_m::peripheral::SCB;
use cortex_m::peripheral::scb::VectActive;
use cortex_m::register::basepri;
use embassy_rp::interrupt::Priority;
use embassy_sync::blocking_mutex::raw::RawMutex;

/// The lowest that there is among those that interrupts use, so that all others can interrupt the app.
pub const FRONT_PRIORITY: Priority = Priority::P3;

/// How many [`Quiet`]s the tasks have.
static QUIET: AtomicU8 = AtomicU8::new(0);

/// Holds the app back while this is there, unless it is the app that has it. Only for Core 0.
struct Quiet(PhantomData<*const ()>);

impl Quiet {
    fn new() -> Self {
        if is_task() {
            QUIET.store(QUIET.load(Relaxed) + 1, Relaxed);
            // SAFETY: it only keeps interrupts from coming that would otherwise.
            unsafe { basepri::write(FRONT_PRIORITY as u8) };
        }
        Self(PhantomData)
    }
}

impl Drop for Quiet {
    fn drop(&mut self) {
        if is_task() {
            let left = QUIET.load(Relaxed) - 1;
            QUIET.store(left, Relaxed);
            if left == 0 {
                // SAFETY: nobody else uses this register, and nothing needs the app to wait any more.
                unsafe { basepri::write(0) };
            }
        }
    }
}

/// Does something that has several parts for the app, so that it does not see only some of them.
pub fn at_once<R>(work: impl FnOnce() -> R) -> R {
    let _quiet = Quiet::new();
    work()
}

/// Whether this is a task, and not the app or another interrupt.
pub fn is_task() -> bool {
    SCB::vect_active() == VectActive::ThreadMode
}

/// A [`RefCell`] for both.
pub struct Shared<T: ?Sized>(RefCell<T>);

impl<T> Shared<T> {
    pub const fn new(value: T) -> Self {
        Self(RefCell::new(value))
    }

    pub fn borrow(&self) -> Held<Ref<'_, T>> {
        let quiet = Quiet::new();
        Held { value: self.0.borrow(), _quiet: quiet }
    }

    pub fn borrow_mut(&self) -> Held<RefMut<'_, T>> {
        let quiet = Quiet::new();
        Held { value: self.0.borrow_mut(), _quiet: quiet }
    }
}

/// What is in a [`Shared`]. Clippy sees to it that nobody has it while waiting.
pub struct Held<R> {
    // This goes first.
    value: R,
    _quiet: Quiet,
}

impl<R: Deref> Deref for Held<R> {
    type Target = R::Target;

    fn deref(&self) -> &R::Target {
        &self.value
    }
}

impl<R: DerefMut> DerefMut for Held<R> {
    fn deref_mut(&mut self) -> &mut R::Target {
        &mut self.value
    }
}

/// A [`Cell`] for both.
pub struct SharedCell<T>(Cell<T>);

impl<T> SharedCell<T> {
    pub const fn new(value: T) -> Self {
        Self(Cell::new(value))
    }

    pub fn set(&self, value: T) {
        self.replace(value);
    }

    pub fn replace(&self, value: T) -> T {
        let _quiet = Quiet::new();
        self.0.replace(value)
    }

    pub fn get(&self) -> T
    where
        T: Copy,
    {
        let _quiet = Quiet::new();
        self.0.get()
    }

    pub fn take(&self) -> T
    where
        T: Default,
    {
        self.replace(T::default())
    }

    /// Changes it, with nobody in between. Returns what it was.
    pub fn update(&self, change: impl FnOnce(T) -> T) -> T
    where
        T: Copy,
    {
        let _quiet = Quiet::new();
        let before = self.0.get();
        self.0.set(change(before));
        before
    }
}

/// For signals, channels and pipes that both use.
pub struct SharedRawMutex(PhantomData<*const ()>);

// SAFETY: it is for Core 0 only, as it is not `Sync`. There, only the app comes in between, and a `Quiet`
// holds that back. Nothing else interrupts the app.
unsafe impl RawMutex for SharedRawMutex {
    const INIT: Self = Self(PhantomData);

    fn lock<R>(&self, work: impl FnOnce() -> R) -> R {
        let _quiet = Quiet::new();
        work()
    }
}
