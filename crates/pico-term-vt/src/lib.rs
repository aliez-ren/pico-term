//! Safe `#![no_std]` Rust wrapper around `libghostty-vt` 1.1.0.

#![no_std]
// A test missing from its list of tests.
#![cfg_attr(feature = "selftest", deny(dead_code))]

extern crate alloc;

pub mod allocator;
pub mod ffi;
mod shims;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

pub use allocator::{memory_stats, reset_peak_memory};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VtError {
    OutOfMemory,
    InvalidValue,
    OutOfSpace,
    NoValue,
    Unsupported,
    Other(i32),
}

impl VtError {
    #[inline]
    pub fn check(code: ffi::GhosttyResult) -> Result<(), Self> {
        match code {
            ffi::GHOSTTY_SUCCESS => Ok(()),
            ffi::GHOSTTY_OUT_OF_MEMORY => Err(Self::OutOfMemory),
            ffi::GHOSTTY_INVALID_VALUE => Err(Self::InvalidValue),
            ffi::GHOSTTY_OUT_OF_SPACE => Err(Self::OutOfSpace),
            ffi::GHOSTTY_NO_VALUE => Err(Self::NoValue),
            ffi::GHOSTTY_UNSUPPORTED => Err(Self::Unsupported),
            other => Err(Self::Other(other)),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const BLACK: Self = Self { r: 0, g: 0, b: 0 };
    pub const WHITE: Self = Self {
        r: 230,
        g: 235,
        b: 245,
    };

    #[inline]
    #[must_use]
    pub const fn to_rgb565(self) -> u16 {
        let r = ((self.r as u16) & 0xF8) << 8;
        let g = ((self.g as u16) & 0xFC) << 3;
        let b = (self.b as u16) >> 3;
        r | g | b
    }

    #[inline]
    #[must_use]
    pub const fn to_argb8888(self) -> u32 {
        0xFF00_0000 | ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }
}

impl From<Rgb> for ffi::GhosttyColorRgb {
    fn from(color: Rgb) -> Self {
        let Rgb { r, g, b } = color;
        Self { r, g, b }
    }
}

impl From<ffi::GhosttyColorRgb> for Rgb {
    #[inline]
    fn from(c: ffi::GhosttyColorRgb) -> Self {
        Self {
            r: c.r,
            g: c.g,
            b: c.b,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Bar,
    Block,
    Underline,
    HollowBlock,
}

#[derive(Debug, Clone, Copy)]
pub struct CursorInfo {
    pub visible: bool,
    pub x: u16,
    pub y: u16,
    pub shape: CursorShape,
    pub color: Option<Rgb>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "independent text attributes")]
pub struct CellInfo {
    pub ch: char,
    /// How many cells the character takes: 2 for wide ones, and 0 for the cell after them.
    pub width: u8,
    pub fg: Rgb,
    pub bg: Rgb,
    pub bold: bool,
    pub inverse: bool,
    pub underline: bool,
    pub faint: bool,
    pub invisible: bool,
}

unsafe extern "C" fn on_terminal_bell(_terminal: ffi::GhosttyTerminal, userdata: *mut c_void) {
    if !userdata.is_null() {
        let flag = unsafe { &*(userdata as *const AtomicBool) };
        flag.store(true, Ordering::Relaxed);
    }
}

/// Owned `GhosttyTerminal` backed by Rust's global allocator.
pub struct Terminal {
    raw: ffi::GhosttyTerminal,
    /// Heap-pinned bell flag so `GHOSTTY_TERMINAL_OPT_USERDATA` stays valid across moves.
    bell_pending: Box<AtomicBool>,
    changed: bool,
}

// Safety: `raw` belongs to this alone, and libghostty-vt has no state besides it. The allocator works
// on both cores.
unsafe impl Send for Terminal {}

impl Terminal {
    pub fn new(cols: u16, rows: u16) -> Result<Self, VtError> {
        let mut raw: ffi::GhosttyTerminal = ptr::null_mut();
        VtError::check(unsafe {
            ffi::ghostty_terminal_new(
                &raw const allocator::RUST_ALLOCATOR,
                &raw mut raw,
                cols,
                rows,
            )
        })?;
        Ok(Self {
            raw,
            bell_pending: Box::new(AtomicBool::new(false)),
            changed: true,
        })
    }

    /// Restores a terminal from a `GHOSTSNP` binary snapshot.
    ///
    /// `max_history_pages`:
    /// - `Some(0)`: decode ONLY the active viewport via `ready()` (minimum SRAM usage for RP2350!)
    ///   and keep no local scrollback for later output either.
    /// - `Some(n)`: decode up to `n` scrollback history pages after `ready()`.
    /// - `None`: decode all history pages through FINISH.
    pub fn from_snapshot(
        bytes: &[u8],
        max_history_pages: Option<usize>,
    ) -> Result<(Self, usize), VtError> {
        let mut decoder: ffi::GhosttySnapshotDecoder = ptr::null_mut();
        VtError::check(unsafe {
            ffi::ghostty_snapshot_decoder_new_buf(
                &raw const allocator::RUST_ALLOCATOR,
                &raw mut decoder,
                bytes.as_ptr(),
                bytes.len(),
            )
        })?;
        Self::decode(&DecoderGuard(decoder), max_history_pages)
    }

    /// Like [`Terminal::from_snapshot`] with `Some(0)`, for a snapshot that is not in SRAM.
    ///
    /// `read` fills the start of a buffer and returns that length: 0 at the end of the snapshot,
    /// `None` if reading failed.
    pub fn from_snapshot_reader<F>(mut read: F) -> Result<Self, VtError>
    where
        F: FnMut(&mut [u8]) -> Option<usize>,
    {
        unsafe extern "C" fn call<F: FnMut(&mut [u8]) -> Option<usize>>(
            userdata: *mut c_void,
            buffer: *mut u8,
            capacity: usize,
            out_read: *mut usize,
        ) -> bool {
            // `userdata` is the `read` below, which outlives the decoder.
            let read = unsafe { &mut *userdata.cast::<F>() };
            let buffer = unsafe { core::slice::from_raw_parts_mut(buffer, capacity) };
            match read(buffer) {
                Some(n) => {
                    unsafe { *out_read = n.min(capacity) };
                    true
                }
                None => false,
            }
        }

        let reader = ffi::GhosttyReader {
            read: call::<F>,
            userdata: (&raw mut read).cast(),
        };
        let mut decoder: ffi::GhosttySnapshotDecoder = ptr::null_mut();
        VtError::check(unsafe {
            ffi::ghostty_snapshot_decoder_new(
                &raw const allocator::RUST_ALLOCATOR,
                &raw mut decoder,
                reader,
            )
        })?;
        Ok(Self::decode(&DecoderGuard(decoder), Some(0))?.0)
    }

    fn decode(
        guard: &DecoderGuard,
        max_history_pages: Option<usize>,
    ) -> Result<(Self, usize), VtError> {
        let decoder = guard.0;

        // Disable Kitty image storage on embedded targets.
        let zero_u64: u64 = 0;
        let _ = unsafe {
            ffi::ghostty_snapshot_decoder_set(
                decoder,
                ffi::GHOSTTY_SNAPSHOT_DECODER_OPT_KITTY_IMAGE_STORAGE_LIMIT,
                (&raw const zero_u64).cast(),
            )
        };

        let mut term_raw: ffi::GhosttyTerminal = ptr::null_mut();
        VtError::check(unsafe { ffi::ghostty_snapshot_decoder_ready(decoder, &raw mut term_raw) })?;
        let mut terminal = Self {
            raw: term_raw,
            bell_pending: Box::new(AtomicBool::new(false)),
            changed: true,
        };

        // The snapshot also restores the server's scrollback limit (~64 MiB). Left in place,
        // live output adds a ~32 KiB page every ~40 rows until the RP2350 heap is exhausted.
        if max_history_pages == Some(0) {
            terminal.set_scrollback_limit(0)?;
        }

        let mut pages_decoded = 0usize;
        loop {
            if let Some(limit) = max_history_pages
                && pages_decoded >= limit
            {
                break;
            }
            let res = unsafe { ffi::ghostty_snapshot_decoder_next(decoder) };
            if res == ffi::GHOSTTY_NO_VALUE {
                break;
            }
            VtError::check(res)?;
            pages_decoded += 1;
        }

        let mut consumed: usize = 0;
        let _ = unsafe {
            ffi::ghostty_snapshot_decoder_get(
                decoder,
                ffi::GHOSTTY_SNAPSHOT_DECODER_DATA_SOURCE_OFFSET,
                (&raw mut consumed).cast(),
            )
        };

        Ok((terminal, consumed))
    }

    /// Limits how much scrollback the terminal keeps. Rex server allows ~64 MiB.
    pub fn set_scrollback_limit(&mut self, max_bytes: usize) -> Result<(), VtError> {
        VtError::check(unsafe {
            ffi::ghostty_terminal_set(
                self.raw,
                ffi::GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES,
                (&raw const max_bytes).cast(),
            )
        })
    }

    /// Sets the colors that programs get unless they choose others. `palette` has the first ones.
    pub fn set_default_colors(
        &mut self,
        foreground: Rgb,
        background: Rgb,
        cursor: Rgb,
        palette: &[Rgb],
    ) -> Result<(), VtError> {
        self.changed = true;
        let mut all = [ffi::GhosttyColorRgb::default(); 256];
        self.get_into(ffi::GHOSTTY_TERMINAL_DATA_COLOR_PALETTE, &mut all);
        for (to, from) in all.iter_mut().zip(palette) {
            *to = (*from).into();
        }
        for (option, color) in [
            (ffi::GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND, foreground),
            (ffi::GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND, background),
            (ffi::GHOSTTY_TERMINAL_OPT_COLOR_CURSOR, cursor),
        ] {
            let color: ffi::GhosttyColorRgb = color.into();
            VtError::check(unsafe {
                ffi::ghostty_terminal_set(self.raw, option, (&raw const color).cast())
            })?;
        }
        VtError::check(unsafe {
            ffi::ghostty_terminal_set(
                self.raw,
                ffi::GHOSTTY_TERMINAL_OPT_COLOR_PALETTE,
                (&raw const all).cast(),
            )
        })
    }

    /// Whether a full-screen program shows its alternate screen.
    #[must_use]
    pub fn on_alternate_screen(&self) -> bool {
        self.get(ffi::GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN, 0i32) != 0
    }

    /// Encodes this terminal like Rex server does for `/api/data`. Fails with
    /// [`VtError::OutOfSpace`] if the snapshot takes more than `max_bytes`.
    pub fn encode_snapshot(&self, max_bytes: usize) -> Result<Vec<u8>, VtError> {
        let mut buf = Vec::new();
        buf.try_reserve_exact(max_bytes)
            .map_err(|_| VtError::OutOfMemory)?;
        buf.resize(max_bytes, 0);
        let mut len = 0usize;
        VtError::check(unsafe {
            ffi::ghostty_snapshot_encode_buf(self.raw, buf.as_mut_ptr(), buf.len(), &raw mut len)
        })?;
        buf.truncate(len);
        Ok(buf)
    }

    /// Registers the `libghostty-vt` BEL (`0x07`) callback so live terminal bells
    /// (excluding OSC terminators like `\x1b]0;title\x07`) can be polled via [`Self::take_bell`].
    pub fn enable_bell(&mut self) {
        self.bell_pending.store(false, Ordering::Relaxed);
        let userdata: *const AtomicBool = &raw const *self.bell_pending;
        let bell_fn: ffi::GhosttyTerminalBellFn = on_terminal_bell;
        unsafe {
            let _ = ffi::ghostty_terminal_set(
                self.raw,
                ffi::GHOSTTY_TERMINAL_OPT_USERDATA,
                userdata.cast(),
            );
            let _ = ffi::ghostty_terminal_set(
                self.raw,
                ffi::GHOSTTY_TERMINAL_OPT_BELL,
                bell_fn as *const c_void,
            );
        }
    }

    /// Returns `true` if one or more BEL (`0x07`) events fired since the last check,
    /// resetting the latched flag.
    #[inline]
    #[must_use]
    pub fn take_bell(&self) -> bool {
        self.bell_pending.swap(false, Ordering::Relaxed)
    }

    pub fn vt_write(&mut self, data: &[u8]) {
        if !data.is_empty() {
            self.changed = true;
            unsafe { ffi::ghostty_terminal_vt_write(self.raw, data.as_ptr(), data.len()) };
        }
    }

    pub fn resize(
        &mut self,
        cols: u16,
        rows: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    ) -> Result<(), VtError> {
        self.changed = true;
        VtError::check(unsafe {
            ffi::ghostty_terminal_resize(self.raw, cols, rows, cell_width_px, cell_height_px)
        })
    }

    /// Returns whether the screen may have changed since the last call.
    pub fn take_changed(&mut self) -> bool {
        core::mem::take(&mut self.changed)
    }

    #[must_use]
    pub fn screen(&self) -> Screen<'_> {
        Screen::new(self)
    }

    /// Default `(foreground, background)`, as the program swapped them with DECSCNM.
    #[must_use]
    pub fn default_colors(&self) -> (Rgb, Rgb) {
        let mut fg = ffi::GhosttyColorRgb::default();
        let mut bg = ffi::GhosttyColorRgb::default();
        if !self.get_into(ffi::GHOSTTY_TERMINAL_DATA_COLOR_FOREGROUND, &mut fg)
            || !self.get_into(ffi::GHOSTTY_TERMINAL_DATA_COLOR_BACKGROUND, &mut bg)
        {
            return (Rgb { r: 255, g: 255, b: 255 }, Rgb::BLACK);
        }
        if self.mode(ffi::GHOSTTY_MODE_REVERSE_COLORS) {
            (bg.into(), fg.into())
        } else {
            (fg.into(), bg.into())
        }
    }

    /// Whether characters that belong together, such as those of `❤️`, share their cells, as
    /// [`grapheme_width`] measures them.
    #[must_use]
    pub fn joins_characters(&self) -> bool {
        self.mode(ffi::GHOSTTY_MODE_GRAPHEME_CLUSTER)
    }

    /// Whether the program wants the other sequences for cursor keys (DECCKM).
    #[must_use]
    pub fn app_cursor_keys(&self) -> bool {
        self.mode(ffi::GHOSTTY_MODE_CURSOR_KEYS)
    }

    fn mode(&self, mode: u16) -> bool {
        let mut config = ffi::GhosttyTerminalModeConfig { mode, value: false };
        self.get_into(ffi::GHOSTTY_TERMINAL_DATA_MODE, &mut config);
        config.value
    }

    /// Reads `data`, whose type `T` must be, into `out`. Returns whether it has a value.
    fn get_into<T>(&self, data: ffi::GhosttyTerminalData, out: &mut T) -> bool {
        let out: *mut T = out;
        unsafe { ffi::ghostty_terminal_get(self.raw, data, out.cast()) == ffi::GHOSTTY_SUCCESS }
    }

    fn get<T>(&self, data: ffi::GhosttyTerminalData, mut value: T) -> T {
        self.get_into(data, &mut value);
        value
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                let _ = ffi::ghostty_terminal_set(
                    self.raw,
                    ffi::GHOSTTY_TERMINAL_OPT_BELL,
                    ptr::null(),
                );
                let _ = ffi::ghostty_terminal_set(
                    self.raw,
                    ffi::GHOSTTY_TERMINAL_OPT_USERDATA,
                    ptr::null(),
                );
                ffi::ghostty_terminal_free(self.raw);
            }
            self.raw = ptr::null_mut();
        }
    }
}

