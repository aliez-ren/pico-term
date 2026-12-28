//! Memory that large tasks share. Each has its place there and one in the PSRAM, and is only in the
//! memory while it runs: whoever comes next moves it out, and it moves back in before it goes on.
//!
//! It always comes back to the same address, so what points to something in it is right again. But
//! nothing may write to it while it does not run: no DMA, no interrupt, and no other task. So the
//! buffers of sockets have to be elsewhere.

#![expect(unsafe_code, reason = "it says what is in the memory, and when")]

use core::cell::{Cell, RefCell};
use core::future::poll_fn;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ops::Range;
use core::pin::Pin;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, Ordering::AcqRel, Ordering::Release};
use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

use critical_section::Mutex;

use crate::psram::PsramStore;

const ALIGN: usize = 16;

/// The memory of a [`Stage`].
#[repr(C, align(16))]
pub struct Memory<const N: usize>(MaybeUninit<[u8; N]>);

impl<const N: usize> Memory<N> {
    #[must_use]
    pub const fn new() -> Self {
        Self(MaybeUninit::uninit())
    }
}

impl<const N: usize> Default for Memory<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether a user has something to do. A task polls all of its parts whenever one of them has, and without
/// this each of those would move in for nothing.
pub struct Wake {
    is_due: AtomicBool,
    task: Mutex<RefCell<Option<Waker>>>,
}

impl Wake {
    const VTABLE: RawWakerVTable = RawWakerVTable::new(
        |this| RawWaker::new(this, &Self::VTABLE),
        Self::wake,
        Self::wake,
        |_| (),
    );

    #[must_use]
    pub const fn new() -> Self {
        Self { is_due: AtomicBool::new(false), task: Mutex::new(RefCell::new(None)) }
    }

    fn waker(&'static self) -> Waker {
        // SAFETY: it is always there, may be used from anywhere, and nothing has to be dropped.
        unsafe { Waker::new(core::ptr::from_ref(self).cast(), &Self::VTABLE) }
    }

    fn wake(this: *const ()) {
        // SAFETY: only `waker` makes one of these.
        let this = unsafe { &*this.cast::<Self>() };
        this.is_due.store(true, Release);
        critical_section::with(|cs| {
            if let Some(task) = &*this.task.borrow_ref(cs) {
                task.wake_by_ref();
            }
        });
    }

    /// Whether to poll now. `task` is what to wake otherwise.
    fn take(&self, task: &Waker) -> bool {
        // First, so that nothing gets lost in between.
        critical_section::with(|cs| {
            let mut known = self.task.borrow_ref_mut(cs);
            match &mut *known {
                Some(known) => known.clone_from(task),
                None => *known = Some(task.clone()),
            }
        });
        self.is_due.swap(false, AcqRel)
    }
}

impl Default for Wake {
    fn default() -> Self {
        Self::new()
    }
}

/// Memory for `USERS`, whose places there may overlap.
pub struct Stage<'m, P, const USERS: usize> {
    memory: NonNull<u8>,
    borrows: PhantomData<&'m mut [u8]>,
    users: [User; USERS],
    wakes: &'static [Wake; USERS],
    psram: RefCell<P>,
    /// Whether the other core works, maybe with what belongs to a user.
    other_core: fn() -> bool,
    /// Those that had to wait for it.
    waiting: RefCell<heapless::Vec<Waker, USERS>>,
}

struct User {
    /// Its place in the memory.
    start: usize,
    len: usize,
    /// Its place in the PSRAM.
    home: usize,
    taken: Cell<bool>,
    /// How much of its place it uses, from the start.
    used: Cell<usize>,
    /// How many things are there.
    there: Cell<usize>,
    /// The future there, once it was polled.
    future: Cell<Option<NonNull<()>>>,
    /// Whether that is in the memory, not in the PSRAM.
    is_in: Cell<bool>,
    /// How many times it was entered and not left yet.
    runs: Cell<u8>,
    /// The other core works with something of it, as long as that works.
    is_held: Cell<bool>,
    /// Of what is in the PSRAM.
    sum: Cell<u32>,
}

