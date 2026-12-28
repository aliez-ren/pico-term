//! Unpacks what the device downloads, and takes in a new firmware for it, as the UF2 file that
//! `scripts/build-uf2.sh` makes, and checks it. Writing it to the flash is up to the firmware that runs.

use heapless::{String, Vec};
use pico_term_vt::num::{to_u8, to_u32};

use crate::fixed::whole;
use crate::i18n::Text;
use crate::psram::PsramStore;
use crate::rex_output::{Inflater, InflaterMemory};
use crate::text;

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
fn version_in(sector: &[u8]) -> Option<String<INFO_LEN>> {
    let at = sector.windows(MARK.len()).position(|bytes| bytes == MARK)?;
    let rest = sector[at + MARK.len()..].split(|&byte| byte == 0).next()?;
    core::str::from_utf8(rest).ok().and_then(whole)
}

pub const CRC_START: u32 = !0;

/// CRC-32 without a table, so that it also works while the flash cannot be read.
#[inline(always)]
#[expect(clippy::inline_always, reason = "it has to be where it is used, in RAM")]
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

/// What [`crc_step`] makes of each byte. A download spends a quarter of its time on checksums without.
static CRC_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        table[byte] = crc_step(0, to_u8(byte));
        byte += 1;
    }
    table
};

#[must_use]
pub fn crc(bytes: &[u8]) -> u32 {
    crc_more(CRC_START, bytes)
}

fn crc_more(crc: u32, bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(crc, |crc, &byte| (crc >> 8) ^ CRC_TABLE[usize::from(crc.to_le_bytes()[0] ^ byte)])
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
    /// It is no dictionary, or not the one that was asked for.
    OtherDictionary,
    Card,
}

impl UpdateError {
    #[must_use]
    pub const fn message(self) -> Text {
        match self {
            Self::NotUf2 => text::NOT_UF2,
            Self::OtherChip => text::OTHER_CHIP,
            Self::Damaged => text::FILE_DAMAGED,
            Self::Incomplete => text::FILE_INCOMPLETE,
            Self::OtherFirmware => text::OTHER_FIRMWARE,
            Self::Memory => text::PSRAM_UNRELIABLE,
            Self::OtherDictionary => text::OTHER_DICTIONARY,
            Self::Card => text::CARD_FAILED,
        }
    }
}

/// A firmware that is complete, in the PSRAM.
#[derive(Debug)]
pub struct Firmware {
    pub version: String<INFO_LEN>,
    /// In order, beginning with the first one of the flash.
    pub sectors: Vec<Sector, { FLASH_BYTES / SECTOR }>,
}

impl Firmware {
    /// For [`Unpacker::new`].
    pub const EMPTY: Self = Self { version: String::new(), sectors: Vec::new() };
}

/// What becomes of a file as it arrives.
pub trait Target {
    /// # Errors
    /// If it is not what it should be, or cannot be kept.
    fn push(&mut self, bytes: &[u8]) -> Result<(), UpdateError>;

    /// All of it came.
    ///
    /// # Errors
    /// The same.
    fn finish(&mut self) -> Result<(), UpdateError>;
}

impl Target for &mut dyn Target {
    fn push(&mut self, bytes: &[u8]) -> Result<(), UpdateError> {
        (**self).push(bytes)
    }

    fn finish(&mut self) -> Result<(), UpdateError> {
        (**self).finish()
    }
}

/// Puts a firmware into the PSRAM.
pub struct Receiver<'a, P> {
    psram: &'a mut P,
    /// The block of the file that is not complete yet.
    block: Vec<u8, BLOCK>,
    blocks: u32,
    total: u32,
    sector: &'a mut [u8; SECTOR],
    /// The one in `sector`.
    index: Option<usize>,
    firmware: &'a mut Firmware,
}

impl<'a, P: PsramStore> Receiver<'a, P> {
    /// What it is goes to `firmware`. It needs a `sector` to work with.
    #[must_use]
    pub fn new(psram: &'a mut P, firmware: &'a mut Firmware, sector: &'a mut [u8; SECTOR]) -> Self {
        firmware.sectors.clear();
        sector.fill(0xFF);
        Self { psram, block: Vec::new(), blocks: 0, total: 0, sector, index: None, firmware }
    }

    /// Whether there is nothing more to come.
    fn is_complete(&self) -> bool {
        self.total != 0 && self.blocks == self.total
    }

