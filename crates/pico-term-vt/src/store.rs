//! Pages of a terminal that are not in SRAM: those of the screen that is not visible, and history.
//!
//! `libghostty-vt` refers to the parts of a page with offsets, so a page works at whatever address it
//! is copied back to.

#![expect(unsafe_code, reason = "callbacks for a library with a C interface")]

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::marker::PhantomData;
use core::ops::Range;
use core::slice;

use heapless::Deque;

use crate::memory::Page;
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

/// How many pages [`History`] can find: more than the 4096 lines that are asked for at most.
const MAX_PAGES: usize = 400;
/// The lengths before a page.
const HEADER_LEN: usize = 8;
/// The room for the node of a page.
const NODE_BLOCKS: usize = 24;

/// The newest rows that scrolled out of a [`crate::Terminal`], in a ring of its pages.
pub(crate) struct History {
    area: Range<usize>,
    /// The number of the first row of each page, and its address. Oldest first.
    pages: Deque<(u32, u32), MAX_PAGES>,
    /// Where the next page goes.
    end: usize,
    /// The number of the row that scrolls out next.
    next_row: u32,
}

impl History {
    pub(crate) const fn new(area: Range<usize>) -> Self {
        Self { end: area.start, area, pages: Deque::new(), next_row: 0 }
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
        let packed_len: usize = parts(memory).map(|(_, part)| PART_HEADER_LEN + part.len()).sum();
        let len = (HEADER_LEN + node.len() + packed_len).next_multiple_of(4);
        if self.pages.is_full() {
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
        let mut at = taken.start;
        let mut write = |bytes: &[u8]| {
            let stored = psram.write(at, bytes);
            at += bytes.len();
            stored
        };
        let stored = taken.end <= self.area.end
            && write(&to_u32(node.len()).to_le_bytes())
            && write(&to_u32(packed_len).to_le_bytes())
            && write(node)
            && parts(memory).all(|(start, part)| {
                write(&to_u16(start / WORD).to_le_bytes())
                    && write(&to_u16(part.len() / WORD).to_le_bytes())
                    && write(part)
            });
        if stored {
            // There is room for it, see above.
            let _ = self.pages.push_back((self.next_row, to_u32(taken.start)));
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
        let next = self.pages.iter().position(|&(first, _)| first > row);
        let next = next.unwrap_or(self.pages.len());
        let &(first, addr) = self.pages.get(next - 1).ok_or(VtError::NoValue)?;
        let end = self.pages.get(next).map_or(self.next_row, |&(first, _)| first);
        let mut at = addr as usize;
        let mut read = |to: &mut [u8]| {
            let is_read = psram.read(at, to);
            at += to.len();
            if is_read { Ok(()) } else { Err(VtError::InvalidValue) }
        };

        let mut lengths = [[0; 4]; 2];
        read(lengths.as_flattened_mut())?;
        let [node_len, mut packed_len] = lengths.map(|bytes| u32::from_le_bytes(bytes) as usize);

        let mut node = [Block([0; 16]); NODE_BLOCKS];
        for (i, block) in node.iter_mut().enumerate().take(node_len.div_ceil(size_of::<Block>())) {
            let len = (node_len - i * size_of::<Block>()).min(size_of::<Block>());
            read(&mut block.0[..len])?;
        }
        if node_len > size_of_val(&node) {
            return Err(VtError::InvalidValue);
        }
        let mut memory = Page::new()?;
        while packed_len > 0 {
            let mut header = [[0; 2]; 2];
            read(header.as_flattened_mut())?;
            let [start, len] = header.map(|bytes| usize::from(u16::from_le_bytes(bytes)) * WORD);
            let part = memory.as_mut_slice().get_mut(start..start + len);
            read(part.ok_or(VtError::InvalidValue)?)?;
            packed_len = packed_len.saturating_sub(PART_HEADER_LEN + len);
        }
        // SAFETY: that is how `push` got them from `libghostty-vt`, and they are aligned as it wants.
        unsafe { ffi::ghostty_page_attach(node.as_mut_ptr().cast(), memory.as_mut_ptr()) };
        Ok(HistoryPage { rows: first..end, node, _memory: memory })
    }
}

/// What a page consists of: a cell, for the most part.
const WORD: usize = 8;
/// Where a part is, and how long, in words.
const PART_HEADER_LEN: usize = 4;

/// The parts of a page that are not zero, and where they start. Most of a page is zero: the ends of its
/// lines, and the room for more styles.
fn parts(memory: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    let is_zero = |at: usize| memory[at..at + WORD] == [0; WORD];
    let end = memory.len() / WORD * WORD;
    let mut at = 0;
    core::iter::from_fn(move || {
        while at < end && is_zero(at) {
            at += WORD;
        }
        let start = at;
        // A single zero takes no more than another header.
        while at < end && !(is_zero(at) && (at + WORD == end || is_zero(at + WORD))) {
            at += WORD;
        }
        (start < at).then(|| (start, &memory[start..at]))
    })
}

/// Some rows of the history, in SRAM.
pub struct HistoryPage {
    rows: Range<u32>,
    node: [Block; NODE_BLOCKS],
    /// `node` points to it.
    _memory: Page,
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

/// Memory with the alignment that `libghostty-vt` wants.
#[derive(Clone, Copy)]
#[repr(C, align(16))]
struct Block([u8; 16]);