struct DecoderGuard(ffi::GhosttySnapshotDecoder);
impl Drop for DecoderGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { ffi::ghostty_snapshot_decoder_free(self.0) };
        }
    }
}

/// What a [`Terminal`] shows, read from its own memory row by row.
///
/// `libghostty-vt` has a render state for this, which copies every cell and its style: 100 KiB at
/// 80x39, and up to 350 KiB when the colors change at every cell.
pub struct Screen<'a> {
    term: &'a Terminal,
    cols: u16,
    rows: u16,
    default_fg: Rgb,
    default_bg: Rgb,
    palette: [ffi::GhosttyColorRgb; 256],
    /// Covers `palette` and the default colors.
    colors_hash: u64,
}

impl<'a> Screen<'a> {
    fn new(term: &'a Terminal) -> Self {
        let mut palette = [ffi::GhosttyColorRgb::default(); 256];
        term.get_into(ffi::GHOSTTY_TERMINAL_DATA_COLOR_PALETTE, &mut palette);
        let (default_fg, default_bg) = term.default_colors();
        let colors_hash = [default_fg, default_bg]
            .into_iter()
            .chain(palette.iter().map(|&color| color.into()))
            .fold(0, |hash, Rgb { r, g, b }| {
                mix(hash, u32::from_be_bytes([0, r, g, b]).into())
            });
        Self {
            term,
            cols: term.get(ffi::GHOSTTY_TERMINAL_DATA_COLS, 0),
            rows: term.get(ffi::GHOSTTY_TERMINAL_DATA_ROWS, 0),
            default_fg,
            default_bg,
            palette,
            colors_hash,
        }
    }

