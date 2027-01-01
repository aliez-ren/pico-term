//! Numbers modulo 2^255 - 19 in eight words, the lowest one first, for processors with `umaal`. That
//! multiplies two words and adds two others, which always fits in two words, so there is no carry to keep.
//!
//! All of this takes any 256 bits, and returns some that are right modulo 2^255 - 19, but maybe not the
//! smallest. It takes the same time for all numbers: there are no branches, and no addresses that depend on
//! them.

use core::arch::naked_asm;
use core::mem::MaybeUninit;

pub type Words = [u32; 8];

/// Calls one of the functions below, which write all of the result.
#[inline]
fn call(
    function: unsafe extern "C" fn(*mut Words, *const Words, *const Words),
    a: &Words,
    b: &Words,
) -> Words {
    let mut result = MaybeUninit::uninit();
    // SAFETY: they read `a` and `b`, and write the whole result.
    unsafe {
        function(result.as_mut_ptr(), a, b);
        result.assume_init()
    }
}

#[inline]
pub fn mul(a: &Words, b: &Words) -> Words {
    call(mul_words, a, b)
}

#[inline]
pub fn add(a: &Words, b: &Words) -> Words {
    call(add_words, a, b)
}

#[inline]
pub fn sub(a: &Words, b: &Words) -> Words {
    call(sub_words, a, b)
}

/// Four words of `a`, in r3 to r6, times the word of `b` at `$at`. `$w0` to `$w3` are what the words before
/// it left for these places, and `$carry` what the memory has for the first. That one is done then, and goes
/// to `$to`. The others and `$carry` are for the next word.
macro_rules! row {
    ($at:literal, $to:literal, $w0:literal, $w1:literal, $w2:literal, $w3:literal, $carry:literal) => {
        concat!(
            "ldr r12, [r2, #",
            $at,
            "]\n",
            "umaal ",
            $w0,
            ", ",
            $carry,
            ", r3, r12\n",
            "umaal ",
            $w1,
            ", ",
            $carry,
            ", r4, r12\n",
            "umaal ",
            $w2,
            ", ",
            $carry,
            ", r5, r12\n",
            "umaal ",
            $w3,
            ", ",
            $carry,
            ", r6, r12\n",
            "str ",
            $w0,
            ", [sp, #",
            $to,
            "]\n",
        )
    };
}

#[unsafe(naked)]
unsafe extern "C" fn mul_words(result: *mut Words, a: *const Words, b: *const Words) {
    naked_asm!(
        "push {{r0, r4-r11, lr}}",
        "sub sp, #64",
        // The lower half of `a` times `b`: twelve words.
        "ldm r1!, {{r3-r6}}",
        "mov r7, #0",
        "mov r8, #0",
        "mov r9, #0",
        "mov r10, #0",
        "mov r11, #0",
        row!("0", "0", "r7", "r8", "r9", "r10", "r11"),
        "mov r7, #0",
        row!("4", "4", "r8", "r9", "r10", "r11", "r7"),
        "mov r8, #0",
        row!("8", "8", "r9", "r10", "r11", "r7", "r8"),
        "mov r9, #0",
        row!("12", "12", "r10", "r11", "r7", "r8", "r9"),
        "mov r10, #0",
        row!("16", "16", "r11", "r7", "r8", "r9", "r10"),
        "mov r11, #0",
        row!("20", "20", "r7", "r8", "r9", "r10", "r11"),
        "mov r7, #0",
        row!("24", "24", "r8", "r9", "r10", "r11", "r7"),
        "mov r8, #0",
        row!("28", "28", "r9", "r10", "r11", "r7", "r8"),
        // The last four words.
        "strd r10, r11, [sp, #32]",
        "strd r7, r8, [sp, #40]",
        // The upper half, four words further up, with what is there already.
        "ldm r1, {{r3-r6}}",
        "mov r7, #0",
        "mov r8, #0",
        "mov r9, #0",
        "mov r10, #0",
        "ldr r11, [sp, #16]",
        row!("0", "16", "r7", "r8", "r9", "r10", "r11"),
        "ldr r7, [sp, #20]",
        row!("4", "20", "r8", "r9", "r10", "r11", "r7"),
        "ldr r8, [sp, #24]",
        row!("8", "24", "r9", "r10", "r11", "r7", "r8"),
        "ldr r9, [sp, #28]",
        row!("12", "28", "r10", "r11", "r7", "r8", "r9"),
        "ldr r10, [sp, #32]",
        row!("16", "32", "r11", "r7", "r8", "r9", "r10"),
        "ldr r11, [sp, #36]",
        row!("20", "36", "r7", "r8", "r9", "r10", "r11"),
        "ldr r7, [sp, #40]",
        row!("24", "40", "r8", "r9", "r10", "r11", "r7"),
        "ldr r8, [sp, #44]",
        row!("28", "44", "r9", "r10", "r11", "r7", "r8"),
        // The last four words are r10, r11, r7 and r8. 2^256 is 38, so the upper eight words times that go
        // to the lower ones.
        "mov r9, #0",
        "mov r12, #38",
        "add lr, sp, #32",
        "ldm lr, {{r4, r5, r6, lr}}",
        "ldm sp, {{r0-r3}}",
        "umaal r0, r9, r4, r12",
        "umaal r1, r9, r5, r12",
        "umaal r2, r9, r6, r12",
        "umaal r3, r9, lr, r12",
        "add lr, sp, #16",
        "ldm lr, {{r4, r5, r6, lr}}",
        "umaal r4, r9, r10, r12",
        "umaal r5, r9, r11, r12",
        "umaal r6, r9, r7, r12",
        "umaal lr, r9, r8, r12",
        // What is left above 2^255, which is 19, is small. So nothing gets that far again.
        "lsls lr, lr, #1",
        "adc r9, r9, r9",
        "lsr lr, lr, #1",
        "mov r12, #19",
        "mul r9, r9, r12",
        "adds r0, r0, r9",
        "adcs r1, r1, #0",
        "adcs r2, r2, #0",
        "adcs r3, r3, #0",
        "adcs r4, r4, #0",
        "adcs r5, r5, #0",
        "adcs r6, r6, #0",
        "adc lr, lr, #0",
        "add sp, #64",
        "pop {{r12}}",
        "stm r12, {{r0-r6, lr}}",
        "pop {{r4-r11, pc}}",
    )
}

