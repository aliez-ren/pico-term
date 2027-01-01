//! Memory for what is only there for a moment. Nothing that uses it calls anything else that does.

#![expect(unsafe_code, reason = "the linker says where it is")]

use crate::room::{Memory, Room};
use crate::scrollback::MAX_LINE;

// SAFETY: `firmware/memory.x` has it where the chip has 4 KiB for USB, which nothing else uses.
unsafe extern "C" {
    /// Whoever runs this has to make it usable before, as `firmware/src/usb_ram.rs` does.
    safe static usb_ram: Memory<MAX_LINE, 1>;
}
const _: () = assert!(size_of::<Memory<MAX_LINE, 1>>() <= 4096, "there is no more");

/// For a line of the history, a page of the dictionary, or a part of the file with the words that were
/// chosen.
// SAFETY: nothing else has it.
pub(crate) static WORK: Room<MAX_LINE, 1, &Memory<MAX_LINE, 1>> = unsafe { Room::over(&usb_ram) };