    #[must_use]
    pub fn dims(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    /// Default `(foreground, background)`.
    #[must_use]
    pub fn default_colors(&self) -> (Rgb, Rgb) {
        (self.default_fg, self.default_bg)
    }

    #[must_use]
    pub fn cursor(&self) -> CursorInfo {
        let term = self.term;
        let mut color = ffi::GhosttyColorRgb::default();
        let has_color = term.get_into(ffi::GHOSTTY_TERMINAL_DATA_COLOR_CURSOR, &mut color);
        CursorInfo {
            visible: term.get(ffi::GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE, false)
                && term.get(ffi::GHOSTTY_TERMINAL_DATA_VIEWPORT_ACTIVE, false),
            x: term.get(ffi::GHOSTTY_TERMINAL_DATA_CURSOR_X, 0),
            y: term.get(ffi::GHOSTTY_TERMINAL_DATA_CURSOR_Y, 0),
            shape: match term.get(
                ffi::GHOSTTY_TERMINAL_DATA_CURSOR_VISUAL_STYLE,
                ffi::GHOSTTY_CURSOR_STYLE_BLOCK,
            ) {
                ffi::GHOSTTY_CURSOR_STYLE_BAR => CursorShape::Bar,
                ffi::GHOSTTY_CURSOR_STYLE_UNDERLINE => CursorShape::Underline,
                ffi::GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW => CursorShape::HollowBlock,
                _ => CursorShape::Block,
            },
            color: has_color.then(|| color.into()),
        }
    }

    /// The cells of row `y` of the screen, from left to right.
    pub fn row(&self, y: u16) -> Result<RowCells<'_>, VtError> {
        let mut at = ffi::GhosttyGridRef {
            node: ptr::null_mut(),
            x: 0,
            y: 0,
        };
        let point = ffi::GhosttyPoint {
            tag: ffi::GHOSTTY_POINT_TAG_VIEWPORT,
            value: ffi::GhosttyPointValue {
                coordinate: ffi::GhosttyPointCoordinate {
                    x: 0,
                    y: u32::from(y),
                },
            },
        };
        let mut view = ffi::GhosttyCellsView {
            ptr: ptr::null(),
            len: 0,
        };
        VtError::check(unsafe {
            ffi::ghostty_terminal_grid_ref(self.term.raw, point, &raw mut at)
        })?;
        VtError::check(unsafe { ffi::ghostty_grid_ref_row_cells(&raw const at, &raw mut view) })?;
        Ok(RowCells {
            screen: self,
            // The terminal keeps them as they are while `self` borrows it.
            cells: unsafe { core::slice::from_raw_parts(view.ptr, view.len) },
            at,
            last: None,
            last_style: None,
        })
    }

