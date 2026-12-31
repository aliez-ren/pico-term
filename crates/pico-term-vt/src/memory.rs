//! The memory of the terminals, which is only for them, and all that they ever get.
//!
//! `libghostty-vt` as we patch it has pages of a single size, and a screen has a fixed number of them.
//! So a terminal always fits, whatever its program sends.

#![expect(unsafe_code, reason = "functions for a library with a C interface")]

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::ops::{Deref, DerefMut};
use core::ptr::{self, NonNull};
use core::slice;
#[cfg(feature = "selftest")]
use core::sync::atomic::AtomicUsize;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use embedded_alloc::LlffHeap;

use crate::VtError;
use crate::ffi::{GhosttyAllocator, GhosttyAllocatorVtable};

/// The length of a page: `ghostty_page_len`.
pub(crate) const PAGE_LEN: usize = 18_160;
/// The most cells of a page.
pub const MAX_PAGE_CELLS: usize = 13 * 80;

/// How many rows a page has, see `embeddedCapacity`.
#[must_use]
pub const fn page_rows(cols: u16) -> u16 {
    if cols <= 64 { 11 } else { crate::num::to_u16(MAX_PAGE_CELLS) / cols }
}

/// Four pages hold a screen, see `embeddedCapacity`. The pages of a snapshot go through one more, and so
/// do those of the history.
const PAGES: usize = 5;
/// For what a terminal has besides its pages. The tests need at most 20 KiB.
pub const OBJECTS_LEN: usize = 24 * 1024;

#[repr(C, align(16))]
struct Memory<const N: usize>(UnsafeCell<[u8; N]>);

// SAFETY: `TAKEN` says who may use a page, and `OBJECTS` who may use the rest.
unsafe impl<const N: usize> Sync for Memory<N> {}

static PAGE_MEMORY: Memory<{ PAGE_LEN * PAGES }> = Memory(UnsafeCell::new([0; PAGE_LEN * PAGES]));
static TAKEN: [AtomicBool; PAGES] = [const { AtomicBool::new(false) }; PAGES];

static OBJECT_MEMORY: Memory<OBJECTS_LEN> = Memory(UnsafeCell::new([0; OBJECTS_LEN]));
static OBJECTS: LlffHeap = LlffHeap::empty();
static HAS_OBJECTS: AtomicBool = AtomicBool::new(false);

/// The most bytes of it in use at once. Tests have to leave some room, as it can be in pieces.
#[cfg(feature = "selftest")]
pub static OBJECTS_PEAK: AtomicUsize = AtomicUsize::new(0);

/// Counts for the tests.
#[cfg(feature = "selftest")]
pub mod usage {
    use super::{AtomicUsize, Relaxed};

    static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
    static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);

    /// Bytes that the terminals use now, and the most since [`reset_peak`].
    pub fn get() -> (usize, usize) {
        (LIVE_BYTES.load(Relaxed), PEAK_BYTES.load(Relaxed))
    }

    /// Has [`get`] forget what was before.
    pub fn reset_peak() {
        PEAK_BYTES.store(LIVE_BYTES.load(Relaxed), Relaxed);
    }

    pub(super) fn add(bytes: usize) {
        PEAK_BYTES.fetch_max(LIVE_BYTES.fetch_add(bytes, Relaxed) + bytes, Relaxed);
    }

    pub(super) fn remove(bytes: usize) {
        LIVE_BYTES.fetch_sub(bytes, Relaxed);
    }
}

/// Tests have several terminals at once, which the board never has. What does not fit is on the heap.
#[cfg(feature = "selftest")]
pub mod overflow {
    use super::{AtomicUsize, Layout, Relaxed};

    static LARGEST: AtomicUsize = AtomicUsize::new(0);

    /// The most bytes that a terminal asked for since the last call when the board has none left for it.
    pub fn take() -> usize {
        LARGEST.swap(0, Relaxed)
    }

    pub(super) fn alloc(layout: Layout) -> *mut u8 {
        LARGEST.fetch_max(layout.size(), Relaxed);
        // SAFETY: nobody asks for a length of 0.
        unsafe { alloc::alloc::alloc(layout) }
    }

