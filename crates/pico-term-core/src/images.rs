//! Images of the Kitty graphics protocol.
//!
//! The libghostty-vt for the RP2350 has no room for them, so [`Images::write`] takes their
//! commands out of the output before the terminal gets it. The pixels go to PSRAM, as large as
//! they are shown. The terminal gets characters instead, from [`IMAGE_CELLS`], which say what
//! image and which part of it a cell shows: they scroll, are erased and are written over like text,
//! and the renderer draws the pixels in their place.
//!
//! Not supported: animations, and images placed by Unicode placeholders or next to others.

use alloc::boxed::Box;
use alloc::format;
use alloc::vec::Vec;
use core::ops::{Range, RangeInclusive};

use pico_term_image::{Base64, DecodeError, Decoder, Format, MAX_DIMENSION, Target, base64_len};
use pico_term_vt::{Rgb, Terminal};

use crate::font::FontSize;
use crate::psram::PsramStore;
use crate::renderer::{SCREEN_H, SCREEN_W};

/// Private characters without a common use. The one after them is Kitty's own placeholder.
const IMAGE_CELLS: RangeInclusive<char> = '\u{100000}'..='\u{10EEEE}';
const FIRST_CELL: u32 = *IMAGE_CELLS.start() as u32;
const CELL_CODES: u32 = *IMAGE_CELLS.end() as u32 - FIRST_CELL;

/// Where the pixels are, enough for five full screens. Snapshots use it before there are any
/// images to show, and the history of herdr-core only what is after it.
pub(crate) const IMAGE_PSRAM_AREA: Range<usize> = 0..1024 * 1024;

/// The keys of a command are shorter.
const MAX_KEYS: usize = 512;
/// The most images and placements to know, as programs can send any number of small ones.
const MAX_IMAGES: usize = 64;
const MAX_PLACEMENTS: usize = 256;
/// The most of a list of images that is kept until the rest of an entry arrives.
const MAX_ENTRY: usize = 1024;
/// IDs of images that came without one.
const FIRST_OWN_ID: u32 = 0x8000_0000;

/// What starts a command.
const START: &[u8; 3] = b"\x1b_G";

#[must_use]
pub fn is_image_cell(ch: char) -> bool {
    IMAGE_CELLS.contains(&ch)
}

/// Finds `len` free numbers below `end`, from `next` on or else from the start. `used` returns the
/// end of something that is in the way.
fn find_free(
    next: u32,
    len: u32,
    end: u32,
    used: impl Fn(&Range<u32>) -> Option<u32>,
) -> Option<Range<u32>> {
    [next, 0].into_iter().find_map(|first| {
        let mut range = first..first + len;
        while range.end <= end {
            match used(&range) {
                Some(end) => range = end..end + len,
                None => return Some(range),
            }
        }
        None
    })
}

fn overlap(a: &Range<u32>, b: &Range<u32>) -> bool {
    a.start < b.end && b.start < a.end
}

/// Which image: the main screen and the alternate one have their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ImageId {
    on_alternate: bool,
    id: u32,
}

struct Image {
    id: ImageId,
    number: u32,
    /// Pixels it was sent with.
    size: (u32, u32),
    /// Pixels in PSRAM, which are fewer if it is shown smaller.
    stored: (u32, u32),
    /// Their place in [`IMAGE_PSRAM_AREA`]. Empty if they are not there yet, or did not fit.
    pixels: Range<u32>,
}

/// How to show an image.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Display {
    /// Of the placement. 0 if it has none.
    id: u32,
    /// The part of the image, where 0 pixels are as many as there are.
    part: (u32, u32, u32, u32),
    /// Pixels to leave free in the first cell.
    offset: (u32, u32),
    /// Cells to fill, or 0.
    cells: (u32, u32),
    z: u32,
    keeps_cursor: bool,
}

/// One or more: `yazi` has one for each cell. Those side by side, whose IDs count up and which
/// show parts side by side of the same image, are the tiles of one here.
struct Placement {
    image: ImageId,
    /// Of the first tile. 0 if it has none.
    own_id: u32,
    tiles: u32,
    z: u32,
    /// Counted from [`FIRST_CELL`], line by line.
    codes: Range<u32>,
    cols: u32,
    fit: Fit,
}

impl Placement {
    fn tile_id(&self, tile: u32) -> u32 {
        if self.own_id == 0 { 0 } else { self.own_id.wrapping_add(tile) }
    }

    const fn tile_cols(&self) -> u32 {
        self.cols / self.tiles
    }

    fn tile_codes(&self, tile: u32) -> Range<u32> {
        if self.tiles == 1 {
            return self.codes.clone();
        }
        let start = self.codes.start + tile * self.tile_cols();
        start..start + self.tile_cols()
    }

    /// Only some of its tiles, of which there are more than one.
    fn with_tiles(&self, tiles: Range<u32>) -> Self {
        let count = tiles.end - tiles.start;
        let cols = count * self.tile_cols();
        let (pixels, part) = (self.fit.size.0 / self.tiles, self.fit.part.2 / self.tiles);
        let start = self.codes.start + tiles.start * self.tile_cols();
        let mut fit = self.fit;
        fit.part.0 += tiles.start * part;
        fit.part.2 = count * part;
        fit.size.0 = count * pixels;
        fit.cells.0 = cols;
        Self {
            image: self.image,
            own_id: self.tile_id(tiles.start),
            tiles: count,
            z: self.z,
            codes: start..start + cols,
            cols,
            fit,
        }
    }

    /// Takes in a placement as one more tile, if it is one.
    fn extend(&mut self, image: ImageId, display: &Display, fit: &Fit, cell_w: u32) -> bool {
        let next = Fit {
            part: (self.fit.part.0 + self.fit.part.2, self.fit.part.1, self.fit.part.2 / self.tiles, self.fit.part.3),
            size: (self.fit.size.0 / self.tiles, self.fit.size.1),
            cells: (self.tile_cols(), 1),
            server_cells: (self.tile_cols(), 1),
            offset: (0, 0),
        };
        let is_next = (image, display.z, display.id) == (self.image, self.z, self.tile_id(self.tiles))
            && *fit == next
            && fit.size.0 == fit.cells.0 * cell_w;
        if is_next {
            self.tiles += 1;
            self.cols += fit.cells.0;
            self.codes.end += fit.cells.0;
            self.fit.part.2 += fit.part.2;
            self.fit.size.0 += fit.size.0;
            self.fit.cells.0 += fit.cells.0;
        }
        is_next
    }
}

/// Where the pixels of an image go in its cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fit {
    part: (u32, u32, u32, u32),
    offset: (u32, u32),
    /// Pixels on the display.
    size: (u32, u32),
    /// Cells it takes here.
    cells: (u32, u32),
    /// Cells it takes on the server, more if it does not fit on this display.
    server_cells: (u32, u32),
}

fn scale(value: u32, numerator: u32, denominator: u32) -> u32 {
    let scaled = u64::from(value) * u64::from(numerator) / u64::from(denominator.max(1));
    u32::try_from(scaled).unwrap_or(u32::MAX)
}

/// Fits `size` into `space` without changing its shape, if it is larger.
fn shrink(size: (u32, u32), space: (u32, u32)) -> (u32, u32) {
    let (width, height) = size;
    if width <= space.0 && height <= space.1 {
        return size;
    }
    let by_width = (space.0, scale(height, space.0, width));
    let (width, height) = if by_width.1 <= space.1 {
        by_width
    } else {
        (scale(width, space.1, height), space.1)
    };
    (width.max(1), height.max(1))
}

impl Fit {
    /// `space` is the cells there are. Sizes are those of libghostty-vt, which the server uses, so
    /// that the cursor is at the same place after it.
    fn new(size: (u32, u32), display: &Display, font: FontSize, space: (u32, u32)) -> Option<Self> {
        let (x, y, width, height) = display.part;
        let (x, y) = (x.min(size.0), y.min(size.1));
        let or_all = |len: u32, all: u32| if len == 0 { all } else { len.min(all) };
        let part = (x, y, or_all(width, size.0 - x), or_all(height, size.1 - y));
        let (cell_w, cell_h) = (font.cell_w() as u32, font.line_h() as u32);
        let offset = (display.offset.0.min(cell_w - 1), display.offset.1.min(cell_h - 1));
        let (cols, rows) = display.cells;
        let across = cols.saturating_mul(cell_w).saturating_sub(offset.0);
        let down = rows.saturating_mul(cell_h).saturating_sub(offset.1);
        let pixels = match (cols, rows) {
            (0, 0) => (part.2, part.3),
            (_, 0) => (across, scale(across, part.3, part.2)),
            (0, _) => (scale(down, part.2, part.3), down),
            _ => (across, down),
        };
        let cells_of = |pixels: (u32, u32)| {
            (
                pixels.0.saturating_add(offset.0).div_ceil(cell_w),
                pixels.1.saturating_add(offset.1).div_ceil(cell_h),
            )
        };
        let server_cells = if cols > 0 && rows > 0 { (cols, rows) } else { cells_of(pixels) };
        if part.2 == 0 || part.3 == 0 || pixels.0 == 0 || pixels.1 == 0 || space.0 == 0 || space.1 == 0 {
            return None;
        }
        let space = (space.0 * cell_w - offset.0, space.1 * cell_h - offset.1);
        let size = shrink(pixels, space);
        Some(Self { part, offset, size, cells: cells_of(size), server_cells })
    }
}

