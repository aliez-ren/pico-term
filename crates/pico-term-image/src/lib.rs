//! Turns the data of an image into RGB565 pixels in PSRAM as it arrives.
//!
//! An image can be larger than the whole heap, so nothing here holds more of it than one line, one
//! line of the smaller picture made from it, and the 32 KiB that zlib may refer back to.

#![no_std]

extern crate alloc;

use alloc::alloc::alloc_zeroed;
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ops::Range;

use miniz_oxide::inflate::TINFLStatus;
use miniz_oxide::inflate::core::{DecompressorOxide, decompress, inflate_flags};

/// Writes RGB565 pixels, two bytes each with the low one first, to an address. Returns whether
/// there was room.
pub type Write<'a> = dyn FnMut(usize, &[u8]) -> bool + 'a;

/// Largest width and height, as in libghostty-vt.
pub const MAX_DIMENSION: u32 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// Damaged, which other terminals do not show either.
    Invalid,
    /// Fine, but not for this decoder.
    Unsupported,
    OutOfMemory,
}

/// Where the pixels go, and how many there are to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub width: u32,
    pub height: u32,
    pub addr: usize,
}

fn zeros(len: usize) -> Result<Vec<u8>, DecodeError> {
    let mut out = Vec::new();
    out.try_reserve_exact(len).map_err(|_| DecodeError::OutOfMemory)?;
    out.resize(len, 0);
    Ok(out)
}

/// Decodes base64 that arrives in pieces.
#[derive(Default)]
pub struct Base64 {
    bits: u32,
    count: u8,
}

impl Base64 {
    #[must_use]
    pub const fn new() -> Self {
        Self { bits: 0, count: 0 }
    }

    /// Decodes the start of `text` into `out`. Returns how much of each it used.
    pub fn decode(&mut self, text: &[u8], out: &mut [u8]) -> (usize, usize) {
        let (mut read, mut written) = (0, 0);
        while read < text.len() {
            // Four characters are three bytes, if there is nothing else between them.
            if self.count == 0 {
                let whole = text[read..].as_chunks::<4>().0.iter();
                for (&[a, b, c, d], out) in whole.zip(out[written..].as_chunks_mut::<3>().0) {
                    let [a, b, c, d] = [a, b, c, d].map(|c| u32::from(VALUES[usize::from(c)]));
                    if (a | b | c | d) >= 64 {
                        break;
                    }
                    let [_, bytes @ ..] = (a << 18 | b << 12 | c << 6 | d).to_be_bytes();
                    *out = bytes;
                    read += 4;
                    written += 3;
                }
            }
            let Some(&c) = text.get(read) else {
                break;
            };
            let value = VALUES[usize::from(c)];
            if value < 64 {
                if written == out.len() {
                    break;
                }
                self.bits = self.bits << 6 | u32::from(value);
                self.count += 6;
                if self.count >= 8 {
                    self.count -= 8;
                    out[written] = (self.bits >> self.count) as u8;
                    written += 1;
                }
            }
            read += 1;
        }
        (read, written)
    }
}

/// How many bytes there are before one that is not of base64.
#[must_use]
#[inline(never)] // It would be made small instead of fast there.
pub fn base64_len(text: &[u8]) -> usize {
    text.iter().position(|&c| VALUES[usize::from(c)] >= 64).unwrap_or(text.len())
}

/// What the characters of base64 stand for, or 64 for others.
static VALUES: [u8; 256] = {
    let digits = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut values = [64; 256];
    let mut i = 0;
    while i < digits.len() {
        values[digits[i] as usize] = i as u8;
        i += 1;
    }
    values
};

/// zlib, with the last 32 KiB of what it unpacked, or all if that is less.
struct Inflate {
    state: Box<DecompressorOxide>,
    window: Vec<u8>,
    at: usize,
    /// The two bytes before the packed data, as far as they are there.
    header: Vec<u8>,
    done: bool,
}

