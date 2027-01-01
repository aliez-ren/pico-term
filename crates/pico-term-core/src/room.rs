//! Memory that large things take turns with. It is as large as what may be there at the same time, so
//! what gets a [`Space`] never has to do without, and leaves nothing in pieces behind.

#![expect(unsafe_code, reason = "it says where in the memory things are, and for how long")]

use core::borrow::Borrow;
use core::cell::{Cell, UnsafeCell};
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ops::{Deref, DerefMut};
use core::pin::Pin;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU16, Ordering::AcqRel, Ordering::Acquire};

const ALIGN: usize = 16;

/// The bytes of a [`Room`].
#[repr(C, align(16))]
pub struct Memory<const PART: usize, const PARTS: usize>(
    UnsafeCell<MaybeUninit<[[u8; PART]; PARTS]>>,
);

// SAFETY: only a `Room` uses it, whose `taken` says who may use a part.
unsafe impl<const PART: usize, const PARTS: usize> Sync for Memory<PART, PARTS> {}

impl<const PART: usize, const PARTS: usize> Memory<PART, PARTS> {
    #[must_use]
    pub const fn new() -> Self {
        Self(UnsafeCell::new(MaybeUninit::uninit()))
    }
}

impl<const PART: usize, const PARTS: usize> Default for Memory<PART, PARTS> {
    fn default() -> Self {
        Self::new()
    }
}

/// Up to sixteen parts of `PART` bytes, for one each or for one that needs all of them. They are in here, or
/// somewhere else with [`Room::over`].
pub struct Room<const PART: usize, const PARTS: usize, M = Memory<PART, PARTS>> {
    memory: M,
    /// A bit for each part.
    taken: AtomicU16,
}

impl<const PART: usize, const PARTS: usize> Room<PART, PARTS> {
    #[must_use]
    pub const fn new() -> Self {
        Self { memory: Memory::new(), taken: AtomicU16::new(0) }
    }
}

impl<const PART: usize, const PARTS: usize> Room<PART, PARTS, &'static Memory<PART, PARTS>> {
    /// With memory that is elsewhere. What says who has it stays in here, as not all memory is fit for that.
    ///
    /// # Safety
    /// No other room may have the same memory.
    #[must_use]
    pub const unsafe fn over(memory: &'static Memory<PART, PARTS>) -> Self {
        Self { memory, taken: AtomicU16::new(0) }
    }
}

impl<const PART: usize, const PARTS: usize, M: Borrow<Memory<PART, PARTS>>> Room<PART, PARTS, M> {
    const ALL: u16 = {
        assert!(PARTS > 0 && PARTS <= 16 && PART.is_multiple_of(ALIGN));
        u16::MAX >> (16 - PARTS)
    };

    /// One of the parts, unless someone has it.
    #[must_use]
    pub fn part(&self, which: usize) -> Option<Space<'_, PART>> {
        if which < PARTS { self.take(1 << which, which * PART) } else { None }
    }

    /// Whichever part nobody has.
    #[must_use]
    pub fn any(&self) -> Option<Space<'_, PART>> {
        (0..PARTS).find_map(|which| self.part(which))
    }

    /// Frees a part whose [`Space`] was forgotten, so that it was never dropped.
    ///
    /// # Safety
    /// Nobody may use what is in there any more.
    pub unsafe fn free(&self, which: usize) {
        self.taken.fetch_and(!(1 << which), AcqRel);
    }

    /// All `LEN` bytes of it, unless someone has a part.
    #[must_use]
    pub fn all<const LEN: usize>(&self) -> Option<Space<'_, LEN>> {
        const { assert!(LEN == PART * PARTS, "that is not all of it") };
        self.take(Self::ALL, 0)
    }

    /// The callers see to it that `LEN` bytes from `start` are those of the `bits`.
    fn take<const LEN: usize>(&self, bits: u16, start: usize) -> Option<Space<'_, LEN>> {
        let free = |taken| (taken & bits == 0).then_some(taken | bits);
        self.taken.try_update(AcqRel, Acquire, free).ok()?;
        // SAFETY: both are within the memory, which is there.
        let start =
            unsafe { NonNull::new_unchecked(self.memory.borrow().0.get().cast::<u8>().add(start)) };
        Some(Space { start, share: Share { taken: &self.taken, bits, there: Cell::new(0) } })
    }
}

impl<const PART: usize, const PARTS: usize> Default for Room<PART, PARTS> {
    fn default() -> Self {
        Self::new()
    }
}

