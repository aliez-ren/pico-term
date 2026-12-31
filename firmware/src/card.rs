//! The microSD card behind the file system.
//!
//! `embedded-sdmmc` writes each block of 512 bytes alone, and a card takes about 2 ms for one, as it writes
//! a whole page of its flash again. Between [`Card::start_long_write`] and [`Card::end_long_write`],
//! blocks that follow each other are one write for the card, however many there are. What the file system
//! notes for each cluster would end that write again and again, so [`LongWrite`] keeps it until there is a
//! block of it.

use core::cell::{Cell, RefCell};

use embassy_rp::Peri;
use embassy_rp::gpio::{Level, Output};
use embassy_rp::pac;
use embassy_rp::peripherals::{PIN_16, PIN_17, PIN_18, PIN_19, SPI0};
use embassy_rp::spi::{Blocking, Config as SpiConfig, Error as SpiError, Spi};
use embassy_time::{Delay, Duration, Instant, Timer};
use embedded_hal::spi::{ErrorType, Operation, SpiBus, SpiDevice};
use embedded_hal_bus::spi::ExclusiveDevice;
use embedded_sdmmc::embedded_sdmmc_types::sdcard::{
    CardType, DATA_RES_ACCEPTED, DATA_RES_MASK, R1_IDLE_STATE, R1_READY_STATE, STOP_TRAN_TOKEN,
    WRITE_MULTIPLE_TOKEN, crc7, crc16,
};
use embedded_sdmmc::{Block, BlockCount, BlockDevice, BlockIdx, SdCard, SdCardError};

/// The most that every card can do, as long as the wires are good.
const FAST_HZ: u32 = 25_000_000;
/// After the first thing that went wrong.
const SLOW_HZ: u32 = 12_000_000;
/// Cards may take half a second for a block.
const LONGEST_WRITE: Duration = Duration::from_secs(1);
/// `CMD13` and `CMD25`, with the bit before them that begins a command.
const SEND_STATUS: u8 = 0x4D;
const WRITE_MULTIPLE_BLOCKS: u8 = 0x59;

/// How long a card that is there may take until it says so. It takes a millisecond after power-on.
const LONGEST_SILENCE: Duration = Duration::from_millis(100);

/// Where a card may be.
pub struct CardSlot {
    spi: Spi<'static, SPI0, Blocking>,
    cs: Output<'static>,
}

impl CardSlot {
    pub fn new(
        spi0: Peri<'static, SPI0>,
        miso: Peri<'static, PIN_16>,
        cs: Peri<'static, PIN_17>,
        sck: Peri<'static, PIN_18>,
        mosi: Peri<'static, PIN_19>,
    ) -> Self {
        let mut cfg = SpiConfig::default();
        // Cards want that at the start.
        cfg.frequency = 400_000;
        let spi = Spi::new_blocking(spi0, sck, mosi, miso, cfg);
        Self { spi, cs: Output::new(cs, Level::High) }
    }

    /// Whether a card answers soon. [`Card::start`] finds slow ones, too, but takes many seconds if there is
    /// none.
    pub async fn answers(&mut self) -> bool {
        /// `CMD0`, which resets the card, with its checksum.
        const RESET: [u8; 6] = [0x40, 0, 0, 0, 0, 0x95];
        let start = Instant::now();
        while start.elapsed() < LONGEST_SILENCE {
            // A card needs 74 clocks before the first command.
            let mut answer = [0xFF; 10];
            let _ = self.spi.blocking_transfer_in_place(&mut answer);
            self.cs.set_low();
            answer.fill(0xFF);
            let asked = self.spi.blocking_write(&RESET);
            let is_read = asked.and_then(|()| self.spi.blocking_transfer_in_place(&mut answer));
            self.cs.set_high();
            // It lets go of the wire one byte later.
            let _ = self.spi.blocking_transfer_in_place(&mut [0xFF]);
            if is_read.is_ok() && answer.iter().find(|&&byte| byte != 0xFF) == Some(&R1_IDLE_STATE)
            {
                return true;
            }
            Timer::after_millis(1).await;
        }
        false
    }
}

type SdSpiDev = ExclusiveDevice<SdSpi, Output<'static>, Delay>;

pub struct Card {
    sd: SdCard<SdSpiDev, Delay>,
    is_slow: Cell<bool>,
    long_write: RefCell<LongWrite>,
    fat: Fat,
}

/// What is not on the card yet.
struct LongWrite {
    is_on: bool,
    /// The block that the card waits for.
    next: Option<u32>,
    /// A block of the first table, if there is one, and whether it differs from that on the card. While this
    /// is not on, any block that was read, see [`Card::with_block`].
    at: Option<u32>,
    is_changed: bool,
    block: Block,
}