impl Inflate {
    /// For data that is `len` bytes unpacked.
    fn new(len: usize) -> Result<Self, DecodeError> {
        // Not `Box::default()`, which has all 10 KiB on the stack first, and panics without memory.
        // SAFETY: it consists of integers and an enum whose first variant is 0, and `new` sets all
        // of it to 0 too. The box frees it with the same layout.
        let state = unsafe {
            let ptr = alloc_zeroed(core::alloc::Layout::new::<DecompressorOxide>());
            if ptr.is_null() {
                return Err(DecodeError::OutOfMemory);
            }
            Box::from_raw(ptr.cast::<DecompressorOxide>())
        };
        Ok(Self {
            state,
            window: zeros(len.clamp(1024, 32 * 1024).next_power_of_two())?,
            at: 0,
            header: Vec::new(),
            done: false,
        })
    }

    fn push(
        &mut self,
        mut packed: &[u8],
        mut take: impl FnMut(&[u8]) -> Result<(), DecodeError>,
    ) -> Result<(), DecodeError> {
        // Without the header: it asks for a window of a size that small images do not need.
        const FLAGS: u32 = inflate_flags::TINFL_FLAG_HAS_MORE_INPUT;
        while self.header.len() < 2 {
            let Some((&byte, rest)) = packed.split_first() else {
                return Ok(());
            };
            packed = rest;
            self.header.push(byte);
            if let [method, flags] = self.header[..]
                && (method & 0xF != 8
                    || flags & 0x20 != 0
                    || !u16::from_be_bytes([method, flags]).is_multiple_of(31))
            {
                return Err(DecodeError::Invalid);
            }
        }
        while !self.done {
            let (status, read, written) =
                decompress(&mut self.state, packed, &mut self.window, self.at, FLAGS);
            packed = &packed[read..];
            take(&self.window[self.at..self.at + written])?;
            self.at = (self.at + written) & (self.window.len() - 1);
            match status {
                TINFLStatus::Done => self.done = true,
                TINFLStatus::HasMoreOutput => {}
                TINFLStatus::NeedsMoreInput => break,
                _ => return Err(DecodeError::Invalid),
            }
        }
        Ok(())
    }
}

/// How the bytes of a line make pixels.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Color {
    Gray,
    GrayAlpha,
    Rgb,
    Rgba,
    /// An index into the palette.
    Palette,
}

#[derive(Clone, Copy)]
struct Layout {
    color: Color,
    /// Bits of each channel.
    depth: u8,
}

impl Layout {
    const fn channels(self) -> usize {
        match self.color {
            Color::Gray | Color::Palette => 1,
            Color::GrayAlpha => 2,
            Color::Rgb => 3,
            Color::Rgba => 4,
        }
    }

    const fn row_len(self, width: u32) -> usize {
        (width as usize * self.channels() * self.depth as usize).div_ceil(8)
    }

    /// Bytes from one pixel to the next, for the filters of PNG.
    const fn step(self) -> usize {
        (self.channels() * self.depth as usize).div_ceil(8)
    }
}

/// Makes the picture from lines, each pixel the average of those it stands for.
struct Scaler {
    source: (u32, u32),
    target: Target,
    background: [u8; 3],
    /// For each pixel of the line being made, the sums of red, green and blue, and of how many.
    sums: Vec<[u32; 4]>,
    /// The next line of the source.
    y: u32,
    /// Counts up by `target.height` with each line of the source, and down by `source.1` with each
    /// line that is done.
    phase: u32,
    /// The line being made.
    line: u32,
}

impl Scaler {
    fn new(source: (u32, u32), target: Target, background: [u8; 3]) -> Result<Self, DecodeError> {
        let mut sums = Vec::new();
        sums.try_reserve_exact(target.width as usize).map_err(|_| DecodeError::OutOfMemory)?;
        sums.resize(target.width as usize, [0; 4]);
        Ok(Self { source, target, background, sums, y: 0, phase: 0, line: 0 })
    }

    const fn is_done(&self) -> bool {
        self.y == self.source.1
    }