/// The keys of a command, such as `a=T,f=100,i=1`.
#[derive(Clone, Copy)]
struct Keys<'a>(&'a [u8]);

impl Keys<'_> {
    /// A number, or the code of a letter. 0 is the default of most keys.
    fn get(self, key: u8) -> u32 {
        self.find(key).unwrap_or(0)
    }

    fn find(self, key: u8) -> Option<u32> {
        let value = self.0.split(|&c| c == b',').rev().find_map(|pair| match pair {
            [k, b'=', value @ ..] if *k == key => Some(value),
            _ => None,
        })?;
        match value {
            [c] if !c.is_ascii_digit() => Some(u32::from(*c)),
            _ => {
                let text = core::str::from_utf8(value).ok()?;
                text.parse().ok().or_else(|| text.parse().ok().map(i32::cast_unsigned))
            }
        }
    }

    fn letter(self, key: u8, default: u8) -> u8 {
        self.find(key).map_or(default, |c| c as u8)
    }

    fn format(self) -> Option<Format> {
        match self.find(b'f').unwrap_or(32) {
            8 => Some(Format::Gray),
            16 => Some(Format::GrayAlpha),
            24 => Some(Format::Rgb),
            32 => Some(Format::Rgba),
            100 => Some(Format::Png),
            _ => None,
        }
    }

    fn display(self) -> Display {
        Display {
            id: self.get(b'p'),
            part: (self.get(b'x'), self.get(b'y'), self.get(b'w'), self.get(b'h')),
            offset: (self.get(b'X'), self.get(b'Y')),
            cells: (self.get(b'c'), self.get(b'r')),
            z: self.get(b'z'),
            keeps_cursor: self.get(b'C') == 1,
        }
    }
}

/// An image that is arriving.
struct Load {
    /// `None` if there is nothing to show, but more of it to come.
    decoder: Option<Decoder>,
    error: Option<DecodeError>,
    /// 0 if it has none.
    id: u32,
    number: u32,
    size: (u32, u32),
    target: Option<Target>,
    /// To show it once it is there, in at most so many cells.
    display: Option<Display>,
    space: (u32, u32),
}

impl Load {
    /// How it is shown, now that its size is known.
    fn fit(&self, size: (u32, u32), font: FontSize) -> Option<Fit> {
        Fit::new(size, self.display.as_ref()?, font, self.space)
    }
}

/// What part of the output comes next.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scan {
    /// This many bytes of [`START`] were there, and are not written yet.
    Text(usize),
    Keys,
    Data,
}

/// An image that a snapshot lists, on one of the two screens.
struct Listed {
    image: ImageId,
    display: Display,
    /// The cell of its top left corner. The line may be above the screen.
    at: (u32, i32),
    /// How many there are side by side. See [`Placement`].
    tiles: u32,
}

impl Listed {
    /// Also returns whether it has a place on the screen. `None` if it is not all there.
    fn read(on_alternate: bool, reader: &mut Reader, page_rows: &[u16], rows: u16) -> Option<(Self, bool)> {
        let lines = |pages: &[u16]| pages.iter().map(|&rows| i32::from(rows)).sum::<i32>();
        let image = ImageId { on_alternate, id: reader.u32()? };
        let is_named = reader.u8()? != 0;
        let placement_id = reader.u32()?;
        let at = match reader.u8()? {
            0 => {
                let page = usize::from(reader.u16()?).min(page_rows.len());
                let (y, x) = (reader.u16()?, reader.u16()?);
                let top = lines(page_rows) - i32::from(rows);
                Some((u32::from(x), lines(&page_rows[..page]) + i32::from(y) - top))
            }
            1 => None,
            _ => {
                reader.skip(17)?;
                None
            }
        };
        let mut next = || reader.u32();
        let display = Display {
            id: if is_named { placement_id } else { 0 },
            offset: (next()?, next()?),
            part: (next()?, next()?, next()?, next()?),
            cells: (next()?, next()?),
            z: next()?,
            keeps_cursor: true,
        };
        Some((Self { image, display, at: at.unwrap_or_default(), tiles: 1 }, at.is_some()))
    }

    fn tile(&self, tile: u32) -> Self {
        let Self { image, mut display, mut at, .. } = *self;
        if display.id != 0 {
            display.id = display.id.wrapping_add(tile);
        }
        display.part.0 = display.part.0.saturating_add(tile.saturating_mul(display.part.2));
        at.0 = at.0.saturating_add(tile.saturating_mul(display.cells.0));
        Self { image, display, at, tiles: 1 }
    }

    /// Takes in the one that comes next in the list, if it is one more tile.
    fn extend(&mut self, next: &Self) -> bool {
        let tile = self.tile(self.tiles);
        let is_next = self.display.cells.0 > 0
            && self.display.cells.1 == 1
            && self.display.part.2 > 0
            && (tile.image, tile.at, tile.display) == (next.image, next.at, next.display);
        self.tiles += u32::from(is_next);
        is_next
    }
}

/// The list of images and placements of a screen, while a snapshot arrives.
#[derive(Default)]
struct List {
    on_alternate: bool,
    /// Images and placements that come. `None` before it is known how many.
    left: Option<(u32, u32)>,
    /// The start of an entry.
    rest: Vec<u8>,
}

/// The pixels of an image in a snapshot, after a header.
struct Payload {
    header: Vec<u8>,
    load: Option<(ImageId, Box<Load>)>,
}

/// Bytes before the pixels: the screen, the image, the frame and their length.
const PAYLOAD_HEADER: usize = 18;

pub struct Images {
    known: Vec<Image>,
    placements: Vec<Placement>,
    /// Where to look for room first, so that what is gone stays as it was for a while.
    next_pixel: u32,
    next_code: u32,
    /// Changes when cells with the same characters show something else.
    revision: u64,
    drawn_revision: u64,
    next_id: u32,
    font: FontSize,
    /// For what is transparent.
    pub(crate) background: Rgb,
    scan: Scan,
    keys: Vec<u8>,
    base64: Base64,
    load: Option<Box<Load>>,
    /// The data of this command belongs to `load`.
    is_loading: bool,
    /// Something could not be shown that a snapshot has.
    wants_snapshot: bool,
    /// From a snapshot that is not complete yet.
    listed: Vec<Listed>,
    list: Option<List>,
    /// Formats of the images whose pixels are still to come.
    formats: Vec<(ImageId, Format)>,
    payload: Option<Payload>,
}

impl Default for Images {
    fn default() -> Self {
        Self::new()
    }
}

