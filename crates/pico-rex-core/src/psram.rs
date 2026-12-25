//! Abstraction over PicoCalc's 8 MB PIO/SPI PSRAM (APS6404L) for caching
//! raw `GHOSTSNP` snapshots, scrollback blocks, and font atlases outside the
//! RP2350's 520 KB on-chip SRAM.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

pub const PICOCALC_PSRAM_BYTES: usize = 8 * 1024 * 1024;

/// Byte-addressable external block store (PIO QSPI PSRAM on PicoCalc, RAM Vec on simulator).
pub trait PsramStore {
    fn capacity(&self) -> usize;
    fn read(&mut self, addr: usize, dst: &mut [u8]) -> bool;
    fn write(&mut self, addr: usize, src: &[u8]) -> bool;
}

/// Host simulator mock backed by a heap `Vec<u8>`.
pub struct MockPsram {
    mem: Vec<u8>,
}

impl MockPsram {
    pub fn new(bytes: usize) -> Self {
        Self {
            mem: vec![0u8; bytes],
        }
    }
}

impl PsramStore for MockPsram {
    fn capacity(&self) -> usize {
        self.mem.len()
    }

    fn read(&mut self, addr: usize, dst: &mut [u8]) -> bool {
        let Some(end) = addr.checked_add(dst.len()) else {
            return false;
        };
        if end > self.mem.len() {
            return false;
        }
        dst.copy_from_slice(&self.mem[addr..end]);
        true
    }

    fn write(&mut self, addr: usize, src: &[u8]) -> bool {
        let Some(end) = addr.checked_add(src.len()) else {
            return false;
        };
        if end > self.mem.len() {
            return false;
        }
        self.mem[addr..end].copy_from_slice(src);
        true
    }
}

#[derive(Debug, Clone)]
struct CacheSlot {
    key: String,
    offset: usize,
    len: usize,
    tick: u64,
}

/// Fixed-slot snapshot cache inside external PSRAM (e.g., 16 slots × 256 KiB = 4 MiB).
pub struct PsramSnapshotCache {
    base_offset: usize,
    slot_size: usize,
    max_slots: usize,
    slots: Vec<CacheSlot>,
    clock: u64,
}

impl PsramSnapshotCache {
    pub fn new(base_offset: usize, slot_size: usize, max_slots: usize) -> Self {
        Self {
            base_offset,
            slot_size,
            max_slots,
            slots: Vec::new(),
            clock: 0,
        }
    }

    pub fn put<P: PsramStore>(&mut self, psram: &mut P, key: &str, data: &[u8]) -> bool {
        if data.len() > self.slot_size || self.max_slots == 0 {
            return false;
        }
        self.clock += 1;
        let tick = self.clock;

        if let Some(slot) = self.slots.iter_mut().find(|s| s.key == key) {
            if !psram.write(slot.offset, data) {
                return false;
            }
            slot.len = data.len();
            slot.tick = tick;
            return true;
        }

        let offset = if self.slots.len() < self.max_slots {
            let off = self.base_offset + self.slots.len() * self.slot_size;
            if !psram.write(off, data) {
                return false;
            }
            self.slots.push(CacheSlot {
                key: String::from(key),
                offset: off,
                len: data.len(),
                tick,
            });
            return true;
        } else {
            // Evict LRU slot
            let (idx, _) = self
                .slots
                .iter()
                .enumerate()
                .min_by_key(|(_, s)| s.tick)
                .unwrap();
            let off = self.slots[idx].offset;
            if !psram.write(off, data) {
                return false;
            }
            self.slots[idx].key.clear();
            self.slots[idx].key.push_str(key);
            self.slots[idx].len = data.len();
            self.slots[idx].tick = tick;
            off
        };
        let _ = offset;
        true
    }

    pub fn get<P: PsramStore>(&mut self, psram: &mut P, key: &str) -> Option<Vec<u8>> {
        self.clock += 1;
        let tick = self.clock;
        let slot = self.slots.iter_mut().find(|s| s.key == key)?;
        let mut buf = vec![0u8; slot.len];
        if !psram.read(slot.offset, &mut buf) {
            return None;
        }
        slot.tick = tick;
        Some(buf)
    }
}
