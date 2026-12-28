//! Low-level C ABI bindings for `libghostty-vt` 1.1.0.

#![expect(unsafe_code, reason = "a library in Zig, behind a C interface")]

use core::ffi::{c_int, c_void};
use core::marker::PhantomData;

pub type GhosttyResult = c_int;
pub const GHOSTTY_SUCCESS: GhosttyResult = 0;
pub const GHOSTTY_OUT_OF_MEMORY: GhosttyResult = -1;
pub const GHOSTTY_INVALID_VALUE: GhosttyResult = -2;
pub const GHOSTTY_OUT_OF_SPACE: GhosttyResult = -3;
pub const GHOSTTY_NO_VALUE: GhosttyResult = -4;
pub const GHOSTTY_UNSUPPORTED: GhosttyResult = -5;

/// The number of an option or of data of an `Of`, which the library has as a `T`. Only this file makes
/// them, so that nobody else has to know the types.
pub struct Field<Of, T>(c_int, PhantomData<fn(Of) -> T>);

impl<Of, T> Field<Of, T> {
    const fn new(number: c_int) -> Self {
        Self(number, PhantomData)
    }

    pub(crate) const fn number(self) -> c_int {
        self.0
    }
}

impl<Of, T> Clone for Field<Of, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Of, T> Copy for Field<Of, T> {}

pub enum TerminalOption {}
pub enum TerminalData {}
pub enum CellData {}
pub enum DecoderOption {}
pub enum DecoderData {}

// Opaque handles
pub type GhosttyTerminal = *mut c_void;
pub type GhosttySnapshotDecoder = *mut c_void;

/// Source of bytes. `read` reports the end with zero bytes, and an error with `false`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyReader {
    pub read: unsafe extern "C" fn(
        userdata: *mut c_void,
        buffer: *mut u8,
        capacity: usize,
        out_read: *mut usize,
    ) -> bool,
    pub userdata: *mut c_void,
}

// Allocator interface (mirrors GhosttyAllocatorVtable / GhosttyAllocator)
pub type GhosttyAllocatorAllocFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    len: usize,
    alignment: u8,
    ret_addr: usize,
) -> *mut c_void;
pub type GhosttyAllocatorResizeFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    memory: *mut c_void,
    memory_len: usize,
    alignment: u8,
    new_len: usize,
    ret_addr: usize,
) -> bool;
pub type GhosttyAllocatorRemapFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    memory: *mut c_void,
    memory_len: usize,
    alignment: u8,
    new_len: usize,
    ret_addr: usize,
) -> *mut c_void;
pub type GhosttyAllocatorFreeFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    memory: *mut c_void,
    memory_len: usize,
    alignment: u8,
    ret_addr: usize,
);

#[repr(C)]
pub struct GhosttyAllocatorVtable {
    pub alloc: GhosttyAllocatorAllocFn,
    pub resize: Option<GhosttyAllocatorResizeFn>,
    pub remap: Option<GhosttyAllocatorRemapFn>,
    pub free: GhosttyAllocatorFreeFn,
    /// Null.
    pub reserved: [usize; 4],
}