impl User {
    fn range(&self) -> Range<usize> {
        self.start..self.start + self.used.get()
    }
}

/// The other core uses the memory.
struct Busy;

impl<'m, P: PsramStore, const USERS: usize> Stage<'m, P, USERS> {
    /// Has a place for each of the ranges. In the PSRAM they are one after the other in `area`.
    /// `wakes` are for nothing else, and `other_core` says whether the other core works.
    ///
    /// # Panics
    /// If they do not fit.
    pub fn new<const N: usize>(
        memory: &'m mut Memory<N>,
        psram: P,
        area: Range<usize>,
        places: [Range<usize>; USERS],
        wakes: &'static [Wake; USERS],
        other_core: fn() -> bool,
    ) -> Self {
        let mut home = area.start;
        let users = places.map(|place| {
            assert!(place.start % ALIGN == 0 && place.end <= N, "no such place");
            let user = User {
                start: place.start,
                len: place.len(),
                home,
                taken: Cell::new(false),
                used: Cell::new(0),
                there: Cell::new(0),
                future: Cell::new(None),
                is_in: Cell::new(true),
                runs: Cell::new(0),
                is_held: Cell::new(false),
                sum: Cell::new(0),
            };
            home += place.len().next_multiple_of(ALIGN);
            user
        });
        assert!(home <= area.end, "too much for the PSRAM");
        Self {
            memory: NonNull::from(memory).cast(),
            borrows: PhantomData,
            users,
            wakes,
            psram: RefCell::new(psram),
            other_core,
            waiting: RefCell::new(heapless::Vec::new()),
        }
    }

    /// The place of a user, unless it is taken or there is no PSRAM.
    pub fn space(&self, which: usize) -> Option<Space<'_, P, USERS>> {
        let user = self.users.get(which)?;
        let is_there = self.psram.borrow().capacity() >= user.home + user.len;
        if !is_there || user.taken.replace(true) {
            return None;
        }
        user.used.set(0);
        user.is_in.set(true);
        Some(Space { stage: self, which })
    }

    /// What a user has in the memory.
    fn bytes(&self, user: &User) -> NonNull<[u8]> {
        // SAFETY: `new` checked that it is within the memory.
        let start = unsafe { self.memory.add(user.start) };
        NonNull::slice_from_raw_parts(start, user.used.get())
    }

    /// Moves the user into the memory, and those out that are in its way.
    fn move_in(&self, which: usize) -> Result<(), Busy> {
        let user = &self.users[which];
        let wanted = user.range();
        let in_the_way = |other: &&User| {
            let range = other.range();
            !core::ptr::eq(*other, user)
                && other.is_in.get()
                && range.start < wanted.end
                && wanted.start < range.end
        };
        for other in self.users.iter().filter(in_the_way) {
            assert_eq!(other.runs.get(), 0, "both are needed at once");
            if other.is_held.get() {
                if (self.other_core)() {
                    return Err(Busy);
                }
                other.is_held.set(false);
            }
        }
        for other in self.users.iter().filter(in_the_way) {
            // SAFETY: it does not run and the other core is done with it, so nobody uses it. It counts
            // as bytes that may be anything, as some of it was never written.
            let bytes = unsafe { self.bytes(other).as_ref() };
            other.sum.set(sum(bytes));
            assert!(self.psram.borrow_mut().write(other.home, bytes), "no PSRAM");
            other.is_in.set(false);
        }
        if !user.is_in.replace(true) {
            // SAFETY: nobody uses it, as it was not there, and all others are out of the way.
            let bytes = unsafe { self.bytes(user).as_mut() };
            assert!(self.psram.borrow_mut().read(user.home, bytes), "no PSRAM");
            assert_eq!(sum(bytes), user.sum.get(), "the PSRAM lost something");
        }
        Ok(())
    }

    /// Does something with what the user has in the memory.
    fn enter<R>(&self, which: usize, work: impl FnOnce() -> R) -> Result<R, Busy> {
        self.move_in(which)?;
        let user = &self.users[which];
        user.runs.set(user.runs.get() + 1);
        let before = (self.other_core)();
        let result = work();
        let is_working = (self.other_core)();
        if is_working && !before {
            // It got the work from this user.
            user.is_held.set(true);
        }
        user.runs.set(user.runs.get() - 1);
        if !is_working {
            for waker in core::mem::take(&mut *self.waiting.borrow_mut()) {
                waker.wake();
            }
        }
        Ok(result)
    }

    /// The same, but waits for the other core.
    fn enter_now<R>(&self, which: usize, work: impl FnOnce() -> R) -> R {
        while self.move_in(which).is_err() {
            core::hint::spin_loop();
        }
        self.enter(which, work).unwrap_or_else(|Busy| unreachable!("it is in the memory"))
    }

    /// Wakes the task once the other core is done.
    fn wait(&self, waker: &Waker) {
        let mut waiting = self.waiting.borrow_mut();
        if waiting.iter().any(|other| other.will_wake(waker)) {
            return;
        }
        if let Err(waker) = waiting.push(waker.clone()) {
            // It asks again until there is room.
            waker.wake();
        }
    }
}