impl Images {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            known: Vec::new(),
            placements: Vec::new(),
            next_pixel: 0,
            next_code: 0,
            revision: 0,
            drawn_revision: 0,
            next_id: FIRST_OWN_ID,
            font: FontSize::Px8,
            background: Rgb::BLACK,
            scan: Scan::Text(0),
            keys: Vec::new(),
            base64: Base64::new(),
            load: None,
            is_loading: false,
            wants_snapshot: false,
            listed: Vec::new(),
            list: None,
            formats: Vec::new(),
            payload: None,
        }
    }

    /// Forgets all images, for another terminal.
    pub fn clear(&mut self, font: FontSize) {
        // What was drawn before does not count.
        let revision = self.revision + 1;
        *self = Self { revision, font, ..Self::new() };
    }

    /// Whether there is any on a screen, as far as is known.
    #[must_use]
    pub fn is_shown(&self) -> bool {
        !self.placements.is_empty()
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether the images may look different since the last call, other than what the terminal has
    /// written to it.
    pub fn take_changed(&mut self) -> bool {
        core::mem::replace(&mut self.drawn_revision, self.revision) != self.revision
    }

    /// Whether the program sent something that only a new snapshot can show. Resets it.
    pub fn take_wants_snapshot(&mut self) -> bool {
        core::mem::take(&mut self.wants_snapshot)
    }

    // ------------------------------------------------------------------------
    // Output
    // ------------------------------------------------------------------------

    /// Writes output to the terminal, except for images.
    pub fn write<P: PsramStore>(
        &mut self,
        psram: &mut P,
        term: &mut Terminal,
        mut bytes: &[u8],
    ) {
        while let Some(&first) = bytes.first() {
            match self.scan {
                Scan::Text(0) => {
                    let start = bytes.windows(START.len()).position(|window| window == START);
                    let held = (1..START.len()).rev().find(|&n| bytes.ends_with(&START[..n]));
                    let end = start.unwrap_or(bytes.len() - held.unwrap_or(0));
                    term.vt_write(&bytes[..end]);
                    if start.is_none() {
                        self.scan = Scan::Text(held.unwrap_or(0));
                        return;
                    }
                    bytes = &bytes[end + START.len()..];
                    self.start_command();
                }
                Scan::Text(held) if first == START[held] => {
                    bytes = &bytes[1..];
                    if held + 1 == START.len() {
                        self.start_command();
                    } else {
                        self.scan = Scan::Text(held + 1);
                    }
                }
                Scan::Text(held) => {
                    term.vt_write(&START[..held]);
                    self.scan = Scan::Text(0);
                }
                Scan::Keys | Scan::Data => {
                    let is_keys = self.scan == Scan::Keys;
                    let ends = |c: u8| matches!(c, 0x18 | 0x1A | 0x1B | 0x9C) || is_keys && c == b';';
                    // Most of it is data, which has nothing of this.
                    let plain = if is_keys { 0 } else { base64_len(bytes) };
                    let end = bytes[plain..].iter().position(|&c| ends(c));
                    let len = end.map_or(bytes.len(), |end| plain + end);
                    let (now, rest) = bytes.split_at(len);
                    if !is_keys {
                        self.load_text(psram, term, now);
                    } else if self.keys.len() + len <= MAX_KEYS {
                        self.keys.extend_from_slice(now);
                    }
                    let Some((&end, rest)) = rest.split_first() else {
                        return;
                    };
                    bytes = rest;
                    let keys = core::mem::take(&mut self.keys);
                    if is_keys {
                        self.begin(term, Keys(&keys));
                    }
                    if end != b';' {
                        self.finish(term, Keys(&keys));
                        // An ESC goes to the terminal with what follows it. That is a `\`, which
                        // does nothing there, or another sequence.
                        self.scan = Scan::Text(usize::from(end == 0x1B));
                        continue;
                    }
                    self.keys = keys;
                    self.scan = Scan::Data;
                }
            }
        }
    }

    fn start_command(&mut self) {
        self.scan = Scan::Keys;
        self.keys.clear();
        self.base64 = Base64::new();
        self.is_loading = false;
    }

    /// Starts a command whose data comes next.
    fn begin(&mut self, term: &Terminal, keys: Keys) {
        let action = keys.letter(b'a', b't');
        if !matches!(action, b't' | b'T' | b'f') {
            return;
        }
        self.is_loading = true;
        if self.load.is_some() {
            return;
        }
        let display = (action == b'T' && keys.get(b'U') == 0 && keys.get(b'P') == 0).then(|| keys.display());
        let mut load = Box::new(Load {
            decoder: None,
            error: None,
            id: keys.get(b'i'),
            number: keys.get(b'I'),
            size: (keys.get(b's'), keys.get(b'v')),
            target: None,
            space: display.map_or((0, 0), |display| space_at_cursor(term, &display)),
            display,
        });
        self.background = term.default_colors().1;
        if action == b't' || action == b'T' {
            match keys.format() {
                // The rest of an image whose start was sent before we were there.
                Some(format) if format != Format::Png && load.size.0 == 0 => {
                    load.error = Some(DecodeError::Unsupported);
                }
                Some(format) if keys.letter(b't', b'd') == b'd' => {
                    let (size, zlib) = (load.size, keys.letter(b'o', 0) == b'z');
                    let fit = load.fit(size, self.font);
                    let background = rgb(self.background);
                    let decoder = Decoder::new(format, size, zlib, background, &mut |size| {
                        load.target = self.reserve(Some(term), size, fit);
                        load.target
                    });
                    match decoder {
                        Ok(decoder) => load.decoder = Some(decoder),
                        Err(error) => load.error = Some(error),
                    }
                }
                _ => {}
            }
        }
        // Of animations, the first image stays. The others only have to arrive.
        self.load = Some(load);
    }

    fn load_text<P: PsramStore>(&mut self, psram: &mut P, term: &Terminal, mut text: &[u8]) {
        if !self.is_loading {
            return;
        }
        let mut bytes = [0; 384];
        while !text.is_empty() {
            let (read, written) = self.base64.decode(text, &mut bytes);
            text = &text[read..];
            self.load_bytes(psram, term, &bytes[..written]);
        }
    }

    fn load_bytes<P: PsramStore>(&mut self, psram: &mut P, term: &Terminal, bytes: &[u8]) {
        let Some(mut load) = self.load.take() else {
            return;
        };
        if let Some(mut decoder) = load.decoder.take() {
            let result = decoder.push(&mut |addr, bytes| psram.write(addr, bytes), bytes, &mut |size| {
                load.size = size;
                load.target = self.reserve(Some(term), size, load.fit(size, self.font));
                load.target
            });
            match result {
                Ok(()) => load.decoder = Some(decoder),
                Err(error) => load.error = Some(error),
            }
        }
        self.load = Some(load);
    }

    /// Makes room for the pixels of an image, for as many as `fit` shows.
    fn reserve(&mut self, term: Option<&Terminal>, size: (u32, u32), fit: Option<Fit>) -> Option<Target> {
        const AREA_LEN: u32 = (IMAGE_PSRAM_AREA.end - IMAGE_PSRAM_AREA.start) as u32;
        let mut stored = shrink(size, (SCREEN_W as u32, SCREEN_H as u32));
        if let Some(fit) = fit
            && fit.part == (0, 0, size.0, size.1)
        {
            stored = (size.0.min(fit.size.0), size.1.min(fit.size.1));
        }
        let len = stored.0 * stored.1 * 2;
        let mut shown = None;
        let pixels = loop {
            let used = |range: &Range<u32>| {
                self.known.iter().map(|image| &image.pixels).find(|old| overlap(old, range)).map(|old| old.end)
            };
            if let Some(pixels) = find_free(self.next_pixel, len, AREA_LEN, used) {
                break pixels;
            }
            // The oldest goes, but better one that nobody sees.
            let shown = shown.get_or_insert_with(|| term.map_or(Vec::new(), |term| self.shown_at(term, None, None)));
            let is_used = |image: &Image, shown: Option<&[u32]>| {
                self.placements.iter().any(|placement| {
                    placement.image == image.id
                        && shown.is_none_or(|shown| is_among(shown, &placement.codes))
                })
            };
            let oldest = (self.known.iter().find(|image| !is_used(image, None)))
                .or_else(|| self.known.iter().find(|image| !is_used(image, Some(shown))))
                .or(self.known.first())?
                .id;
            self.remove_images(|image| image.id == oldest);
        };
        self.next_pixel = pixels.end;
        Some(Target {
            width: stored.0,
            height: stored.1,
            addr: IMAGE_PSRAM_AREA.start + pixels.start as usize,
        })
    }

    /// Does what a command says, after its data.
    fn finish(&mut self, term: &mut Terminal, keys: Keys) {
        if core::mem::take(&mut self.is_loading) {
            if keys.get(b'm') != 1
                && let Some(load) = self.load.take()
            {
                self.finish_load(term, *load);
            }
            return;
        }
        match keys.letter(b'a', b't') {
            b'p' if keys.get(b'U') == 0 && keys.get(b'P') == 0 => {
                if let Some(id) = self.find(term, keys) {
                    self.place(term, id, &keys.display());
                }
            }
            b'd' => self.delete(term, keys),
            _ => {}
        }
    }

    fn finish_load(&mut self, term: &mut Terminal, mut load: Load) {
        // Its memory is free from here on.
        let is_done = load.decoder.take().is_some_and(|decoder| decoder.is_done());
        match load.error {
            Some(DecodeError::Unsupported) => {
                self.wants_snapshot = true;
                return;
            }
            Some(DecodeError::Invalid) => return,
            None if !is_done => return,
            // Without memory for it, there still is room for it on the screen.
            Some(DecodeError::OutOfMemory) | None => {}
        }
        let id = if load.id == 0 {
            self.next_id = self.next_id.checked_add(1).unwrap_or(FIRST_OWN_ID);
            self.next_id
        } else {
            load.id
        };
        let id = ImageId { on_alternate: term.on_alternate_screen(), id };
        self.add_image(id, load.number, load.size, load.target.filter(|_| is_done));
        if let Some(display) = &load.display {
            self.place(term, id, display);
        }
    }

    // ------------------------------------------------------------------------
    // Images and placements
    // ------------------------------------------------------------------------

    /// Adds an image instead of the one with the same ID.
    fn add_image(&mut self, id: ImageId, number: u32, size: (u32, u32), target: Option<Target>) {
        self.remove_images(|image| image.id == id);
        if self.known.len() == MAX_IMAGES {
            let oldest = self.known[0].id;
            self.remove_images(|image| image.id == oldest);
        }
        let mut image = Image { id, number, size, stored: (0, 0), pixels: 0..0 };
        image.set_pixels(target);
        self.known.push(image);
    }

    fn remove_images(&mut self, mut is_gone: impl FnMut(&Image) -> bool) {
        let placements = &mut self.placements;
        let before = placements.len();
        self.known.retain(|image| {
            let is_gone = is_gone(image);
            if is_gone {
                placements.retain(|placement| placement.image != image.id);
            }
            !is_gone
        });
        self.revision += u64::from(placements.len() != before);
    }

    /// The image that a command names.
    fn find(&self, term: &Terminal, keys: Keys) -> Option<ImageId> {
        let on_alternate = term.on_alternate_screen();
        let (id, number) = (keys.get(b'i'), keys.get(b'I'));
        let is_named = |image: &&Image| {
            image.id.on_alternate == on_alternate
                && if id > 0 { image.id.id == id } else { number > 0 && image.number == number }
        };
        self.known.iter().rev().find(is_named).map(|image| image.id)
    }

    /// Reserves the characters for a placement.
    fn add_placement(&mut self, term: &Terminal, id: ImageId, display: &Display, fit: Fit) -> Option<Range<u32>> {
        let len = fit.cells.0 * fit.cells.1;
        let before = self.placements.len();
        if display.id != 0 {
            self.retain_tiles(|old, tile| old.image != id || old.tile_id(tile) != display.id);
        }
        let cell_w = self.font.cell_w() as u32;
        let next = self.next_code..self.next_code.saturating_add(len);
        if next.end <= CELL_CODES
            && !self.placements.iter().any(|old| overlap(&old.codes, &next))
            && let Some(last) = self.placements.last_mut()
            && last.codes.end == next.start
            && last.extend(id, display, &fit, cell_w)
        {
            self.next_code = next.end;
            return Some(next);
        }
        let mut free = self.free_codes(len);
        if free.is_none() || self.placements.len() >= MAX_PLACEMENTS {
            // Those that were written over or erased. The other screen cannot be asked.
            let shown = self.shown_at(term, None, None);
            let on_alternate = term.on_alternate_screen();
            self.placements.retain(|old| {
                old.image.on_alternate != on_alternate || is_among(&shown, &old.codes)
            });
            let extra = (self.placements.len() + 1).saturating_sub(MAX_PLACEMENTS);
            self.placements.drain(..extra);
            free = self.free_codes(len);
        }
        if free.is_none() {
            self.placements.clear();
            free = self.free_codes(len);
        }
        self.revision += u64::from(self.placements.len() != before);
        let codes = free?;
        self.next_code = codes.end;
        self.placements.push(Placement {
            image: id,
            own_id: display.id,
            tiles: 1,
            z: display.z,
            codes: codes.clone(),
            cols: fit.cells.0,
            fit,
        });
        Some(codes)
    }

    /// Keeps the tiles that `is_kept` says, of all placements.
    fn retain_tiles(&mut self, mut is_kept: impl FnMut(&Placement, u32) -> bool) {
        let mut at = 0;
        while let Some(placement) = self.placements.get(at) {
            let Some(gone) = (0..placement.tiles).find(|&tile| !is_kept(placement, tile)) else {
                at += 1;
                continue;
            };
            let kept = (gone + 1..placement.tiles).find(|&tile| is_kept(placement, tile));
            let after = kept.map(|kept| placement.with_tiles(kept..placement.tiles));
            let before = (gone > 0).then(|| placement.with_tiles(0..gone));
            self.revision += 1;
            // What comes after is looked at next.
            match (before, after) {
                (None, None) => {
                    self.placements.remove(at);
                }
                (Some(one), None) | (None, Some(one)) => {
                    at += usize::from(gone > 0);
                    self.placements[at - usize::from(gone > 0)] = one;
                }
                (Some(before), Some(after)) => {
                    self.placements[at] = before;
                    at += 1;
                    self.placements.insert(at, after);
                }
            }
        }
    }

    fn free_codes(&self, len: u32) -> Option<Range<u32>> {
        find_free(self.next_code, len, CELL_CODES, |range| {
            self.placements.iter().find(|old| overlap(&old.codes, range)).map(|old| old.codes.end)
        })
    }

    /// Shows an image at the cursor and moves it as the server does.
    fn place(&mut self, term: &mut Terminal, id: ImageId, display: &Display) {
        let Some(image) = self.known.iter().find(|image| image.id == id) else {
            return;
        };
        let Some(fit) = Fit::new(image.size, display, self.font, space_at_cursor(term, display)) else {
            return;
        };
        let Some(codes) = self.add_placement(term, id, display, fit) else {
            return;
        };
        let (cols, rows) = term.size();
        let (x, y) = term.cursor_position();
        let [cols, rows, x, y] = [cols, rows, x, y].map(u32::from);
        let end = x.saturating_add(fit.server_cells.0);
        let wraps = end >= cols;
        if !display.keeps_cursor {
            // An image that is smaller here is where its last lines are on the server.
            let moves = (fit.server_cells.1 - 1).saturating_add(u32::from(wraps)).min(2 * rows - 1 - y);
            for _ in 0..moves.saturating_sub(fit.cells.1 - 1 + u32::from(wraps)) {
                term.vt_write(b"\x1bD");
            }
        }
        for row in 0..fit.cells.1 {
            if row > 0 {
                term.vt_write(if display.keeps_cursor { b"\x1b[B" } else { b"\x1bD" });
            }
            write_row(term, x, &codes, fit.cells.0, row);
        }
        let column = if display.keeps_cursor {
            if fit.cells.1 > 1 {
                term.vt_write(format!("\x1b[{}A", fit.cells.1 - 1).as_bytes());
            }
            x
        } else if wraps {
            term.vt_write(b"\x1bD");
            0
        } else {
            end
        };
        term.vt_write(format!("\x1b[{}G", column + 1).as_bytes());
    }

    fn delete(&mut self, term: &Terminal, keys: Keys) {
        let on_alternate = term.on_alternate_screen();
        let what = keys.letter(b'd', b'a');
        let placement_id = keys.get(b'p');
        let (x, y, z) = (keys.get(b'x'), keys.get(b'y'), keys.get(b'z'));
        let named = match what.to_ascii_lowercase() {
            b'i' | b'n' => self.find(term, keys),
            _ => None,
        };
        let shown = match what.to_ascii_lowercase() {
            b'c' => {
                let (x, y) = term.cursor_position();
                self.shown_at(term, Some(x.into()), Some(y.into()))
            }
            b'p' | b'q' if x > 0 && y > 0 => self.shown_at(term, Some(x - 1), Some(y - 1)),
            b'x' if x > 0 => self.shown_at(term, Some(x - 1), None),
            b'y' if y > 0 => self.shown_at(term, None, Some(y - 1)),
            _ => Vec::new(),
        };
        let mut gone = Vec::new();
        self.retain_tiles(|placement, tile| {
            let codes = placement.tile_codes(tile);
            let is_gone = placement.image.on_alternate == on_alternate
                && match what.to_ascii_lowercase() {
                    b'a' => true,
                    b'i' | b'n' => {
                        Some(placement.image) == named
                            && (placement_id == 0 || placement.tile_id(tile) == placement_id)
                    }
                    b'c' | b'p' | b'x' | b'y' => is_among(&shown, &codes),
                    b'q' => is_among(&shown, &codes) && placement.z == z,
                    b'z' => placement.z == z,
                    b'r' => (x..=y).contains(&placement.image.id),
                    _ => false,
                };
            if is_gone && !gone.contains(&placement.image) {
                gone.push(placement.image);
            }
            !is_gone
        });
        // Capital letters are for the image too, if it is not shown elsewhere.
        if what.is_ascii_uppercase() {
            let is_named = |id: ImageId| {
                Some(id) == named
                    || what == b'R' && id.on_alternate == on_alternate && (x..=y).contains(&id.id)
            };
            let placements = &self.placements;
            self.known.retain(|image| {
                !(gone.contains(&image.id) || is_named(image.id))
                    || placements.iter().any(|placement| placement.image == image.id)
            });
        }
    }

    /// A code of each tile that is in a cell, a column or a line of the screen.
    fn shown_at(&self, term: &Terminal, x: Option<u32>, y: Option<u32>) -> Vec<u32> {
        let screen = term.screen();
        let mut shown = Vec::new();
        for row in 0..screen.dims().1 {
            if y.is_some_and(|y| y != u32::from(row)) {
                continue;
            }
            let Ok(mut cells) = screen.row(row) else {
                continue;
            };
            let mut column = 0;
            while let Some(cell) = cells.next_cell() {
                if x.is_none_or(|x| x == column)
                    && let Some(placement) = self.placement_of(cell.ch)
                {
                    let code = u32::from(cell.ch) - FIRST_CELL;
                    let tile = (code - placement.codes.start) % placement.cols / placement.tile_cols();
                    let first = placement.tile_codes(tile).start;
                    if shown.last() != Some(&first) && !shown.contains(&first) {
                        shown.push(first);
                    }
                }
                column += 1;
            }
        }
        shown
    }

    fn placement_of(&self, ch: char) -> Option<&Placement> {
        let code = u32::from(ch).checked_sub(FIRST_CELL)?;
        self.placements.iter().find(|placement| placement.codes.contains(&code))
    }

    // ------------------------------------------------------------------------
    // Drawing
    // ------------------------------------------------------------------------

    /// Draws the cells that start with `chars` into `strip`, a line of text on the display that is
    /// `SCREEN_W` wide, at `left`. Returns how many it did, at least one: all that show the same
    /// line of the same image.
    pub fn draw(
        &self,
        psram: &mut dyn PsramStore,
        chars: &[char],
        strip: &mut [u16],
        left: usize,
        font: FontSize,
    ) -> usize {
        /// What there is to see of an image without its pixels.
        const MISSING: u16 = 0x7BEF;
        let Some(placement) = chars.first().and_then(|&ch| self.placement_of(ch)) else {
            return 1;
        };
        let first = u32::from(chars[0]) - FIRST_CELL - placement.codes.start;
        let (row, col) = (first / placement.cols, first % placement.cols);
        let count = (chars.iter().zip(u32::from(chars[0])..))
            .take((placement.cols - col) as usize)
            .take_while(|&(&ch, code)| u32::from(ch) == code)
            .count();
        let Some(image) = self.known.iter().find(|image| image.id == placement.image) else {
            return count;
        };
        let Fit { part, offset, size, .. } = placement.fit;
        let (cell_w, line_h) = (font.cell_w(), font.line_h());
        // The pixels of the placement that these cells have, and where the first one goes.
        let start = col as usize * cell_w;
        let skipped = (offset.0 as usize).saturating_sub(start);
        let from = (start + skipped - offset.0 as usize).min(size.0 as usize);
        let to = (start + count * cell_w).saturating_sub(offset.0 as usize).min(size.0 as usize);
        let left = left + skipped;
        let to = to.min(from + SCREEN_W.saturating_sub(left));
        if from >= to {
            return count;
        }

        // Pixels in PSRAM for one on the display, and the first one: 16 bits after the point.
        let along = |stored: u32, all: u32, part_at: u32, part_len: u32, shown: u32| {
            let all = u64::from(all.max(1));
            let step = ((u64::from(part_len) * u64::from(stored)) << 16) / (all * u64::from(shown));
            let first = ((u64::from(part_at) * u64::from(stored)) << 16) / all;
            (step as u32, first as u32 + step as u32 / 2)
        };
        let across = along(image.stored.0, image.size.0, part.0, part.2, size.0);
        let down = along(image.stored.1, image.size.1, part.1, part.3, size.1);
        let stored_x = |x: usize| {
            ((across.1 + across.0 * x as u32) >> 16).min(image.stored.0.saturating_sub(1)) as usize
        };
        let (first_x, last_x) = (stored_x(from), stored_x(to - 1));
        let mut line = [0u8; SCREEN_W * 2];
        let mut line_y = None;
        for y in 0..line_h {
            let Some(shown_y) = (row as usize * line_h + y).checked_sub(offset.1 as usize) else {
                continue;
            };
            if shown_y >= size.1 as usize {
                break;
            }
            let at = y * SCREEN_W + left;
            let out = &mut strip[at..at + to - from];
            if image.pixels.is_empty() {
                out.fill(MISSING);
                continue;
            }
            let y = ((down.1 + down.0 * shown_y as u32) >> 16).min(image.stored.1 - 1);
            let pixels = &mut line[..(last_x - first_x + 1) * 2];
            if line_y.replace(y) != Some(y) {
                let addr = image.pixels.start as usize + ((y * image.stored.0) as usize + first_x) * 2;
                psram.read(IMAGE_PSRAM_AREA.start + addr, pixels);
            }
            let pixels = pixels.as_chunks::<2>().0;
            for (x, out) in (from..to).zip(out) {
                *out = u16::from_le_bytes(pixels[stored_x(x) - first_x]);
            }
        }
        count
    }

    // ------------------------------------------------------------------------
    // Snapshots
    // ------------------------------------------------------------------------

    /// Starts to read the images and placements of one screen from a snapshot.
    pub(crate) fn start_list(&mut self) {
        self.list = Some(List::default());
    }

    /// `page_rows` is how many lines each page of the screen has, of which the last `rows` are shown.
    pub(crate) fn push_list(&mut self, bytes: &[u8], page_rows: &[u16], rows: u16) {
        for bytes in bytes.chunks(MAX_ENTRY / 2) {
            let Some(mut list) = self.list.take() else {
                return;
            };
            let mut text = core::mem::take(&mut list.rest);
            text.extend_from_slice(bytes);
            let mut rest = &text[..];
            loop {
                let mut reader = Reader(rest);
                // An image that is still arriving comes after them.
                if list.left == Some((0, 0)) {
                    return;
                }
                if self.read_entry(&mut list, &mut reader, page_rows, rows).is_none() {
                    break;
                }
                rest = reader.0;
            }
            if rest.len() > MAX_ENTRY {
                return;
            }
            list.rest = rest.to_vec();
            self.list = Some(list);
        }
    }

    /// `None` if it is not all there.
    fn read_entry(&mut self, list: &mut List, reader: &mut Reader, page_rows: &[u16], rows: u16) -> Option<()> {
        let on_alternate = list.on_alternate;
        match &mut list.left {
            None => {
                let on_alternate = reader.u16()? != 0;
                reader.skip(8)?;
                let left = (reader.u32()?, reader.u32()?);
                reader.skip(1)?;
                (list.on_alternate, list.left) = (on_alternate, Some(left));
            }
            Some((images @ 1.., _)) => {
                let id = ImageId { on_alternate, id: reader.u32()? };
                let number = reader.u32()?;
                let size = (reader.u32()?, reader.u32()?);
                let format = match reader.u8()? {
                    0 => Some(Format::Rgb),
                    1 => Some(Format::Rgba),
                    3 => Some(Format::GrayAlpha),
                    4 => Some(Format::Gray),
                    _ => None,
                };
                reader.skip(9)?;
                if reader.u8()? != 0 {
                    reader.skip(17)?;
                    let frames = reader.u32()?;
                    reader.skip((frames as usize).checked_mul(12)?)?;
                }
                *images -= 1;
                if let Some(format) = format
                    && (1..=MAX_DIMENSION).contains(&size.0)
                    && (1..=MAX_DIMENSION).contains(&size.1)
                {
                    self.add_image(id, number, size, None);
                    self.formats.push((id, format));
                }
            }
            Some((_, placements)) => {
                let (listed, has_place) = Listed::read(on_alternate, reader, page_rows, rows)?;
                *placements = placements.saturating_sub(1);
                if has_place
                    && !self.listed.last_mut().is_some_and(|last| last.extend(&listed))
                    && self.listed.len() < MAX_PLACEMENTS
                {
                    self.listed.push(listed);
                }
            }
        }
        Some(())
    }

    /// Shows the images that were listed, on the terminal of the snapshot.
    pub fn show_listed(&mut self, term: &mut Terminal) {
        let listed = core::mem::take(&mut self.listed);
        // Lines are counted from elsewhere then.
        if term.origin_mode() {
            return;
        }
        let on_alternate = term.on_alternate_screen();
        let (x, y) = term.cursor_position();
        let mut is_moved = false;
        for listed in listed.iter().flat_map(|listed| (0..listed.tiles).map(|tile| listed.tile(tile))) {
            // Only the screen that is shown can be written to.
            let Some(fit) = self.listed_fit(&listed).filter(|_| listed.image.on_alternate == on_alternate)
            else {
                continue;
            };
            // As in `place`.
            let smaller = fit.server_cells.1.saturating_sub(fit.cells.1).min(i32::MAX as u32).cast_signed();
            let top = listed.at.1.saturating_add(smaller);
            let lines = top.max(0)..top.saturating_add(fit.cells.1.cast_signed()).min(term.size().1.into());
            if lines.is_empty() {
                continue;
            }
            let Some(codes) = self.add_placement(term, listed.image, &listed.display, fit) else {
                continue;
            };
            for line in lines {
                is_moved = true;
                term.vt_write(format!("\x1b[{}H", line + 1).as_bytes());
                write_row(term, listed.at.0, &codes, fit.cells.0, (line - top).cast_unsigned());
            }
        }
        if is_moved {
            term.vt_write(format!("\x1b[{};{}H", y + 1, x + 1).as_bytes());
        }
    }

    fn listed_fit(&self, listed: &Listed) -> Option<Fit> {
        let image = self.known.iter().find(|image| image.id == listed.image)?;
        let space = (u32::from(self.font.cols()).saturating_sub(listed.at.0), u32::from(self.font.rows()) - 1);
        Fit::new(image.size, &listed.display, self.font, space)
    }

    /// Starts to read the pixels of an image from a snapshot.
    pub(crate) fn start_payload(&mut self) {
        self.payload = Some(Payload { header: Vec::new(), load: None });
    }

    pub(crate) fn push_payload<P: PsramStore>(
        &mut self,
        psram: &mut P,
        mut bytes: &[u8],
    ) {
        let Some(mut payload) = self.payload.take() else {
            return;
        };
        if payload.header.len() < PAYLOAD_HEADER {
            let n = bytes.len().min(PAYLOAD_HEADER - payload.header.len());
            payload.header.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            if payload.header.len() == PAYLOAD_HEADER {
                payload.load = self.payload_load(&payload.header);
            }
        }
        if let Some((_, load)) = &mut payload.load
            && let Some(decoder) = &mut load.decoder
            // The format needs no header, so its pixels have their place already.
            && decoder.push(&mut |addr, bytes| psram.write(addr, bytes), bytes, &mut |_| None).is_err()
        {
            payload.load = None;
        }
        self.payload = Some(payload);
    }

    fn payload_load(&mut self, header: &[u8]) -> Option<(ImageId, Box<Load>)> {
        let mut header = Reader(header);
        let id = ImageId { on_alternate: header.u16()? != 0, id: header.u32()? };
        // The others are of an animation.
        if header.u32()? != 1 {
            return None;
        }
        let format = self.formats.iter().find(|(image, _)| *image == id)?.1;
        let size = self.known.iter().find(|image| image.id == id)?.size;
        // They may be there before `show_listed`.
        let fit = (self.placements.iter().find(|placement| placement.image == id))
            .map(|placement| placement.fit)
            .or_else(|| self.listed_fit(self.listed.iter().find(|listed| listed.image == id)?));
        let mut target = None;
        let decoder = Decoder::new(format, size, false, rgb(self.background), &mut |size| {
            target = self.reserve(None, size, fit);
            target
        });
        let load = Load {
            decoder: Some(decoder.ok()?),
            error: None,
            id: id.id,
            number: 0,
            size,
            target,
            display: None,
            space: (0, 0),
        };
        Some((id, Box::new(load)))
    }

    pub(crate) fn finish_payload(&mut self) {
        if let Some(Payload { load: Some((id, load)), .. }) = self.payload.take()
            && load.decoder.is_some_and(|decoder| decoder.is_done())
            && let Some(image) = self.known.iter_mut().find(|image| image.id == id)
        {
            image.set_pixels(load.target);
            self.revision += 1;
        }
    }
}