    /// Hashes what row `y` shows, together with `seed`. Reads far less than [`Self::row`] does.
    pub fn row_hash(&self, y: u16, seed: u64) -> Result<u64, VtError> {
        let mut row = self.row(y)?;
        let mut hash = mix(self.colors_hash, seed);
        let mut last = None;
        let mut last_style = None;
        for (x, &raw) in row.cells.iter().enumerate() {
            hash = mix(hash, raw);
            if last.replace(raw) == Some(raw) {
                continue;
            }
            // A style's number may come to mean another style.
            let style_id = cell_get(raw, ffi::GHOSTTY_CELL_DATA_STYLE_ID, 0u16);
            if last_style.replace(style_id) != Some(style_id) {
                row.at.x = x as u16;
                let style = row.style(style_id);
                for color in [style.fg_color, style.bg_color] {
                    let [a, b, c] = color.value;
                    hash = mix(hash, u32::from_be_bytes([color.tag, a, b, c]).into());
                }
                hash = mix(hash, style.flags.into());
            }
        }
        Ok(hash)
    }
}

/// Adds `word` to `hash`. Folding the high bits down lets it change every bit of the next product.
fn mix(hash: u64, word: u64) -> u64 {
    let hash = (hash ^ word).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    hash ^ hash >> 32
}