/// `LEN` bytes of a [`Room`], which are free again when this is dropped. What does not fit does not
/// build.
pub struct Space<'r, const LEN: usize> {
    start: NonNull<u8>,
    share: Share<'r>,
}

/// The parts that a [`Space`] has.
struct Share<'r> {
    taken: &'r AtomicU16,
    bits: u16,
    /// How many things are there. One that is forgotten without a drop keeps its place for ever.
    there: Cell<usize>,
}

impl Drop for Share<'_> {
    fn drop(&mut self) {
        if self.there.get() == 0 {
            self.taken.fetch_and(!self.bits, AcqRel);
        }
    }
}

impl<'r, const LEN: usize> Space<'r, LEN> {
    /// Makes a value right there, without a copy on the stack. Also returns the space behind it.
    pub fn place<T>(
        &mut self,
        make: impl FnOnce() -> T,
    ) -> (Pin<Placed<'_, T>>, Rest<'_, LEN, ((), T)>) {
        let rest =
            Rest { start: self.start, there: &self.share.there, before: PhantomData::<fn()> };
        rest.fill(make)
    }

    /// The same for two values that keep the space. The compiler would put one together on the stack.
    ///
    /// # Panics
    /// If something was forgotten there without a drop.
    pub fn hold<A, B>(
        self,
        first: impl FnOnce() -> A,
        second: impl FnOnce() -> B,
    ) -> Held<'r, A, B> {
        assert_eq!(self.share.there.get(), 0, "something was forgotten here");
        let first = Part(put::<LEN, (), A>(self.start, first));
        let second = Part(put::<LEN, ((), A), B>(self.start, second));
        Held { first, second, share: self.share }
    }
}

/// What is left of a [`Space`] behind the things `Before`.
pub struct Rest<'s, const LEN: usize, Before> {
    start: NonNull<u8>,
    there: &'s Cell<usize>,
    before: PhantomData<fn() -> Before>,
}

impl<'s, const LEN: usize, Before: Things> Rest<'s, LEN, Before> {
    /// See [`Space::place`].
    pub fn place<T>(
        &mut self,
        make: impl FnOnce() -> T,
    ) -> (Pin<Placed<'_, T>>, Rest<'_, LEN, (Before, T)>) {
        Rest { start: self.start, there: self.there, before: PhantomData::<fn() -> Before> }
            .fill(make)
    }

    fn fill<T>(self, make: impl FnOnce() -> T) -> (Pin<Placed<'s, T>>, Rest<'s, LEN, (Before, T)>) {
        let Self { start, there, .. } = self;
        // Otherwise one that is behind the others was forgotten, and may still be in use.
        assert_eq!(there.get(), Before::COUNT, "something was forgotten here");
        let value = put::<LEN, Before, T>(start, make);
        there.set(Before::COUNT + 1);
        let placed = Placed { value, there, owns: PhantomData };
        // SAFETY: it stays there until it is dropped: `Placed` gives away no more than a reference, and
        // without its drop nobody else gets the space.
        (unsafe { Pin::new_unchecked(placed) }, Rest { start, there, before: PhantomData })
    }
}

/// Things that are in a [`Space`] one after the other: `()`, or others and one more.
pub trait Things {
    const COUNT: usize;
    /// How many bytes they take.
    const LEN: usize;
}

impl Things for () {
    const COUNT: usize = 0;
    const LEN: usize = 0;
}

impl<Before: Things, T> Things for (Before, T) {
    const COUNT: usize = Before::COUNT + 1;
    const LEN: usize = Before::LEN.next_multiple_of(ALIGN) + size_of::<T>();
}

/// Makes a value behind the others in a space of `LEN` bytes from `start`, where nothing else may be.
#[inline(never)]
fn put<const LEN: usize, Before: Things, T>(
    start: NonNull<u8>,
    make: impl FnOnce() -> T,
) -> NonNull<T> {
    const {
        assert!(align_of::<T>() <= ALIGN);
        assert!(<(Before, T)>::LEN <= LEN, "the room is too small");
    }
    // SAFETY: it is within the space, aligned as the space is, and nobody else gets it.
    unsafe {
        let place = start.add(Before::LEN.next_multiple_of(ALIGN)).cast::<T>();
        place.write(make());
        place
    }
}

