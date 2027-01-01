//! Clears memory with eight words at a time. The one that Rust brings takes two, and the terminal clears a page
//! each time one is full of lines.

#![expect(unsafe_code, reason = "the compiler calls it by this name")]

use core::arch::naked_asm;

/// For memory that starts at a whole word. `__aeabi_memclr` also gets here, with all but the first bytes.
#[unsafe(naked)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __aeabi_memclr4(start: *mut u32, len: usize) {
    naked_asm!(
        "movs r2, #0",
        "subs r1, #32",
        "blo 3f",
        "push {{r4-r8, lr}}",
        "mov r3, r2",
        "mov r4, r2",
        "mov r5, r2",
        "mov r6, r2",
        "mov r7, r2",
        "mov r8, r2",
        "mov r12, r2",
        ".p2align 3",
        "2:",
        "subs r1, #32",
        "stmia r0!, {{r2-r8, r12}}",
        "bhs 2b",
        "pop {{r4-r8, lr}}",
        // The bits of what is left say how much that is, from 16 down to 1.
        "3:",
        "lsls r3, r1, #28",
        "itt cs",
        "strdcs r2, r2, [r0], #8",
        "strdcs r2, r2, [r0], #8",
        "it mi",
        "strdmi r2, r2, [r0], #8",
        "lsls r3, r1, #30",
        "it cs",
        "strcs r2, [r0], #4",
        "it mi",
        "strhmi r2, [r0], #2",
        "lsls r3, r1, #31",
        "it mi",
        "strbmi r2, [r0]",
        "bx lr",
    )
}

/// For memory that starts at two whole words.
#[unsafe(naked)]
#[unsafe(no_mangle)]
unsafe extern "C" fn __aeabi_memclr8(start: *mut u64, len: usize) {
    naked_asm!("b {}", sym __aeabi_memclr4)
}