pub struct RowCells<'a> {
    screen: &'a Screen<'a>,
    cells: &'a [ffi::GhosttyCell],
    /// The next cell. A row is in one page, so its cells only differ in `x`.
    at: ffi::GhosttyGridRef,
    /// The previous cell and its style: most cells look like the one before them.
    last: Option<(ffi::GhosttyCell, CellInfo)>,
    last_style: Option<(u16, ffi::GhosttyStyle)>,
}

impl RowCells<'_> {
    pub fn next_cell(&mut self) -> Option<CellInfo> {
        let raw = *self.cells.get(self.at.x as usize)?;
        let info = match self.last {
            Some((last, info)) if last == raw => info,
            _ => self.read_cell(raw),
        };
        self.last = Some((raw, info));
        self.at.x += 1;
        Some(info)
    }

    /// The style of the next cell, which is number `style_id`.
    fn style(&mut self, style_id: u16) -> ffi::GhosttyStyle {
        match self.last_style {
            Some((id, style)) if id == style_id => style,
            _ => {
                let mut style = ffi::GhosttyStyle::DEFAULT;
                let _ = unsafe { ffi::ghostty_grid_ref_style(&raw const self.at, &raw mut style) };
                self.last_style = Some((style_id, style));
                style
            }
        }
    }

    fn read_cell(&mut self, raw: ffi::GhosttyCell) -> CellInfo {
        let style = self.style(cell_get(raw, ffi::GHOSTTY_CELL_DATA_STYLE_ID, 0u16));

        let palette = &self.screen.palette;
        let resolve = |color: ffi::GhosttyStyleColor, default: Rgb| match color.tag {
            ffi::GHOSTTY_STYLE_COLOR_PALETTE => palette[color.value[0] as usize].into(),
            ffi::GHOSTTY_STYLE_COLOR_RGB => {
                let [r, g, b] = color.value;
                Rgb { r, g, b }
            }
            _ => default,
        };
        let fg = resolve(style.fg_color, self.screen.default_fg);
        // An erased cell holds its background color in place of text.
        let bg = match cell_get(raw, ffi::GHOSTTY_CELL_DATA_CONTENT_TAG, 0) {
            ffi::GHOSTTY_CELL_CONTENT_BG_COLOR_PALETTE => {
                let index = cell_get(raw, ffi::GHOSTTY_CELL_DATA_COLOR_PALETTE, 0u8);
                palette[index as usize].into()
            }
            ffi::GHOSTTY_CELL_CONTENT_BG_COLOR_RGB => {
                let none = ffi::GhosttyColorRgb::default();
                cell_get(raw, ffi::GHOSTTY_CELL_DATA_COLOR_RGB, none).into()
            }
            _ => resolve(style.bg_color, self.screen.default_bg),
        };
        let ch = match cell_get(raw, ffi::GHOSTTY_CELL_DATA_CODEPOINT, 0u32) {
            0 => ' ',
            code => char::from_u32(code).unwrap_or(' '),
        };

        let narrow = ffi::GHOSTTY_CELL_WIDE_NARROW;
        let width = match cell_get(raw, ffi::GHOSTTY_CELL_DATA_WIDE, narrow) {
            ffi::GHOSTTY_CELL_WIDE_WIDE => 2,
            ffi::GHOSTTY_CELL_WIDE_SPACER_TAIL => 0,
            _ => 1,
        };

        let inverse = (style.flags & ffi::GHOSTTY_STYLE_FLAG_INVERSE) != 0;
        let (fg, bg) = if inverse { (bg, fg) } else { (fg, bg) };
        CellInfo {
            ch,
            width,
            fg,
            bg,
            bold: (style.flags & ffi::GHOSTTY_STYLE_FLAG_BOLD) != 0,
            inverse,
            underline: (style.flags & ffi::GHOSTTY_STYLE_UNDERLINE_MASK) != 0,
            faint: (style.flags & ffi::GHOSTTY_STYLE_FLAG_FAINT) != 0,
            invisible: (style.flags & ffi::GHOSTTY_STYLE_FLAG_INVISIBLE) != 0,
        }
    }
}

