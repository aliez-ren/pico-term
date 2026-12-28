//! Pages of a terminal that are not in SRAM: those of the screen that is not visible, and history.
//!
//! `libghostty-vt` refers to the parts of a page with offsets, so a page works at whatever address it
//! is copied back to.

#![expect(unsafe_code, reason = "callbacks for a library with a C interface")]

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::marker::PhantomData;
use core::ops::Range;
use core::slice;

use crate::num::{to_u16, to_u32};
use crate::raw::Row;
use crate::{VtError, ffi};

/// Byte-addressable external block store (PIO QSPI PSRAM on PicoCalc).
pub trait PsramStore {
    fn capacity(&self) -> usize;
    fn read(&mut self, addr: usize, dst: &mut [u8]) -> bool;
    fn write(&mut self, addr: usize, src: &[u8]) -> bool;
}

/// What the callbacks of a [`ffi::GhosttyPageStore`] need.
pub(crate) struct Context<'a, P> {
    psram: &'a RefCell<&'a mut P>,
    /// Half of it is for each screen.
    parked: Range<usize>,
    history: Option<&'a mut History>,
}

impl<'a, P: PsramStore> Context<'a, P> {
    pub(crate) fn new(
        psram: &'a RefCell<&'a mut P>,
        parked: Range<usize>,
        history: Option<&'a mut History>,
    ) -> Self {
        Self { psram, parked, history }
    }

    pub(crate) fn as_page_store(&mut self) -> PageStore<'_> {
        let has_history = self.history.is_some();
        let store = ffi::GhosttyPageStore {
            userdata: (&raw mut *self).cast(),
            write: write::<P>,
            read: read::<P>,
            retire: has_history.then_some(retire::<P>),
            clear: has_history.then_some(clear::<P>),
        };
        PageStore { store, context: PhantomData }
    }

    /// The address of a screen's bytes, if there is room for them.
    fn address(&self, screen: c_int, at: usize, len: usize) -> Option<usize> {
        let room = self.parked.len() / 2;
        let start = self.parked.start + room * usize::try_from(screen).ok()?;
        (at + len <= room && start < self.parked.end).then_some(start + at)
    }
}

/// Borrows a [`Context`], which its callbacks use.
pub(crate) struct PageStore<'a> {
    store: ffi::GhosttyPageStore,
    context: PhantomData<&'a mut ()>,
}

impl PageStore<'_> {
    pub(crate) fn as_ptr(&self) -> *const ffi::GhosttyPageStore {
        &raw const self.store
    }
}

