//! Safe functions for what [`ffi`] declares, and the only ones that call it.

#![expect(unsafe_code, reason = "a library in Zig, behind a C interface")]

use alloc::boxed::Box;
use core::ffi::c_void;
use core::marker::PhantomData;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::ffi::{self, Field};
use crate::store::PageStore;
use crate::{VtError, allocator};

/// Owns a `GhosttyTerminal`, whose memory is from Rust's global allocator.
pub(crate) struct Terminal {
    handle: NonNull<c_void>,
    /// In a box, as the library has its address.
    bell: Box<AtomicBool>,
}

// SAFETY: `handle` belongs to this alone, and libghostty-vt has no state besides it. The allocator
// works on both cores.
unsafe impl Send for Terminal {}

unsafe extern "C" fn on_bell(_terminal: ffi::GhosttyTerminal, userdata: *mut c_void) {
    // SAFETY: it is the `bell` of the terminal, which `enable_bell` set.
    let bell = unsafe { &*userdata.cast::<AtomicBool>() };
    bell.store(true, Ordering::Relaxed);
}

impl Terminal {
    pub(crate) fn new(cols: u16, rows: u16) -> Result<Self, VtError> {
        let mut handle = ptr::null_mut();
        // SAFETY: the allocator is there forever, and the handle is written to a place for one.
        VtError::check(unsafe {
            let allocator = &raw const allocator::RUST_ALLOCATOR;
            ffi::ghostty_terminal_new(allocator, &raw mut handle, cols, rows)
        })?;
        Self::from_handle(handle)
    }

    /// `handle` has to be a new one.
    fn from_handle(handle: ffi::GhosttyTerminal) -> Result<Self, VtError> {
        let handle = NonNull::new(handle).ok_or(VtError::NoValue)?;
        Ok(Self { handle, bell: Box::new(AtomicBool::new(false)) })
    }

    pub(crate) fn set<T>(
        &mut self,
        option: Field<ffi::TerminalOption, T>,
        value: &T,
    ) -> Result<(), VtError> {
        let value: *const T = value;
        // SAFETY: `Field` says that the option is a `T`, which the library copies.
        VtError::check(unsafe {
            ffi::ghostty_terminal_set(self.handle.as_ptr(), option.number(), value.cast())
        })
    }

    /// Returns whether it has a value. Otherwise `out` stays as it is.
    pub(crate) fn get_into<T>(&self, data: Field<ffi::TerminalData, T>, out: &mut T) -> bool {
        let out: *mut T = out;
        // SAFETY: `Field` says that the data is a `T`.
        let result =
            unsafe { ffi::ghostty_terminal_get(self.handle.as_ptr(), data.number(), out.cast()) };
        result == ffi::GHOSTTY_SUCCESS
    }

    /// Returns `value` if there is none.
    pub(crate) fn get<T>(&self, data: Field<ffi::TerminalData, T>, mut value: T) -> T {
        self.get_into(data, &mut value);
        value
    }

    /// Has [`Self::take_bell`] tell of bells from now on.
    pub(crate) fn enable_bell(&mut self) {
        let bell: *const AtomicBool = &raw const *self.bell;
        let callback: ffi::GhosttyTerminalBellFn = on_bell;
        // SAFETY: the option is the pointer itself, and the box is there for as long as the terminal,
        // whose drop ends this first.
        unsafe {
            let handle = self.handle.as_ptr();
            ffi::ghostty_terminal_set(handle, ffi::GHOSTTY_TERMINAL_OPT_USERDATA, bell.cast());
            let callback = callback as *const c_void;
            ffi::ghostty_terminal_set(handle, ffi::GHOSTTY_TERMINAL_OPT_BELL, callback);
        }
    }

    /// Whether there was a bell since the last call.
    pub(crate) fn take_bell(&self) -> bool {
        self.bell.swap(false, Ordering::Relaxed)
    }

    pub(crate) fn write(&mut self, data: &[u8]) {
        // SAFETY: the library only reads the data, and does not keep it.
        unsafe {
            ffi::ghostty_terminal_vt_write(self.handle.as_ptr(), data.as_ptr(), data.len());
        }
    }

    pub(crate) fn resize(
        &mut self,
        (cols, rows): (u16, u16),
        (cell_width, cell_height): (u32, u32),
    ) -> Result<(), VtError> {
        // SAFETY: the terminal is there, and nobody else uses it.
        VtError::check(unsafe {
            let handle = self.handle.as_ptr();
            ffi::ghostty_terminal_resize(handle, cols, rows, cell_width, cell_height)
        })
    }