/// Where the tables of the file system are, which say what cluster follows on which one. The second is a
/// copy of the first.
struct Fat {
    start: u32,
    len: u32,
    has_copy: bool,
    /// Whether the entries have 32 bits. Only small cards have others.
    is_wide: bool,
    /// Blocks of a cluster.
    cluster: u8,
    /// Where the first cluster is.
    data: u32,
}

impl Fat {
    const NONE: Self =
        Self { start: 0, len: 0, has_copy: false, is_wide: false, cluster: 0, data: 0 };

    /// The start of the first partition, from the first block of the card.
    fn partition(block: &[u8; Block::LEN]) -> u32 {
        u32_at(block, 0x1BE + 8)
    }

    /// From the first block of the partition.
    fn new(partition: u32, block: &[u8; Block::LEN]) -> Self {
        let short_len = u32::from(u16_at(block, 22));
        let start = partition.saturating_add(u16_at(block, 14).into());
        let len = if short_len == 0 { u32_at(block, 36) } else { short_len };
        Self {
            start,
            len,
            has_copy: block[16] > 1,
            is_wide: short_len == 0,
            cluster: block[13],
            data: start.saturating_add(len.saturating_mul(block[16].into())),
        }
    }

    fn is_first(&self, at: u32) -> bool {
        at.checked_sub(self.start).is_some_and(|at| at < self.len)
    }

    fn is_copy(&self, at: u32) -> bool {
        self.has_copy && at.checked_sub(self.len).is_some_and(|at| self.is_first(at))
    }
}

fn u16_at(block: &[u8; Block::LEN], at: usize) -> u16 {
    u16::from_le_bytes([block[at], block[at + 1]])
}

fn u32_at(block: &[u8; Block::LEN], at: usize) -> u32 {
    u32::from_le_bytes([block[at], block[at + 1], block[at + 2], block[at + 3]])
}

impl Card {
    /// Returns its size in bytes, too, or nothing if there is none.
    pub fn start(CardSlot { spi, cs }: CardSlot) -> Option<(Self, u64)> {
        let sd = SdCard::new(ExclusiveDevice::new(SdSpi(spi), cs, Delay).ok()?, Delay);
        let size = sd.num_bytes().ok()?;
        let long_write = LongWrite {
            is_on: false,
            next: None,
            at: None,
            is_changed: false,
            block: Block::new(),
        };
        let long_write = RefCell::new(long_write);
        let mut card = Self { sd, is_slow: Cell::new(false), long_write, fat: Fat::NONE };
        card.set_frequency(FAST_HZ);
        card.fat = card.find_fat().unwrap_or(Fat::NONE);
        Some((card, size))
    }

    fn find_fat(&self) -> Option<Fat> {
        let partition = self.with_block(0, Fat::partition)?;
        self.with_block(partition, |block| Fat::new(partition, block))
    }

    /// Calls `look` with a block, which stays for the next time. `None` during a long write, or if it cannot
    /// be read.
    pub fn with_block<R>(&self, at: u32, look: impl FnOnce(&[u8; Block::LEN]) -> R) -> Option<R> {
        let mut long = self.long_write.borrow_mut();
        let long = &mut *long;
        if long.is_on {
            return None;
        }
        if long.at != Some(at) {
            long.at = None;
            let block = &mut long.block;
            self.try_twice(|| self.sd.read(core::slice::from_mut(block), BlockIdx(at))).ok()?;
            long.at = Some(at);
        }
        Some(look(&long.block.contents))
    }

    /// Bytes of a cluster, if this knows how to find them.
    pub fn cluster_len(&self) -> Option<u32> {
        let len = u32::from(self.fat.cluster) * Block::LEN_U32;
        (self.fat.is_wide && len > 0).then_some(len)
    }

    /// Which cluster of a file follows on this one.
    pub fn next_cluster(&self, cluster: u32) -> Option<u32> {
        const ENTRIES: u32 = Block::LEN_U32 / 4;
        let at = self.fat.start.checked_add(cluster / ENTRIES)?;
        if !self.fat.is_first(at) {
            return None;
        }
        let entry = self.with_block(at, |block| u32_at(block, (cluster % ENTRIES) as usize * 4))?;
        // The upper bits mean nothing, and what is behind this is the end.
        Some(entry & 0x0FFF_FFFF).filter(|next| (2..0x0FFF_FFF7).contains(next))
    }