    pub(super) fn free(memory: *mut u8, layout: Layout) {
        // SAFETY: it is from `alloc`, as it is not from anywhere else.
        unsafe { alloc::alloc::dealloc(memory, layout) }
    }
}

#[cfg(not(feature = "selftest"))]
mod overflow {
    use super::{Layout, ptr};

    pub(super) fn alloc(_layout: Layout) -> *mut u8 {
        ptr::null_mut()
    }

    pub(super) fn free(_memory: *mut u8, _layout: Layout) {}
}

/// Which of our pages this is.
fn page_index(memory: *mut u8) -> Option<usize> {
    let offset = (memory as usize).checked_sub(PAGE_MEMORY.0.get() as usize)?;
    Some(offset / PAGE_LEN).filter(|&page| page < PAGES)
}

fn alloc(layout: Layout) -> *mut u8 {
    let memory = if layout.size() == PAGE_LEN {
        let free = |taken: &AtomicBool| {
            !critical_section::with(|_| {
                let was_taken = taken.load(Relaxed);
                taken.store(true, Relaxed);
                was_taken
            })
        };
        match TAKEN.iter().position(free) {
            // SAFETY: there are that many.
            Some(page) => unsafe { PAGE_MEMORY.0.get().cast::<u8>().add(page * PAGE_LEN) },
            None => overflow::alloc(layout),
        }
    } else {
        critical_section::with(|_| {
            if !HAS_OBJECTS.swap(true, Relaxed) {
                // SAFETY: this is the only time, and the memory is for nothing else.
                unsafe { OBJECTS.init(OBJECT_MEMORY.0.get() as usize, OBJECTS_LEN) };
            }
        });
        // SAFETY: nobody asks for a length of 0.
        let memory = unsafe { OBJECTS.alloc(layout) };
        #[cfg(feature = "selftest")]
        OBJECTS_PEAK.fetch_max(OBJECTS.used(), Relaxed);
        if memory.is_null() { overflow::alloc(layout) } else { memory }
    };
    #[cfg(feature = "selftest")]
    if !memory.is_null() {
        usage::add(layout.size());
    }
    memory
}

/// # Safety
/// `memory` has to be from [`alloc`] with this layout.
unsafe fn free(memory: *mut u8, layout: Layout) {
    let objects = OBJECT_MEMORY.0.get() as usize;
    if let Some(page) = page_index(memory) {
        TAKEN[page].store(false, Relaxed);
    } else if (objects..objects + OBJECTS_LEN).contains(&(memory as usize)) {
        // SAFETY: the caller promises it.
        unsafe { OBJECTS.dealloc(memory, layout) };
    } else {
        overflow::free(memory, layout);
    }
    #[cfg(feature = "selftest")]
    usage::remove(layout.size());
}

const PAGE_LAYOUT: Layout = match Layout::from_size_align(PAGE_LEN, 16) {
    Ok(layout) => layout,
    Err(_) => panic!("a page has a size"),
};

/// The memory of a page that is no part of a terminal.
pub(crate) struct Page(NonNull<u8>);

impl Page {
    pub(crate) fn new() -> Result<Self, VtError> {
        let memory = NonNull::new(alloc(PAGE_LAYOUT)).ok_or(VtError::OutOfMemory)?;
        // SAFETY: it has this length. Nobody else has it.
        unsafe { memory.write_bytes(0, PAGE_LEN) };
        Ok(Self(memory))
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut u8 {
        self.0.as_ptr()
    }

    pub(crate) fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `new` filled it, and nobody else has it.
        unsafe { slice::from_raw_parts_mut(self.0.as_ptr(), PAGE_LEN) }
    }
}

// SAFETY: it belongs to this alone.
unsafe impl Send for Page {}
// SAFETY: a shared one only gives out what a shared slice does.
unsafe impl Sync for Page {}

impl Drop for Page {
    fn drop(&mut self) {
        // SAFETY: it is from `new`, and is not used again.
        unsafe { free(self.0.as_ptr(), PAGE_LAYOUT) };
    }
}

