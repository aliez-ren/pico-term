//! Takes in a new firmware for the device, as the UF2 file that `scripts/build-uf2.sh` makes, and
//! checks it. Writing it to the flash is up to the firmware that runs.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::psram::PsramStore;

/// What the flash is erased by.
pub const SECTOR: usize = 4096;
const FLASH_BASE: u32 = 0x1000_0000;
/// The flash of the Pico 2 W. The PSRAM up to here holds the new contents, each byte at its place.
pub const FLASH_BYTES: usize = 4 * 1024 * 1024;

const BLOCK: usize = 512;
const PAGE: usize = 256;
const FAMILY_RP2350_ARM_S: u32 = 0xE48B_FF59;
const HAS_FAMILY: u32 = 0x2000;

/// In the first sector of every firmware that can update itself, before its version.
const MARK: &[u8] = b"PICO TERM firmware ";
pub const INFO_LEN: usize = 80;

/// What a firmware has in its first sector to say what it is. The rest is 0.
///
/// # Panics
/// If the version is too long, which only happens while building.
#[must_use]
pub const fn firmware_info(version: &str) -> [u8; INFO_LEN] {
    let mut info = [0; INFO_LEN];
    let version = version.as_bytes();
    assert!(MARK.len() + version.len() < INFO_LEN);
    let mut at = 0;
    while at < MARK.len() + version.len() {
        info[at] = if at < MARK.len() { MARK[at] } else { version[at - MARK.len()] };
        at += 1;
    }
    info
}

/// The version in the first sector of a firmware.
fn version_in(sector: &[u8]) -> Option<String> {
    let at = sector.windows(MARK.len()).position(|bytes| bytes == MARK)?;
    let rest = sector[at + MARK.len()..].split(|&byte| byte == 0).next()?;
    core::str::from_utf8(rest).ok().map(String::from)
}

pub const CRC_START: u32 = !0;

/// CRC-32 without a table, so that it also works while the flash cannot be read.
#[inline(always)]
#[allow(clippy::inline_always)] // It has to be where it is used, in RAM.
#[must_use]
pub const fn crc_step(crc: u32, byte: u8) -> u32 {
    let mut crc = crc ^ byte as u32;
    let mut bit = 0;
    while bit < 8 {
        crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        bit += 1;
    }
    crc
}

#[must_use]
pub fn crc(bytes: &[u8]) -> u32 {
    bytes.iter().fold(CRC_START, |crc, &byte| crc_step(crc, byte))
}

/// One sector of the flash and the checksum of what belongs there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct Sector {
    pub index: u32,
    pub crc: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateError {
    NotUf2,
    OtherChip,
    Damaged,
    Incomplete,
    /// It is for this chip, but does not say that it is ours.
    OtherFirmware,
    Memory,
}

impl UpdateError {
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::NotUf2 => "This is not a UF2 file",
            Self::OtherChip => "This is not for the Pico 2 W",
            Self::Damaged => "The file is damaged",
            Self::Incomplete => "Only a part of the file came",
            Self::OtherFirmware => "This is not PICO TERM, or too old to update itself",
            Self::Memory => "The PSRAM does not keep what is written to it",
        }
    }
}

/// A firmware that is complete, in the PSRAM.
#[derive(Debug)]
pub struct Firmware {
    pub version: String,
    /// In order, beginning with the first one of the flash.
    pub sectors: Vec<Sector>,
}

/// Puts the file into the PSRAM as it arrives.
pub struct Receiver {
    /// The block of the file that is not complete yet.
    block: Vec<u8>,
    blocks: u32,
    total: u32,
    sector: Box<[u8]>,
    /// The one in `sector`.
    index: Option<usize>,
    sectors: Vec<Sector>,
}

impl Default for Receiver {
    fn default() -> Self {
        Self {
            block: Vec::with_capacity(BLOCK),
            blocks: 0,
            total: 0,
            sector: vec![0xFF; SECTOR].into_boxed_slice(),
            index: None,
            sectors: Vec::with_capacity(FLASH_BYTES / SECTOR),
        }
    }
}

impl Receiver {
    /// Bytes that arrived, and those of the whole file, which is 0 until it is known.
    #[must_use]
    pub fn progress(&self) -> (usize, usize) {
        (self.blocks as usize * BLOCK + self.block.len(), self.total as usize * BLOCK)
    }