/// How many cells a terminal gives the character: 2 for wide ones, and 0 for those that only change
/// the one before, and for control characters.
#[must_use]
pub fn char_width(ch: char) -> usize {
    ffi::ghostty_unicode_codepoint_width(ch.into()).into()
}

/// Measures the characters at the start of `text` that belong together. Returns their length in
/// bytes, which is only 0 at the end of `text`, and how many cells a terminal that joins them gives
/// them.
#[must_use]
pub fn grapheme_width(text: &str) -> (usize, usize) {
    const MAX: usize = 32;
    let mut code_points = [0; MAX];
    let mut len = 0;
    let mut chars = text.chars().take(MAX);
    // Most characters are alone, which the next one shows.
    let mut wanted = 2;
    loop {
        while len < wanted
            && let Some(ch) = chars.next()
        {
            code_points[len] = ch.into();
            len += 1;
        }
        let mut width = 0;
        let used = unsafe {
            ffi::ghostty_unicode_grapheme_width(code_points.as_ptr(), len, &raw mut width)
        };
        if used < wanted || wanted == MAX {
            let bytes = text.chars().take(used).map(char::len_utf8).sum();
            return (bytes, width.into());
        }
        wanted *= 2;
    }
}

/// Reads one field of a cell, whose type `T` must be. Returns `value` if the cell has none.
fn cell_get<T>(cell: ffi::GhosttyCell, data: ffi::GhosttyCellData, mut value: T) -> T {
    let _ = unsafe { ffi::ghostty_cell_get(cell, data, (&raw mut value).cast()) };
    value
}

