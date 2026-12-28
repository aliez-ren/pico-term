//! Memory that large things take turns with. It is as large as what may be there at the same time, so
//! what gets a [`Space`] never has to do without, and leaves nothing in pieces behind.

#![expect(unsafe_code, reason = "it says where in the memory things are, and for how long")]

use core::cell::{Cell, UnsafeCell};
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ops::{Deref, DerefMut};
use core::pin::Pin;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU8, Ordering::AcqRel, Ordering::Acquire};

const ALIGN: usize = 16;

#[repr(C, align(16))]
struct Memory<const N: usize>(UnsafeCell<MaybeUninit<[u8; N]>>);

/// `N` bytes in up to eight equal parts, for one each or for one that needs all of it.
pub struct Room<const N: usize, const PARTS: usize> {
    memory: Memory<N>,
    /// A bit for each part.
    taken: AtomicU8,
}

// SAFETY: `taken` says who may use a part.
unsafe impl<const N: usize, const PARTS: usize> Sync for Room<N, PARTS> {}

impl<const N: usize, const PARTS: usize> Room<N, PARTS> {
    const PART: usize = N / PARTS / ALIGN * ALIGN;
    const ALL: u8 = {
        assert!(PARTS > 0 && PARTS <= 8);
        u8::MAX >> (8 - PARTS)
    };

    #[must_use]
    pub const fn new() -> Self {
        Self { memory: Memory(UnsafeCell::new(MaybeUninit::uninit())), taken: AtomicU8::new(0) }
    }

    /// One of the parts, unless someone has it.
    #[must_use]
    pub fn part(&self, which: usize) -> Option<Space<'_>> {
        if which < PARTS { self.take(1 << which, which * Self::PART, Self::PART) } else { None }
    }

    /// Whichever part nobody has.
    #[must_use]
    pub fn any(&self) -> Option<Space<'_>> {
        (0..PARTS).find_map(|which| self.part(which))
    }

    /// Frees a part whose [`Space`] was forgotten, so that it was never dropped.
    ///
    /// # Safety
    /// Nobody may use what is in there any more.
    pub unsafe fn free(&self, which: usize) {
        self.taken.fetch_and(!(1 << which), AcqRel);
    }

    /// All of it, unless someone has a part.
    #[must_use]
    pub fn all(&self) -> Option<Space<'_>> {
        self.take(Self::ALL, 0, N)
    }

    fn take(&self, bits: u8, start: usize, len: usize) -> Option<Space<'_>> {
        let free = |taken| (taken & bits == 0).then_some(taken | bits);
        self.taken.try_update(AcqRel, Acquire, free).ok()?;
        // SAFETY: both are within the memory, which is there.
        let start = unsafe { NonNull::new_unchecked(self.memory.0.get().cast::<u8>().add(start)) };
        Some(Space {
            taken: &self.taken,
            bits,
            start,
            len,
            used: Cell::new(0),
            there: Cell::new(0),
        })
    }
}

impl<const N: usize, const PARTS: usize> Default for Room<N, PARTS> {
    fn default() -> Self {
        Self::new()
    }
}

/// A part of a [`Room`], which is free again when this is dropped.
pub struct Space<'r> {
    taken: &'r AtomicU8,
    bits: u8,
    start: NonNull<u8>,
    len: usize,
    /// Everything before this has been given away.
    used: Cell<usize>,
    /// How many things are there. One that is forgotten without a drop keeps its place for ever.
    there: Cell<usize>,
}

impl<'r> Space<'r> {
    /// Which part it is, or the first of them.
    #[must_use]
    pub const fn part(&self) -> usize {
        self.bits.trailing_zeros() as usize
    }

