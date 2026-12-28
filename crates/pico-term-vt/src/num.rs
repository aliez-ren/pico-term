//! Numbers in smaller types, without a panic for those that do not fit.

/// `usize` has 32 bits on the RP2350, so nothing is lost. Inline, as code in RAM uses it while the
/// flash cannot be read.
#[inline(always)]
#[must_use]
#[expect(clippy::inline_always, reason = "see above")]
#[expect(clippy::cast_possible_truncation, reason = "checked for the target")]
pub const fn to_u32(n: usize) -> u32 {
    const { assert!(usize::BITS <= u32::BITS) };
    n as u32
}

/// The largest `u16` for all that do not fit.
#[inline]
#[must_use]
#[expect(clippy::cast_possible_truncation, reason = "checked")]
pub const fn to_u16(n: usize) -> u16 {
    if n > u16::MAX as usize { u16::MAX } else { n as u16 }
}

/// The largest `u8` for all that do not fit.
#[inline]
#[must_use]
#[expect(clippy::cast_possible_truncation, reason = "checked")]
pub const fn to_u8(n: usize) -> u8 {
    if n > u8::MAX as usize { u8::MAX } else { n as u8 }
}