    /// Whether there is nothing more to come.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.total != 0 && self.blocks == self.total
    }

    pub fn push<P: PsramStore>(&mut self, psram: &mut P, mut bytes: &[u8]) -> Result<(), UpdateError> {
        while !bytes.is_empty() && !self.is_complete() {
            let (now, later) = bytes.split_at(bytes.len().min(BLOCK - self.block.len()));
            self.block.extend_from_slice(now);
            bytes = later;
            if self.block.len() == BLOCK {
                let block = core::mem::take(&mut self.block);
                self.take_block(psram, &block)?;
                self.block = block;
                self.block.clear();
            }
        }
        Ok(())
    }

    fn take_block<P: PsramStore>(&mut self, psram: &mut P, block: &[u8]) -> Result<(), UpdateError> {
        let word = |at: usize| u32::from_le_bytes([block[at], block[at + 1], block[at + 2], block[at + 3]]);
        if (word(0), word(4), word(508)) != (0x0A32_4655, 0x9E5D_5157, 0x0AB1_6F30) {
            return Err(if self.blocks == 0 { UpdateError::NotUf2 } else { UpdateError::Damaged });
        }
        if word(8) != HAS_FAMILY || word(28) != FAMILY_RP2350_ARM_S {
            return Err(UpdateError::OtherChip);
        }
        let (number, total) = (word(20), word(24));
        if self.blocks == 0 {
            self.total = total;
        }
        let at = word(12).wrapping_sub(FLASH_BASE) as usize;
        if number != self.blocks || total != self.total || total == 0 || word(16) as usize != PAGE {
            return Err(UpdateError::Damaged);
        }
        if at >= FLASH_BYTES || !at.is_multiple_of(PAGE) {
            return Err(UpdateError::OtherChip);
        }
        let index = at / SECTOR;
        if self.index != Some(index) {
            self.store_sector(psram)?;
            if self.sectors.last().is_some_and(|last| last.index as usize >= index) {
                return Err(UpdateError::Damaged);
            }
            self.sector.fill(0xFF);
            self.index = Some(index);
        }
        self.sector[at % SECTOR..][..PAGE].copy_from_slice(&block[32..32 + PAGE]);
        self.blocks += 1;
        Ok(())
    }

    /// Writes the sector that was collected to the PSRAM, if there is one, and checks that.
    fn store_sector<P: PsramStore>(&mut self, psram: &mut P) -> Result<(), UpdateError> {
        let Some(index) = self.index.take() else {
            return Ok(());
        };
        let sector = Sector { index: index as u32, crc: crc(&self.sector) };
        let stored = psram.write(index * SECTOR, &self.sector)
            && psram.read(index * SECTOR, &mut self.sector)
            && crc(&self.sector) == sector.crc;
        if !stored {
            return Err(UpdateError::Memory);
        }
        self.sectors.push(sector);
        Ok(())
    }

    pub fn finish<P: PsramStore>(mut self, psram: &mut P) -> Result<Firmware, UpdateError> {
        if !self.is_complete() {
            return Err(UpdateError::Incomplete);
        }
        self.store_sector(psram)?;
        if self.sectors.first().is_none_or(|first| first.index != 0) {
            return Err(UpdateError::OtherFirmware);
        }
        if !psram.read(0, &mut self.sector) {
            return Err(UpdateError::Memory);
        }
        let version = version_in(&self.sector).ok_or(UpdateError::OtherFirmware)?;
        Ok(Firmware { version, sectors: self.sectors })
    }
}