    /// Makes a value right there, without a copy on the stack. `None` if it does not fit behind the
    /// others.
    #[inline(never)]
    pub fn place<T>(&self, make: impl FnOnce() -> T) -> Option<Pin<Placed<'_, T>>> {
        let value = self.put(make)?;
        self.there.set(self.there.get() + 1);
        let placed = Placed { value, there: &self.there, owns: PhantomData };
        // SAFETY: it stays there until it is dropped: `Placed` gives away no more than a reference, and
        // without its drop nobody else gets the space.
        Some(unsafe { Pin::new_unchecked(placed) })
    }

    /// The same for a value that keeps the space. It comes in two parts, as the compiler would put
    /// one together on the stack.
    pub fn hold<A, B>(
        self,
        first: impl FnOnce() -> A,
        second: impl FnOnce() -> B,
    ) -> Option<Held<'r, A, B>> {
        let first = Part(self.put(first)?);
        let second = Part(self.put(second)?);
        Some(Held { first, second, space: self })
    }

    #[inline(never)]
    fn put<T>(&self, make: impl FnOnce() -> T) -> Option<NonNull<T>> {
        const { assert!(align_of::<T>() <= ALIGN) };
        let start = self.used.get().next_multiple_of(ALIGN);
        let end = start.checked_add(size_of::<T>()).filter(|&end| end <= self.len)?;
        self.used.set(end);
        // SAFETY: it is within the space, aligned as the space is, and nobody else gets it.
        unsafe {
            let place = self.start.add(start).cast::<T>();
            place.write(make());
            Some(place)
        }
    }
}

impl Drop for Space<'_> {
    fn drop(&mut self) {
        if self.there.get() == 0 {
            self.taken.fetch_and(!self.bits, AcqRel);
        }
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
    space: Space<'r>,
}

impl<A, B> Held<'_, A, B> {
    /// See [`Space::part`].
    #[must_use]
    pub const fn part(&self) -> usize {
        self.space.part()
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
        let room = Room::<100, 2>::new();
        let first = room.part(0).unwrap();
        assert!(room.part(0).is_none() && room.all().is_none() && room.part(2).is_none());
        let second = room.any().unwrap();
        assert_eq!((first.part(), second.part(), room.any().is_none()), (0, 1, true));
        // They do not get into each other's way.
        let mut a = first.place(|| [1_u8; 48]).unwrap();
        let b = second.place(|| [2_u8; 48]).unwrap();
        a[47] = 3;
        assert_eq!((a[0], a[47], b[0], b[47]), (1, 3, 2, 2));
        drop((a, b));
        drop(first);
        assert!(room.part(0).is_some() && room.all().is_none());
        drop(second);
        let all = room.all().unwrap();
        assert!(room.any().is_none());
        assert!(all.place(|| [0_u8; 100]).is_some());
    }

    fn values_live_in_the_space() {
        let room = Room::<64, 1>::new();
        let there = Rc::new(());
        let space = room.all().unwrap();
        let byte = space.place(|| 1_u8).unwrap();
        let aligned = space.place(|| (7_u64, there.clone())).unwrap();
        assert_eq!((*byte, aligned.0, &raw const aligned.0 as usize % 8), (1, 7, 0));
        // What is too large is not even made.
        assert!(space.place(|| -> [u8; 33] { unreachable!() }).is_none());
        assert_eq!(Rc::strong_count(&there), 2);
        drop((byte, aligned));
        assert_eq!(Rc::strong_count(&there), 1);
        drop(space);

        let held = room.all().unwrap().hold(|| there.clone(), || there.clone()).unwrap();
        assert_eq!((Rc::strong_count(&there), room.all().is_none()), (3, true));
        drop(held);
        assert_eq!(Rc::strong_count(&there), 1);

        // If there is only room for one of the two, that is gone again too.
        assert!(room.all().unwrap().hold(|| there.clone(), || [0_u8; 64]).is_none());
        assert_eq!((Rc::strong_count(&there), room.all().is_some()), (1, true));

        // Nobody gets the place of one that may still be in use.
        let space = room.all().unwrap();
        core::mem::forget(space.place(|| 1_u8));
        drop(space);
        assert!(room.all().is_none());
        // SAFETY: the reference to it is gone.
        unsafe { room.free(0) };
        assert!(room.all().is_some());
    }
}