    /// `add` adds the colors of some pixels of the next line to the sums it gets.
    #[inline(never)] // Its caller would have too few registers for the loops.
    fn push(
        &mut self,
        write: &mut Write,
        mut add: impl FnMut(Range<usize>, [u32; 3]) -> [u32; 3],
    ) -> Result<(), DecodeError> {
        // Of many lines that make one, every other is enough.
        if self.y % 2 == 1 && self.source.1 >= 4 * self.target.height {
            return self.next_line(write);
        }
        for (sum, xs) in self.sums.iter_mut().zip(columns(self.source.0, self.target.width)) {
            let [red, green, blue, count] = *sum;
            let len = xs.len() as u32;
            let [red, green, blue] = add(xs, [red, green, blue]);
            *sum = [red, green, blue, count + len];
        }
        self.next_line(write)
    }

    /// As `push`, for the pixels that most images have.
    #[inline(never)]
    fn push_solid(&mut self, write: &mut Write, pixels: &[[u8; 3]]) -> Result<(), DecodeError> {
        // The sums of a line are made in 16 bits, and the last pixel has no byte after it.
        let is_wide = self.source.0.div_ceil(self.target.width) > 256;
        let Some((_, sums)) = self.sums.split_last_mut().filter(|_| !is_wide) else {
            return self.push(write, |xs, sums| add_each(xs, sums, |x| pixels[x]));
        };
        if self.y % 2 == 1 && self.source.1 >= 4 * self.target.height {
            return self.next_line(write);
        }
        let mut end = 0;
        for (sum, xs) in sums.iter_mut().zip(columns(self.source.0, self.target.width)) {
            let (mut outer, mut green) = (0, 0);
            for pixel in &pixels[xs.clone()] {
                // SAFETY: it is not the last one, so there are four bytes.
                let pixel = u32::from_ne_bytes(unsafe { core::ptr::from_ref(pixel).cast::<[u8; 4]>().read() });
                outer = simd::add_outer(outer, pixel);
                green += pixel >> 8 & 0xFF;
            }
            sum[0] += outer & 0xFFFF;
            sum[1] += green;
            sum[2] += outer >> 16;
            sum[3] += xs.len() as u32;
            end = xs.end;
        }
        if let Some(sum) = self.sums.last_mut() {
            let [red, green, blue] = add_each(end..pixels.len(), [sum[0], sum[1], sum[2]], |x| pixels[x]);
            *sum = [red, green, blue, sum[3] + (pixels.len() - end) as u32];
        }
        self.next_line(write)
    }

    fn next_line(&mut self, write: &mut Write) -> Result<(), DecodeError> {
        self.y += 1;
        self.phase += self.target.height;
        if self.phase >= self.source.1 {
            self.phase -= self.source.1;
            self.write_line(write)?;
        }
        Ok(())
    }

    fn write_line(&mut self, write: &mut Write) -> Result<(), DecodeError> {
        let mut addr = self.target.addr + (self.line * self.target.width) as usize * 2;
        for sums in self.sums.chunks_mut(32) {
            let mut bytes = [0; 64];
            for (sum, out) in sums.iter_mut().zip(bytes.as_chunks_mut::<2>().0) {
                let [r, g, b, count] = core::mem::take(sum);
                let mean = |sum: u32| ((sum + count / 2) / count.max(1)) as u16;
                *out = ((mean(r) & 0xF8) << 8 | (mean(g) & 0xFC) << 3 | mean(b) >> 3).to_le_bytes();
            }
            let bytes = &bytes[..sums.len() * 2];
            if !write(addr, bytes) {
                return Err(DecodeError::OutOfMemory);
            }
            addr += bytes.len();
        }
        self.line += 1;
        Ok(())
    }
}

/// Which of `width` columns make each of `cols`, which are not more.
fn columns(width: u32, cols: u32) -> impl Iterator<Item = Range<usize>> {
    let (whole, part) = (width / cols, width % cols);
    let (mut x, mut phase) = (0, 0);
    (0..cols).map(move |_| {
        let start = x;
        x += whole as usize;
        phase += part;
        if phase >= cols {
            phase -= cols;
            x += 1;
        }
        start..x
    })
}

/// Puts lines together from bytes, and makes pixels of them.
struct Rows {
    scaler: Scaler,
    layout: Layout,
    /// Lines start with the number of a filter.
    filtered: bool,
    filter: u8,
    /// The line so far, and what is left of the one before it.
    row: Vec<u8>,
    at: usize,
    /// What the filters need of the line before, for the pixel to the left.
    above_left: [u8; 8],
    palette: Vec<[u8; 4]>,
    /// This gray or color is transparent.
    clear: Option<[u8; 3]>,
}

