//! The firmware of the CYW43439, which is compressed in the flash. The chip gets it once after each
//! start, as it is unpacked.

use core::ops::Range;

use cyw43::FirmwareSource;

use crate::stage::{Inflater, SharedStage};

/// `build.rs` makes it.
static PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/43439A0.deflate"));
const LEN: usize = match usize::from_str_radix(env!("WIFI_FIRMWARE_LEN"), 10) {
    Ok(len) => len,
    Err(_) => panic!("not a number"),
};

/// A multiple of four, as the window is.
const PIECE: usize = 512;

pub struct WifiFirmware {
    inflater: Inflater,
    packed: &'static [u8],
    len: usize,
    /// What was unpacked, but is not in `piece` yet.
    made: Range<usize>,
    piece: [u8; PIECE],
}

impl WifiFirmware {
    /// # Panics
    /// If something else decompresses, or there is no PSRAM.
    pub fn new(stage: SharedStage) -> Self {
        let inflater = stage.inflater().expect("nothing else runs yet");
        Self { inflater, packed: PACKED, len: 0, made: 0..0, piece: [0; PIECE] }
    }
}

impl FirmwareSource for WifiFirmware {
    /// # Panics
    /// If the flash is damaged.
    fn next(&mut self) -> Option<&[u8]> {
        if self.made.is_empty() {
            if self.inflater.is_done() {
                assert!(self.len == LEN, "The Wi-Fi firmware is damaged");
                return None;
            }
            // As there is always all of the input, each one but the last fills the window.
            let (read, made) = self.inflater.inflate(self.packed).expect("the Wi-Fi firmware");
            assert!(!made.is_empty(), "The Wi-Fi firmware is damaged");
            self.packed = &self.packed[read..];
            self.len += made.len();
            self.made = made;
        }
        let len = self.made.len().min(PIECE);
        let piece = &mut self.piece[..len];
        let now = self.made.start..self.made.start + len;
        self.made.start = now.end;
        self.inflater.with_output(now, |bytes| piece.copy_from_slice(bytes));
        Some(piece)
    }
}