    /// The first block of a cluster.
    pub fn first_block(&self, cluster: u32) -> Option<u32> {
        cluster.checked_sub(2)?.checked_mul(self.fat.cluster.into())?.checked_add(self.fat.data)
    }

    fn set_frequency(&self, hz: u32) {
        self.sd.spi(|device| device.bus_mut().0.set_frequency(hz));
    }

    /// Does it once more if it fails, and from then on slower, in case that was why.
    fn try_twice(
        &self,
        mut work: impl FnMut() -> Result<(), SdCardError>,
    ) -> Result<(), SdCardError> {
        work().or_else(|_| {
            if !self.is_slow.replace(true) {
                self.set_frequency(SLOW_HZ);
            }
            work()
        })
    }

    /// From here on, not all that is written is on the card before [`Self::end_long_write`].
    pub fn start_long_write(&self) {
        let mut long = self.long_write.borrow_mut();
        (long.is_on, long.at, long.is_changed) = (true, None, false);
    }

    /// Has the card write all that it did not yet.
    pub fn settle(&self) -> Result<(), SdCardError> {
        self.write_fat(&mut self.long_write.borrow_mut())
    }

    /// Does the same, and writes each block at once from then on.
    pub fn end_long_write(&self) -> Result<(), SdCardError> {
        let mut long = self.long_write.borrow_mut();
        long.is_on = false;
        let done = self.write_fat(&mut long);
        long.at = None;
        done
    }

    fn write_fat(&self, long: &mut LongWrite) -> Result<(), SdCardError> {
        self.end_blocks(long)?;
        let Some(at) = long.at.filter(|_| core::mem::take(&mut long.is_changed)) else {
            return Ok(());
        };
        let copy = self.fat.has_copy.then_some(at + self.fat.len);
        for at in [Some(at), copy].into_iter().flatten() {
            let block = core::slice::from_ref(&long.block);
            self.try_twice(|| self.sd.write(block, BlockIdx(at)))?;
        }
        Ok(())
    }

    /// Goes on with the write if this is the next block, or else begins another one.
    fn write_block(&self, long: &mut LongWrite, block: &Block, at: u32) -> Result<(), SdCardError> {
        if long.next != Some(at) {
            self.end_blocks(long)?;
        }
        self.try_twice(|| {
            // Not twice, if the first time fails.
            if long.next.take().is_none() {
                self.begin_blocks(at)?;
            }
            let sent = self.sd.spi(|device| send_block(device, &block.contents));
            if sent.is_err() {
                // It takes nothing else before. What it says of the block is known already.
                let _ = self.stop_blocks();
            }
            sent
        })?;
        long.next = Some(at + 1);
        Ok(())
    }

    fn begin_blocks(&self, at: u32) -> Result<(), SdCardError> {
        let at = match self.sd.get_card_type().ok_or(SdCardError::CardNotFound)? {
            CardType::SD1 | CardType::SD2 => at * Block::LEN_U32,
            CardType::SdhcSdxc => at,
        };
        let [state, _] = self.sd.spi(|device| command(device, WRITE_MULTIPLE_BLOCKS, at))?;
        if state == R1_READY_STATE { Ok(()) } else { Err(SdCardError::WriteError) }
    }

    fn end_blocks(&self, long: &mut LongWrite) -> Result<(), SdCardError> {
        if long.next.take().is_some() { self.stop_blocks() } else { Ok(()) }
    }

    /// Returns whether all blocks since [`Self::begin_blocks`] are on the card.
    fn stop_blocks(&self) -> Result<(), SdCardError> {
        self.sd.spi(|device| {
            wait(device)?;
            // It takes a byte until it says that it is busy.
            device.write(&[STOP_TRAN_TOKEN, 0xFF]).map_err(|_| SdCardError::Transport)?;
            let status = command(device, SEND_STATUS, 0)?;
            if status == [R1_READY_STATE, 0] { Ok(()) } else { Err(SdCardError::WriteError) }
        })
    }
}

impl BlockDevice for Card {
    type Error = SdCardError;

    fn read(&self, blocks: &mut [Block], start: BlockIdx) -> Result<(), SdCardError> {
        let mut long = self.long_write.borrow_mut();
        let long = &mut *long;
        if let [block] = blocks
            && long.is_on
            && self.fat.is_first(start.0)
        {
            if long.at != Some(start.0) {
                self.write_fat(long)?;
                long.at = None;
                let kept = &mut long.block;
                self.try_twice(|| self.sd.read(core::slice::from_mut(kept), start))?;
                long.at = Some(start.0);
            }
            block.contents = long.block.contents;
            return Ok(());
        }
        self.end_blocks(long)?;
        self.try_twice(|| self.sd.read(blocks, start))
    }