impl Image {
    fn set_pixels(&mut self, target: Option<Target>) {
        if let Some(Target { width, height, addr }) = target {
            let start = (addr - IMAGE_PSRAM_AREA.start) as u32;
            self.stored = (width, height);
            self.pixels = start..start + width * height * 2;
        }
    }
}

/// Cells there are for an image at the cursor.
fn space_at_cursor(term: &Terminal, display: &Display) -> (u32, u32) {
    let (cols, rows) = term.size();
    let (x, y) = term.cursor_position();
    // After an image as wide as the screen, the cursor goes to the next line.
    let rows = if display.keeps_cursor { rows.saturating_sub(y) } else { rows - 1 };
    (cols.saturating_sub(x).into(), rows.into())
}

const fn rgb(color: Rgb) -> [u8; 3] {
    [color.r, color.g, color.b]
}

fn is_among(shown: &[u32], codes: &Range<u32>) -> bool {
    shown.iter().any(|code| codes.contains(code))
}

/// Writes a line of the characters of a placement, from column `x` on.
fn write_row(term: &mut Terminal, x: u32, codes: &Range<u32>, cols: u32, row: u32) {
    let mut text = format!("\x1b[{}G", x + 1);
    let first = FIRST_CELL + codes.start + row * cols;
    text.extend((first..first + cols).filter_map(char::from_u32));
    term.vt_write(text.as_bytes());
}

