//! Pages of a terminal that are not in SRAM: those of the screen that is not visible, and history.
//!
//! `libghostty-vt` refers to the parts of a page with offsets, so a page works at whatever address it
//! is copied back to.

use alloc::alloc::{Layout, alloc, dealloc};
use alloc::collections::VecDeque;
use core::ffi::{c_int, c_void};
use core::ops::Range;
use core::ptr::NonNull;
use core::slice;

use crate::{VtError, ffi};

/// Byte-addressable external block store (PIO QSPI PSRAM on PicoCalc).
pub trait PsramStore {
    fn capacity(&self) -> usize;
    fn read(&mut self, addr: usize, dst: &mut [u8]) -> bool;
    fn write(&mut self, addr: usize, src: &[u8]) -> bool;
}

/// What the callbacks of a [`ffi::GhosttyPageStore`] need.
pub(crate) struct Context<'a, P> {
    psram: *mut P,
    /// Half of it is for each screen.
    parked: Range<usize>,
    history: Option<&'a mut History>,
}

impl<'a, P: PsramStore> Context<'a, P> {
    /// `psram` has to be valid, and used by nobody else while `libghostty-vt` runs a callback.
    pub(crate) fn new(
        psram: *mut P,
        parked: Range<usize>,
        history: Option<&'a mut History>,
    ) -> Self {
        Self { psram, parked, history }
    }

    /// Valid as long as `self` stays where it is and is not used otherwise.
    pub(crate) fn as_page_store(&mut self) -> ffi::GhosttyPageStore {
        let has_history = self.history.is_some();
        ffi::GhosttyPageStore {
            userdata: (&raw mut *self).cast(),
            write: write::<P>,
            read: read::<P>,
            retire: has_history.then_some(retire::<P>),
            clear: has_history.then_some(clear::<P>),
        }
    }

    /// The address of a screen's bytes, if there is room for them.
    fn address(&self, screen: c_int, at: usize, len: usize) -> Option<usize> {
        let room = self.parked.len() / 2;
        let start = self.parked.start + room * usize::try_from(screen).ok()?;
        (at + len <= room && start < self.parked.end).then_some(start + at)
    }
}

unsafe extern "C" fn write<P: PsramStore>(
    userdata: *mut c_void,
    screen: c_int,
    at: usize,
    data: *const u8,
    len: usize,
) -> bool {
    let context = unsafe { &*userdata.cast::<Context<'_, P>>() };
    let data = unsafe { slice::from_raw_parts(data, len) };
    let psram = unsafe { &mut *context.psram };
    context.address(screen, at, len).is_some_and(|addr| psram.write(addr, data))
}

unsafe extern "C" fn read<P: PsramStore>(
    userdata: *mut c_void,
    screen: c_int,
    at: usize,
    data: *mut u8,
    len: usize,
) -> bool {
    let context = unsafe { &*userdata.cast::<Context<'_, P>>() };
    let data = unsafe { slice::from_raw_parts_mut(data, len) };
    let psram = unsafe { &mut *context.psram };
    context.address(screen, at, len).is_some_and(|addr| psram.read(addr, data))
}

unsafe extern "C" fn retire<P: PsramStore>(
    userdata: *mut c_void,
    node: *const u8,
    node_len: usize,
    memory: *const u8,
    memory_len: usize,
    rows: usize,
) {
    let context = unsafe { &mut *userdata.cast::<Context<'_, P>>() };
    let node = unsafe { slice::from_raw_parts(node, node_len) };
    let memory = unsafe { slice::from_raw_parts(memory, memory_len) };
    let psram = unsafe { &mut *context.psram };
    if let Some(history) = &mut context.history {
        history.push(psram, node, memory, rows as u32);
    }
}

unsafe extern "C" fn clear<P: PsramStore>(userdata: *mut c_void, rows: usize) {
    let context = unsafe { &mut *userdata.cast::<Context<'_, P>>() };
    if let Some(history) = &mut context.history {
        history.clear(rows as u32);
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
        header[..4].copy_from_slice(&(node.len() as u32).to_le_bytes());
        header[4..].copy_from_slice(&(memory.len() as u32).to_le_bytes());
        let mut at = taken.start;
        let stored = taken.end <= self.area.end
            && [&header[..], node, memory].into_iter().all(|part| {
                let stored = psram.write(at, part);
                at += part.len();
                stored
            });
        if stored {
            self.pages.push_back((self.next_row, taken.start as u32));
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
        let (mut node, mut memory) = (Bytes::new(len(0))?, Bytes::new(len(4))?);
        if !psram.read(addr + HEADER_LEN, node.as_mut_slice())
            || !psram.read(addr + HEADER_LEN + len(0), memory.as_mut_slice())
        {
            return Err(VtError::InvalidValue);
        }
        unsafe { ffi::ghostty_page_attach(node.ptr.as_ptr().cast(), memory.ptr.as_ptr()) };
        Ok(HistoryPage { rows: first..end, node, _memory: memory })
    }
}

/// Some rows of the history, in SRAM.
pub struct HistoryPage {
    rows: Range<u32>,
    node: Bytes,
    /// `node` points to it.
    _memory: Bytes,
}

impl HistoryPage {
    /// The numbers of the rows, as in [`crate::Terminal::lines`].
    #[must_use]
    pub fn rows(&self) -> Range<u32> {
        self.rows.clone()
    }

    pub(crate) fn grid_ref(&self, row: u32) -> Option<ffi::GhosttyGridRef> {
        let y = self.rows.contains(&row).then(|| (row - self.rows.start) as u16)?;
        Some(ffi::GhosttyGridRef { node: self.node.ptr.as_ptr().cast(), x: 0, y })
    }
}

/// Memory with the alignment that `libghostty-vt` wants for pages.
struct Bytes {
    ptr: NonNull<u8>,
    layout: Layout,
}

// Safety: it belongs to this alone, and so does what is in it.
unsafe impl Send for Bytes {}
unsafe impl Sync for Bytes {}

impl Bytes {
    fn new(len: usize) -> Result<Self, VtError> {
        let layout = Layout::from_size_align(len, 16).map_err(|_| VtError::InvalidValue)?;
        if len == 0 {
            return Err(VtError::InvalidValue);
        }
        let ptr = NonNull::new(unsafe { alloc(layout) }).ok_or(VtError::OutOfMemory)?;
        unsafe { ptr.write_bytes(0, len) };
        Ok(Self { ptr, layout })
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { slice::from_raw_parts_mut(self.ptr.as_ptr(), self.layout.size()) }
    }
}

impl Drop for Bytes {
    fn drop(&mut self) {
        unsafe { dealloc(self.ptr.as_ptr(), self.layout) };
    }
}
