//! The firmware of the CYW43439, which is compressed in the flash. The chip gets it once after each
//! start, when most of the heap is still free.

use alloc::vec;
use alloc::vec::Vec;

use cyw43::{A4, Aligned};
use miniz_oxide::inflate::TINFLStatus;
use miniz_oxide::inflate::core::inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
use miniz_oxide::inflate::core::{DecompressorOxide, decompress};

use crate::net::try_boxed;

/// `build.rs` makes it.
static PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/43439A0.deflate"));
const LEN: usize = match usize::from_str_radix(env!("WIFI_FIRMWARE_LEN"), 10) {
    Ok(len) => len,
    Err(_) => panic!("not a number"),
};

pub struct WifiFirmware(Vec<u32>);

impl WifiFirmware {
    fn bytes_mut(&mut self) -> &mut [u8] {
        // Safety: the words have at least `LEN` bytes, and any bytes make words.
        unsafe { core::slice::from_raw_parts_mut(self.0.as_mut_ptr().cast(), LEN) }
    }

    pub fn as_aligned(&self) -> &Aligned<A4, [u8]> {
        // The length stays the same with the cast below, so it is that of the bytes.
        let bytes = core::ptr::slice_from_raw_parts(self.0.as_ptr(), LEN);
        // Safety: it is what `bytes_mut` has, and `Aligned` only adds that words are aligned.
        unsafe { &*(bytes as *const Aligned<A4, [u8]>) }
    }
}

/// # Panics
/// If the flash is damaged.
#[inline(never)]
pub fn unpack() -> WifiFirmware {
    let mut firmware = WifiFirmware(vec![0; LEN.div_ceil(4)]);
    let mut state = try_boxed(DecompressorOxide::new).expect("the heap is still empty");
    let flags = TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
    let (status, _, len) = decompress(&mut state, PACKED, firmware.bytes_mut(), 0, flags);
    assert!(status == TINFLStatus::Done && len == LEN, "The Wi-Fi firmware is damaged");
    firmware
}
