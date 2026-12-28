//! Bridges Rust's global `alloc` allocator to `GhosttyAllocator` with live/peak
//! byte tracking so we can observe exact RAM consumption on RP2350.

#![expect(unsafe_code, reason = "functions for a library with a C interface")]

use alloc::alloc::{Layout, alloc, dealloc};
use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::ffi::{GhosttyAllocator, GhosttyAllocatorVtable};

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Returns `(current_live_bytes, peak_live_bytes)` allocated by `libghostty-vt`.
pub fn memory_stats() -> (usize, usize) {
    (LIVE_BYTES.load(Ordering::Relaxed), PEAK_BYTES.load(Ordering::Relaxed))
}

/// Resets the recorded peak memory watermark to the current live usage.
pub fn reset_peak_memory() {
    let live = LIVE_BYTES.load(Ordering::Relaxed);
    PEAK_BYTES.store(live, Ordering::Relaxed);
}

#[inline]
fn layout_from(len: usize, alignment_log2: u8) -> Option<Layout> {
    if len == 0 || alignment_log2 >= 29 {
        return None;
    }
    let align = 1usize << (alignment_log2 as usize);
    Layout::from_size_align(len, align).ok()
}

unsafe extern "C" fn rust_alloc(
    _ctx: *mut c_void,
    len: usize,
    alignment: u8,
    _ret_addr: usize,
) -> *mut c_void {
    let Some(layout) = layout_from(len, alignment) else {
        return ptr::null_mut();
    };
    // SAFETY: `layout_from` refuses a length of 0.
    let ptr = unsafe { alloc(layout) };
    if !ptr.is_null() {
        let new_live = LIVE_BYTES.fetch_add(len, Ordering::Relaxed) + len;
        let mut peak = PEAK_BYTES.load(Ordering::Relaxed);
        while new_live > peak {
            match PEAK_BYTES.compare_exchange_weak(
                peak,
                new_live,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => peak = actual,
            }
        }
    }
    ptr.cast()
}

unsafe extern "C" fn rust_free(
    _ctx: *mut c_void,
    memory: *mut c_void,
    memory_len: usize,
    alignment: u8,
    _ret_addr: usize,
) {
    if memory.is_null() {
        return;
    }
    if let Some(layout) = layout_from(memory_len, alignment) {
        // SAFETY: it is from `rust_alloc`, with the same length and alignment.
        unsafe { dealloc(memory.cast(), layout) };
        LIVE_BYTES.fetch_sub(memory_len, Ordering::Relaxed);
    }
}

static VTABLE: GhosttyAllocatorVtable = GhosttyAllocatorVtable {
    alloc: rust_alloc,
    resize: None,
    remap: None,
    free: rust_free,
    reserved: [0; 4],
};

/// Global `GhosttyAllocator` backed by Rust's `#[global_allocator]`.
pub static RUST_ALLOCATOR: GhosttyAllocator = GhosttyAllocator { ctx: 0, vtable: &VTABLE };