impl Rows {
    fn push(&mut self, write: &mut Write, mut bytes: &[u8]) -> Result<(), DecodeError> {
        while !bytes.is_empty() && !self.scaler.is_done() {
            if self.filtered && self.at == 0 {
                self.filter = bytes[0];
                if self.filter > 4 {
                    return Err(DecodeError::Invalid);
                }
                self.above_left = [0; 8];
                bytes = &bytes[1..];
                // The line itself starts at 1, so that 0 is before the filter.
                self.at = 1;
                continue;
            }
            let start = self.at - usize::from(self.filtered);
            let n = bytes.len().min(self.row.len() - start);
            let (now, rest) = bytes.split_at(n);
            bytes = rest;
            if self.filtered {
                self.unfilter(start, now);
            } else {
                self.row[start..start + n].copy_from_slice(now);
            }
            self.at += n;
            if start + n == self.row.len() {
                self.at = 0;
                self.finish_row(write)?;
            }
        }
        Ok(())
    }

    fn unfilter(&mut self, start: usize, bytes: &[u8]) {
        match (self.filter, self.layout.step()) {
            (0, _) => self.row[start..start + bytes.len()].copy_from_slice(bytes),
            (2, _) => add(&mut self.row[start..start + bytes.len()], bytes),
            (_, 3) => self.unfilter_pixels::<3>(start, bytes),
            (_, 4) => self.unfilter_pixels::<4>(start, bytes),
            _ => self.unfilter_bytes(start, bytes),
        }
    }

    /// For the filters that need the pixel to the left, of `STEP` bytes: 3 or 4.
    #[inline(never)]
    fn unfilter_pixels<const STEP: usize>(&mut self, start: usize, bytes: &[u8]) {
        // The rest of a pixel that is there in part.
        let (first, bytes) = bytes.split_at(bytes.len().min((STEP - start % STEP) % STEP));
        self.unfilter_bytes(start, first);
        let start = start + first.len();
        // Each pixel is read as four bytes, of which the last one may be of the next pixel.
        let Some(more) = bytes.len().checked_sub(4) else {
            return self.unfilter_bytes(start, bytes);
        };
        let count = more / STEP + 1;
        let mut left = [0; 4];
        if start > 0 {
            left[..STEP].copy_from_slice(&self.row[start - STEP..start]);
        }
        let mut above_left = [0; 4];
        above_left[..STEP].copy_from_slice(&self.above_left[..STEP]);
        let (left, mut above_left) = (u32::from_le_bytes(left), u32::from_le_bytes(above_left));
        let row = &mut self.row[start..start + bytes.len()];
        match self.filter {
            1 => unfilter_words::<STEP>(row, bytes, count, left, |left, _| left),
            3 => unfilter_words::<STEP>(row, bytes, count, left, simd::mean),
            _ => unfilter_words::<STEP>(row, bytes, count, left, |left, above| {
                simd::paeth(left, above, core::mem::replace(&mut above_left, above))
            }),
        }
        self.above_left[..STEP].copy_from_slice(&above_left.to_le_bytes()[..STEP]);
        self.unfilter_bytes(start + count * STEP, &bytes[count * STEP..]);
    }

    fn unfilter_bytes(&mut self, start: usize, bytes: &[u8]) {
        let step = self.layout.step();
        for (i, &byte) in (start..).zip(bytes) {
            let left = if i >= step { self.row[i - step] } else { 0 };
            let above = self.row[i];
            let above_left = core::mem::replace(&mut self.above_left[i % step], above);
            let guess = match self.filter {
                0 => 0,
                1 => left,
                2 => above,
                3 => left.midpoint(above),
                _ => paeth(left.into(), above.into(), above_left.into()) as u8,
            };
            self.row[i] = byte.wrapping_add(guess);
        }
    }

