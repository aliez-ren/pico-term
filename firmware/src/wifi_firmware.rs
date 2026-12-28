//! The firmware of the CYW43439, which is compressed in the flash. The chip gets it once after each
//! start, as it is unpacked.

use cyw43::FirmwareSource;
use pico_term_core::rex_output::Inflater;

use crate::room;

/// `build.rs` makes it.
static PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/43439A0.deflate"));
const LEN: usize = match usize::from_str_radix(env!("WIFI_FIRMWARE_LEN"), 10) {
    Ok(len) => len,
    Err(_) => panic!("not a number"),
};

pub struct WifiFirmware {
    inflater: Inflater,
    packed: &'static [u8],
    len: usize,
}

impl WifiFirmware {
    /// # Panics
    /// If something else has the room.
    pub fn new() -> Self {
        let inflater = room::inflater().expect("nothing else runs yet");
        Self { inflater, packed: PACKED, len: 0 }
    }
}

impl FirmwareSource for WifiFirmware {
    /// # Panics
    /// If the flash is damaged.
    fn next(&mut self) -> Option<&[u8]> {
        if self.inflater.is_done() {
            assert!(self.len == LEN, "The Wi-Fi firmware is damaged");
            return None;
        }
        // As there is always all of the input, each one but the last fills the window.
        let (read, made) = self.inflater.inflate(self.packed).expect("the Wi-Fi firmware");
        assert!(!made.is_empty(), "The Wi-Fi firmware is damaged");
        self.packed = &self.packed[read..];
        self.len += made.len();
        Some(self.inflater.output(made))
    }
}