/// Finds out whether the bytes are still the same.
fn sum(bytes: &[u8]) -> u32 {
    let (words, rest) = bytes.as_chunks::<4>();
    let add = |sum: u32, word: u32| sum.rotate_left(1).wrapping_add(word);
    let sum = words.iter().fold(0, |sum, word| add(sum, u32::from_le_bytes(*word)));
    rest.iter().fold(sum, |sum, &byte| add(sum, byte.into()))
}

/// The place of a user in a [`Stage`], which is free again when this is dropped.
pub struct Space<'s, P: PsramStore, const USERS: usize> {
    stage: &'s Stage<'s, P, USERS>,
    which: usize,
}

impl<'s, P: PsramStore, const USERS: usize> Space<'s, P, USERS> {
    /// Makes a value right there, without a copy on the stack. `None` if it does not fit behind the
    /// others.
    pub fn place<T>(&self, make: impl FnOnce() -> T) -> Option<Placed<'_, T, P, USERS>> {
        let value = self.put(make)?;
        let user = &self.stage.users[self.which];
        user.there.set(user.there.get() + 1);
        self.stage.wakes[self.which].is_due.store(true, Release);
        Some(Placed { value, space: self, owns: PhantomData })
    }

    /// The same for a value that is there as long as the space.
    ///
    /// # Safety
    /// It may only be used by something in this space, as it is not in the memory otherwise.
    #[expect(clippy::mut_from_ref, reason = "each one is another value")]
    pub unsafe fn keep<T>(&self, make: impl FnOnce() -> T) -> Option<&mut T> {
        // SAFETY: only this has it, and the caller sees to it that it is there.
        self.put(make).map(|mut value| unsafe { value.as_mut() })
    }

    /// The same for two values that keep the space. The compiler would put one together on the stack.
    pub fn hold<A, B>(
        self,
        first: impl FnOnce() -> A,
        second: impl FnOnce() -> B,
    ) -> Option<Held<'s, A, B, P, USERS>> {
        const { assert!(!core::mem::needs_drop::<(A, B)>(), "nobody drops them") };
        let (first, second) = (self.put(first)?, self.put(second)?);
        Some(Held { first, second, space: self })
    }

    #[inline(never)]
    fn put<T>(&self, make: impl FnOnce() -> T) -> Option<NonNull<T>> {
        const { assert!(align_of::<T>() <= ALIGN) };
        let user = &self.stage.users[self.which];
        let start = user.used.get().next_multiple_of(ALIGN);
        let end = start.checked_add(size_of::<T>()).filter(|&end| end <= user.len)?;
        // The others first come back as they were.
        self.stage.enter_now(self.which, || {});
        user.used.set(end);
        Some(self.stage.enter_now(self.which, || {
            // SAFETY: it is within the place of the user, aligned as that is, behind all others that
            // are there, and in the memory now.
            unsafe {
                let value = self.stage.bytes(user).cast::<u8>().add(start).cast::<T>();
                value.write(make());
                value
            }
        }))
    }
}