    fn finish_row(&mut self, write: &mut Write) -> Result<(), DecodeError> {
        let (row, clear) = (&self.row[..], self.clear);
        let below = self.scaler.background;
        let depth = usize::from(self.layout.depth);
        // Of 16 bits, the first 8 are enough.
        let wide = depth / 8;
        let solid = |rgb: [u8; 3]| if clear == Some(rgb) { below } else { rgb };
        let small = |x: usize| {
            let bit = x * depth;
            row[bit / 8] >> (8 - depth - bit % 8) & (0xFF >> (8 - depth))
        };
        let scaler = &mut self.scaler;
        match self.layout.color {
            // Most images are one of these two.
            Color::Rgb if depth == 8 && clear.is_none() => {
                let pixels = row.as_chunks::<3>().0;
                scaler.push_solid(write, pixels)
            }
            Color::Rgba if depth == 8 => {
                let pixels = row.as_chunks::<4>().0;
                scaler.push(write, |xs, sums| add_clear(&pixels[xs], sums, below))
            }
            Color::Rgb => scaler.push(write, |xs, sums| {
                add_each(xs, sums, |x| {
                    let at = x * 3 * wide;
                    solid([row[at], row[at + wide], row[at + 2 * wide]])
                })
            }),
            Color::Rgba => scaler.push(write, |xs, sums| {
                add_each(xs, sums, |x| {
                    let at = x * 4 * wide;
                    mix([row[at], row[at + wide], row[at + 2 * wide], row[at + 3 * wide]], below)
                })
            }),
            Color::GrayAlpha => scaler.push(write, |xs, sums| {
                add_each(xs, sums, |x| {
                    let at = x * 2 * wide;
                    mix([row[at], row[at], row[at], row[at + wide]], below)
                })
            }),
            Color::Gray => scaler.push(write, |xs, sums| {
                add_each(xs, sums, |x| {
                    solid([if wide > 0 { row[x * wide] } else { small(x) * (255 / (0xFF >> (8 - depth))) }; 3])
                })
            }),
            Color::Palette => {
                let palette = &self.palette;
                scaler.push(write, |xs, sums| {
                    add_each(xs, sums, |x| {
                        let index = if depth == 8 { row[x] } else { small(x) };
                        mix(palette.get(usize::from(index)).copied().unwrap_or([0, 0, 0, 255]), below)
                    })
                })
            }
        }
    }
}

/// The color of a pixel that may be transparent, on a background.
fn mix([r, g, b, alpha]: [u8; 4], below: [u8; 3]) -> [u8; 3] {
    if alpha == 255 {
        return [r, g, b];
    }
    let mix = |color: u8, below: u8| {
        let (color, below, alpha) = (u32::from(color), u32::from(below), u32::from(alpha));
        ((color * alpha + below * (255 - alpha) + 127) / 255) as u8
    };
    [mix(r, below[0]), mix(g, below[1]), mix(b, below[2])]
}

fn add_each(xs: Range<usize>, sums: [u32; 3], color: impl Fn(usize) -> [u8; 3]) -> [u32; 3] {
    let [mut red, mut green, mut blue] = sums;
    for [r, g, b] in xs.map(color) {
        red += u32::from(r);
        green += u32::from(g);
        blue += u32::from(b);
    }
    [red, green, blue]
}

fn add_clear(pixels: &[[u8; 4]], [mut red, mut green, mut blue]: [u32; 3], below: [u8; 3]) -> [u32; 3] {
    for &pixel in pixels {
        let [r, g, b] = if pixel[3] == 255 { [pixel[0], pixel[1], pixel[2]] } else { mix(pixel, below) };
        red += u32::from(r);
        green += u32::from(g);
        blue += u32::from(b);
    }
    [red, green, blue]
}

/// Adds `bytes` to those of `row`.
fn add(row: &mut [u8], bytes: &[u8]) {
    let (row, last_row) = row.as_chunks_mut::<4>();
    let (bytes, last_bytes) = bytes.as_chunks::<4>();
    for (row, bytes) in row.iter_mut().zip(bytes) {
        *row = simd::add(u32::from_ne_bytes(*row), u32::from_ne_bytes(*bytes)).to_ne_bytes();
    }
    for (row, byte) in last_row.iter_mut().zip(last_bytes) {
        *row = row.wrapping_add(*byte);
    }
}

/// Instructions of the Cortex-M33 for four bytes at once, which Rust only has as assembly. They need the
/// `target-cpu` in firmware/.cargo/config.toml.
mod simd {
    use core::arch::asm;

