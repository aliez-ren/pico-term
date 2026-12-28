//! The heap, for Tailscale, the IME, the lists and messages. Connections have memory of their own, and
//! what takes turns is in `room.rs`.

#![expect(unsafe_code, reason = "that is what an allocator is")]

use core::alloc::{GlobalAlloc, Layout};
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use embedded_alloc::LlffHeap;

/// The tests have no room, but several terminals at once, and servers.
pub const SIZE: usize = if cfg!(feature = "selftest") { 256 * 1024 } else { 100 * 1024 };
/// Only for the heap, and for the stack of a fault, after which nothing uses the heap.
pub static mut MEMORY: [MaybeUninit<u8>; SIZE] = [MaybeUninit::uninit(); SIZE];

#[global_allocator]
static HEAP: Heap = Heap { heap: LlffHeap::empty() };
/// The most bytes in use so far.
static HEAP_PEAK: AtomicUsize = AtomicUsize::new(0);

struct Heap {
    heap: LlffHeap,
}

// SAFETY: it is that of `LlffHeap`, which also has a critical section for each call.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller promises the same.
        let ptr = unsafe { self.heap.alloc(layout) };
        HEAP_PEAK.fetch_max(self.heap.used(), Relaxed);
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller promises the same.
        unsafe { self.heap.dealloc(ptr, layout) }
    }
}

/// To be called once, before anything else.
pub fn init() {
    assert_eq!(HEAP.heap.free() + HEAP.heap.used(), 0, "the heap is there already");
    // SAFETY: it had no memory yet, and this is for nothing else.
    unsafe { HEAP.heap.init(&raw mut MEMORY as usize, SIZE) }
}

/// Bytes in use now, and at most since [`reset_peak`].
pub fn usage() -> (usize, usize) {
    (HEAP.heap.used(), HEAP_PEAK.load(Relaxed))
}

pub fn reset_peak() {
    HEAP_PEAK.store(HEAP.heap.used(), Relaxed);
}