    /// Does `work` with a store for pages.
    pub(crate) fn with_store<R>(
        &mut self,
        store: &PageStore<'_>,
        work: impl FnOnce(&mut Self) -> R,
    ) -> R {
        // SAFETY: the store is there until the terminal forgets it below. A panic never gets back here,
        // but restarts the board.
        unsafe { ffi::ghostty_terminal_set_page_store(self.handle.as_ptr(), store.as_ptr()) };
        let result = work(self);
        // SAFETY: it may have none.
        unsafe { ffi::ghostty_terminal_set_page_store(self.handle.as_ptr(), ptr::null()) };
        result
    }

    /// Writes a snapshot to `out`, and returns its length.
    pub(crate) fn encode(&self, out: &mut [u8]) -> Result<usize, VtError> {
        let mut len = 0;
        // SAFETY: the library gets the room there is, and writes no more.
        VtError::check(unsafe {
            let handle = self.handle.as_ptr();
            ffi::ghostty_snapshot_encode_buf(handle, out.as_mut_ptr(), out.len(), &raw mut len)
        })?;
        Ok(len)
    }

    /// Row `y` of the part that `tag` names.
    pub(crate) fn row(&self, tag: ffi::GhosttyPointTag, y: u32) -> Result<Row<'_>, VtError> {
        let mut at = ffi::GhosttyGridRef { node: ptr::null_mut(), x: 0, y: 0 };
        let coordinate = ffi::GhosttyPointCoordinate { x: 0, y };
        let point = ffi::GhosttyPoint { tag, value: ffi::GhosttyPointValue { coordinate } };
        // SAFETY: the library checks the point, and writes to a place for a reference.
        VtError::check(unsafe {
            ffi::ghostty_terminal_grid_ref(self.handle.as_ptr(), point, &raw mut at)
        })?;
        // SAFETY: the terminal keeps its pages as they are while `self` is borrowed.
        unsafe { Row::new(&at) }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        // SAFETY: it belongs to this alone, and is not used again.
        unsafe {
            let handle = self.handle.as_ptr();
            ffi::ghostty_terminal_set(handle, ffi::GHOSTTY_TERMINAL_OPT_BELL, ptr::null());
            ffi::ghostty_terminal_set(handle, ffi::GHOSTTY_TERMINAL_OPT_USERDATA, ptr::null());
            ffi::ghostty_terminal_free(handle);
        }
    }
}

/// A row of a page, which stays as it is meanwhile.
#[derive(Clone, Copy)]
pub(crate) struct Row<'a> {
    node: NonNull<c_void>,
    y: u16,
    pub(crate) cells: &'a [ffi::GhosttyCell],
}

impl Row<'_> {
    /// # Safety
    /// `at` has to be a row of a page that stays as it is for the lifetime.
    pub(crate) unsafe fn new(at: &ffi::GhosttyGridRef) -> Result<Self, VtError> {
        let mut view = ffi::GhosttyCellsView { ptr: ptr::null(), len: 0 };
        // SAFETY: the caller promises the row, and there is a place for the view.
        VtError::check(unsafe { ffi::ghostty_grid_ref_row_cells(at, &raw mut view) })?;
        let node = NonNull::new(at.node).ok_or(VtError::NoValue)?;
        // SAFETY: they are in the page, which stays as it is.
        let cells = unsafe { core::slice::from_raw_parts(view.ptr, view.len) };
        Ok(Self { node, y: at.y, cells })
    }

    /// The style of cell `x`.
    pub(crate) fn style(&self, x: usize) -> ffi::GhosttyStyle {
        let mut style = ffi::GhosttyStyle::DEFAULT;
        if let (Ok(x), true) = (u16::try_from(x), x < self.cells.len()) {
            let at = ffi::GhosttyGridRef { node: self.node.as_ptr(), x, y: self.y };
            // SAFETY: `new` got the row, and it has this cell.
            unsafe { ffi::ghostty_grid_ref_style(&raw const at, &raw mut style) };
        }
        style
    }
}

/// Reads one field of a cell. Returns `value` if the cell has none.
pub(crate) fn cell_get<T>(
    cell: ffi::GhosttyCell,
    data: Field<ffi::CellData, T>,
    mut value: T,
) -> T {
    // SAFETY: `Field` says that the data is a `T`. A cell is only a number.
    unsafe { ffi::ghostty_cell_get(cell, data.number(), (&raw mut value).cast()) };
    value
}

/// How many of the code points belong together, and how many cells they take.
pub(crate) fn grapheme_width(code_points: &[u32]) -> (usize, u8) {
    let mut width = 0;
    // SAFETY: the library gets how many there are, and a place for the width.
    let used = unsafe {
        let len = code_points.len();
        ffi::ghostty_unicode_grapheme_width(code_points.as_ptr(), len, &raw mut width)
    };
    (used, width)
}