    pub fn add(a: u32, b: u32) -> u32 {
        let sum;
        // SAFETY: it only changes the register and flags.
        unsafe {
            asm!("uadd8 {}, {}, {}", out(reg) sum, in(reg) a, in(reg) b,
                options(pure, nomem, nostack));
        }
        sum
    }

    /// Rounded down.
    pub fn mean(a: u32, b: u32) -> u32 {
        let mean;
        // SAFETY: it only changes the register.
        unsafe {
            asm!("uhadd8 {}, {}, {}", out(reg) mean, in(reg) a, in(reg) b,
                options(pure, nomem, nostack));
        }
        mean
    }

    /// As [`super::paeth`]. With `c` between the other two, `low` is as far from the sum as `high`
    /// is from `c`, and the other way round. So `low` is closest if twice that is not more than
    /// from `low` to `c`. Where `c` is not between them, one of the two is 0, which is right too.
    pub fn paeth(a: u32, b: u32, c: u32) -> u32 {
        let guess;
        // SAFETY: it only changes registers and flags.
        unsafe {
            asm!(
                // `sel` takes the bytes of the first one where the last `usub8` was not negative.
                "usub8 {t}, {a}, {b}",
                "sel {high}, {a}, {b}",
                "sel {low}, {b}, {a}",
                "uqsub8 {from_low}, {c}, {low}",
                "uqsub8 {from_high}, {high}, {c}",
                "uqadd8 {t}, {from_high}, {from_high}",
                "usub8 {t}, {from_low}, {t}",
                "sel {low}, {low}, {c}",
                "uqadd8 {t}, {from_low}, {from_low}",
                "usub8 {t}, {from_high}, {t}",
                "sel {low}, {high}, {low}",
                a = in(reg) a, b = in(reg) b, c = in(reg) c,
                t = out(reg) _, high = out(reg) _, low = out(reg) guess,
                from_low = out(reg) _, from_high = out(reg) _,
                options(pure, nomem, nostack)
            );
        }
        guess
    }

    /// Adds the first and the third byte of `pixel` to the halves of `sums`.
    pub fn add_outer(sums: u32, pixel: u32) -> u32 {
        let sum;
        // SAFETY: it only changes the register.
        unsafe {
            asm!("uxtab16 {}, {}, {}", out(reg) sum, in(reg) sums, in(reg) pixel,
                options(pure, nomem, nostack, preserves_flags));
        }
        sum
    }
}

/// Undoes a filter for `count` pixels, all colors of one at once. `guess` gets the pixel to the left
/// and the one above.
#[inline(always)]
#[allow(clippy::inline_always)] // It is one loop for each filter.
fn unfilter_words<const STEP: usize>(
    row: &mut [u8],
    bytes: &[u8],
    count: usize,
    mut left: u32,
    mut guess: impl FnMut(u32, u32) -> u32,
) {
    // The bytes that are of the pixel.
    let mask = u32::MAX >> (32 - 8 * STEP);
    assert!(count > 0 && (count - 1) * STEP + 4 <= row.len().min(bytes.len()));
    for i in 0..count {
        // SAFETY: four bytes from here on are in both, as asserted.
        unsafe {
            let at = row.as_mut_ptr().add(i * STEP).cast::<[u8; 4]>();
            let above = u32::from_ne_bytes(at.read());
            let byte = u32::from_ne_bytes(bytes.as_ptr().add(i * STEP).cast::<[u8; 4]>().read());
            left = simd::add(guess(left, above), byte);
            at.write((left & mask | above & !mask).to_ne_bytes());
        }
    }
}

/// The one of the three that is closest to `left + above - above_left`.
fn paeth(left: u32, above: u32, above_left: u32) -> u32 {
    let (low, high) = (left.min(above), left.max(above));
    // How far it is from each depends only on where this is.
    let middle = (3 * above_left).cast_signed() - (left + above).cast_signed();
    let guess = if high.cast_signed() <= middle { low } else { above_left };
    if middle <= low.cast_signed() { high } else { guess }
}