unsafe extern "C" fn write<P: PsramStore>(
    userdata: *mut c_void,
    screen: c_int,
    at: usize,
    data: *const u8,
    len: usize,
) -> bool {
    // SAFETY: `as_page_store` made it of this type, and nothing else uses it during a callback.
    let context = unsafe { &*userdata.cast::<Context<'_, P>>() };
    // SAFETY: `libghostty-vt` passes a part of a page.
    let data = unsafe { slice::from_raw_parts(data, len) };
    let addr = context.address(screen, at, len);
    addr.is_some_and(|addr| context.psram.borrow_mut().write(addr, data))
}

unsafe extern "C" fn read<P: PsramStore>(
    userdata: *mut c_void,
    screen: c_int,
    at: usize,
    data: *mut u8,
    len: usize,
) -> bool {
    // SAFETY: `as_page_store` made it of this type, and nothing else uses it during a callback.
    let context = unsafe { &*userdata.cast::<Context<'_, P>>() };
    // SAFETY: `libghostty-vt` passes a part of a page.
    let data = unsafe { slice::from_raw_parts_mut(data, len) };
    let addr = context.address(screen, at, len);
    addr.is_some_and(|addr| context.psram.borrow_mut().read(addr, data))
}

unsafe extern "C" fn retire<P: PsramStore>(
    userdata: *mut c_void,
    node: *const u8,
    node_len: usize,
    memory: *const u8,
    memory_len: usize,
    rows: usize,
) {
    // SAFETY: `as_page_store` made it of this type, and nothing else uses it during a callback.
    let context = unsafe { &mut *userdata.cast::<Context<'_, P>>() };
    // SAFETY: `libghostty-vt` passes both parts of a page, which it frees afterwards.
    let (node, memory) = unsafe {
        (slice::from_raw_parts(node, node_len), slice::from_raw_parts(memory, memory_len))
    };
    if let Some(history) = &mut context.history {
        history.push(*context.psram.borrow_mut(), node, memory, to_u32(rows));
    }
}

unsafe extern "C" fn clear<P: PsramStore>(userdata: *mut c_void, rows: usize) {
    // SAFETY: `as_page_store` made it of this type, and nothing else uses it during a callback.
    let context = unsafe { &mut *userdata.cast::<Context<'_, P>>() };
    if let Some(history) = &mut context.history {
        history.clear(to_u32(rows));
    }
}

/// How many pages [`History`] can find. More would not fit in the PSRAM that is for them.
const MAX_PAGES: usize = 256;
/// The lengths before a page.
const HEADER_LEN: usize = 8;

/// The newest rows that scrolled out of a [`crate::Terminal`], in a ring of its pages.
pub(crate) struct History {
    area: Range<usize>,
    /// The number of the first row of each page, and its address. Oldest first.
    pages: VecDeque<(u32, u32)>,
    /// Where the next page goes.
    end: usize,
    /// The number of the row that scrolls out next.
    next_row: u32,
}

impl History {
    pub(crate) fn new(area: Range<usize>) -> Result<Self, VtError> {
        let mut pages = VecDeque::new();
        pages.try_reserve_exact(MAX_PAGES).map_err(|_| VtError::OutOfMemory)?;
        Ok(Self { end: area.start, area, pages, next_row: 0 })
    }

    /// The rows that are here.
    pub(crate) fn rows(&self) -> Range<u32> {
        self.pages.front().map_or(self.next_row, |&(row, _)| row)..self.next_row
    }

    /// The program cleared it, together with this many rows that were not here yet.
    fn clear(&mut self, rows: u32) {
        self.pages.clear();
        self.next_row += rows;
    }

    fn push<P: PsramStore>(&mut self, psram: &mut P, node: &[u8], memory: &[u8], rows: u32) {
        let len = (HEADER_LEN + node.len() + memory.len()).next_multiple_of(4);
        if self.pages.len() == MAX_PAGES {
            self.pages.pop_front();
        }
        if self.end + len > self.area.end {
            // The oldest ones are up there.
            while self.pages.front().is_some_and(|&(_, addr)| addr as usize >= self.end) {
                self.pages.pop_front();
            }
            self.end = self.area.start;
        }
        let taken = self.end..self.end + len;
        while self.pages.front().is_some_and(|&(_, addr)| taken.contains(&(addr as usize))) {
            self.pages.pop_front();
        }
        let mut header = [0; HEADER_LEN];
        header[..4].copy_from_slice(&to_u32(node.len()).to_le_bytes());
        header[4..].copy_from_slice(&to_u32(memory.len()).to_le_bytes());
        let mut at = taken.start;
        let stored = taken.end <= self.area.end
            && [&header[..], node, memory].into_iter().all(|part| {
                let stored = psram.write(at, part);
                at += part.len();
                stored
            });
        if stored {
            self.pages.push_back((self.next_row, to_u32(taken.start)));
            self.end = taken.end;
        } else {
            // There must not be a gap.
            self.pages.clear();
        }
        self.next_row += rows;
    }

    /// Reads the page that has the row.
    pub(crate) fn load<P: PsramStore>(
        &self,
        psram: &mut P,
        row: u32,
    ) -> Result<HistoryPage, VtError> {
        if !self.rows().contains(&row) {
            return Err(VtError::NoValue);
        }
        let next = self.pages.partition_point(|&(first, _)| first <= row);
        let (first, addr) = self.pages[next - 1];
        let end = self.pages.get(next).map_or(self.next_row, |&(first, _)| first);
        let addr = addr as usize;
        let mut header = [0; HEADER_LEN];
        if !psram.read(addr, &mut header) {
            return Err(VtError::InvalidValue);
        }
        let len = |at: usize| {
            u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
                as usize
        };
        let addr = addr + HEADER_LEN;
        let mut node = read_blocks(psram, addr, len(0))?;
        let mut memory = read_blocks(psram, addr + len(0), len(4))?;
        // SAFETY: that is how `push` got them from `libghostty-vt`, and they are aligned as it wants.
        unsafe { ffi::ghostty_page_attach(node.as_mut_ptr().cast(), memory.as_mut_ptr().cast()) };
        Ok(HistoryPage { rows: first..end, node, _memory: memory })
    }
}

/// Some rows of the history, in SRAM.
pub struct HistoryPage {
    rows: Range<u32>,
    node: Vec<Block>,
    /// `node` points to it.
    _memory: Vec<Block>,
}

impl HistoryPage {
    /// The numbers of the rows, as in [`crate::Terminal::lines`].
    #[must_use]
    pub fn rows(&self) -> Range<u32> {
        self.rows.clone()
    }

    pub(crate) fn row(&self, row: u32) -> Result<Row<'_>, VtError> {
        if !self.rows.contains(&row) {
            return Err(VtError::NoValue);
        }
        let y = to_u16((row - self.rows.start) as usize);
        let node = self.node.as_ptr().cast_mut().cast();
        // SAFETY: the page has this row, and stays as it is while `self` is borrowed.
        unsafe { Row::new(&ffi::GhosttyGridRef { node, x: 0, y }) }
    }
}

/// Memory with the alignment that `libghostty-vt` wants for pages.
#[derive(Clone, Copy)]
#[repr(C, align(16))]
struct Block([u8; 16]);

/// Reads `len` bytes.
fn read_blocks<P: PsramStore>(
    psram: &mut P,
    addr: usize,
    len: usize,
) -> Result<Vec<Block>, VtError> {
    if len == 0 || addr.checked_add(len).is_none_or(|end| end > psram.capacity()) {
        return Err(VtError::InvalidValue);
    }
    let count = len.div_ceil(size_of::<Block>());
    let mut blocks = Vec::new();
    blocks.try_reserve_exact(count).map_err(|_| VtError::OutOfMemory)?;
    blocks.resize(count, Block([0; 16]));
    for (i, block) in blocks.iter_mut().enumerate() {
        let at = i * size_of::<Block>();
        let part = (len - at).min(size_of::<Block>());
        if !psram.read(addr + at, &mut block.0[..part]) {
            return Err(VtError::InvalidValue);
        }
    }
    Ok(blocks)
}