#[repr(C)]
pub struct GhosttyAllocator {
    /// The first argument of all of them. Ours need none, so it is null.
    pub ctx: usize,
    pub vtable: &'static GhosttyAllocatorVtable,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GhosttyColorRgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GhosttyStyleColor {
    pub tag: u8,
    pub value: [u8; 3],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GhosttyStyle {
    pub fg_color: GhosttyStyleColor,
    pub bg_color: GhosttyStyleColor,
    pub underline_color: GhosttyStyleColor,
    pub flags: u16,
    pub reserved: u16,
}

impl GhosttyStyle {
    pub const DEFAULT: Self = {
        let none = GhosttyStyleColor { tag: 0, value: [0; 3] };
        Self { fg_color: none, bg_color: none, underline_color: none, flags: 0, reserved: 0 }
    };
}

pub const GHOSTTY_STYLE_FLAG_BOLD: u16 = 1 << 0;
pub const GHOSTTY_STYLE_FLAG_ITALIC: u16 = 1 << 1;
pub const GHOSTTY_STYLE_FLAG_FAINT: u16 = 1 << 2;
pub const GHOSTTY_STYLE_FLAG_INVERSE: u16 = 1 << 4;
pub const GHOSTTY_STYLE_FLAG_INVISIBLE: u16 = 1 << 5;
pub const GHOSTTY_STYLE_FLAG_STRIKETHROUGH: u16 = 1 << 6;
pub const GHOSTTY_STYLE_UNDERLINE_MASK: u16 = 0x7 << 8;

// Cursor shapes
pub type GhosttyCursorStyle = c_int;
pub const GHOSTTY_CURSOR_STYLE_BAR: GhosttyCursorStyle = 0;
pub const GHOSTTY_CURSOR_STYLE_BLOCK: GhosttyCursorStyle = 1;
pub const GHOSTTY_CURSOR_STYLE_UNDERLINE: GhosttyCursorStyle = 2;
pub const GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW: GhosttyCursorStyle = 3;

// Terminal options & callbacks
pub type GhosttyTerminalOption = c_int;
// Pointers, which the library takes as they are.
pub const GHOSTTY_TERMINAL_OPT_USERDATA: GhosttyTerminalOption = 1;
pub const GHOSTTY_TERMINAL_OPT_BELL: GhosttyTerminalOption = 3;
pub const GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND: Field<TerminalOption, GhosttyColorRgb> =
    Field::new(12);
pub const GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND: Field<TerminalOption, GhosttyColorRgb> =
    Field::new(13);
pub const GHOSTTY_TERMINAL_OPT_COLOR_CURSOR: Field<TerminalOption, GhosttyColorRgb> =
    Field::new(14);
pub const GHOSTTY_TERMINAL_OPT_COLOR_PALETTE: Field<TerminalOption, [GhosttyColorRgb; 256]> =
    Field::new(15);
pub const GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES: Field<TerminalOption, usize> = Field::new(28);

pub type GhosttyTerminalBellFn =
    unsafe extern "C" fn(terminal: GhosttyTerminal, userdata: *mut c_void);

// Terminal data
pub type GhosttyTerminalData = c_int;
pub const GHOSTTY_TERMINAL_DATA_COLS: Field<TerminalData, u16> = Field::new(1);
pub const GHOSTTY_TERMINAL_DATA_ROWS: Field<TerminalData, u16> = Field::new(2);
pub const GHOSTTY_TERMINAL_DATA_CURSOR_X: Field<TerminalData, u16> = Field::new(3);
pub const GHOSTTY_TERMINAL_DATA_CURSOR_Y: Field<TerminalData, u16> = Field::new(4);
pub const GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE: Field<TerminalData, bool> = Field::new(7);
pub const GHOSTTY_TERMINAL_DATA_TOTAL_ROWS: Field<TerminalData, usize> = Field::new(14);
pub const GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS: Field<TerminalData, usize> = Field::new(15);
pub const GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN: Field<TerminalData, c_int> = Field::new(6);
pub const GHOSTTY_TERMINAL_DATA_COLOR_FOREGROUND: Field<TerminalData, GhosttyColorRgb> =
    Field::new(18);
pub const GHOSTTY_TERMINAL_DATA_COLOR_BACKGROUND: Field<TerminalData, GhosttyColorRgb> =
    Field::new(19);
pub const GHOSTTY_TERMINAL_DATA_COLOR_CURSOR: Field<TerminalData, GhosttyColorRgb> = Field::new(20);
pub const GHOSTTY_TERMINAL_DATA_COLOR_PALETTE: Field<TerminalData, [GhosttyColorRgb; 256]> =
    Field::new(21);
pub const GHOSTTY_TERMINAL_DATA_VIEWPORT_ACTIVE: Field<TerminalData, bool> = Field::new(32);
pub const GHOSTTY_TERMINAL_DATA_MODE: Field<TerminalData, GhosttyTerminalModeConfig> =
    Field::new(37);
/// From patches/libghostty-vt/0004-read-screen-from-terminal.patch.
pub const GHOSTTY_TERMINAL_DATA_CURSOR_VISUAL_STYLE: Field<TerminalData, GhosttyCursorStyle> =
    Field::new(1000);

#[repr(C)]
pub struct GhosttyTerminalModeConfig {
    pub mode: u16,
    pub value: bool,
}
/// DECCKM: cursor keys send other sequences.
pub const GHOSTTY_MODE_CURSOR_KEYS: u16 = 1;
/// DECSCNM: swaps the default foreground and background.
pub const GHOSTTY_MODE_REVERSE_COLORS: u16 = 5;
/// The program is in the middle of a frame.
pub const GHOSTTY_MODE_SYNCHRONIZED_OUTPUT: u16 = 2026;
/// Characters that belong together share their cells.
pub const GHOSTTY_MODE_GRAPHEME_CLUSTER: u16 = 2027;

// Grid references
pub type GhosttyPointTag = c_int;
pub const GHOSTTY_POINT_TAG_VIEWPORT: GhosttyPointTag = 1;
/// All rows that the terminal still has.
pub const GHOSTTY_POINT_TAG_SCREEN: GhosttyPointTag = 2;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyPointCoordinate {
    pub x: u16,
    pub y: u32,
}

#[repr(C)]
pub union GhosttyPointValue {
    pub coordinate: GhosttyPointCoordinate,
    pub _padding: [u64; 2],
}

#[repr(C)]
pub struct GhosttyPoint {
    pub tag: GhosttyPointTag,
    pub value: GhosttyPointValue,
}

/// One cell of the terminal, until the terminal changes.
#[repr(C)]
pub struct GhosttyGridRef {
    pub node: *mut c_void,
    pub x: u16,
    pub y: u16,
}

/// Takes pages of a terminal. From patches/libghostty-vt/0008-pages-outside-of-sram.patch.
#[repr(C)]
pub struct GhosttyPageStore {
    pub userdata: *mut c_void,
    pub write: unsafe extern "C" fn(*mut c_void, c_int, usize, *const u8, usize) -> bool,
    pub read: unsafe extern "C" fn(*mut c_void, c_int, usize, *mut u8, usize) -> bool,
    pub retire: Option<GhosttyPageRetireFn>,
    pub clear: Option<unsafe extern "C" fn(*mut c_void, usize)>,
}

/// Gets the node of a page, its memory, and how many rows it has.
pub type GhosttyPageRetireFn =
    unsafe extern "C" fn(*mut c_void, *const u8, usize, *const u8, usize, usize);

pub type GhosttyCell = u64;

#[repr(C)]
pub struct GhosttyCellsView {
    pub ptr: *const GhosttyCell,
    pub len: usize,
}

pub type GhosttyCellData = c_int;
pub const GHOSTTY_CELL_DATA_CODEPOINT: Field<CellData, u32> = Field::new(1);
pub const GHOSTTY_CELL_DATA_CONTENT_TAG: Field<CellData, GhosttyCellContentTag> = Field::new(2);
pub const GHOSTTY_CELL_DATA_WIDE: Field<CellData, GhosttyCellWide> = Field::new(3);
pub const GHOSTTY_CELL_DATA_STYLE_ID: Field<CellData, u16> = Field::new(6);
pub const GHOSTTY_CELL_DATA_COLOR_PALETTE: Field<CellData, u8> = Field::new(10);
pub const GHOSTTY_CELL_DATA_COLOR_RGB: Field<CellData, GhosttyColorRgb> = Field::new(11);

pub type GhosttyCellWide = c_int;
pub const GHOSTTY_CELL_WIDE_NARROW: GhosttyCellWide = 0;
pub const GHOSTTY_CELL_WIDE_WIDE: GhosttyCellWide = 1;
pub const GHOSTTY_CELL_WIDE_SPACER_TAIL: GhosttyCellWide = 2;

pub type GhosttyCellContentTag = c_int;
pub const GHOSTTY_CELL_CONTENT_BG_COLOR_PALETTE: GhosttyCellContentTag = 2;
pub const GHOSTTY_CELL_CONTENT_BG_COLOR_RGB: GhosttyCellContentTag = 3;

pub const GHOSTTY_STYLE_COLOR_PALETTE: u8 = 1;
pub const GHOSTTY_STYLE_COLOR_RGB: u8 = 2;

// Snapshot decoder options & data
pub type GhosttySnapshotDecoderOption = c_int;
pub const GHOSTTY_SNAPSHOT_DECODER_OPT_KITTY_IMAGE_STORAGE_LIMIT: Field<DecoderOption, u64> =
    Field::new(4);

pub type GhosttySnapshotDecoderData = c_int;
pub const GHOSTTY_SNAPSHOT_DECODER_DATA_SOURCE_OFFSET: Field<DecoderData, usize> = Field::new(2);

unsafe extern "C" {
    pub safe fn ghostty_unicode_codepoint_width(cp: u32) -> u8;
    pub fn ghostty_unicode_grapheme_width(cps: *const u32, len: usize, width: *mut u8) -> usize;

    // Terminal lifecycle & IO
    pub fn ghostty_terminal_new(
        allocator: *const GhosttyAllocator,
        terminal: *mut GhosttyTerminal,
        cols: u16,
        rows: u16,
    ) -> GhosttyResult;
    pub fn ghostty_terminal_free(terminal: GhosttyTerminal);
    pub fn ghostty_terminal_set(
        terminal: GhosttyTerminal,
        option: GhosttyTerminalOption,
        value: *const c_void,
    ) -> GhosttyResult;
    pub fn ghostty_terminal_reset(terminal: GhosttyTerminal);
    pub fn ghostty_terminal_resize(
        terminal: GhosttyTerminal,
        cols: u16,
        rows: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    ) -> GhosttyResult;
    /// From patches/libghostty-vt/0008-pages-outside-of-sram.patch.
    pub fn ghostty_terminal_set_page_store(
        terminal: GhosttyTerminal,
        store: *const GhosttyPageStore,
    );
    pub fn ghostty_terminal_vt_write(terminal: GhosttyTerminal, data: *const u8, len: usize);
    pub fn ghostty_terminal_get(
        terminal: GhosttyTerminal,
        data: GhosttyTerminalData,
        out: *mut c_void,
    ) -> GhosttyResult;

    // Grid references
    pub fn ghostty_terminal_grid_ref(
        terminal: GhosttyTerminal,
        point: GhosttyPoint,
        out_ref: *mut GhosttyGridRef,
    ) -> GhosttyResult;
    /// From patches/libghostty-vt/0004-read-screen-from-terminal.patch.
    pub fn ghostty_grid_ref_row_cells(
        grid_ref: *const GhosttyGridRef,
        out_cells: *mut GhosttyCellsView,
    ) -> GhosttyResult;
    /// From patches/libghostty-vt/0008-pages-outside-of-sram.patch.
    pub fn ghostty_page_attach(node: *mut c_void, memory: *mut u8);
    pub fn ghostty_grid_ref_style(
        grid_ref: *const GhosttyGridRef,
        out_style: *mut GhosttyStyle,
    ) -> GhosttyResult;
    pub fn ghostty_cell_get(
        cell: GhosttyCell,
        data: GhosttyCellData,
        out: *mut c_void,
    ) -> GhosttyResult;

    // Snapshot encoder
    pub fn ghostty_snapshot_encode_buf(
        terminal: GhosttyTerminal,
        buf: *mut u8,
        buf_len: usize,
        out_written: *mut usize,
    ) -> GhosttyResult;

    // Snapshot decoder
    pub fn ghostty_snapshot_decoder_new(
        allocator: *const GhosttyAllocator,
        decoder: *mut GhosttySnapshotDecoder,
        reader: GhosttyReader,
    ) -> GhosttyResult;
    pub fn ghostty_snapshot_decoder_new_buf(
        allocator: *const GhosttyAllocator,
        decoder: *mut GhosttySnapshotDecoder,
        ptr: *const u8,
        len: usize,
    ) -> GhosttyResult;
    pub fn ghostty_snapshot_decoder_free(decoder: GhosttySnapshotDecoder);
    pub fn ghostty_snapshot_decoder_set(
        decoder: GhosttySnapshotDecoder,
        option: GhosttySnapshotDecoderOption,
        value: *const c_void,
    ) -> GhosttyResult;
    /// From patches/libghostty-vt/0008-pages-outside-of-sram.patch.
    pub fn ghostty_snapshot_decoder_set_page_store(
        decoder: GhosttySnapshotDecoder,
        store: *const GhosttyPageStore,
    );
    pub fn ghostty_snapshot_decoder_ready(
        decoder: GhosttySnapshotDecoder,
        terminal: *mut GhosttyTerminal,
    ) -> GhosttyResult;
    pub fn ghostty_snapshot_decoder_next(decoder: GhosttySnapshotDecoder) -> GhosttyResult;
    pub fn ghostty_snapshot_decoder_get(
        decoder: GhosttySnapshotDecoder,
        data: GhosttySnapshotDecoderData,
        out: *mut c_void,
    ) -> GhosttyResult;
}