/// Something else in the memory of a page, which has to be gone before the next terminal needs that.
pub struct OnPage<T>(NonNull<T>);

impl<T> OnPage<T> {
    /// Makes it there, without a copy on the stack. `None` as long as there are terminals.
    #[inline(never)]
    pub fn new(make: impl FnOnce() -> T) -> Option<Self> {
        const { assert!(size_of::<T>() <= PAGE_LEN && align_of::<T>() <= PAGE_LAYOUT.align()) };
        let memory = NonNull::new(alloc(PAGE_LAYOUT))?.cast::<T>();
        // SAFETY: it is large enough, and nobody else has it.
        unsafe { memory.write(make()) };
        Some(Self(memory))
    }
}

impl<T> Deref for OnPage<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: `new` wrote it, and it changes only through `deref_mut`.
        unsafe { self.0.as_ref() }
    }
}

impl<T> DerefMut for OnPage<T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the same, and nobody else has it.
        unsafe { self.0.as_mut() }
    }
}

impl<T> Drop for OnPage<T> {
    fn drop(&mut self) {
        // SAFETY: it is from `new`, and is not used again.
        unsafe {
            self.0.drop_in_place();
            free(self.0.as_ptr().cast(), PAGE_LAYOUT);
        }
    }
}

/// Something of ours that a terminal has, and that stays where it is.
pub(crate) struct Object<T>(NonNull<T>);

impl<T> Object<T> {
    pub(crate) fn new(value: T) -> Result<Self, VtError> {
        const { assert!(size_of::<T>() > 0) };
        let memory =
            NonNull::new(alloc(Layout::new::<T>())).ok_or(VtError::OutOfMemory)?.cast::<T>();
        // SAFETY: it has this layout, and nobody else has it.
        unsafe { memory.write(value) };
        Ok(Self(memory))
    }
}

// SAFETY: it belongs to this alone.
unsafe impl<T: Send> Send for Object<T> {}
// SAFETY: a shared one only gives out what a shared reference does.
unsafe impl<T: Sync> Sync for Object<T> {}

impl<T> Deref for Object<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: `new` wrote it, and it changes only through `deref_mut`.
        unsafe { self.0.as_ref() }
    }
}

impl<T> DerefMut for Object<T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the same, and nobody else has it.
        unsafe { self.0.as_mut() }
    }
}

impl<T> Drop for Object<T> {
    fn drop(&mut self) {
        // SAFETY: it is from `new`, and is not used again.
        unsafe {
            self.0.drop_in_place();
            free(self.0.as_ptr().cast(), Layout::new::<T>());
        }
    }
}

fn layout_from(len: usize, alignment_log2: u8) -> Option<Layout> {
    let align = 1usize.checked_shl(alignment_log2.into())?;
    Layout::from_size_align(len, align).ok().filter(|layout| layout.size() > 0)
}

unsafe extern "C" fn library_alloc(
    _ctx: *mut c_void,
    len: usize,
    alignment: u8,
    _ret_addr: usize,
) -> *mut c_void {
    layout_from(len, alignment).map_or(ptr::null_mut(), |layout| alloc(layout).cast())
}

unsafe extern "C" fn library_free(
    _ctx: *mut c_void,
    memory: *mut c_void,
    len: usize,
    alignment: u8,
    _ret_addr: usize,
) {
    if let Some(layout) = layout_from(len, alignment)
        && !memory.is_null()
    {
        // SAFETY: it is from `library_alloc`, with the same length and alignment.
        unsafe { free(memory.cast(), layout) };
    }
}

static VTABLE: GhosttyAllocatorVtable = GhosttyAllocatorVtable {
    alloc: library_alloc,
    resize: None,
    remap: None,
    free: library_free,
    reserved: [0; 4],
};

/// What `libghostty-vt` gets its memory from.
pub(crate) static ALLOCATOR: GhosttyAllocator = GhosttyAllocator { ctx: 0, vtable: &VTABLE };
