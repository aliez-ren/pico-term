//! The firmware of the CYW43439, which is compressed in the flash. The chip gets it once after each
//! start, when most of the heap is still free.

use alloc::boxed::Box;
use core::pin::Pin;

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

pub struct WifiFirmware(Pin<Box<Aligned<A4, [u8; LEN]>>>);

impl WifiFirmware {
    pub fn as_aligned(&self) -> &Aligned<A4, [u8]> {
        &*self.0
    }
}

/// # Panics
/// If the flash is damaged.
#[inline(never)]
#[expect(clippy::large_stack_arrays, reason = "`try_boxed` makes it on the heap")]
pub fn unpack() -> WifiFirmware {
    let mut firmware = try_boxed(|| Aligned([0; LEN])).expect("the heap is still empty");
    let mut state = try_boxed(DecompressorOxide::new).expect("the heap is still empty");
    let flags = TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
    let (status, _, len) = decompress(&mut state, PACKED, &mut **firmware, 0, flags);
    assert!(status == TINFLStatus::Done && len == LEN, "The Wi-Fi firmware is damaged");
    WifiFirmware(firmware)
}