impl<P: PsramStore, const USERS: usize> Drop for Space<'_, P, USERS> {
    fn drop(&mut self) {
        let user = &self.stage.users[self.which];
        // One that is forgotten without a drop keeps its place for ever.
        if user.there.get() == 0 {
            user.used.set(0);
            user.taken.set(false);
        }
    }
}

/// A value in a [`Space`].
pub struct Placed<'s, T, P: PsramStore, const USERS: usize> {
    value: NonNull<T>,
    space: &'s Space<'s, P, USERS>,
    owns: PhantomData<T>,
}

/// The value stays where it is if this moves.
impl<T, P: PsramStore, const USERS: usize> Unpin for Placed<'_, T, P, USERS> {}

impl<T, P: PsramStore, const USERS: usize> Placed<'_, T, P, USERS> {
    /// Does something with the value, which is in the memory meanwhile.
    pub fn with<R>(&mut self, work: impl FnOnce(&mut T) -> R) -> R
    where
        T: Unpin,
    {
        let Self { value, space, .. } = self;
        // SAFETY: it is there, and only this has it.
        space.stage.enter_now(space.which, || work(unsafe { value.as_mut() }))
    }
}

/// Runs in the memory, and only moves there once it is woken. There can be one in each space.
impl<F: Future, P: PsramStore, const USERS: usize> Future for Placed<'_, F, P, USERS> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let Self { value, space, .. } = &mut *self;
        let user = &space.stage.users[space.which];
        let future = user.future.get().unwrap_or(value.cast());
        assert!(future == value.cast(), "two futures would take the wakes of each other");
        user.future.set(Some(future));
        let wake = &space.stage.wakes[space.which];
        if !wake.take(cx.waker()) {
            return Poll::Pending;
        }
        let waker = wake.waker();
        let polled = space.stage.enter(space.which, || {
            // SAFETY: it is there, and only this has it. It never gets another address: this gives
            // away no more than a reference, and without its drop nobody else gets the space.
            unsafe { Pin::new_unchecked(value.as_mut()) }.poll(&mut Context::from_waker(&waker))
        });
        polled.unwrap_or_else(|Busy| {
            space.stage.wait(&waker);
            Poll::Pending
        })
    }
}

impl<T, P: PsramStore, const USERS: usize> Drop for Placed<'_, T, P, USERS> {
    fn drop(&mut self) {
        let Self { value, space, .. } = self;
        // SAFETY: nobody uses it any more.
        space.stage.enter_now(space.which, || unsafe { value.drop_in_place() });
        let user = &space.stage.users[space.which];
        user.there.set(user.there.get() - 1);
        if user.future.get() == Some(value.cast()) {
            user.future.set(None);
        }
    }
}

/// Two values and the [`Space`] that they are in.
pub struct Held<'s, A, B, P: PsramStore, const USERS: usize> {
    first: NonNull<A>,
    second: NonNull<B>,
    space: Space<'s, P, USERS>,
}