/// Reads numbers from a record of a snapshot, or `None` past its end.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (now, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(*now)
    }

    fn u8(&mut self) -> Option<u8> {
        self.array().map(u8::from_le_bytes)
    }

    fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn skip(&mut self, len: usize) -> Option<()> {
        self.0 = self.0.get(len..)?;
        Some(())
    }
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use crate::prediction::Prediction;
    use crate::renderer::{DisplaySink, StripRenderer};
    use crate::selftest::{Board, BoardPsram};
    use crate::snapshot_stream::{SnapshotAssembler, SnapshotEvent};
    use alloc::string::String;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use pico_term_vt::{Test, test_list};

    impl Images {
        /// Whether an image is there, and not only the room for it.
        pub(crate) fn has_pixels(&self) -> bool {
            self.known.iter().any(|image| !image.pixels.is_empty())
        }
    }

    pub const BOARD_TESTS: &[Test<fn(&Board)>] = &test_list![
        images_are_shown_at_the_cursor_in_any_pieces,
        all_formats_make_the_same_pixels,
        large_images_are_made_to_fit,
        cursor_goes_where_the_server_has_it,
        images_scroll_and_are_erased_like_text,
        deleted_images_are_gone,
        images_that_are_seen_stay_when_room_is_needed,
        damaged_images_leave_the_text_alone,
        snapshots_bring_their_images,
        full_hd_png_takes_little_memory,
        images_may_have_a_placement_for_each_cell,
    ];

    const FONT: FontSize = FontSize::Px8;
    /// 40x30 pixels, of the colors of `color_at`. Made with all filters of PNG.
    const RGB_PNG: &[u8] = include_bytes!("../assets/selftest/rgb.png");
    /// The same with 16 bits, and nothing in the first 8 columns.
    const RGBA16_PNG: &[u8] = include_bytes!("../assets/selftest/rgba16.png");
    /// 40x30 pixels, whose colors are `(x + y) % 4`: red, green, blue, and nothing.
    const PALETTE_PNG: &[u8] = include_bytes!("../assets/selftest/palette2.png");
    /// 1920x1080 pixels: four columns, which get bluer to the right, and green in the lower half.
    pub(crate) const FULL_HD_PNG: &[u8] = include_bytes!("../assets/selftest/full-hd.png");
    /// Of Rex: 60 lines of text, `RGB_PNG`, "after" and 36 lines, and then the image again in 20x2
    /// cells after "next: ". And its first 24 lines from line 10, column 41 on, with a placement for
    /// each cell.
    pub(crate) const SNAPSHOT: &[u8] = include_bytes!("../assets/selftest/image.snap");

    fn color_at(x: usize, y: usize) -> u16 {
        Rgb { r: (x * 6) as u8, g: (y * 8) as u8, b: (x * y) as u8 }.to_rgb565()
    }

    struct Pixels(Vec<u16>);

    impl DisplaySink for Pixels {
        fn push_strip(&mut self, y: u16, _height: u16, rgb565: &[u16]) {
            let at = usize::from(y) * SCREEN_W;
            self.0[at..at + rgb565.len()].copy_from_slice(rgb565);
        }
    }

    struct Screen {
        psram: BoardPsram,
        term: Terminal,
        images: Images,
        renderer: StripRenderer,
        display: Pixels,
    }

    impl Screen {
        fn new(board: &Board) -> Self {
            let mut term = Terminal::new(FONT.cols(), FONT.rows()).unwrap();
            term.set_scrollback_limit(0).unwrap();
            term.vt_write(b"\x1b[?25l");
            let mut images = Images::new();
            images.clear(FONT);
            Self {
                psram: board.psram(IMAGE_PSRAM_AREA.end),
                term,
                images,
                renderer: StripRenderer::new(),
                display: Pixels(alloc::vec![0; SCREEN_W * SCREEN_H]),
            }
        }

        fn write(&mut self, bytes: impl AsRef<[u8]>) {
            self.images.write(&mut self.psram, &mut self.term, bytes.as_ref());
        }

        fn send(&mut self, keys: &str, data: &[u8]) {
            send(keys, data, |bytes| self.write(bytes));
        }

        /// Draws only what changed, as the app does.
        fn draw(&mut self) {
            let images = Some((&self.images, &mut self.psram as &mut dyn PsramStore));
            let prediction = Prediction::default();
            self.renderer.draw_terminal(&mut self.display, &self.term, &prediction, images, false).unwrap();
        }

        fn pixel(&self, x: usize, y: usize) -> u16 {
            self.display.0[y * SCREEN_W + x]
        }

        fn background(&self) -> u16 {
            self.term.default_colors().1.to_rgb565()
        }

        /// Whether `RGB_PNG` is there in its own size, from line `from` of its pixels on.
        fn has_image(&self, left: usize, top: usize, from: usize) -> bool {
            (from..30).all(|y| (0..40).all(|x| self.pixel(left + x, top + y - from) == color_at(x, y)))
        }

        fn is_blank(&self, left: usize, top: usize, width: usize, height: usize) -> bool {
            (top..top + height)
                .all(|y| (left..left + width).all(|x| self.pixel(x, y) == self.background()))
        }

        fn row_text(&self, y: u16) -> String {
            let screen = self.term.screen();
            let mut row = screen.row(y).unwrap();
            let cells = core::iter::from_fn(|| row.next_cell()).map(|cell| cell.ch);
            let text: String = cells.filter(|&ch| !is_image_cell(ch)).collect();
            String::from(text.trim())
        }
    }

    /// Gives `write` a command with its data in chunks, as programs send it.
    pub(crate) fn send(keys: &str, data: &[u8], mut write: impl FnMut(&[u8])) {
        let chunks = data.chunks(768);
        let last = chunks.len().saturating_sub(1);
        for (i, chunk) in chunks.enumerate() {
            let keys = if i == 0 { format!("{keys},") } else { String::new() };
            let (more, data) = (u8::from(i < last), STANDARD.encode(chunk));
            write(format!("\x1b_G{keys}m={more};{data}\x1b\\").as_bytes());
        }
    }

    fn command(keys: &str, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        send(keys, data, |bytes| out.extend_from_slice(bytes));
        out
    }

    fn raw_rgb() -> Vec<u8> {
        let pixels = (0..30).flat_map(|y| (0..40).map(move |x| (x, y)));
        pixels.flat_map(|(x, y): (usize, usize)| [x * 6, y * 8, x * y].map(|c| c as u8)).collect()
    }

    fn images_are_shown_at_the_cursor_in_any_pieces(board: &Board) {
        let mut output = b"one\r\n\x1b[31mtwo \x1b[0m".to_vec();
        output.extend_from_slice(&command("a=T,f=100,q=2", RGB_PNG));
        output.extend_from_slice("\x1b[1m三\x1b[0m\x1b_other\x1b\\!".as_bytes());
        for piece in [1, 2, 3, 100, 4096] {
            let mut screen = Screen::new(board);
            output.chunks(piece).for_each(|piece| screen.write(piece));
            screen.draw();
            assert!(screen.has_image(4 * 4, 8, 0), "{piece}");
            // 30 pixels are 4 lines, and the text goes on in the last one.
            assert!(screen.is_blank(4 * 4, 8 + 30, 40, 2));
            assert_eq!((screen.row_text(0).as_str(), screen.row_text(1).as_str()), ("one", "two"));
            assert_eq!(screen.row_text(4), "三 !");
            assert_eq!(screen.term.cursor_position(), (4 + 10 + 3, 4));
        }
    }

    fn all_formats_make_the_same_pixels(board: &Board) {
        let raw = raw_rgb();
        // Blocks that are not compressed: a header, and each with its length and that inverted.
        let mut zlib = alloc::vec![0x78, 0x01];
        for (i, block) in raw.chunks(1000).enumerate() {
            let len = block.len() as u16;
            zlib.push(u8::from((i + 1) * 1000 >= raw.len()));
            zlib.extend_from_slice(&len.to_le_bytes());
            zlib.extend_from_slice(&(!len).to_le_bytes());
            zlib.extend_from_slice(block);
        }
        let rgba: Vec<u8> = raw.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect();
        for (keys, data) in [
            ("a=T,f=24,s=40,v=30", &raw),
            ("a=T,f=24,s=40,v=30,o=z", &zlib),
            ("a=T,s=40,v=30", &rgba),
        ] {
            let mut screen = Screen::new(board);
            screen.send(keys, data);
            screen.draw();
            assert!(screen.has_image(0, 0, 0), "{keys}");
        }

        let mut screen = Screen::new(board);
        screen.write(b"\x1b]10;#FFFFFF\x07\x1b]11;#102030\x07");
        let background = Rgb { r: 0x10, g: 0x20, b: 0x30 }.to_rgb565();
        screen.send("a=T,f=100", RGBA16_PNG);
        screen.send("a=T,f=100", PALETTE_PNG);
        screen.draw();
        let colors = [(255, 0, 0), (0, 255, 0), (0, 0, 255)].map(|(r, g, b)| Rgb { r, g, b }.to_rgb565());
        for (x, y) in (0..30).flat_map(|y| (0..40).map(move |x| (x, y))) {
            let expected = if x < 8 { background } else { color_at(x, y) };
            assert_eq!(screen.pixel(x, y), expected, "16 bits: {x}, {y}");
            // The second one starts in the last line of the first.
            let expected = colors.get((x + y) % 4).copied().unwrap_or(background);
            assert_eq!(screen.pixel(40 + x, 24 + y), expected, "palette: {x}, {y}");
        }
    }

    fn large_images_are_made_to_fit(board: &Board) {
        // An image in four colors, one for each quarter.
        let show = |keys: &str, width: usize, height: usize| {
            let mut screen = Screen::new(board);
            screen.write(b"$ show\r\n");
            screen.write(format!("\x1b_Ga=T,f=24,s={width},v={height}{keys},m=1;\x1b\\"));
            for y in 0..height {
                let row: Vec<u8> = (0..width)
                    .flat_map(|x| [u8::from(2 * x >= width) * 255, u8::from(2 * y >= height) * 255, 0])
                    .collect();
                let more = u8::from(y + 1 < height);
                screen.write(format!("\x1b_Gm={more};{}\x1b\\", STANDARD.encode(row)));
            }
            screen.write(b"end");
            screen.draw();
            screen
        };
        let color = |right: bool, down: bool| {
            Rgb { r: u8::from(right) * 255, g: u8::from(down) * 255, b: 0 }.to_rgb565()
        };
        let assert_quarters = |screen: &Screen, top: usize, width: usize, height: usize| {
            for (x, y) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                for (px, py) in [(0, 0), (width / 2 - 1, 0), (0, height / 2 - 1), (width / 2 - 1, height / 2 - 1)] {
                    let at = (x * width / 2 + px, top + y * height / 2 + py);
                    assert_eq!(screen.pixel(at.0, at.1), color(x == 1, y == 1), "{at:?} of {width}x{height}");
                }
            }
        };
        // Twice as wide as the screen: 20 lines on the server, of which the last 10 have it here.
        // Then one higher than the screen, one in as many cells as the program says, and a small
        // one that is made larger.
        for (keys, size, top, shown, end) in [
            ("", (640, 160), 11 * 8, (320, 80), 21),
            ("", (100, 400), 8, (76, 304), 38),
            (",c=20,r=6", (300, 200), 8, (80, 48), 6),
            (",c=10,r=4", (20, 8), 8, (40, 32), 4),
        ] {
            let screen = show(keys, size.0, size.1);
            assert_quarters(&screen, top, shown.0, shown.1);
            assert_eq!(screen.row_text(end), "end", "{size:?}");
        }
        // Only a part, without moving the cursor.
        let screen = show(",x=20,w=20,C=1", 40, 16);
        assert_eq!(screen.row_text(1), "end");
        assert_eq!((screen.pixel(19, 15), screen.pixel(19, 16)), (color(true, false), color(true, true)));
    }

    /// As in `display` of libghostty-vt's `graphics_exec.zig`.
    fn cursor_goes_where_the_server_has_it(board: &Board) {
        let mut screen = Screen::new(board);
        screen.send("a=t,i=1,f=100", RGB_PNG);
        assert_eq!(screen.term.cursor_position(), (0, 0));
        for (from, keys, to) in [
            ((0, 0), "", (10, 3)),
            ((5, 2), ",c=4,r=1", (9, 2)),
            ((5, 2), ",c=4", (9, 3)),
            ((5, 2), ",r=8", (5 + 22, 9)),
            // Up to the edge and past it.
            ((69, 0), "", (79, 3)),
            ((70, 0), "", (0, 4)),
            ((75, 10), "", (0, 14)),
            // At the end of the screen, which scrolls.
            ((0, 38), "", (10, 38)),
            ((0, 0), ",c=80,r=100", (0, 38)),
            ((7, 20), ",C=1", (7, 20)),
            ((79, 38), ",C=1", (79, 38)),
        ] {
            let at = format!("\x1b[{};{}H", from.1 + 1, from.0 + 1);
            screen.write(at);
            screen.write(format!("\x1b_Ga=p,i=1{keys}\x1b\\"));
            assert_eq!(screen.term.cursor_position(), to, "{keys} at {from:?}");
        }
    }

    fn images_scroll_and_are_erased_like_text(board: &Board) {
        let mut screen = Screen::new(board);
        screen.send("a=T,f=100", RGB_PNG);
        screen.write(b"\x1b[39;1H");
        screen.draw();
        assert!(screen.has_image(0, 0, 0));
        screen.write(b"\n");
        screen.draw();
        assert!(screen.has_image(0, 0, 8));
        assert!(screen.is_blank(0, 24, 40, 8));
        // Text over it, and the rest of the line stays.
        screen.write(b"\x1b[1;1H\x1b[44m  \x1b[0m");
        screen.draw();
        assert_ne!(screen.pixel(7, 0), color_at(7, 8));
        assert_eq!(screen.pixel(8, 0), color_at(8, 8));
        screen.write(b"\x1b[2J");
        screen.draw();
        assert!(screen.is_blank(0, 0, SCREEN_W, FONT.rows() as usize * 8));
        // The other screen has its own.
        screen.write(b"\x1b[H");
        screen.send("a=T,i=5,f=100", RGB_PNG);
        screen.write(b"\x1b[?1049h\x1b[H\x1b_Ga=p,i=5\x1b\\\x1b_Ga=d,d=A\x1b\\");
        screen.draw();
        assert!(screen.is_blank(0, 0, 40, 32));
        screen.write(b"\x1b[?1049l");
        screen.draw();
        assert!(screen.has_image(0, 0, 0));
    }

    fn deleted_images_are_gone(board: &Board) {
        let mut screen = Screen::new(board);
        screen.send("a=t,i=1,f=100", RGB_PNG);
        screen.send("a=t,I=9,f=100", RGB_PNG);
        let places = [("i=1,p=1", 0), ("i=1,p=2,z=4", 1), ("I=9", 2), ("i=1,p=3", 3)];
        for (keys, is_gone) in [
            ("d=i,i=1,p=2", [false, true, false, false]),
            ("d=i,i=1", [true, true, false, true]),
            ("d=n,I=9", [false, false, true, false]),
            ("d=r,x=1,y=5", [true, true, false, true]),
            ("d=z,z=4", [false, true, false, false]),
            ("d=c", [false, false, false, true]),
            ("d=p,x=21,y=4", [false, true, false, false]),
            ("d=q,x=21,y=4,z=5", [false; 4]),
            ("d=x,x=1", [true, false, false, false]),
            ("d=y,y=5", [false; 4]),
            ("d=y,y=1", [true; 4]),
            ("d=a", [true; 4]),
            ("d=A", [true; 4]),
        ] {
            for (place, at) in places {
                screen.write(format!("\x1b[1;{}H\x1b_Ga=p,C=1,{place}\x1b\\", at * 20 + 1));
            }
            screen.draw();
            let lefts = [0, 1, 2, 3].map(|at| at * 20 * 4);
            assert!(lefts.iter().all(|&left| screen.has_image(left, 0, 0)), "before {keys}");
            screen.write(format!("\x1b_Ga=d,{keys}\x1b\\"));
            screen.draw();
            assert_eq!(lefts.map(|left| screen.is_blank(left, 0, 40, 30)), is_gone, "{keys}");
            screen.write(b"\x1b_Ga=d\x1b\\\x1b[2J");
        }
        // The last one was for the images too.
        assert!(screen.images.known.is_empty());
    }

    fn images_that_are_seen_stay_when_room_is_needed(board: &Board) {
        let mut screen = Screen::new(board);
        screen.send("a=T,f=100", RGB_PNG);
        // Like a video, whose pictures take 150 KB each, and more characters than there are.
        for i in 0..40u8 {
            let one = [i, 255 - i, 7];
            screen.write(b"\x1b[6;1H");
            // Made larger, so that the test does not take long.
            screen.send("a=T,i=3,C=1,f=24,s=1,v=1,c=80,r=30", &one);
            if i % 13 == 0 {
                screen.draw();
                assert!(screen.has_image(0, 0, 0), "picture {i}");
                let [r, g, b] = one;
                assert_eq!(screen.pixel(319, 6 * 8), Rgb { r, g, b }.to_rgb565());
            }
        }
        // Pixels: more than fit, of images that are not shown.
        let raw = alloc::vec![9; 200 * 200];
        for i in 10..30 {
            screen.send(&format!("a=t,i={i},f=8,s=200,v=200"), &raw);
        }
        let ranges: Vec<_> = screen.images.known.iter().map(|image| image.pixels.clone()).collect();
        for (i, a) in ranges.iter().enumerate() {
            assert!(a.end as usize <= IMAGE_PSRAM_AREA.end && !a.is_empty());
            assert!(ranges[..i].iter().all(|b| !overlap(a, b)));
        }
        assert!(ranges.len() > 10, "{}", ranges.len());
        screen.write(b"\x1b[2;1H");
        screen.draw();
        assert!(screen.has_image(0, 0, 0));
    }

    fn damaged_images_leave_the_text_alone(board: &Board) {
        let mut cut = command("a=T,f=100", &RGB_PNG[..600]);
        cut.extend_from_slice(b"text");
        let mut wrong = RGB_PNG.to_vec();
        wrong[100..200].fill(0xFF);
        let mut wrong = command("a=T,f=100", &wrong);
        wrong.extend_from_slice(b"text");
        for output in [
            &cut[..],
            &wrong,
            b"\x1b_Ga=T,f=100;????\x1b\\text",
            b"\x1b_Ga=T,f=24,s=99999,v=99999;AAAA\x1b\\text",
            b"\x1b_Ga=p,i=77\x1b\\text",
            b"\x1b_G\x1b\\text",
            b"\x1b_G;;;\x1b\\text",
            b"\x1b_Gthis,is=not,,=,a=command\x1b\\text",
            b"\x1b_Ga=q,i=1,s=1,v=1,f=24;AAAA\x1b\\text",
        ] {
            let mut screen = Screen::new(board);
            screen.write(output);
            screen.draw();
            assert_eq!(screen.row_text(0), "text", "{}", output.escape_ascii());
            assert_eq!(screen.term.cursor_position(), (4, 0));
        }
        // The rest of an image, whose start came before the snapshot.
        let whole = command("a=T,f=100", RGB_PNG);
        let second = whole.windows(3).rposition(|w| w == START).unwrap();
        let mut screen = Screen::new(board);
        screen.write(&whole[second..]);
        assert!(screen.images.take_wants_snapshot());
        assert!(!screen.images.take_wants_snapshot());
    }

    fn snapshots_bring_their_images(board: &Board) {
        for piece in [1, 100, 4096, SNAPSHOT.len()] {
            let mut screen = Screen::new(board);
            let mut assembler = SnapshotAssembler::new(160 * 1024, Some(0), 0..2 * 1024 * 1024);
            let mut psram = board.psram(2 * 1024 * 1024);
            let mut is_complete = false;
            for piece in SNAPSHOT.chunks(piece) {
                match assembler.push(&mut psram, &mut screen.images, piece).unwrap() {
                    Some(SnapshotEvent::Ready { terminal, history_pending, .. }) => {
                        screen.term = terminal;
                        screen.images.show_listed(&mut screen.term);
                        assert_eq!(screen.term.cursor_position(), (4, 2));
                        is_complete = !history_pending;
                    }
                    Some(SnapshotEvent::Finished { .. }) => is_complete = true,
                    None => {}
                }
            }
            assert!(is_complete);
            screen.write(b"\x1b[?25l");
            screen.draw();
            // Only its last line is still on the screen.
            assert!(screen.has_image(0, 0, 24), "{piece}");
            assert_eq!(screen.row_text(0), "after");
            assert_eq!(screen.row_text(1), "line 0");
            // 40x30 pixels in 80x16: each column twice, and about every second line.
            assert_eq!(screen.row_text(37), "next:");
            assert_eq!(screen.row_text(38), "end");
            for x in 0..80 {
                assert_eq!(screen.pixel(6 * 4 + x, 37 * 8), color_at(x / 2, 0), "column {x}");
            }
            assert!((0..24).all(|y| (0..40).all(|x| screen.pixel(160 + x, 72 + y) == color_at(x, y))));
            // Output goes on, and knows the images.
            screen.write(b"\x1b[20;50H\x1b_Ga=p,i=7\x1b\\");
            screen.draw();
            let shown = (0..30).all(|y| (0..40).all(|x| screen.pixel(49 * 4 + x, 19 * 8 + y) != screen.background()));
            assert!(shown);
        }
    }

    fn full_hd_png_takes_little_memory(board: &Board) {
        // Of which about 4 KiB are for making the commands. The tests of `app` have the limit of a
        // pane with an image.
        const MAX: usize = 60 * 1024;
        let mut screen = Screen::new(board);
        let before = (board.heap_use)().0;
        (board.reset_heap_peak)();
        // As `kitten icat` does it, in as many cells as fit.
        screen.send("a=T,f=100,c=80,r=23", FULL_HD_PNG);
        let used = (board.heap_use)().1 - before;
        assert!(used <= MAX, "{used} bytes of heap");
        screen.draw();
        for (x, y) in [(0, 0), (79, 80), (80, 91), (200, 93), (319, 183)] {
            let blue = x % 80 * 3 + 1;
            let green = u8::from(y >= 92) * 255;
            let near = [blue - 1, blue, blue + 1]
                .map(|b| Rgb { r: (x / 80 * 80) as u8, g: green, b: b as u8 }.to_rgb565());
            assert!(near.contains(&screen.pixel(x, y)), "{x}, {y}: {:#x}", screen.pixel(x, y));
        }
    }

    /// As `yazi` does it.
    fn images_may_have_a_placement_for_each_cell(board: &Board) {
        let gray = |x: usize, y: usize| (x * 3 + y * 5) as u8;
        let color = |x: usize, y: usize| {
            let v = gray(x, y);
            Rgb { r: v, g: v, b: v }.to_rgb565()
        };
        let mut screen = Screen::new(board);
        screen.write(b"\x1b_Ga=t,i=5,f=8,s=320,v=304,m=1;\x1b\\");
        for y in 0..304 {
            let row: Vec<u8> = (0..320).map(|x| gray(x, y)).collect();
            screen.write(format!("\x1b_Gm={};{}\x1b\\", u8::from(y < 303), STANDARD.encode(row)));
        }
        let place = |screen: &mut Screen, col: usize, row: usize| {
            screen.write(format!(
                "\x1b[{};{}H\x1b_Ga=p,i=5,p={},x={},y={},w=4,h=8,c=1,r=1,z=-1,C=1\x1b\\",
                row + 1, col + 1, row * 80 + col + 1, col * 4, row * 8
            ));
        };
        let assert_only_missing = |screen: &mut Screen, is_missing: &dyn Fn(usize, usize) -> bool| {
            screen.draw();
            for (col, row) in (0..38).flat_map(|row| (0..80).map(move |col| (col, row))) {
                let (x, y) = (col * 4, row * 8);
                if is_missing(col, row) {
                    assert!(screen.is_blank(x, y, 4, 8), "{col}, {row}");
                } else {
                    assert_eq!(screen.pixel(x + 1, y + 2), color(x + 1, y + 2), "{col}, {row}");
                    assert_eq!(screen.pixel(x + 3, y + 7), color(x + 3, y + 7), "{col}, {row}");
                }
            }
        };
        (0..38).for_each(|row| (0..80).for_each(|col| place(&mut screen, col, row)));
        assert_eq!(screen.images.placements.len(), 38);
        assert_only_missing(&mut screen, &|_, _| false);

        // Each can still go alone: by its ID, by its place, with its column, and by moving.
        screen.write(b"\x1b_Ga=d,d=i,i=5,p=164\x1b\\\x1b_Ga=d,d=p,x=1,y=1\x1b\\\x1b_Ga=d,d=x,x=80\x1b\\");
        let is_missing = |col, row| matches!((col, row), (3, 2) | (0, 0) | (79, _));
        assert_only_missing(&mut screen, &is_missing);
        screen.write(b"\x1b[39;1H\x1b_Ga=p,i=5,p=170,x=0,y=0,w=4,h=8,c=1,r=1,C=1\x1b\\");
        assert_only_missing(&mut screen, &|col, row| is_missing(col, row) || (col, row) == (9, 2));
        assert_eq!(screen.pixel(1, 38 * 8 + 2), color(1, 2));
        screen.write(b"\x1b_Ga=d,d=I,i=5\x1b\\");
        assert_only_missing(&mut screen, &|_, _| true);
        assert!(screen.images.known.is_empty() && screen.images.placements.is_empty());
    }
}