/// A value in a [`Space`].
pub struct Placed<'s, T> {
    value: NonNull<T>,
    there: &'s Cell<usize>,
    owns: PhantomData<T>,
}

impl<T> Deref for Placed<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: it is there, and only this has it.
        unsafe { self.value.as_ref() }
    }
}

impl<T> DerefMut for Placed<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: it is there, and only this has it.
        unsafe { self.value.as_mut() }
    }
}

impl<T> Drop for Placed<'_, T> {
    fn drop(&mut self) {
        self.there.set(self.there.get() - 1);
        // SAFETY: nobody uses it any more.
        unsafe { self.value.drop_in_place() }
    }
}

/// Two values and the [`Space`] that they are in, which is only free after them.
pub struct Held<'r, A, B> {
    first: Part<A>,
    second: Part<B>,
    share: Share<'r>,
}

// SAFETY: a reference to it gives away no more than one to `B`, and what counts the things there is only
// used when it is dropped.
unsafe impl<A: Sync, B: Sync> Sync for Held<'_, A, B> {}

impl<A, B> Held<'_, A, B> {
    /// Which part it has, or the first of them.
    #[must_use]
    pub const fn part(&self) -> usize {
        self.share.bits.trailing_zeros() as usize
    }

    #[must_use]
    pub fn second(&self) -> &B {
        // SAFETY: it is there, and only this has it.
        unsafe { self.second.0.as_ref() }
    }

    pub fn both(&mut self) -> (&mut A, &mut B) {
        // SAFETY: they are there, next to each other, and only this has them.
        unsafe { (self.first.0.as_mut(), self.second.0.as_mut()) }
    }
}

/// A value that [`Held`] owns.
struct Part<T>(NonNull<T>);

impl<T> Drop for Part<T> {
    fn drop(&mut self) {
        // SAFETY: nobody uses it any more.
        unsafe { self.0.drop_in_place() }
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use alloc::rc::Rc;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![parts_and_all_take_turns, values_live_in_the_space];

    fn parts_and_all_take_turns() {
        let room = Room::<48, 2>::new();
        let mut first = room.part(0).unwrap();
        assert!(room.part(0).is_none() && room.all::<96>().is_none() && room.part(2).is_none());
        let mut second = room.any().unwrap();
        assert_eq!((first.share.bits, second.share.bits, room.any().is_none()), (1, 2, true));
        // They do not get into each other's way.
        let (mut a, _) = first.place(|| [1_u8; 48]);
        let (b, _) = second.place(|| [2_u8; 48]);
        a[47] = 3;
        assert_eq!((a[0], a[47], b[0], b[47]), (1, 3, 2, 2));
        drop((a, b));
        drop(first);
        assert!(room.part(0).is_some() && room.all::<96>().is_none());
        drop(second);
        let mut all = room.all::<96>().unwrap();
        assert!(room.any().is_none());
        assert_eq!(all.place(|| [4_u8; 96]).0[95], 4);
    }

    fn values_live_in_the_space() {
        let room = Room::<64, 1>::new();
        let there = Rc::new(());
        let mut space = room.any().unwrap();
        let (mut byte, mut rest) = space.place(|| 1_u8);
        let (aligned, mut rest) = rest.place(|| (7_u64, there.clone()));
        let (last, _) = rest.place(|| [5_u8; 32]);
        *byte = 2;
        let address = |value: *const u8| value as usize;
        assert_eq!((*byte, aligned.0, last[31]), (2, 7, 5));
        assert_eq!(address((&raw const aligned.0).cast()), address(&raw const *byte) + 16);
        assert_eq!(address(&raw const last[0]), address(&raw const *byte) + 32);
        assert_eq!(Rc::strong_count(&there), 2);
        drop((byte, aligned, last));
        assert_eq!(Rc::strong_count(&there), 1);
        // The next one gets the place of the first.
        assert_eq!(*space.place(|| 3_u8).0, 3);
        drop(space);

        let held = room.any().unwrap().hold(|| there.clone(), || there.clone());
        assert_eq!((Rc::strong_count(&there), room.any().is_none()), (3, true));
        drop(held);
        assert_eq!(Rc::strong_count(&there), 1);

        // Nobody gets the place of one that may still be in use.
        let mut space = room.any().unwrap();
        core::mem::forget(space.place(|| 1_u8).0);
        drop(space);
        assert!(room.any().is_none());
        // SAFETY: the reference to it is gone.
        unsafe { room.free(0) };
        assert!(room.any().is_some());
    }
}
