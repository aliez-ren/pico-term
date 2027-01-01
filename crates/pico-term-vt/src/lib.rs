//! Safe `#![no_std]` Rust wrapper around `libghostty-vt` 1.1.0.

#![no_std]
// A test missing from its list of tests.
#![cfg_attr(feature = "selftest", deny(dead_code))]

#[cfg(feature = "selftest")]
extern crate alloc;

pub mod ffi;
pub mod marks;
pub mod memory;
pub mod num;
mod raw;
mod store;

use core::cell::RefCell;
use core::ops::Range;

pub use marks::{Marks, apart, join};
use num::to_u32;
#[cfg(feature = "selftest")]
use raw::cell_get;
use raw::{Cell, Row};
use store::{Context, History};
pub use store::{HistoryPage, PsramStore};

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
    /// # Errors
    /// If the library says that something went wrong.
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
    pub const WHITE: Self = Self { r: 230, g: 235, b: 245 };

    #[inline]
    #[must_use]
    pub const fn to_rgb565(self) -> u16 {
        let r = ((self.r as u16) & 0xF8) << 8;
        let g = ((self.g as u16) & 0xFC) << 3;
        let b = (self.b as u16) >> 3;
        r | g | b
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
        Self { r: c.r, g: c.g, b: c.b }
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

/// A terminal, whose screen is in the memory of [`memory`].
pub struct Terminal {
    raw: raw::Terminal,
    changed: bool,
    /// See [`Terminal::keep_history`].
    history: Option<memory::Object<History>>,
}

impl Terminal {
    /// # Errors
    /// If there is not enough memory, or the size is 0.
    pub fn new(cols: u16, rows: u16) -> Result<Self, VtError> {
        Ok(Self::from_raw(raw::Terminal::new(cols, rows)?))
    }

    fn from_raw(raw: raw::Terminal) -> Self {
        Self { raw, changed: true, history: None }
    }

    /// Restores a terminal from a `GHOSTSNP` binary snapshot, without its history. If the alternate
    /// screen is visible, the other one goes to PSRAM (see [`Terminal::vt_write_with`]).
    ///
    /// `read` fills the start of a buffer and returns that length: 0 at the end of the snapshot,
    /// `None` if reading failed.
    ///
    /// # Errors
    /// If the snapshot is damaged or cut, `read` failed, or there is not enough memory.
    pub fn from_snapshot_reader<P, F>(
        psram: &mut P,
        parked: Range<usize>,
        mut read: F,
    ) -> Result<Self, VtError>
    where
        P: PsramStore,
        F: FnMut(&mut P, &mut [u8]) -> Option<usize>,
    {
        let psram = &RefCell::new(psram);
        let mut context = Context::new(psram, parked, None);
        let store = context.as_page_store();
        let mut source = |buffer: &mut [u8]| read(*psram.borrow_mut(), buffer);
        // With a store, this leaves the scrollback out.
        let mut decoder = raw::Decoder::from_source(&mut source, &store)?;
        // Disable Kitty image storage on embedded targets.
        decoder.set(ffi::GHOSTTY_SNAPSHOT_DECODER_OPT_KITTY_IMAGE_STORAGE_LIMIT, &0);
        let mut term = Self::from_raw(decoder.ready()?);
        // Without any, each line that scrolls moves all rows of the screen instead of starting a new
        // one.
        term.set_scrollback_limit(1)?;
        Ok(term)
    }

    /// Limits how much scrollback the terminal keeps. Rex server allows ~64 MiB.
    ///
    /// # Errors
    /// If the library refuses it.
    pub fn set_scrollback_limit(&mut self, max_bytes: usize) -> Result<(), VtError> {
        self.raw.set(ffi::GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, &max_bytes)
    }

    /// Sets the colors that programs get unless they choose others. `palette` has the first ones.
    ///
    /// # Errors
    /// If the library refuses one.
    pub fn set_default_colors(
        &mut self,
        foreground: Rgb,
        background: Rgb,
        cursor: Rgb,
        palette: &[Rgb],
    ) -> Result<(), VtError> {
        self.changed = true;
        let mut all = [ffi::GhosttyColorRgb::default(); 256];
        self.raw.get_into(ffi::GHOSTTY_TERMINAL_DATA_COLOR_PALETTE, &mut all);
        for (to, from) in all.iter_mut().zip(palette) {
            *to = (*from).into();
        }
        for (option, color) in [
            (ffi::GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND, foreground),
            (ffi::GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND, background),
            (ffi::GHOSTTY_TERMINAL_OPT_COLOR_CURSOR, cursor),
        ] {
            self.raw.set(option, &color.into())?;
        }
        self.raw.set(ffi::GHOSTTY_TERMINAL_OPT_COLOR_PALETTE, &all)
    }

    /// Whether a full-screen program shows its alternate screen.
    #[must_use]
    pub fn on_alternate_screen(&self) -> bool {
        self.raw.get(ffi::GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN, 0) != 0
    }

    /// Encodes this terminal like Rex server does for `/api/data`. Fails with
    /// [`VtError::OutOfSpace`] if the snapshot takes more than `max_bytes`.
    ///
    /// # Errors
    /// If it takes more than `max_bytes`, or there is not enough memory.
    #[cfg(feature = "selftest")]
    pub fn encode_snapshot(&self, max_bytes: usize) -> Result<alloc::vec::Vec<u8>, VtError> {
        let mut buf = alloc::vec::Vec::new();
        buf.try_reserve_exact(max_bytes).map_err(|_| VtError::OutOfMemory)?;
        buf.resize(max_bytes, 0);
        let len = self.raw.encode(&mut buf)?;
        buf.truncate(len);
        Ok(buf)
    }

    /// Registers the `libghostty-vt` BEL (`0x07`) callback so live terminal bells
    /// (excluding OSC terminators like `\x1b]0;title\x07`) can be polled via [`Self::take_bell`].
    pub fn enable_bell(&mut self) {
        self.raw.take_bell();
        self.raw.enable_bell();
    }

    /// Returns `true` if one or more BEL (`0x07`) events fired since the last check,
    /// resetting the latched flag.
    #[inline]
    #[must_use]
    pub fn take_bell(&self) -> bool {
        self.raw.take_bell()
    }

    /// For a terminal whose program does not switch between the screens, and that has no history.
    /// See [`Self::vt_write_with`].
    pub fn vt_write(&mut self, data: &[u8]) {
        if !data.is_empty() {
            self.changed = true;
            self.raw.write(data);
        }
    }

    /// Writes output to the terminal. `parked` is the part of the PSRAM that has the screen that is
    /// not visible: there is not enough SRAM for both. It has to be the same every time.
    pub fn vt_write_with<P: PsramStore>(
        &mut self,
        psram: &mut P,
        parked: Range<usize>,
        data: &[u8],
    ) {
        if !data.is_empty() {
            self.changed = true;
            self.with_store(psram, parked, |raw| raw.write(data));
        }
    }

    fn with_store<P: PsramStore, R>(
        &mut self,
        psram: &mut P,
        parked: Range<usize>,
        work: impl FnOnce(&mut raw::Terminal) -> R,
    ) -> R {
        let psram = RefCell::new(psram);
        let mut context = Context::new(&psram, parked, self.history.as_deref_mut());
        self.raw.with_store(&context.as_page_store(), work)
    }

    /// Keeps what scrolls out of the primary screen in this part of the PSRAM, as much as fits.
    ///
    /// # Errors
    /// If there is not enough memory.
    pub fn keep_history(&mut self, area: Range<usize>) -> Result<(), VtError> {
        self.history = Some(memory::Object::new(History::new(area))?);
        // As few pages as the terminal can work with.
        self.set_scrollback_limit(1)
    }

    /// The numbers of the lines of the history and, at the end, of the primary screen, which must
    /// be visible. A line keeps its number until the program clears the history.
    #[must_use]
    pub fn lines(&self) -> Range<u32> {
        let stored = self.history.as_ref().map_or(0..0, |history| history.rows());
        let rows = self.raw.get(ffi::GHOSTTY_TERMINAL_DATA_TOTAL_ROWS, 0usize);
        stored.start..stored.end + to_u32(rows)
    }

    /// Reads the part of the history with this line. Returns `None` for a line that is still in
    /// SRAM, so that [`Screen::line`] has it.
    ///
    /// # Errors
    /// If the page cannot be read, or there is not enough memory.
    pub fn load_history<P: PsramStore>(
        &self,
        psram: &mut P,
        line: u32,
    ) -> Result<Option<HistoryPage>, VtError> {
        match &self.history {
            Some(history) if line < history.rows().end => history.load(psram, line).map(Some),
            _ => Ok(None),
        }
    }

    /// What [`Self::take_changed`] will say.
    #[must_use]
    pub const fn has_changed(&self) -> bool {
        self.changed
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
        if !self.raw.get_into(ffi::GHOSTTY_TERMINAL_DATA_COLOR_FOREGROUND, &mut fg)
            || !self.raw.get_into(ffi::GHOSTTY_TERMINAL_DATA_COLOR_BACKGROUND, &mut bg)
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

    /// Whether the program is in the middle of a frame, which is not to be shown before it is
    /// complete (synchronized output).
    #[must_use]
    pub fn is_mid_frame(&self) -> bool {
        self.mode(ffi::GHOSTTY_MODE_SYNCHRONIZED_OUTPUT)
    }

    fn mode(&self, mode: u16) -> bool {
        let mut config = ffi::GhosttyTerminalModeConfig { mode, value: false };
        self.raw.get_into(ffi::GHOSTTY_TERMINAL_DATA_MODE, &mut config);
        config.value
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
        term.raw.get_into(ffi::GHOSTTY_TERMINAL_DATA_COLOR_PALETTE, &mut palette);
        let (fg, bg) = term.default_colors();
        let colors_hash = [fg, bg]
            .into_iter()
            .chain(palette.iter().map(|&color| color.into()))
            .fold(0, |hash, Rgb { r, g, b }| mix(hash, u32::from_be_bytes([0, r, g, b]).into()));
        Self {
            term,
            cols: term.raw.get(ffi::GHOSTTY_TERMINAL_DATA_COLS, 0),
            rows: term.raw.get(ffi::GHOSTTY_TERMINAL_DATA_ROWS, 0),
            default_fg: fg,
            default_bg: bg,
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
        let has_color = term.raw.get_into(ffi::GHOSTTY_TERMINAL_DATA_COLOR_CURSOR, &mut color);
        CursorInfo {
            visible: term.raw.get(ffi::GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE, false)
                && term.raw.get(ffi::GHOSTTY_TERMINAL_DATA_VIEWPORT_ACTIVE, false),
            x: term.raw.get(ffi::GHOSTTY_TERMINAL_DATA_CURSOR_X, 0),
            y: term.raw.get(ffi::GHOSTTY_TERMINAL_DATA_CURSOR_Y, 0),
            shape: match term.raw.get(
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
    ///
    /// # Errors
    /// If there is no such row.
    pub fn row(&self, y: u16) -> Result<RowCells<'_>, VtError> {
        Ok(self.cells(self.term.raw.row(ffi::GHOSTTY_POINT_TAG_VIEWPORT, y.into())?))
    }

    /// The cells of a line, numbered as in [`Terminal::lines`]. `page` is what
    /// [`Terminal::load_history`] returned for it.
    ///
    /// # Errors
    /// If there is no such line, or it is not in `page`.
    pub fn line<'b>(
        &'b self,
        page: Option<&'b HistoryPage>,
        line: u32,
    ) -> Result<RowCells<'b>, VtError> {
        let row = if let Some(page) = page {
            page.row(line)?
        } else {
            let stored = self.term.history.as_ref().map_or(0, |history| history.rows().end);
            let y = line.checked_sub(stored).ok_or(VtError::NoValue)?;
            self.term.raw.row(ffi::GHOSTTY_POINT_TAG_SCREEN, y)?
        };
        Ok(self.cells(row))
    }

    fn cells<'b>(&'b self, row: Row<'b>) -> RowCells<'b> {
        RowCells { screen: self, row, x: 0, last: None, last_style: None, looks_like_last: false }
    }

    /// Hashes what row `y` shows, together with `seed`. Reads far less than [`Self::row`] does.
    ///
    /// # Errors
    /// If there is no such row.
    pub fn row_hash(&self, y: u16, seed: u64) -> Result<u64, VtError> {
        let row = self.row(y)?;
        let mut hash = mix(self.colors_hash, seed);
        let mut last = None;
        let mut last_style = None;
        for (x, &raw) in row.row.cells.iter().enumerate() {
            hash = mix(hash, raw);
            if Cell(raw).has_marks() {
                let ch = row.row.join_marks(x, character(Cell(raw)));
                hash = mix(hash, u32::from(ch).into());
            }
            if last.replace(raw) == Some(raw) {
                continue;
            }
            // A style's number may come to mean another style.
            let style_id = Cell(raw).style_id();
            if last_style.replace(style_id) != Some(style_id) {
                let style = row.row.style(x);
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
    row: Row<'a>,
    /// The next cell.
    x: usize,
    /// The previous cell and its style: most cells look like the one before them.
    last: Option<(ffi::GhosttyCell, CellInfo)>,
    last_style: Option<(u16, ffi::GhosttyStyle)>,
    looks_like_last: bool,
}

impl RowCells<'_> {
    /// The character of the next cell, with the marks on it.
    #[inline]
    fn character(&self, cell: Cell) -> char {
        let ch = character(cell);
        if cell.has_marks() { self.row.join_marks(self.x, ch) } else { ch }
    }

    pub fn next_cell(&mut self) -> Option<CellInfo> {
        let raw = *self.row.cells.get(self.x)?;
        self.looks_like_last = true;
        let info = match self.last {
            Some((last, info)) if last == raw && !Cell(raw).has_marks() => info,
            Some((last, info)) if Cell(raw).looks_like(Cell(last)) => {
                CellInfo { ch: self.character(Cell(raw)), width: width(Cell(raw)), ..info }
            }
            _ => {
                self.looks_like_last = false;
                self.read_cell(Cell(raw))
            }
        };
        self.last = Some((raw, info));
        self.x += 1;
        Some(info)
    }

    /// Whether the last cell surely has the colors and attributes of the one before it.
    #[must_use]
    pub const fn looks_like_last(&self) -> bool {
        self.looks_like_last
    }

    /// The character of the next cell, if that has one, takes one cell, and looks like the one that
    /// [`Self::next_cell`] returned last. This is a faster way to most of them.
    #[inline]
    pub fn next_char(&mut self) -> Option<char> {
        let raw = Cell(*self.row.cells.get(self.x)?);
        let (last, _) = self.last.as_ref()?;
        if !raw.is_narrow_like(Cell(*last)) {
            return None;
        }
        self.x += 1;
        Some(character(raw))
    }

    /// The style of the next cell, which is number `style_id`.
    fn style(&mut self, style_id: u16) -> ffi::GhosttyStyle {
        match self.last_style {
            Some((id, style)) if id == style_id => style,
            _ => {
                let style = self.row.style(self.x);
                self.last_style = Some((style_id, style));
                style
            }
        }
    }

    fn read_cell(&mut self, cell: Cell) -> CellInfo {
        let style = self.style(cell.style_id());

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
        let bg = match cell.content_tag() {
            ffi::GHOSTTY_CELL_CONTENT_BG_COLOR_PALETTE => {
                palette[usize::from(cell.palette_index())].into()
            }
            ffi::GHOSTTY_CELL_CONTENT_BG_COLOR_RGB => {
                let [r, g, b] = cell.rgb();
                Rgb { r, g, b }
            }
            _ => resolve(style.bg_color, self.screen.default_bg),
        };

        let inverse = (style.flags & ffi::GHOSTTY_STYLE_FLAG_INVERSE) != 0;
        let (fg, bg) = if inverse { (bg, fg) } else { (fg, bg) };
        CellInfo {
            ch: self.character(cell),
            width: width(cell),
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

fn character(cell: Cell) -> char {
    match cell.code_point() {
        0 => ' ',
        code => char::from_u32(code).unwrap_or(' '),
    }
}

fn width(cell: Cell) -> u8 {
    match cell.wide() {
        ffi::GHOSTTY_CELL_WIDE_WIDE => 2,
        ffi::GHOSTTY_CELL_WIDE_SPACER_TAIL => 0,
        _ => 1,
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
        let (used, width) = raw::grapheme_width(&code_points[..len]);
        if used < wanted || wanted == MAX {
            let bytes = text.chars().take(used).map(char::len_utf8).sum();
            return (bytes, width.into());
        }
        wanted *= 2;
    }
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
    use alloc::vec::Vec;

    use super::*;
    use crate::num::to_u8;

    pub const TESTS: &[Test] = &crate::test_list![
        pages_have_the_length_of_the_library,
        terminal_write_and_render,
        terminal_bell_triggers_on_bel_and_ignores_osc_terminator,
        viewport_only_snapshot_keeps_little_scrollback_for_live_output,
        cut_snapshots_are_rejected,
        screen_resolves_colors_and_cursor,
        text_is_the_same_in_pieces,
        cells_are_read_as_the_library_does,
        cells_know_their_width,
        row_hash_changes_with_what_the_row_shows,
        repeats_and_many_styles_show,
        all_marks_stay,
        more_styles_than_fit_look_alike,
        the_other_screen_goes_to_psram,
        history_goes_to_psram,
        history_is_cleared_with_the_terminal,
    ];

    /// Stands for the PSRAM.
    struct Ram(Vec<u8>);

    impl PsramStore for Ram {
        fn capacity(&self) -> usize {
            self.0.len()
        }
        fn read(&mut self, addr: usize, dst: &mut [u8]) -> bool {
            self.0.get(addr..addr + dst.len()).map(|src| dst.copy_from_slice(src)).is_some()
        }
        fn write(&mut self, addr: usize, src: &[u8]) -> bool {
            self.0.get_mut(addr..addr + src.len()).map(|dst| dst.copy_from_slice(src)).is_some()
        }
    }

    fn colored(i: usize) -> alloc::string::String {
        alloc::format!(
            "\x1b[38;5;{}mline {i} 中\x1b[0m e\u{301} \x1b]8;;http://x/{i}\x1b\\L\x1b]8;;\x1b\\",
            i % 200
        )
    }

    fn assert_same_rows(a: &Terminal, b: &Terminal, case: &str) {
        let (a, b) = (a.screen(), b.screen());
        for y in 0..a.dims().1 {
            let (mut a, mut b) = (a.row(y).unwrap(), b.row(y).unwrap());
            while let Some(cell) = a.next_cell() {
                assert_eq!(Some(cell), b.next_cell(), "{case}: row {y}");
            }
        }
        let (a, b) = (a.cursor(), b.cursor());
        assert_eq!((a.x, a.y), (b.x, b.y), "{case}");
    }

    fn the_other_screen_goes_to_psram() {
        const AREA: usize = 80 * 1024;
        // No room, and room for each screen.
        for (size, frees) in [(16, false), (AREA, true)] {
            let mut ram = Ram(alloc::vec![0; size]);
            let (mut term, mut both) =
                (Terminal::new(53, 10).unwrap(), Terminal::new(53, 10).unwrap());
            let mut write = |term: &mut Terminal, both: &mut Terminal, text: &str| {
                term.vt_write_with(&mut ram, 0..size, text.as_bytes());
                both.vt_write(text.as_bytes());
                assert_same_rows(term, both, text);
            };
            for i in 0..40 {
                write(&mut term, &mut both, &(colored(i) + "\r\n"));
            }
            let start = memory::usage::get().0;
            term.vt_write_with(&mut ram, 0..size, b"\x1b[31m\x1b[?1049hvim");
            let end = memory::usage::get().0;
            both.vt_write(b"\x1b[31m\x1b[?1049hvim");
            let mut write = |term: &mut Terminal, both: &mut Terminal, text: &str| {
                term.vt_write_with(&mut ram, 0..size, text.as_bytes());
                both.vt_write(text.as_bytes());
                assert_same_rows(term, both, text);
            };
            // `both` has a second screen now.
            write(&mut term, &mut both, &colored(7));
            for text in [
                "\x1b[?1049l\x1b[1mshell",
                "\x1b[?47h",
                "\x1b[5;5Hx",
                "\x1b[?47l\r\n",
                "\x1b[?1047h",
            ] {
                write(&mut term, &mut both, text);
            }
            assert_eq!(end < start + 16 * 1024, frees, "{end} bytes after {start}");
            write(&mut term, &mut both, "\x1b[?1047l$ ");
            write(&mut term, &mut both, "\x1b[?1049hvim");
            // The primary screen is in the PSRAM now.
            write(&mut term, &mut both, "\x1bcnew");
            write(&mut term, &mut both, "\x1b[?1049hvim");
        }
    }

    fn history_text(term: &Terminal, ram: &mut Ram, line: u32) -> alloc::string::String {
        let page = term.load_history(ram, line).expect("read history");
        let screen = term.screen();
        let mut cells = screen.line(page.as_ref(), line).expect("read line");
        core::iter::from_fn(|| cells.next_cell()).map(|cell| cell.ch).collect()
    }

    fn history_goes_to_psram() {
        let mut ram = Ram(alloc::vec![0; 40 * 1024]);
        let (parked, area) = (0..0, 1000..40 * 1024);
        let mut term = Terminal::new(53, 25).unwrap();
        term.keep_history(area).unwrap();
        let mut most = 0;
        for i in 0..1000usize {
            term.vt_write_with(&mut ram, parked.clone(), (colored(i) + "\r\n").as_bytes());
            let lines = term.lines();
            assert_eq!(lines.end as usize, (i + 2).max(25), "after line {i}");
            // Nothing is lost until the PSRAM is full.
            assert!(lines.start == 0 || lines.len() > 80, "{lines:?} after line {i}");
            most = most.max(lines.len());
            if i % 97 == 0 || i == 999 {
                for line in lines.clone().step_by(7).chain([to_u32(i)]) {
                    let text = history_text(&term, &mut ram, line);
                    let expected = if line as usize <= i {
                        alloc::format!("line {line} 中")
                    } else {
                        alloc::string::String::new()
                    };
                    assert!(text.starts_with(&expected), "line {line} of {i}: {text:?}");
                }
                assert!(
                    term.load_history(&mut ram, lines.start.wrapping_sub(1))
                        .is_ok_and(|page| page.is_none())
                        || lines.start > 0
                );
            }
        }
        assert!(most < 400);
        // The colors are there too.
        let line = term.lines().start + 3;
        let page = term.load_history(&mut ram, line).unwrap();
        let mut expected = Terminal::new(53, 25).unwrap();
        expected.vt_write(colored(line as usize).as_bytes());
        let (screen, wanted) = (term.screen(), expected.screen());
        let (mut a, mut b) = (screen.line(page.as_ref(), line).unwrap(), wanted.row(0).unwrap());
        for _ in 0..53 {
            assert_eq!(a.next_cell().unwrap(), b.next_cell().unwrap());
        }
    }

    fn history_is_cleared_with_the_terminal() {
        let mut ram = Ram(alloc::vec![0; 100 * 1024]);
        let mut term = Terminal::new(53, 25).unwrap();
        term.keep_history(0..100 * 1024).unwrap();
        for clear in ["\x1b[3J", "\x1bc"] {
            for i in 0..100 {
                term.vt_write_with(&mut ram, 0..0, alloc::format!("line {i}\r\n").as_bytes());
            }
            assert!(term.lines().len() > 100);
            term.vt_write_with(&mut ram, 0..0, clear.as_bytes());
            assert_eq!(term.lines().len(), 25, "after {clear:?}");
            let start = term.lines().start;
            assert!(term.load_history(&mut ram, start).unwrap().is_none());
        }
    }

    fn pages_have_the_length_of_the_library() {
        assert_eq!(memory::PAGE_LEN, ffi::ghostty_page_len());
    }

    fn terminal_write_and_render() {
        memory::usage::reset_peak();
        let mut term = Terminal::new(53, 25).expect("create terminal");
        term.vt_write(b"Hello \x1b[1;32mPicoCalc\x1b[0m!");
        assert!(term.take_changed());
        assert!(!term.take_changed());
        assert_eq!(term.screen().dims(), (53, 25));
        assert!(row_text(&term, 0).starts_with("Hello PicoCalc!"));
        let (live, peak) = memory::usage::get();
        assert!(live > 0 && peak >= live);
        drop(term);
        assert_eq!(memory::usage::get().0, 0, "Terminal drop must free all bytes");

        // Verify repeated open/close cycles never accumulate leaked libghostty-vt memory.
        for _ in 0..5 {
            let mut t = Terminal::new(80, 39).expect("create terminal");
            t.vt_write(b"Cycle test \x1b[38;2;120;200;255mcolor\x1b[0m\r\n");
            drop(t);
            assert_eq!(memory::usage::get().0, 0, "cycle leaked libghostty-vt memory");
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
        term.raw.get(ffi::GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS, usize::MAX)
    }

    fn row_text(term: &Terminal, y: u16) -> alloc::string::String {
        let screen = term.screen();
        let mut cells = screen.row(y).expect("read row");
        core::iter::from_fn(|| cells.next_cell()).map(|cell| cell.ch).collect()
    }

    fn viewport_only_snapshot_keeps_little_scrollback_for_live_output() {
        // Like Rex server: the source terminal advertises a huge scrollback limit.
        let mut server = Terminal::new(80, 39).expect("create terminal");
        server.set_scrollback_limit(64 * 1024 * 1024).expect("set limit");
        server.vt_write(b"server prompt\r\n");

        let snapshot = server.encode_snapshot(64 * 1024).expect("encode snapshot");
        let mut ram = Ram(Vec::new());
        let mut term = restore(&mut ram, &snapshot).expect("restore viewport");
        for i in 0..5000 {
            term.vt_write(alloc::format!("live output {i}\r\n").as_bytes());
        }
        let kept = scrollback_rows(&term);
        assert!(kept < 40, "live output must not accumulate history: {kept} rows");

        // The visible screen still tracks the newest output.
        let line = row_text(&term, 37);
        assert!(line.starts_with("live output 4999"), "got: {line:?}");
    }

    fn restore(ram: &mut Ram, mut snapshot: &[u8]) -> Result<Terminal, VtError> {
        let parked = 0..ram.0.len();
        Terminal::from_snapshot_reader(ram, parked, |_, dst| {
            let n = dst.len().min(snapshot.len()).min(100);
            dst[..n].copy_from_slice(&snapshot[..n]);
            snapshot = &snapshot[n..];
            Some(n)
        })
    }

    /// The test runner checks that nothing stays allocated.
    fn cut_snapshots_are_rejected() {
        let mut server = Terminal::new(20, 4).expect("create terminal");
        server.vt_write(b"primary\x1b[?1049halternate");
        let snapshot = server.encode_snapshot(64 * 1024).expect("encode snapshot");
        let mut ram = Ram(alloc::vec![0; 128 * 1024]);
        let mut restore = |snapshot: &[u8]| restore(&mut ram, snapshot);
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
        assert!(Terminal::from_snapshot_reader(&mut Ram(Vec::new()), 0..0, |_, _| None).is_err());
    }

    /// The library looks at several bytes at a time, where there are as many.
    fn text_is_the_same_in_pieces() {
        let parts = [
            "a",
            "word ",
            "中",
            "\u{e9}",
            "😀",
            "\t",
            "\r\n",
            "\x1b[31m",
            "\x1b[m",
            "\x08",
            "\x7f",
            "long text ",
        ];
        let mut number = 1u32;
        for _ in 0..40 {
            let mut text = alloc::string::String::new();
            for _ in 0..60 {
                number = number.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                text.push_str(parts[(number >> 16) as usize % parts.len()]);
            }
            let bytes = text.as_bytes();
            let [whole, pieces] = [bytes.len(), 1].map(|len| {
                let mut term = Terminal::new(40, 12).expect("create terminal");
                for piece in bytes.chunks(len) {
                    term.vt_write(piece);
                }
                let screen = term.screen();
                let rows: [_; 12] = core::array::from_fn(|y| {
                    let y = u16::try_from(y).expect("small number");
                    screen.row_hash(y, 0).expect("hash row")
                });
                rows
            });
            assert!(whole == pieces, "{text:?}");
        }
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
            // Only what is on the character differs.
            "\x1b[He\u{301}",
            "\x1b[He\u{302}",
            "\x1b[He\u{302}\u{323}",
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

    /// Although a page only has memory for few of them.
    fn all_marks_stay() {
        const COLS: u16 = 64;
        const ROWS: u16 = 31;
        let mut term = Terminal::new(COLS, ROWS).expect("create terminal");
        let texts = ["e\u{301}", "x\u{323}\u{302}", "か\u{3099}", "\u{1112}\u{1161}\u{11AB}", "n"];
        let shown = ['é', join(join('x', 0x323), 0x302), 'が', '한', 'n'];
        for _ in 0..ROWS {
            term.vt_write(b"\r\n");
            for text in texts.iter().cycle().take(40) {
                term.vt_write(text.as_bytes());
            }
        }
        let screen = term.screen();
        for y in 0..ROWS {
            let mut row = screen.row(y).expect("read row");
            let cells = core::iter::from_fn(|| row.next_cell()).filter(|cell| cell.width > 0);
            assert!(
                cells.map(|cell| cell.ch).take(40).eq(shown.into_iter().cycle().take(40)),
                "{y}"
            );
        }
    }

    fn repeats_and_many_styles_show() {
        const COLS: u16 = 64;
        const ROWS: u16 = 31;
        let mut term = Terminal::new(COLS, ROWS).expect("create terminal");
        // More than one of the pieces in patches/libghostty-vt/0006-memory-of-a-fixed-size.patch.
        term.vt_write(b"x\x1b[599b");
        let cursor = term.screen().cursor();
        assert_eq!((cursor.x, cursor.y), (600 % COLS, 600 / COLS));
        for y in 0..10 {
            let screen = term.screen();
            let mut row = screen.row(y).expect("read row");
            let count =
                core::iter::from_fn(|| row.next_cell()).filter(|cell| cell.ch == 'x').count();
            assert_eq!(count, if y == 9 { 600 % 64 } else { 64 }, "row {y}");
        }

        // Each cell has a style of its own.
        let color = |x: u16, y: u16| Rgb { r: to_u8(x.into()), g: to_u8(y.into()), b: 7 };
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

    /// The small font has more cells than there is room for styles. The others then look much the same.
    fn more_styles_than_fit_look_alike() {
        let mut term = Terminal::new(80, 39).expect("create terminal");
        for round in 0..3u16 {
            for y in 0..39u16 {
                for x in 0..80u16 {
                    let (row, col, x) = (y + 1, x + 1, x * 3 + round);
                    let text = alloc::format!("\x1b[{row};{col}H\x1b[38;2;{x};{};0m#", y * 6);
                    term.vt_write(text.as_bytes());
                }
            }
        }
        let screen = term.screen();
        let mut exact = 0;
        for y in 0..39u16 {
            let mut row = screen.row(y).expect("read row");
            for x in 0..80u16 {
                let cell = row.next_cell().expect("read cell");
                let wanted = Rgb { r: to_u8((x * 3 + 2).into()), g: to_u8((y * 6).into()), b: 0 };
                let off = u16::from(cell.fg.r.abs_diff(wanted.r))
                    + u16::from(cell.fg.g.abs_diff(wanted.g))
                    + u16::from(cell.fg.b);
                exact += u32::from(off == 0);
                assert!(cell.ch == '#' && off < 100, "{x}, {y}: {:?} for {wanted:?}", cell.fg);
            }
        }
        assert!(exact > 39 * 80 / 6, "{exact} cells have their own color");
    }

    fn cells_are_read_as_the_library_does() {
        let mut term = Terminal::new(20, 6).expect("create terminal");
        term.vt_write("a中⏱⚪①e\u{301}😀\u{10FFFD}\r\n".as_bytes());
        term.vt_write(b"\x1b[31mred\x1b[48;2;1;2;3;1mrgb\x1b[48;5;200mpalette\r\n");
        // These cells have a color in place of a character.
        term.vt_write(b"\x1b[48;2;250;130;7m\x1b[K\r\n\x1b[48;5;200m\x1b[K\r\n");
        term.vt_write(b"\x1b[m\x1b]8;;https://example.com/\x1b\\link\x1b]8;;\x1b\\\x1b[1\"qkeep");
        let screen = term.screen();
        let mut tags = [0; 4];
        for y in 0..6 {
            for &raw in screen.row(y).expect("read row").row.cells {
                let cell = Cell(raw);
                let tag = cell_get(raw, ffi::GHOSTTY_CELL_DATA_CONTENT_TAG, 0);
                assert_eq!(cell.content_tag(), tag);
                tags[(raw & 0b11) as usize] += 1;
                let code_point = cell_get(raw, ffi::GHOSTTY_CELL_DATA_CODEPOINT, 0u32);
                assert_eq!(cell.code_point(), code_point);
                assert_eq!(cell.style_id(), cell_get(raw, ffi::GHOSTTY_CELL_DATA_STYLE_ID, 0u16));
                let narrow = ffi::GHOSTTY_CELL_WIDE_NARROW;
                assert_eq!(cell.wide(), cell_get(raw, ffi::GHOSTTY_CELL_DATA_WIDE, narrow));
                if tag == ffi::GHOSTTY_CELL_CONTENT_BG_COLOR_PALETTE {
                    let index = cell_get(raw, ffi::GHOSTTY_CELL_DATA_COLOR_PALETTE, 0u8);
                    assert_eq!(cell.palette_index(), index);
                }
                if tag == ffi::GHOSTTY_CELL_CONTENT_BG_COLOR_RGB {
                    let none = ffi::GhosttyColorRgb::default();
                    let rgb = cell_get(raw, ffi::GHOSTTY_CELL_DATA_COLOR_RGB, none);
                    assert_eq!(cell.rgb(), [rgb.r, rgb.g, rgb.b]);
                }
            }
        }
        assert!(tags.iter().all(|&count| count > 0), "{tags:?}");
    }

    fn cells_know_their_width() {
        let mut term = Terminal::new(20, 4).expect("create terminal");
        term.vt_write("a中⏱⚪①e\u{301}😀".as_bytes());
        let screen = term.screen();
        let mut row = screen.row(0).expect("read row");
        let cells = core::iter::from_fn(|| row.next_cell()).map(|cell| (cell.ch, cell.width));
        let expected = [
            ('a', 1),
            ('中', 2),
            (' ', 0),
            ('⏱', 1),
            ('⚪', 2),
            (' ', 0),
            ('①', 1),
            ('é', 1),
            ('😀', 2),
            (' ', 0),
            (' ', 1),
        ];
        assert_eq!(cells.take(expected.len()).collect::<Vec<_>>(), expected);
        // Joined characters, measured as the terminal does it.
        for text in [
            "❤\u{FE0F}",
            "👨\u{200D}👩\u{200D}👧",
            "👍\u{1F3FD}",
            "1\u{FE0F}\u{20E3}",
            "🇨🇳",
            "e\u{301}",
            "❤",
            "中",
        ] {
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

        assert_eq!(
            ['a', '中', '⏱', '⚪', '\u{301}', '\u{FE0F}'].map(char_width),
            [1, 2, 1, 2, 0, 0]
        );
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
        assert_eq!(look(4), ('é', rgb(0x10), rgb(0x20)));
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
