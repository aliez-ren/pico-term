//! The heap: most of the on-chip SRAM, for terminals, connections, Tailscale and the IME.

use core::alloc::{GlobalAlloc, Layout};
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use embedded_alloc::LlffHeap;

const SIZE: usize = 411 * 1024;
pub static mut MEMORY: [MaybeUninit<u8>; SIZE] = [MaybeUninit::uninit(); SIZE];

#[global_allocator]
static HEAP: Heap = Heap {
    heap: LlffHeap::empty(),
};
/// The most bytes in use so far.
static HEAP_PEAK: AtomicUsize = AtomicUsize::new(0);

struct Heap {
    heap: LlffHeap,
}

unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { self.heap.alloc(layout) };
        HEAP_PEAK.fetch_max(self.heap.used(), Relaxed);
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { self.heap.dealloc(ptr, layout) }
    }
}

/// To be called once, before anything else.
pub fn init() {
    unsafe { HEAP.heap.init(&raw mut MEMORY as usize, SIZE) }
}

/// Bytes in use now, and at most since [`reset_peak`].
#[allow(dead_code)] // For the tests.
pub fn usage() -> (usize, usize) {
    (HEAP.heap.used(), HEAP_PEAK.load(Relaxed))
}

#[allow(dead_code)]
pub fn reset_peak() {
    HEAP_PEAK.store(HEAP.heap.used(), Relaxed);
}