/// The parts of a PNG file.
enum Png {
    Signature,
    /// The length and the name of a chunk.
    Header,
    /// A chunk that is read as a whole.
    Chunk { name: [u8; 4], len: usize },
    /// The rest of a chunk: pixels, or a checksum or something else without a meaning here.
    Rest { left: usize, is_pixels: bool },
    End,
}

const CHECKSUM: Png = Png::Rest { left: 4, is_pixels: false };

/// The formats of the Kitty graphics protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Png,
    Gray,
    GrayAlpha,
    Rgb,
    Rgba,
}

pub struct Decoder {
    /// `None` for formats without one.
    png: Option<Png>,
    /// A part of a PNG file that has not arrived as a whole.
    part: Vec<u8>,
    inflate: Option<Inflate>,
    rows: Option<Rows>,
    background: [u8; 3],
}

impl Decoder {
    /// `size` is that of an image without a header. `place` gets the size and returns where to put
    /// the pixels. Transparent ones get the color of `background`.
    pub fn new(
        format: Format,
        size: (u32, u32),
        zlib: bool,
        background: [u8; 3],
        place: &mut dyn FnMut((u32, u32)) -> Option<Target>,
    ) -> Result<Self, DecodeError> {
        let mut decoder = Self {
            png: None,
            part: Vec::new(),
            inflate: None,
            rows: None,
            background,
        };
        let color = match format {
            Format::Png => {
                decoder.png = Some(Png::Signature);
                return if zlib { Err(DecodeError::Unsupported) } else { Ok(decoder) };
            }
            Format::Gray => Color::Gray,
            Format::GrayAlpha => Color::GrayAlpha,
            Format::Rgb => Color::Rgb,
            Format::Rgba => Color::Rgba,
        };
        decoder.start(size, Layout { color, depth: 8 }, zlib, place)?;
        Ok(decoder)
    }

    fn start(
        &mut self,
        size: (u32, u32),
        layout: Layout,
        zlib: bool,
        place: &mut dyn FnMut((u32, u32)) -> Option<Target>,
    ) -> Result<(), DecodeError> {
        let (width, height) = size;
        if !(1..=MAX_DIMENSION).contains(&width) || !(1..=MAX_DIMENSION).contains(&height) {
            return Err(DecodeError::Invalid);
        }
        let target = place(size).ok_or(DecodeError::OutOfMemory)?;
        let filtered = self.png.is_some();
        let row = zeros(layout.row_len(width))?;
        if zlib {
            let len = (row.len() + usize::from(filtered)).saturating_mul(height as usize);
            self.inflate = Some(Inflate::new(len)?);
        }
        self.rows = Some(Rows {
            scaler: Scaler::new(size, target, self.background)?,
            layout,
            filtered,
            filter: 0,
            row,
            at: 0,
            above_left: [0; 8],
            palette: Vec::new(),
            clear: None,
        });
        Ok(())
    }