    fn take_block(&mut self, block: &[u8]) -> Result<(), UpdateError> {
        let word = |at: usize| {
            u32::from_le_bytes([block[at], block[at + 1], block[at + 2], block[at + 3]])
        };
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
            self.store_sector()?;
            if self.firmware.sectors.last().is_some_and(|last| last.index as usize >= index) {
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
    fn store_sector(&mut self) -> Result<(), UpdateError> {
        let Some(index) = self.index.take() else {
            return Ok(());
        };
        let sector = Sector { index: to_u32(index), crc: crc(self.sector) };
        let stored = self.psram.write(index * SECTOR, self.sector)
            && self.psram.read(index * SECTOR, self.sector)
            && crc(self.sector) == sector.crc;
        if !stored {
            return Err(UpdateError::Memory);
        }
        // They only go up, so there is room for all.
        self.firmware.sectors.push(sector).map_err(|_| UpdateError::Damaged)
    }
}

impl<P: PsramStore> Target for Receiver<'_, P> {
    fn push(&mut self, mut bytes: &[u8]) -> Result<(), UpdateError> {
        while !bytes.is_empty() && !self.is_complete() {
            let (now, later) = bytes.split_at(bytes.len().min(BLOCK - self.block.len()));
            let _ = self.block.extend_from_slice(now);
            bytes = later;
            if self.block.is_full() {
                let block = core::mem::take(&mut self.block);
                self.take_block(&block)?;
            }
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), UpdateError> {
        if !self.is_complete() {
            return Err(UpdateError::Incomplete);
        }
        self.store_sector()?;
        if self.firmware.sectors.first().is_none_or(|first| first.index != 0) {
            return Err(UpdateError::OtherFirmware);
        }
        if !self.psram.read(0, self.sector) {
            return Err(UpdateError::Memory);
        }
        self.firmware.version = version_in(self.sector).ok_or(UpdateError::OtherFirmware)?;
        Ok(())
    }
}

/// What gzip writes before the compressed file without its name (`-n`). The rest is a time and such.
const GZIP: [u8; 4] = [0x1F, 0x8B, 8, 0];
const GZIP_HEADER: usize = 10;
/// The checksum and the length of the file.
const GZIP_TRAILER: usize = 8;

/// Unpacks a file that is compressed with gzip as it arrives.
pub struct Unpacker<M, T> {
    header: Vec<u8, GZIP_HEADER>,
    inflater: Inflater<M>,
    trailer: Vec<u8, GZIP_TRAILER>,
    crc: u32,
    len: usize,
    target: T,
}

impl<M: InflaterMemory, T: Target> Unpacker<M, T> {
    #[must_use]
    pub const fn new(inflater: Inflater<M>, target: T) -> Self {
        Self { header: Vec::new(), inflater, trailer: Vec::new(), crc: CRC_START, len: 0, target }
    }

    /// Whether there is nothing more to come.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.trailer.is_full()
    }

    /// # Errors
    /// If it is damaged, or the target does not take it.
    pub fn push(&mut self, mut bytes: &[u8]) -> Result<(), UpdateError> {
        while !bytes.is_empty() && !self.is_complete() {
            if !self.header.is_full() {
                bytes = fill(&mut self.header, bytes);
                if self.header.is_full() && !self.header.starts_with(&GZIP) {
                    return Err(UpdateError::Damaged);
                }
            } else if self.inflater.is_done() {
                bytes = fill(&mut self.trailer, bytes);
            } else {
                let (read, made) =
                    self.inflater.inflate(bytes).map_err(|_| UpdateError::Damaged)?;
                bytes = &bytes[read..];
                let Self { inflater, crc, len, target, .. } = self;
                inflater.with_output(made, |file| {
                    *crc = crc_more(*crc, file);
                    *len += file.len();
                    target.push(file)
                })?;
            }
        }
        Ok(())
    }

    /// # Errors
    /// If something is missing or damaged, or the target does not take it.
    pub fn finish(mut self) -> Result<(), UpdateError> {
        let &[c0, c1, c2, c3, l0, l1, l2, l3] = self.trailer.as_slice() else {
            return Err(UpdateError::Incomplete);
        };
        let (crc, len) =
            (u32::from_le_bytes([c0, c1, c2, c3]), u32::from_le_bytes([l0, l1, l2, l3]));
        if !self.crc != crc || self.len != len as usize {
            return Err(UpdateError::Damaged);
        }
        self.target.finish()
    }
}

/// Moves bytes to `part` until it is full, and returns the others.
fn fill<'a, const N: usize>(part: &mut Vec<u8, N>, bytes: &'a [u8]) -> &'a [u8] {
    let (now, later) = bytes.split_at(bytes.len().min(N - part.len()));
    let _ = part.extend_from_slice(now);
    later
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::boxed::Box;
    use alloc::vec::Vec;

    use super::*;
    use crate::rex_output::tests::inflater;
    use crate::selftest::Board;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![checksum_is_the_usual_one];

    pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
        firmware_is_put_in_its_place,
        other_files_are_refused,
        packed_files_are_unpacked
    ];

    fn checksum_is_the_usual_one() {
        assert_eq!(!crc(b"123456789"), 0xCBF4_3926);
        // The one that checks the flash.
        assert_eq!(
            b"123456789".iter().fold(CRC_START, |crc, &byte| crc_step(crc, byte)),
            crc(b"123456789")
        );
    }

    /// A block with `PAGE` bytes for each of `addresses`. The first one says what the firmware is.
    fn uf2(addresses: &[u32], version: Option<&str>) -> Vec<u8> {
        let mut file = Vec::new();
        for (number, &address) in addresses.iter().enumerate() {
            let mut block = [0; BLOCK];
            let mut put =
                |at: usize, word: u32| block[at..at + 4].copy_from_slice(&word.to_le_bytes());
            put(0, 0x0A32_4655);
            put(4, 0x9E5D_5157);
            put(8, HAS_FAMILY);
            put(12, address);
            put(16, to_u32(PAGE));
            put(20, to_u32(number));
            put(24, to_u32(addresses.len()));
            put(28, FAMILY_RP2350_ARM_S);
            put(508, 0x0AB1_6F30);
            block[32..32 + PAGE].fill(to_u8((number + 1) % 256));
            if let (0, Some(version)) = (number, version) {
                block[40..40 + INFO_LEN].copy_from_slice(&firmware_info(version));
            }
            file.extend_from_slice(&block);
        }
        file
    }

    const ADDRESSES: [u32; 4] = [0x1000_0000, 0x1000_0100, 0x1000_1F00, 0x103F_FF00];

    fn receive(board: &Board, file: &[u8], step: usize) -> Result<Box<Firmware>, UpdateError> {
        let mut psram = board.psram(FLASH_BYTES);
        let (mut firmware, mut sector) = (Box::new(Firmware::EMPTY), Box::new([0; SECTOR]));
        let mut receiver = Receiver::new(&mut psram, &mut firmware, &mut sector);
        for bytes in file.chunks(step) {
            receiver.push(bytes)?;
        }
        receiver.finish()?;
        Ok(firmware)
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

    /// `uf2(&ADDRESSES, Some("1.2.3 (abc)"))`, by `gzip -9n`.
    const PACKED: &[u8] = include_bytes!("../assets/selftest/firmware.uf2.gz");

    fn packed_files_are_unpacked(board: &Board) {
        let unpack = |file: &[u8], step: usize| {
            let mut psram = board.psram(FLASH_BYTES);
            let (mut firmware, mut sector) = (Box::new(Firmware::EMPTY), Box::new([0; SECTOR]));
            let receiver = Receiver::new(&mut psram, &mut firmware, &mut sector);
            let mut unpacker = Unpacker::new(inflater(), receiver);
            for bytes in file.chunks(step) {
                unpacker.push(bytes)?;
            }
            unpacker.finish()?;
            Ok::<_, UpdateError>(firmware)
        };
        let plain = receive(board, &uf2(&ADDRESSES, Some("1.2.3 (abc)")), 4096).unwrap();
        for step in 1..=PACKED.len() {
            let firmware = unpack(PACKED, step).unwrap();
            assert_eq!(firmware.version, plain.version);
            assert_eq!(firmware.sectors, plain.sectors);
        }
        for len in [0, 5, 10, 60, PACKED.len() - 8, PACKED.len() - 1] {
            assert_eq!(unpack(&PACKED[..len], 7).unwrap_err(), UpdateError::Incomplete);
        }
        // The header, the checksum and the length.
        for at in [0, 3, PACKED.len() - 8, PACKED.len() - 4] {
            let mut file = Vec::from(PACKED);
            file[at] ^= 1;
            assert_eq!(unpack(&file, 100).unwrap_err(), UpdateError::Damaged, "{at}");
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