#[unsafe(naked)]
unsafe extern "C" fn add_words(result: *mut Words, a: *const Words, b: *const Words) {
    naked_asm!(
        "push {{r4-r11, lr}}",
        "ldm r1, {{r3-r10}}",
        "ldrd r11, r12, [r2]",
        "adds r3, r3, r11",
        "adcs r4, r4, r12",
        "ldrd r11, r12, [r2, #8]",
        "adcs r5, r5, r11",
        "adcs r6, r6, r12",
        "ldrd r11, r12, [r2, #16]",
        "adcs r7, r7, r11",
        "adcs r8, r8, r12",
        "ldrd r11, r12, [r2, #24]",
        "adcs r9, r9, r11",
        "adcs r10, r10, r12",
        // What is above 2^255 times 19, as in `mul_words`.
        "mov r11, #0",
        "adc r11, r11, #0",
        "lsls r10, r10, #1",
        "adc r11, r11, r11",
        "lsr r10, r10, #1",
        "mov r12, #19",
        "mul r11, r11, r12",
        "adds r3, r3, r11",
        "adcs r4, r4, #0",
        "adcs r5, r5, #0",
        "adcs r6, r6, #0",
        "adcs r7, r7, #0",
        "adcs r8, r8, #0",
        "adcs r9, r9, #0",
        "adc r10, r10, #0",
        "stm r0, {{r3-r10}}",
        "pop {{r4-r11, pc}}",
    )
}

#[unsafe(naked)]
unsafe extern "C" fn sub_words(result: *mut Words, a: *const Words, b: *const Words) {
    naked_asm!(
        "push {{r4-r11, lr}}",
        "ldm r1, {{r3-r10}}",
        "ldrd r11, r12, [r2]",
        "subs r3, r3, r11",
        "sbcs r4, r4, r12",
        "ldrd r11, r12, [r2, #8]",
        "sbcs r5, r5, r11",
        "sbcs r6, r6, r12",
        "ldrd r11, r12, [r2, #16]",
        "sbcs r7, r7, r11",
        "sbcs r8, r8, r12",
        "ldrd r11, r12, [r2, #24]",
        "sbcs r9, r9, r11",
        "sbcs r10, r10, r12",
        // -1 if `b` was larger: 2^256 is missing then. With `top` for the highest bit, this is the other 255
        // bits and (top + 2 * r11) * 2^255, so those and 2^255 - 19 * (1 - top - 2 * r11). That is never
        // below 0.
        "sbc r11, r11, r11",
        "mvn r12, r10",
        "lsr r12, r12, #31",
        "sub r12, r12, r11, lsl #1",
        "mov r11, #19",
        "mul r12, r12, r11",
        "orr r10, r10, #0x80000000",
        "subs r3, r3, r12",
        "sbcs r4, r4, #0",
        "sbcs r5, r5, #0",
        "sbcs r6, r6, #0",
        "sbcs r7, r7, #0",
        "sbcs r8, r8, #0",
        "sbcs r9, r9, #0",
        "sbc r10, r10, #0",
        "stm r0, {{r3-r10}}",
        "pop {{r4-r11, pc}}",
    )
}