    /// Whether all pixels are there.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.rows.as_ref().is_some_and(|rows| rows.scaler.is_done())
    }

    pub fn push(
        &mut self,
        write: &mut Write,
        mut bytes: &[u8],
        place: &mut dyn FnMut((u32, u32)) -> Option<Target>,
    ) -> Result<(), DecodeError> {
        while !bytes.is_empty() {
            let Some(png) = &mut self.png else {
                return self.pixels(write, bytes);
            };
            let whole = match png {
                Png::Signature | Png::Header => 8,
                Png::Chunk { len, .. } => *len,
                &mut Png::Rest { left, is_pixels } => {
                    let (now, rest) = bytes.split_at(bytes.len().min(left));
                    bytes = rest;
                    *png = match left - now.len() {
                        0 if is_pixels => CHECKSUM,
                        0 => Png::Header,
                        left => Png::Rest { left, is_pixels },
                    };
                    if is_pixels {
                        self.pixels(write, now)?;
                    }
                    continue;
                }
                Png::End => return Ok(()),
            };
            let n = bytes.len().min(whole - self.part.len());
            self.part.try_reserve(n).map_err(|_| DecodeError::OutOfMemory)?;
            self.part.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            if self.part.len() == whole {
                let part = core::mem::take(&mut self.part);
                self.png = Some(self.png_part(&part, place)?);
            }
        }
        Ok(())
    }

    fn pixels(&mut self, write: &mut Write, bytes: &[u8]) -> Result<(), DecodeError> {
        let rows = self.rows.as_mut().ok_or(DecodeError::Invalid)?;
        match &mut self.inflate {
            Some(inflate) => inflate.push(bytes, |bytes| rows.push(write, bytes)),
            None => rows.push(write, bytes),
        }
    }

    /// Reads a part of a PNG file and returns what comes after it.
    fn png_part(
        &mut self,
        part: &[u8],
        place: &mut dyn FnMut((u32, u32)) -> Option<Target>,
    ) -> Result<Png, DecodeError> {
        let u32_at = |at: usize| u32::from_be_bytes([part[at], part[at + 1], part[at + 2], part[at + 3]]);
        match self.png {
            Some(Png::Signature) if part == b"\x89PNG\r\n\x1a\n" => Ok(Png::Header),
            Some(Png::Header) => {
                let len = u32_at(0) as usize;
                let name = [part[4], part[5], part[6], part[7]];
                let has_header = self.rows.is_some();
                Ok(match &name {
                    b"IHDR" if !has_header && len == 13 => Png::Chunk { name, len },
                    _ if !has_header => return Err(DecodeError::Invalid),
                    b"PLTE" | b"tRNS" if (1..=768).contains(&len) => Png::Chunk { name, len },
                    b"IDAT" if len > 0 => Png::Rest { left: len, is_pixels: true },
                    b"IEND" => Png::End,
                    _ => Png::Rest { left: len.saturating_add(4), is_pixels: false },
                })
            }
            Some(Png::Chunk { name, .. }) => {
                if &name == b"IHDR" {
                    let color = match part[9] {
                        0 => Color::Gray,
                        2 => Color::Rgb,
                        3 => Color::Palette,
                        4 => Color::GrayAlpha,
                        6 => Color::Rgba,
                        _ => return Err(DecodeError::Invalid),
                    };
                    let depth = part[8];
                    let is_valid = match color {
                        Color::Gray => matches!(depth, 1 | 2 | 4 | 8 | 16),
                        Color::Palette => matches!(depth, 1 | 2 | 4 | 8),
                        _ => matches!(depth, 8 | 16),
                    };
                    if !is_valid {
                        return Err(DecodeError::Invalid);
                    }
                    // Interlaced: the lines of seven small images, one after the other.
                    if part[12] != 0 {
                        return Err(DecodeError::Unsupported);
                    }
                    self.start((u32_at(0), u32_at(4)), Layout { color, depth }, true, place)?;
                } else if let Some(rows) = &mut self.rows {
                    rows.read_colors(name, part)?;
                }
                Ok(CHECKSUM)
            }
            _ => Err(DecodeError::Invalid),
        }
    }
}

impl Rows {
    /// Reads the palette, or what is transparent.
    fn read_colors(&mut self, name: [u8; 4], part: &[u8]) -> Result<(), DecodeError> {
        if &name == b"PLTE" {
            let colors = part.as_chunks::<3>().0;
            self.palette.clear();
            self.palette.try_reserve_exact(colors.len()).map_err(|_| DecodeError::OutOfMemory)?;
            self.palette.extend(colors.iter().map(|&[r, g, b]| [r, g, b, 255]));
            return Ok(());
        }
        // A color has 16 bits for each channel, with as many of them in use as the pixels have.
        let depth = usize::from(self.layout.depth);
        let channel = |i: usize| match part.get(2 * i..2 * i + 2) {
            Some(&[high, _]) if depth == 16 => high,
            Some(&[_, low]) if depth == 8 => low,
            Some(&[_, low]) => (low & (0xFF >> (8 - depth))) * (255 / (0xFF >> (8 - depth))),
            _ => 0,
        };
        match self.layout.color {
            Color::Palette => {
                for (color, &alpha) in self.palette.iter_mut().zip(part) {
                    color[3] = alpha;
                }
            }
            Color::Gray => self.clear = Some([channel(0); 3]),
            Color::Rgb => self.clear = Some([channel(0), channel(1), channel(2)]),
            Color::GrayAlpha | Color::Rgba => {}
        }
        Ok(())
    }
}