/// The name of a test and the function to run, which panics if the test fails.
#[cfg(feature = "selftest")]
pub type Test<F = fn()> = (&'static str, F);

/// Names test functions for a list of [`Test`]s.
#[cfg(feature = "selftest")]
#[macro_export]
macro_rules! test_list {
    ($($name:ident),* $(,)?) => {
        [$((concat!(module_path!(), "::", stringify!($name)), $name)),*]
    };
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;

    pub const TESTS: &[Test] = &crate::test_list![
        terminal_write_and_render,
        terminal_bell_triggers_on_bel_and_ignores_osc_terminator,
        viewport_only_snapshot_keeps_no_scrollback_for_live_output,
        cut_snapshots_are_rejected,
        screen_resolves_colors_and_cursor,
        cells_know_their_width,
        row_hash_changes_with_what_the_row_shows,
        repeats_and_many_styles_show,
    ];

    fn terminal_write_and_render() {
        reset_peak_memory();
        let mut term = Terminal::new(53, 25).expect("create terminal");
        term.vt_write(b"Hello \x1b[1;32mPicoCalc\x1b[0m!");
        assert!(term.take_changed());
        assert!(!term.take_changed());
        assert_eq!(term.screen().dims(), (53, 25));
        assert!(row_text(&term, 0).starts_with("Hello PicoCalc!"));
        let (live, peak) = memory_stats();
        assert!(live > 0 && peak >= live);
        drop(term);
        assert_eq!(memory_stats().0, 0, "Terminal drop must free all bytes");

        // Verify repeated open/close cycles never accumulate leaked libghostty-vt memory.
        for _ in 0..5 {
            let mut t = Terminal::new(80, 39).expect("create terminal");
            t.vt_write(b"Cycle test \x1b[38;2;120;200;255mcolor\x1b[0m\r\n");
            drop(t);
            assert_eq!(memory_stats().0, 0, "cycle leaked libghostty-vt memory");
        }
    }

    fn terminal_bell_triggers_on_bel_and_ignores_osc_terminator() {
        let mut term = Terminal::new(80, 24).expect("create terminal");
        term.enable_bell();
        assert!(!term.take_bell());

        // OSC window title terminated by BEL (0x07) must NOT trigger an audible bell.
        term.vt_write(b"\x1b]0;pico-term title\x07hello");
        assert!(!term.take_bell(), "OSC terminator should not ring bell");

        // Standalone BEL (0x07) MUST trigger the bell and clear once consumed.
        term.vt_write(b"ping\x07");
        assert!(term.take_bell(), "standalone BEL should ring bell");
        assert!(!term.take_bell(), "bell flag should reset after take_bell");
    }

    fn scrollback_rows(term: &Terminal) -> usize {
        term.get(ffi::GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS, usize::MAX)
    }

    fn row_text(term: &Terminal, y: u16) -> alloc::string::String {
        let screen = term.screen();
        let mut cells = screen.row(y).expect("read row");
        core::iter::from_fn(|| cells.next_cell()).map(|cell| cell.ch).collect()
    }

    fn viewport_only_snapshot_keeps_no_scrollback_for_live_output() {
        // Like Rex server: the source terminal advertises a huge scrollback limit.
        let mut server = Terminal::new(80, 39).expect("create terminal");
        server.set_scrollback_limit(64 * 1024 * 1024).expect("set limit");
        server.vt_write(b"server prompt\r\n");

        let snapshot = server.encode_snapshot(64 * 1024).expect("encode snapshot");
        let (mut term, _) = Terminal::from_snapshot(&snapshot, Some(0)).expect("restore viewport");
        for i in 0..5000 {
            term.vt_write(alloc::format!("live output {i}\r\n").as_bytes());
        }
        assert_eq!(scrollback_rows(&term), 0, "live output must not accumulate history");

        // The visible screen still tracks the newest output.
        let line = row_text(&term, 37);
        assert!(line.starts_with("live output 4999"), "got: {line:?}");
    }

    /// The test runner checks that nothing stays allocated.
    fn cut_snapshots_are_rejected() {
        let mut server = Terminal::new(20, 4).expect("create terminal");
        server.vt_write(b"primary\x1b[?1049halternate");
        let snapshot = server.encode_snapshot(64 * 1024).expect("encode snapshot");
        let restore = |mut rest: &[u8]| {
            Terminal::from_snapshot_reader(|dst| {
                let n = dst.len().min(rest.len()).min(100);
                dst[..n].copy_from_slice(&rest[..n]);
                rest = &rest[n..];
                Some(n)
            })
        };
        let term = restore(&snapshot).expect("restore viewport");
        assert!(row_text(&term, 0).contains("alternate"));
        // FINISH and the empty history come after what the viewport needs.
        let mut rejected = 0;
        for len in (0..snapshot.len()).step_by(7) {
            match restore(&snapshot[..len]) {
                Ok(_) => assert!(snapshot.len() - len < 200, "restored from {len} bytes"),
                Err(_) => rejected += 1,
            }
        }
        assert!(rejected > 20);
        assert!(Terminal::from_snapshot_reader(|_| None).is_err());
    }

    fn row_hash_changes_with_what_the_row_shows() {
        let mut term = Terminal::new(20, 4).expect("create terminal");
        let hash = |term: &Terminal| term.screen().row_hash(0, 0).expect("hash row");
        let mut seen = alloc::vec![hash(&term)];
        for text in [
            "\x1b[HA",
            "\x1b[HB",
            "\x1b[H\x1b[31mB",
            // Each of these styles is the only one, so they may have the same number.
            "\x1b[H\x1b[32mB",
            "\x1b[H\x1b[38;2;1;2;3mB",
            "\x1b[H\x1b[38;2;1;2;4mB",
            "\x1b[H\x1b[38;2;1;2;4;1mB",
            "\x1b[H\x1b[0mAB",
            "\x1b[HBA",
            "\x1b[H中",
            // Default colors, which only count once both are set, then a palette entry.
            "\x1b]10;#101112\x07\x1b]11;#202122\x07",
            "\x1b]11;#202123\x07",
            "\x1b]4;1;#a0a1a2\x07",
        ] {
            term.vt_write(text.as_bytes());
            let new = hash(&term);
            assert!(!seen.contains(&new), "after {text:?}");
            seen.push(new);
        }
        assert_ne!(term.screen().row_hash(0, 1), term.screen().row_hash(0, 0));
        // Other rows, and writing the same again.
        term.vt_write("\x1b[2;1Hother\x1b[H中".as_bytes());
        assert_eq!(seen.last(), Some(&hash(&term)));
    }

    fn repeats_and_many_styles_show() {
        const COLS: u16 = 53;
        const ROWS: u16 = 40;
        let mut term = Terminal::new(COLS, ROWS).expect("create terminal");
        // More than one of the pieces in patches/libghostty-vt/0007-less-stack.patch.
        term.vt_write(b"x\x1b[599b");
        let cursor = term.screen().cursor();
        assert_eq!((cursor.x, cursor.y), (600 % COLS, 600 / COLS));
        for y in 0..12 {
            let screen = term.screen();
            let mut row = screen.row(y).expect("read row");
            let count = core::iter::from_fn(|| row.next_cell()).filter(|cell| cell.ch == 'x').count();
            assert_eq!(count, if y == 11 { 600 % 53 } else { 53 }, "row {y}");
        }

        // Each cell has a style of its own.
        let color = |x: u16, y: u16| Rgb { r: x as u8, g: y as u8, b: 7 };
        for y in 0..ROWS {
            for x in 0..COLS {
                let (row, col) = (y + 1, x + 1);
                term.vt_write(alloc::format!("\x1b[{row};{col}H\x1b[38;2;{x};{y};7m#").as_bytes());
            }
        }
        let screen = term.screen();
        for y in 0..ROWS {
            let mut row = screen.row(y).expect("read row");
            for x in 0..COLS {
                let cell = row.next_cell().expect("read cell");
                assert_eq!((cell.ch, cell.fg), ('#', color(x, y)), "{x}, {y}");
            }
        }
    }

    fn cells_know_their_width() {
        let mut term = Terminal::new(20, 4).expect("create terminal");
        term.vt_write("a中⏱⚪①e\u{301}😀".as_bytes());
        let screen = term.screen();
        let mut row = screen.row(0).expect("read row");
        let cells = core::iter::from_fn(|| row.next_cell()).map(|cell| (cell.ch, cell.width));
        let expected =
            [('a', 1), ('中', 2), (' ', 0), ('⏱', 1), ('⚪', 2), (' ', 0), ('①', 1), ('e', 1), ('😀', 2), (' ', 0), (' ', 1)];
        assert_eq!(cells.take(expected.len()).collect::<Vec<_>>(), expected);
        // Joined characters, measured as the terminal does it.
        for text in ["❤\u{FE0F}", "👨\u{200D}👩\u{200D}👧", "👍\u{1F3FD}", "1\u{FE0F}\u{20E3}", "🇨🇳", "e\u{301}", "❤", "中"] {
            let mut term = Terminal::new(20, 4).expect("create terminal");
            term.vt_write(b"\x1b[?2027h");
            assert!(term.joins_characters());
            term.vt_write(alloc::format!("{text}x").as_bytes());
            let line = alloc::format!("{text}x");
            let (bytes, width) = grapheme_width(&line);
            assert_eq!(bytes, text.len(), "{text}");
            let screen = term.screen();
            let mut row = screen.row(0).expect("read row");
            let x = core::iter::from_fn(|| row.next_cell()).position(|cell| cell.ch == 'x');
            assert_eq!(x, Some(width), "{text}");
        }
        assert_eq!(grapheme_width(""), (0, 0));
        assert_eq!(grapheme_width(&"e\u{301}".repeat(40)), (3, 1));

        assert_eq!(['a', '中', '⏱', '⚪', '\u{301}', '\u{FE0F}'].map(char_width), [1, 2, 1, 2, 0, 0]);
    }

    fn screen_resolves_colors_and_cursor() {
        let mut term = Terminal::new(20, 4).expect("create terminal");
        // Default colors, a changed palette entry, and a bar cursor.
        term.vt_write(b"\x1b]10;#101112\x07\x1b]11;#202122\x07\x1b]4;1;#a0a1a2\x07\x1b[5 q");
        term.vt_write("\x1b[31;48;2;1;2;3mA\x1b[7mB\x1b[0m中e\u{301}\x1b[41m\x1b[K".as_bytes());
        let rgb = |v: u8| Rgb { r: v, g: v + 1, b: v + 2 };
        let cells = |term: &Terminal| -> Vec<CellInfo> {
            let screen = term.screen();
            let mut row = screen.row(0).expect("read row");
            core::iter::from_fn(|| row.next_cell()).collect()
        };
        let row = cells(&term);
        assert_eq!(row.len(), 20);
        let look = |x: usize| (row[x].ch, row[x].fg, row[x].bg);
        assert_eq!(look(0), ('A', rgb(0xa0), rgb(1)));
        assert_eq!(look(1), ('B', rgb(1), rgb(0xa0)));
        assert_eq!(look(2), ('中', rgb(0x10), rgb(0x20)));
        assert_eq!(look(3), (' ', rgb(0x10), rgb(0x20)));
        assert_eq!(look(4), ('e', rgb(0x10), rgb(0x20)));
        // Erased with a background color, which the cell holds instead of a style.
        assert_eq!(look(19), (' ', rgb(0x10), rgb(0xa0)));

        let cursor = term.screen().cursor();
        assert!(cursor.visible);
        assert_eq!((cursor.x, cursor.y, cursor.shape), (5, 0, CursorShape::Bar));
        assert_eq!(cursor.color, None);
        term.vt_write(b"\x1b[4 q\x1b]12;#303132\x07\x1b[?25l\x1b[?5h");
        let cursor = term.screen().cursor();
        assert!(!cursor.visible);
        assert_eq!((cursor.shape, cursor.color), (CursorShape::Underline, Some(rgb(0x30))));
        // DECSCNM swapped the default colors.
        assert_eq!((cells(&term)[4].fg, cells(&term)[4].bg), (rgb(0x20), rgb(0x10)));
    }
}