    fn write(&self, blocks: &[Block], start: BlockIdx) -> Result<(), SdCardError> {
        let mut long = self.long_write.borrow_mut();
        if !long.is_on {
            long.at = None;
            return self.try_twice(|| self.sd.write(blocks, start));
        }
        for (block, at) in blocks.iter().zip(start.0..) {
            if self.fat.is_first(at) {
                if long.at != Some(at) {
                    self.write_fat(&mut long)?;
                    long.at = Some(at);
                }
                long.block.contents = block.contents;
                long.is_changed = true;
            } else if !self.fat.is_copy(at) {
                self.write_block(&mut long, block, at)?;
            }
        }
        Ok(())
    }

    fn num_blocks(&self) -> Result<BlockCount, SdCardError> {
        self.sd.num_blocks()
    }
}

/// Until the card is not busy any more.
fn wait(device: &mut SdSpiDev) -> Result<(), SdCardError> {
    let start = Instant::now();
    loop {
        let mut states = [0; 4];
        device.read(&mut states).map_err(|_| SdCardError::Transport)?;
        if states[3] == 0xFF {
            return Ok(());
        }
        if start.elapsed() > LONGEST_WRITE {
            return Err(SdCardError::TimeoutWaitNotBusy);
        }
    }
}

/// Returns the first two bytes of the answer.
fn command(device: &mut SdSpiDev, command: u8, argument: u32) -> Result<[u8; 2], SdCardError> {
    wait(device)?;
    let [a, b, c, d] = argument.to_be_bytes();
    let mut bytes = [command, a, b, c, d, 0];
    bytes[5] = crc7(&bytes[..5]) << 1 | 1;
    // It comes after eight bytes at most.
    let mut answer = [0; 10];
    let work = &mut [Operation::Write(&bytes), Operation::Read(&mut answer)];
    device.transaction(work).map_err(|_| SdCardError::Transport)?;
    let state = answer[..9].iter().position(|byte| byte & 0x80 == 0);
    let state = state.ok_or(SdCardError::WriteError)?;
    Ok([answer[state], answer[state + 1]])
}

fn send_block(device: &mut SdSpiDev, block: &[u8; Block::LEN]) -> Result<(), SdCardError> {
    wait(device)?;
    let mut answer = [0];
    let work = &mut [
        Operation::Write(&[WRITE_MULTIPLE_TOKEN]),
        Operation::Write(block),
        Operation::Write(&crc16(block).to_be_bytes()),
        Operation::Read(&mut answer),
    ];
    device.transaction(work).map_err(|_| SdCardError::Transport)?;
    let is_taken = answer[0] & DATA_RES_MASK == DATA_RES_ACCEPTED;
    if is_taken { Ok(()) } else { Err(SdCardError::WriteError) }
}

/// The SPI of the card. Its driver waits for each byte before it sends the next one, which takes three times
/// as long as the bytes themselves. This one always has some on the way.
struct SdSpi(Spi<'static, SPI0, Blocking>);

/// So many bytes can wait to be sent, and as many to be read.
const FIFO: usize = 8;

impl ErrorType for SdSpi {
    type Error = SpiError;
}

impl SpiBus for SdSpi {
    fn read(&mut self, words: &mut [u8]) -> Result<(), SpiError> {
        words.fill(0xFF);
        self.transfer_in_place(words)
    }

    fn write(&mut self, words: &[u8]) -> Result<(), SpiError> {
        for &word in words {
            while !pac::SPI0.sr().read().tnf() {}
            pac::SPI0.dr().write_value(pac::spi::regs::Dr(word.into()));
        }
        self.flush()?;
        // Nobody wants what came meanwhile.
        while pac::SPI0.sr().read().rne() {
            pac::SPI0.dr().read();
        }
        pac::SPI0.icr().write(|w| w.set_roric(true));
        Ok(())
    }

    fn transfer(&mut self, read: &mut [u8], write: &[u8]) -> Result<(), SpiError> {
        self.0.blocking_transfer(read, write)
    }

    fn transfer_in_place(&mut self, words: &mut [u8]) -> Result<(), SpiError> {
        let (mut sent, mut received) = (0, 0);
        while received < words.len() {
            let status = pac::SPI0.sr().read();
            if status.rne() {
                words[received] = pac::SPI0.dr().read().data().to_le_bytes()[0];
                received += 1;
            }
            if sent < words.len() && sent - received < FIFO && status.tnf() {
                pac::SPI0.dr().write_value(pac::spi::regs::Dr(words[sent].into()));
                sent += 1;
            }
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), SpiError> {
        self.0.flush()
    }
}