impl<A: Unpin, B: Unpin, P: PsramStore, const USERS: usize> Held<'_, A, B, P, USERS> {
    /// Waits until the other core works with nothing that is in the way.
    pub async fn ready(&self) {
        let Space { stage, which } = &self.space;
        poll_fn(|cx| {
            if stage.move_in(*which).is_ok() {
                return Poll::Ready(());
            }
            stage.wait(cx.waker());
            Poll::Pending
        })
        .await;
    }

    /// Does something with both, which are in the memory meanwhile.
    pub fn with<R>(&mut self, work: impl FnOnce(&mut A, &mut B) -> R) -> R {
        let Self { first, second, space } = self;
        // SAFETY: they are there, next to each other, and only this has them.
        space.stage.enter_now(space.which, || unsafe { work(first.as_mut(), second.as_mut()) })
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::rc::Rc;
    use core::sync::atomic::AtomicU32;
    use core::sync::atomic::Ordering::Relaxed;

    use pico_term_vt::test_list;

    use super::*;
    use crate::psram::STAGE_PSRAM_AREA;
    use crate::selftest::{Board, BoardTest};

    pub const BOARD_TESTS: &[BoardTest] = &test_list![
        a_task_goes_on_after_others_had_the_memory,
        only_what_is_woken_moves_in,
        the_other_core_keeps_what_it_works_with,
        places_are_free_again,
    ];

    fn poll<F: Future + Unpin>(future: &mut F) -> Poll<F::Output> {
        Pin::new(future).poll(&mut Context::from_waker(Waker::noop()))
    }

    /// Has a pointer to something in itself, and goes on once each time.
    async fn count(seed: u32) -> u32 {
        let mut numbers = [seed; 200];
        let numbers = &mut numbers;
        for step in 0..3 {
            for (at, number) in (0..).zip(numbers.iter_mut()) {
                assert_eq!(*number, seed + step * at);
                *number += at;
            }
            let mut waited = false;
            poll_fn(|cx| {
                cx.waker().wake_by_ref();
                if core::mem::replace(&mut waited, true) { Poll::Ready(()) } else { Poll::Pending }
            })
            .await;
        }
        numbers.iter().sum()
    }

    fn a_task_goes_on_after_others_had_the_memory(board: &Board) {
        static WAKES: [Wake; 3] = [const { Wake::new() }; 3];
        let psram = board.psram(STAGE_PSRAM_AREA.end);
        let mut memory = Memory::<2048>::new();
        // The third one is in the way of both others.
        let places = [0..1024, 1024..2048, 0..2048];
        let stage =
            Stage::<_, 3>::new(&mut memory, psram, STAGE_PSRAM_AREA, places, &WAKES, || false);
        let spaces = [0, 1, 2].map(|which| stage.space(which).unwrap());
        let mut tasks = [0, 1, 2].map(|at| spaces[at].place(|| count(to_seed(at))).unwrap());
        for _ in 0..3 {
            for task in &mut tasks {
                assert!(poll(task).is_pending());
            }
        }
        for (at, task) in tasks.iter_mut().enumerate() {
            let expected = to_seed(at) * 200 + 3 * (199 * 200 / 2);
            assert_eq!(poll(task), Poll::Ready(expected));
        }
    }

    fn to_seed(at: usize) -> u32 {
        [1_000_000, 2_000_000, 3_000_000][at]
    }

    fn only_what_is_woken_moves_in(board: &Board) {
        static WAKES: [Wake; 2] = [const { Wake::new() }; 2];
        static POLLS: AtomicU32 = AtomicU32::new(0);
        let psram = board.psram(STAGE_PSRAM_AREA.end);
        let mut memory = Memory::<1024>::new();
        let places = [0..1024, 0..1024];
        let stage =
            Stage::<_, 2>::new(&mut memory, psram, STAGE_PSRAM_AREA, places, &WAKES, || false);
        let (first, second) = (stage.space(0).unwrap(), stage.space(1).unwrap());
        let waker: RefCell<Option<Waker>> = RefCell::new(None);
        let mut waits = first
            .place(|| {
                poll_fn(|cx| {
                    POLLS.fetch_add(1, Relaxed);
                    let is_first = waker.borrow().is_none();
                    *waker.borrow_mut() = Some(cx.waker().clone());
                    if is_first { Poll::Pending } else { Poll::Ready(()) }
                })
            })
            .unwrap();
        assert!(poll(&mut waits).is_pending());
        let mut other = second.place(|| count(1)).unwrap();
        assert!(poll(&mut other).is_pending());
        assert!(poll(&mut waits).is_pending());
        assert_eq!((POLLS.load(Relaxed), stage.users[0].is_in.get()), (1, false));
        waker.borrow().as_ref().unwrap().wake_by_ref();
        assert!(poll(&mut waits).is_ready());
        assert_eq!((POLLS.load(Relaxed), stage.users[1].is_in.get()), (2, false));
    }

    fn the_other_core_keeps_what_it_works_with(board: &Board) {
        static WORKS: AtomicBool = AtomicBool::new(false);
        static WAKES: [Wake; 2] = [const { Wake::new() }; 2];
        let psram = board.psram(STAGE_PSRAM_AREA.end);
        let mut memory = Memory::<1024>::new();
        let stage = Stage::<_, 2>::new(
            &mut memory,
            psram,
            STAGE_PSRAM_AREA,
            [0..1024, 0..1024],
            &WAKES,
            || WORKS.load(Relaxed),
        );
        let (first, second) = (stage.space(0).unwrap(), stage.space(1).unwrap());
        let mut other = second.place(|| count(7)).unwrap();
        let mut worker = first
            .place(|| async {
                WORKS.store(true, Relaxed);
                poll_fn(|cx| {
                    cx.waker().wake_by_ref();
                    if WORKS.load(Relaxed) { Poll::Pending } else { Poll::Ready(()) }
                })
                .await;
            })
            .unwrap();
        assert!(poll(&mut worker).is_pending());
        // Waits, and does not even begin.
        assert!(poll(&mut other).is_pending());
        assert_eq!((stage.users[0].is_in.get(), stage.waiting.borrow().len()), (true, 1));
        WORKS.store(false, Relaxed);
        assert!(poll(&mut worker).is_ready());
        assert!(stage.waiting.borrow().is_empty());
        assert!(poll(&mut other).is_pending());
        assert!(!stage.users[0].is_in.get());
    }

    fn places_are_free_again(board: &Board) {
        static WAKES: [Wake; 2] = [const { Wake::new() }; 2];
        let psram = board.psram(STAGE_PSRAM_AREA.end);
        let mut memory = Memory::<256>::new();
        let stage = Stage::<_, 2>::new(
            &mut memory,
            psram,
            STAGE_PSRAM_AREA,
            [0..256, 0..256],
            &WAKES,
            || false,
        );
        let value = Rc::new(5);
        {
            let (first, second) = (stage.space(0).unwrap(), stage.space(1).unwrap());
            assert!(stage.space(0).is_none() && stage.space(2).is_none());
            let mut kept = first.place(|| value.clone()).unwrap();
            // What is too large is not even made.
            assert!(first.place(|| -> [u8; 256] { unreachable!() }).is_none());
            let mut bytes = second.place(|| [9_u8; 200]).unwrap();
            assert_eq!(kept.with(|kept| **kept), 5);
            assert_eq!(
                bytes.with(|bytes| bytes.iter().map(|&byte| u32::from(byte)).sum::<u32>()),
                1800
            );
            assert_eq!(Rc::strong_count(&value), 2);
        }
        assert_eq!(Rc::strong_count(&value), 1);
        let space = stage.space(0).unwrap();
        let mut again = space.place(|| [1_u8; 256]).unwrap();
        assert_eq!(again.with(|bytes| bytes[255]), 1);
        drop(again);
        drop(space);

        // Two values that others get in the way of.
        let mut both = stage.space(0).unwrap().hold(|| 7_u32, || [3_u8; 200]).unwrap();
        let other = stage.space(1).unwrap();
        for round in 0..3 {
            both.with(|first, second| {
                assert_eq!((*first, second[199]), (7 + round, 3));
                *first += 1;
            });
            // SAFETY: nobody uses it.
            assert!(round > 0 || unsafe { other.keep(|| [0_u8; 200]) }.is_some());
            other.place(|| ()).unwrap().with(|()| ());
        }
    }
}