/// Decodes a snapshot, and borrows where that comes from.
pub(crate) struct Decoder<'a> {
    handle: ffi::GhosttySnapshotDecoder,
    /// What `ready` returned.
    terminal: Option<NonNull<c_void>>,
    source: PhantomData<&'a mut ()>,
}

/// Fills the start of a buffer and returns that length: 0 at the end, and `None` for an error.
pub(crate) trait Source: FnMut(&mut [u8]) -> Option<usize> {}
impl<F: FnMut(&mut [u8]) -> Option<usize>> Source for F {}

unsafe extern "C" fn read_source<F: Source>(
    userdata: *mut c_void,
    buffer: *mut u8,
    capacity: usize,
    out_read: *mut usize,
) -> bool {
    // SAFETY: it is what `from_source` borrowed, for longer than there is a decoder. The library passes
    // a buffer with this much room, and a place for the length.
    let (read, buffer, out_read) = unsafe {
        let buffer = core::slice::from_raw_parts_mut(buffer, capacity);
        (&mut *userdata.cast::<F>(), buffer, &mut *out_read)
    };
    let len = read(buffer);
    *out_read = len.unwrap_or(0).min(capacity);
    len.is_some()
}

impl<'a> Decoder<'a> {
    pub(crate) fn from_bytes(bytes: &'a [u8]) -> Result<Self, VtError> {
        let mut handle = ptr::null_mut();
        // SAFETY: the allocator is there forever, and the bytes for as long as the decoder.
        VtError::check(unsafe {
            let allocator = &raw const allocator::RUST_ALLOCATOR;
            let (bytes, len) = (bytes.as_ptr(), bytes.len());
            ffi::ghostty_snapshot_decoder_new_buf(allocator, &raw mut handle, bytes, len)
        })?;
        Ok(Self { handle, terminal: None, source: PhantomData })
    }

    /// Pages that are not visible go to `store`.
    pub(crate) fn from_source<F: Source>(
        source: &'a mut F,
        store: &'a PageStore<'_>,
    ) -> Result<Self, VtError> {
        let userdata: *mut F = source;
        let reader = ffi::GhosttyReader { read: read_source::<F>, userdata: userdata.cast() };
        let mut handle = ptr::null_mut();
        // SAFETY: the allocator is there forever, and the others for as long as the decoder.
        VtError::check(unsafe {
            let allocator = &raw const allocator::RUST_ALLOCATOR;
            ffi::ghostty_snapshot_decoder_new(allocator, &raw mut handle, reader)
        })?;
        let decoder = Self { handle, terminal: None, source: PhantomData };
        // SAFETY: as above.
        unsafe { ffi::ghostty_snapshot_decoder_set_page_store(handle, store.as_ptr()) };
        Ok(decoder)
    }

    pub(crate) fn set<T>(&mut self, option: Field<ffi::DecoderOption, T>, value: &T) {
        let value: *const T = value;
        // SAFETY: `Field` says that the option is a `T`, which the library copies.
        unsafe { ffi::ghostty_snapshot_decoder_set(self.handle, option.number(), value.cast()) };
    }

    /// Returns `value` if there is none.
    pub(crate) fn get<T>(&self, data: Field<ffi::DecoderData, T>, mut value: T) -> T {
        let out = (&raw mut value).cast();
        // SAFETY: `Field` says that the data is a `T`.
        unsafe { ffi::ghostty_snapshot_decoder_get(self.handle, data.number(), out) };
        value
    }

    /// Decodes all that comes before the history.
    pub(crate) fn ready(&mut self) -> Result<Terminal, VtError> {
        let mut handle = ptr::null_mut();
        // SAFETY: the terminal is written to a place for one, and then belongs to us.
        VtError::check(unsafe {
            ffi::ghostty_snapshot_decoder_ready(self.handle, &raw mut handle)
        })?;
        let terminal = Terminal::from_handle(handle)?;
        self.terminal = Some(terminal.handle);
        Ok(terminal)
    }

    /// Decodes another page of the history into the terminal of [`Self::ready`]. Returns whether there
    /// was one.
    pub(crate) fn next(&mut self, terminal: &mut Terminal) -> Result<bool, VtError> {
        if self.terminal != Some(terminal.handle) {
            return Err(VtError::NoValue);
        }
        // SAFETY: the library writes to this terminal, which is still there and which nobody else uses.
        match unsafe { ffi::ghostty_snapshot_decoder_next(self.handle) } {
            ffi::GHOSTTY_NO_VALUE => Ok(false),
            result => VtError::check(result).map(|()| true),
        }
    }
}

impl Drop for Decoder<'_> {
    fn drop(&mut self) {
        // SAFETY: it belongs to this alone, and is not used again.
        unsafe { ffi::ghostty_snapshot_decoder_free(self.handle) };
    }
}
