//! Safe `#![no_std]` Rust wrapper around `libghostty-vt` 1.1.0.

#![no_std]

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
    pub const fn to_rgb565(self) -> u16 {
        let r = ((self.r as u16) & 0xF8) << 8;
        let g = ((self.g as u16) & 0xFC) << 3;
        let b = (self.b as u16) >> 3;
        r | g | b
    }

    #[inline]
    pub const fn to_argb8888(self) -> u32 {
        0xFF00_0000 | ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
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
pub enum DirtyState {
    Clean,
    Partial,
    Full,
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

#[derive(Debug, Clone, Copy)]
pub struct CellInfo {
    pub ch: char,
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
}

impl Terminal {
    pub fn new(cols: u16, rows: u16) -> Result<Self, VtError> {
        let mut raw: ffi::GhosttyTerminal = ptr::null_mut();
        VtError::check(unsafe {
            ffi::ghostty_terminal_new(&allocator::RUST_ALLOCATOR, &mut raw, cols, rows)
        })?;
        Ok(Self {
            raw,
            bell_pending: Box::new(AtomicBool::new(false)),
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
                &allocator::RUST_ALLOCATOR,
                &mut decoder,
                bytes.as_ptr(),
                bytes.len(),
            )
        })?;

        let _guard = DecoderGuard(decoder);

        // Disable Kitty image storage on embedded targets.
        let zero_u64: u64 = 0;
        let _ = unsafe {
            ffi::ghostty_snapshot_decoder_set(
                decoder,
                ffi::GHOSTTY_SNAPSHOT_DECODER_OPT_KITTY_IMAGE_STORAGE_LIMIT,
                (&zero_u64 as *const u64).cast(),
            )
        };

        let mut term_raw: ffi::GhosttyTerminal = ptr::null_mut();
        VtError::check(unsafe { ffi::ghostty_snapshot_decoder_ready(decoder, &mut term_raw) })?;
        let mut terminal = Self {
            raw: term_raw,
            bell_pending: Box::new(AtomicBool::new(false)),
        };

        // The snapshot also restores the server's scrollback limit (~64 MiB). Left in place,
        // live output adds a ~32 KiB page every ~40 rows until the RP2350 heap is exhausted.
        if max_history_pages == Some(0) {
            terminal.set_scrollback_limit(0)?;
        }

        let mut pages_decoded = 0usize;
        loop {
            if let Some(limit) = max_history_pages {
                if pages_decoded >= limit {
                    break;
                }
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
                (&mut consumed as *mut usize).cast(),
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
                (&max_bytes as *const usize).cast(),
            )
        })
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
            ffi::ghostty_snapshot_encode_buf(self.raw, buf.as_mut_ptr(), buf.len(), &mut len)
        })?;
        buf.truncate(len);
        Ok(buf)
    }

    /// Registers the `libghostty-vt` BEL (`0x07`) callback so live terminal bells
    /// (excluding OSC terminators like `\x1b]0;title\x07`) can be polled via [`Self::take_bell`].
    pub fn enable_bell(&mut self) {
        self.bell_pending.store(false, Ordering::Relaxed);
        let userdata: *const AtomicBool = &*self.bell_pending;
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
    pub fn take_bell(&self) -> bool {
        self.bell_pending.swap(false, Ordering::Relaxed)
    }

    pub fn vt_write(&mut self, data: &[u8]) {
        if !data.is_empty() {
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
        VtError::check(unsafe {
            ffi::ghostty_terminal_resize(self.raw, cols, rows, cell_width_px, cell_height_px)
        })
    }

    pub fn scroll_delta(&mut self, delta: isize) -> Result<(), VtError> {
        let behavior = ffi::GhosttyTerminalScrollViewport {
            tag: ffi::GHOSTTY_TERMINAL_SCROLL_VIEWPORT_DELTA,
            value: ffi::GhosttyTerminalScrollViewportValue { delta },
        };
        VtError::check(unsafe { ffi::ghostty_terminal_scroll_viewport(self.raw, behavior) })
    }

    pub fn scroll_bottom(&mut self) -> Result<(), VtError> {
        let behavior = ffi::GhosttyTerminalScrollViewport {
            tag: ffi::GHOSTTY_TERMINAL_SCROLL_VIEWPORT_BOTTOM,
            value: ffi::GhosttyTerminalScrollViewportValue { delta: 0 },
        };
        VtError::check(unsafe { ffi::ghostty_terminal_scroll_viewport(self.raw, behavior) })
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

/// Reusable render state + row/cell iterators to avoid per-frame allocations.
pub struct RenderState {
    state: ffi::GhosttyRenderState,
    row_iter: ffi::GhosttyRenderStateRowIterator,
    row_cells: ffi::GhosttyRenderStateRowCells,
}

impl RenderState {
    pub fn new() -> Result<Self, VtError> {
        let mut state: ffi::GhosttyRenderState = ptr::null_mut();
        VtError::check(unsafe {
            ffi::ghostty_render_state_new(&allocator::RUST_ALLOCATOR, &mut state)
        })?;

        let mut row_iter: ffi::GhosttyRenderStateRowIterator = ptr::null_mut();
        if let Err(e) = VtError::check(unsafe {
            ffi::ghostty_render_state_row_iterator_new(&allocator::RUST_ALLOCATOR, &mut row_iter)
        }) {
            unsafe { ffi::ghostty_render_state_free(state) };
            return Err(e);
        }

        let mut row_cells: ffi::GhosttyRenderStateRowCells = ptr::null_mut();
        if let Err(e) = VtError::check(unsafe {
            ffi::ghostty_render_state_row_cells_new(&allocator::RUST_ALLOCATOR, &mut row_cells)
        }) {
            unsafe {
                ffi::ghostty_render_state_row_iterator_free(row_iter);
                ffi::ghostty_render_state_free(state);
            }
            return Err(e);
        }

        Ok(Self {
            state,
            row_iter,
            row_cells,
        })
    }

    pub fn update(&mut self, terminal: &Terminal) -> Result<DirtyState, VtError> {
        VtError::check(unsafe { ffi::ghostty_render_state_update(self.state, terminal.raw) })?;
        let mut dirty: ffi::GhosttyRenderStateDirty = ffi::GHOSTTY_RENDER_STATE_DIRTY_FALSE;
        VtError::check(unsafe {
            ffi::ghostty_render_state_get(
                self.state,
                ffi::GHOSTTY_RENDER_STATE_DATA_DIRTY,
                (&mut dirty as *mut ffi::GhosttyRenderStateDirty).cast(),
            )
        })?;
        Ok(match dirty {
            ffi::GHOSTTY_RENDER_STATE_DIRTY_FALSE => DirtyState::Clean,
            ffi::GHOSTTY_RENDER_STATE_DIRTY_PARTIAL => DirtyState::Partial,
            _ => DirtyState::Full,
        })
    }

    pub fn clean(&mut self) -> Result<(), VtError> {
        VtError::check(unsafe { ffi::ghostty_render_state_clean(self.state) })
    }

    pub fn dims(&self) -> (u16, u16) {
        let mut cols: u16 = 0;
        let mut rows: u16 = 0;
        unsafe {
            let _ = ffi::ghostty_render_state_get(
                self.state,
                ffi::GHOSTTY_RENDER_STATE_DATA_COLS,
                (&mut cols as *mut u16).cast(),
            );
            let _ = ffi::ghostty_render_state_get(
                self.state,
                ffi::GHOSTTY_RENDER_STATE_DATA_ROWS,
                (&mut rows as *mut u16).cast(),
            );
        }
        (cols, rows)
    }

    pub fn default_colors(&self) -> (Rgb, Rgb) {
        let mut fg = ffi::GhosttyColorRgb::default();
        let mut bg = ffi::GhosttyColorRgb::default();
        let fg_ok = unsafe {
            ffi::ghostty_render_state_get(
                self.state,
                ffi::GHOSTTY_RENDER_STATE_DATA_COLOR_FOREGROUND,
                (&mut fg as *mut ffi::GhosttyColorRgb).cast(),
            ) == ffi::GHOSTTY_SUCCESS
        };
        let bg_ok = unsafe {
            ffi::ghostty_render_state_get(
                self.state,
                ffi::GHOSTTY_RENDER_STATE_DATA_COLOR_BACKGROUND,
                (&mut bg as *mut ffi::GhosttyColorRgb).cast(),
            ) == ffi::GHOSTTY_SUCCESS
        };
        (
            if fg_ok { fg.into() } else { Rgb::WHITE },
            if bg_ok { bg.into() } else { Rgb::BLACK },
        )
    }

    pub fn cursor(&self) -> CursorInfo {
        let mut visible = false;
        let mut has_vp = false;
        let mut x: u16 = 0;
        let mut y: u16 = 0;
        let mut style: ffi::GhosttyCursorStyle = ffi::GHOSTTY_CURSOR_STYLE_BLOCK;
        let mut color = ffi::GhosttyColorRgb::default();

        unsafe {
            let _ = ffi::ghostty_render_state_get(
                self.state,
                ffi::GHOSTTY_RENDER_STATE_DATA_CURSOR_VISIBLE,
                (&mut visible as *mut bool).cast(),
            );
            let _ = ffi::ghostty_render_state_get(
                self.state,
                ffi::GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_HAS_VALUE,
                (&mut has_vp as *mut bool).cast(),
            );
            if has_vp {
                let _ = ffi::ghostty_render_state_get(
                    self.state,
                    ffi::GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_X,
                    (&mut x as *mut u16).cast(),
                );
                let _ = ffi::ghostty_render_state_get(
                    self.state,
                    ffi::GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_Y,
                    (&mut y as *mut u16).cast(),
                );
            }
            let _ = ffi::ghostty_render_state_get(
                self.state,
                ffi::GHOSTTY_RENDER_STATE_DATA_CURSOR_VISUAL_STYLE,
                (&mut style as *mut ffi::GhosttyCursorStyle).cast(),
            );
        }
        let has_color = unsafe {
            ffi::ghostty_render_state_get(
                self.state,
                ffi::GHOSTTY_RENDER_STATE_DATA_COLOR_CURSOR,
                (&mut color as *mut ffi::GhosttyColorRgb).cast(),
            ) == ffi::GHOSTTY_SUCCESS
        };

        CursorInfo {
            visible: visible && has_vp,
            x,
            y,
            shape: match style {
                ffi::GHOSTTY_CURSOR_STYLE_BAR => CursorShape::Bar,
                ffi::GHOSTTY_CURSOR_STYLE_UNDERLINE => CursorShape::Underline,
                ffi::GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW => CursorShape::HollowBlock,
                _ => CursorShape::Block,
            },
            color: if has_color { Some(color.into()) } else { None },
        }
    }

    /// Visits every row (or only dirty rows if `dirty_only` is true), invoking
    /// `on_row(y, &mut row_cells_walker)` for each row.
    pub fn visit_rows<F>(&mut self, dirty_only: bool, mut on_row: F) -> Result<(), VtError>
    where
        F: FnMut(u16, &mut RowCells<'_>),
    {
        let (default_fg, default_bg) = self.default_colors();

        VtError::check(unsafe {
            ffi::ghostty_render_state_get(
                self.state,
                ffi::GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR,
                (&mut self.row_iter as *mut ffi::GhosttyRenderStateRowIterator).cast(),
            )
        })?;

        let mut row_idx: u16 = 0;
        loop {
            let y = if dirty_only {
                let mut out_y: u16 = 0;
                if !unsafe {
                    ffi::ghostty_render_state_row_iterator_next_dirty(self.row_iter, &mut out_y)
                } {
                    break;
                }
                out_y
            } else {
                if !unsafe { ffi::ghostty_render_state_row_iterator_next(self.row_iter) } {
                    break;
                }
                let y = row_idx;
                row_idx += 1;
                y
            };

            VtError::check(unsafe {
                ffi::ghostty_render_state_row_get(
                    self.row_iter,
                    ffi::GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
                    (&mut self.row_cells as *mut ffi::GhosttyRenderStateRowCells).cast(),
                )
            })?;

            let mut walker = RowCells {
                cells: self.row_cells,
                default_fg,
                default_bg,
                _marker: core::marker::PhantomData,
            };
            on_row(y, &mut walker);
        }

        Ok(())
    }
}

impl Drop for RenderState {
    fn drop(&mut self) {
        unsafe {
            ffi::ghostty_render_state_row_cells_free(self.row_cells);
            ffi::ghostty_render_state_row_iterator_free(self.row_iter);
            ffi::ghostty_render_state_free(self.state);
        }
    }
}

pub struct RowCells<'a> {
    cells: ffi::GhosttyRenderStateRowCells,
    default_fg: Rgb,
    default_bg: Rgb,
    _marker: core::marker::PhantomData<&'a ()>,
}

impl RowCells<'_> {
    pub fn next_cell(&mut self) -> Option<CellInfo> {
        if !unsafe { ffi::ghostty_render_state_row_cells_next(self.cells) } {
            return None;
        }

        let mut codepoints = [0u32; 4];
        let mut cp_buf = ffi::GhosttyCodepointBuffer {
            ptr: codepoints.as_mut_ptr(),
            cap: codepoints.len(),
            len: 0,
        };
        let _ = unsafe {
            ffi::ghostty_render_state_row_cells_get(
                self.cells,
                ffi::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_BUF,
                (&mut cp_buf as *mut ffi::GhosttyCodepointBuffer).cast(),
            )
        };
        let ch = if cp_buf.len > 0 {
            char::from_u32(codepoints[0]).unwrap_or(' ')
        } else {
            ' '
        };

        let mut fg_raw = ffi::GhosttyColorRgb::default();
        let fg = if unsafe {
            ffi::ghostty_render_state_row_cells_get(
                self.cells,
                ffi::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR,
                (&mut fg_raw as *mut ffi::GhosttyColorRgb).cast(),
            ) == ffi::GHOSTTY_SUCCESS
        } {
            fg_raw.into()
        } else {
            self.default_fg
        };

        let mut bg_raw = ffi::GhosttyColorRgb::default();
        let bg = if unsafe {
            ffi::ghostty_render_state_row_cells_get(
                self.cells,
                ffi::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR,
                (&mut bg_raw as *mut ffi::GhosttyColorRgb).cast(),
            ) == ffi::GHOSTTY_SUCCESS
        } {
            bg_raw.into()
        } else {
            self.default_bg
        };

        let mut style = ffi::GhosttyStyle {
            fg_color: ffi::GhosttyStyleColor {
                tag: 0,
                value: [0; 3],
            },
            bg_color: ffi::GhosttyStyleColor {
                tag: 0,
                value: [0; 3],
            },
            underline_color: ffi::GhosttyStyleColor {
                tag: 0,
                value: [0; 3],
            },
            flags: 0,
            reserved: 0,
        };
        let _ = unsafe {
            ffi::ghostty_render_state_row_cells_get(
                self.cells,
                ffi::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE,
                (&mut style as *mut ffi::GhosttyStyle).cast(),
            )
        };

        let inverse = (style.flags & ffi::GHOSTTY_STYLE_FLAG_INVERSE) != 0;
        let (fg, bg) = if inverse { (bg, fg) } else { (fg, bg) };

        Some(CellInfo {
            ch,
            fg,
            bg,
            bold: (style.flags & ffi::GHOSTTY_STYLE_FLAG_BOLD) != 0,
            inverse,
            underline: (style.flags & ffi::GHOSTTY_STYLE_UNDERLINE_MASK) != 0,
            faint: (style.flags & ffi::GHOSTTY_STYLE_FLAG_FAINT) != 0,
            invisible: (style.flags & ffi::GHOSTTY_STYLE_FLAG_INVISIBLE) != 0,
        })
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use std::sync::{Mutex, MutexGuard, PoisonError};

    /// `memory_stats()` is process-global, so tests that allocate terminals must not overlap.
    fn serial() -> MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[test]
    fn terminal_write_and_render() {
        let _serial = serial();
        reset_peak_memory();
        let mut term = Terminal::new(53, 25).expect("create terminal");
        term.vt_write(b"Hello \x1b[1;32mPicoCalc\x1b[0m!");
        let mut rs = RenderState::new().expect("create render state");
        let dirty = rs.update(&term).expect("update render state");
        assert_ne!(dirty, DirtyState::Clean);
        assert_eq!(rs.dims(), (53, 25));

        let mut first_line = alloc::string::String::new();
        rs.visit_rows(false, |y, cells| {
            if y == 0 {
                while let Some(cell) = cells.next_cell() {
                    first_line.push(cell.ch);
                }
            }
        })
        .expect("visit rows");

        assert!(first_line.starts_with("Hello PicoCalc!"), "got: {first_line:?}");
        let (live, peak) = memory_stats();
        assert!(live > 0 && peak >= live);
        drop(rs);
        drop(term);
        assert_eq!(memory_stats().0, 0, "Terminal+RenderState drop must free all bytes");

        // Verify repeated open/close cycles never accumulate leaked libghostty-vt memory.
        for _ in 0..5 {
            let mut t = Terminal::new(80, 39).expect("create terminal");
            t.vt_write(b"Cycle test \x1b[38;2;120;200;255mcolor\x1b[0m\r\n");
            let mut r = RenderState::new().expect("create render state");
            let _ = r.update(&t).expect("update render state");
            drop(r);
            drop(t);
            assert_eq!(memory_stats().0, 0, "cycle leaked libghostty-vt memory");
        }
    }

    #[test]
    fn terminal_bell_triggers_on_bel_and_ignores_osc_terminator() {
        let _serial = serial();
        let mut term = Terminal::new(80, 24).expect("create terminal");
        term.enable_bell();
        assert!(!term.take_bell());

        // OSC window title terminated by BEL (0x07) must NOT trigger an audible bell.
        term.vt_write(b"\x1b]0;pico-rex title\x07hello");
        assert!(!term.take_bell(), "OSC terminator should not ring bell");

        // Standalone BEL (0x07) MUST trigger the bell and clear once consumed.
        term.vt_write(b"ping\x07");
        assert!(term.take_bell(), "standalone BEL should ring bell");
        assert!(!term.take_bell(), "bell flag should reset after take_bell");
    }

    unsafe extern "C" {
        fn ghostty_terminal_get(
            terminal: ffi::GhosttyTerminal,
            data: core::ffi::c_int,
            out: *mut c_void,
        ) -> ffi::GhosttyResult;
    }

    fn scrollback_rows(term: &Terminal) -> usize {
        const GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS: core::ffi::c_int = 15;
        let mut rows = 0usize;
        let res = unsafe {
            ghostty_terminal_get(
                term.raw,
                GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS,
                (&mut rows as *mut usize).cast(),
            )
        };
        assert_eq!(res, ffi::GHOSTTY_SUCCESS);
        rows
    }

    #[test]
    fn viewport_only_snapshot_keeps_no_scrollback_for_live_output() {
        let _serial = serial();
        // Like Rex server: the source terminal advertises a huge scrollback limit.
        let mut server = Terminal::new(80, 39).expect("create terminal");
        server.set_scrollback_limit(64 * 1024 * 1024).expect("set limit");
        server.vt_write(b"server prompt\r\n");

        let snapshot = server.encode_snapshot(4 * 1024 * 1024).expect("encode snapshot");
        let (mut term, _) = Terminal::from_snapshot(&snapshot, Some(0)).expect("restore viewport");
        for i in 0..5000 {
            term.vt_write(alloc::format!("live output {i}\r\n").as_bytes());
        }
        assert_eq!(scrollback_rows(&term), 0, "live output must not accumulate history");

        // The visible screen still tracks the newest output.
        let mut rs = RenderState::new().expect("create render state");
        rs.update(&term).expect("update render state");
        let mut line = alloc::string::String::new();
        rs.visit_rows(false, |y, cells| {
            if y == 37 {
                while let Some(cell) = cells.next_cell() {
                    line.push(cell.ch);
                }
            }
        })
        .expect("visit rows");
        assert!(line.starts_with("live output 4999"), "got: {line:?}");
    }
}
