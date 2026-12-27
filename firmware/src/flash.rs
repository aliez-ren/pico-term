//! Makes reads from the flash as fast as programs with the Pico SDK have them. All code runs from
//! there, through a cache of 16 KiB.

use core::ptr::{read_volatile, write_volatile};

/// The boot ROM leaves the flash at 50 MHz, and sends the command again with each read. This is what
/// `boot2_w25q080.S` of the Pico SDK sets for the Pico 2 W: 75 MHz, and only the first read has a
/// command.
///
/// To be called before Core 1 starts. The boot ROM and its functions for the flash end this by
/// themselves, so it is only for this run.
pub fn speed_up() {
    cortex_m::interrupt::free(|_| unsafe { set_read_mode() });
}

/// In RAM, as the flash cannot be read halfway through. So this may not call anything either, which
/// `scripts/build-uf2.sh` checks.
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
unsafe extern "C" fn set_read_mode() {
    const QMI: usize = 0x400D_0000;
    const M0_TIMING: *mut u32 = (QMI + 0x0C) as *mut u32;
    const M0_RFMT: *mut u32 = (QMI + 0x10) as *mut u32;
    const M0_RCMD: *mut u32 = (QMI + 0x14) as *mut u32;
    const FLASH_UNCACHED: *const u32 = 0x1400_0000 as *const u32;

    /// 150 MHz / 2, sampled two half cycles later, and select stays on for a moment after a read.
    const TIMING: u32 = 1 << 30 | 2 << 8 | 2;
    const QUAD_READ: u32 = 0xEB;
    /// Has the flash take the next read without a command.
    const CONTINUOUS: u32 = 0xA0;
    const PREFIX: u32 = 1 << 12;
    /// Four lines for all but the command, eight bits of mode and four cycles to wait.
    const FORMAT: u32 = 4 << 16 | 2 << 14 | 2 << 8 | 2 << 6 | 2 << 4 | 2 << 2;

    unsafe {
        // Otherwise the boot ROM found that this flash cannot do it.
        if read_volatile(M0_RCMD) & 0xFF != QUAD_READ || read_volatile(M0_RFMT) != FORMAT | PREFIX {
            return;
        }
        write_volatile(M0_TIMING, TIMING);
        write_volatile(M0_RCMD, CONTINUOUS << 8 | QUAD_READ);
        write_volatile(M0_RFMT, FORMAT | PREFIX);
        cortex_m::asm::dsb();
        // The one with the command.
        read_volatile(FLASH_UNCACHED);
        write_volatile(M0_RFMT, FORMAT);
        cortex_m::asm::dsb();
    }
}