/// The command that prints the file on the server. It is looked for in the home folder.
#[must_use]
pub fn read_command(file: &str) -> String {
    let file = file.trim();
    let file = file.strip_prefix("~/").unwrap_or(file);
    let mut command = String::from("exec cat -- '");
    command.push_str(&file.replace('\'', r"'\''"));
    command.push_str("' 2>/dev/null");
    command
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::selftest::Board;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![files_are_quoted_for_the_shell, checksum_is_the_usual_one];

    pub const BOARD_TESTS: &[Test<fn(&Board)>] =
        &test_list![firmware_is_put_in_its_place, other_files_are_refused];

    fn files_are_quoted_for_the_shell() {
        assert_eq!(read_command(" ~/a b.uf2"), "exec cat -- 'a b.uf2' 2>/dev/null");
        assert_eq!(read_command("/x'; rm y"), r"exec cat -- '/x'\''; rm y' 2>/dev/null");
    }

    fn checksum_is_the_usual_one() {
        assert_eq!(!crc(b"123456789"), 0xCBF4_3926);
    }

    /// A block with `PAGE` bytes for each of `addresses`. The first one says what the firmware is.
    fn uf2(addresses: &[u32], version: Option<&str>) -> Vec<u8> {
        let mut file = Vec::new();
        for (number, &address) in addresses.iter().enumerate() {
            let mut block = [0; BLOCK];
            let mut put = |at: usize, word: u32| block[at..at + 4].copy_from_slice(&word.to_le_bytes());
            put(0, 0x0A32_4655);
            put(4, 0x9E5D_5157);
            put(8, HAS_FAMILY);
            put(12, address);
            put(16, PAGE as u32);
            put(20, number as u32);
            put(24, addresses.len() as u32);
            put(28, FAMILY_RP2350_ARM_S);
            put(508, 0x0AB1_6F30);
            block[32..32 + PAGE].fill(number as u8 + 1);
            if let (0, Some(version)) = (number, version) {
                block[40..40 + INFO_LEN].copy_from_slice(&firmware_info(version));
            }
            file.extend_from_slice(&block);
        }
        file
    }

    const ADDRESSES: [u32; 4] = [0x1000_0000, 0x1000_0100, 0x1000_1F00, 0x103F_FF00];

    fn receive(board: &Board, file: &[u8], step: usize) -> Result<Firmware, UpdateError> {
        let mut psram = board.psram(FLASH_BYTES);
        let mut receiver = Receiver::default();
        for bytes in file.chunks(step) {
            receiver.push(&mut psram, bytes)?;
        }
        receiver.finish(&mut psram)
    }

    fn firmware_is_put_in_its_place(board: &Board) {
        let file = uf2(&ADDRESSES, Some("1.2.3 (abc)"));
        for step in [1, 500, 4096] {
            let firmware = receive(board, &file, step).unwrap();
            assert_eq!(firmware.version, "1.2.3 (abc)");
            let sectors: Vec<u32> = firmware.sectors.iter().map(|sector| sector.index).collect();
            assert_eq!(sectors, [0, 1, 1023]);
            let mut sector = [0; SECTOR];
            assert!(board.psram(FLASH_BYTES).read(SECTOR, &mut sector));
            assert_eq!(crc(&sector), firmware.sectors[1].crc);
            // What the file leaves out is like erased flash.
            assert_eq!((sector[0xEFF], sector[0xF00], sector[0xFFF]), (0xFF, 3, 3));
        }
    }

    fn other_files_are_refused(board: &Board) {
        let good = uf2(&ADDRESSES, Some("1"));
        let refused = |file: &[u8]| receive(board, file, 1000).unwrap_err();
        let changed = |at: usize, to: u8| {
            let mut file = good.clone();
            file[at] = to;
            refused(&file)
        };
        assert_eq!(refused(&[]), UpdateError::Incomplete);
        assert_eq!(refused(&good[..good.len() - 1]), UpdateError::Incomplete);
        assert_eq!(refused(&[b'x'; 600]), UpdateError::NotUf2);
        assert_eq!(changed(28, 0x56), UpdateError::OtherChip);
        assert_eq!(changed(BLOCK + 508, 0), UpdateError::Damaged);
        assert_eq!(changed(BLOCK + 20, 2), UpdateError::Damaged);
        assert_eq!(refused(&uf2(&ADDRESSES, None)), UpdateError::OtherFirmware);
        assert_eq!(refused(&uf2(&ADDRESSES[2..], Some("1"))), UpdateError::OtherFirmware);
        assert_eq!(refused(&uf2(&[0x1000_0000, 0x1040_0000], Some("1"))), UpdateError::OtherChip);
        let twice = [0x1000_0000, 0x1000_1000, 0x1000_0100];
        assert_eq!(refused(&uf2(&twice, Some("1"))), UpdateError::Damaged);
    }
}
