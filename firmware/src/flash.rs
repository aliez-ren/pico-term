//! Makes reads from the flash as fast as programs with the Pico SDK have them. All code runs from
//! there, through a cache of 16 KiB.

#![expect(unsafe_code, reason = "it runs from RAM, and reads the flash without the cache")]

use core::ptr::read_volatile;

use embassy_rp::pac;
use embassy_rp::pac::qmi::regs::{Rcmd, Rfmt, Timing};

/// The boot ROM leaves the flash at 50 MHz, and sends the command again with each read. This is what
/// `boot2_w25q080.S` of the Pico SDK sets for the Pico 2 W: 75 MHz, and only the first read has a
/// command.
///
/// To be called before Core 1 starts. The boot ROM and its functions for the flash end this by
/// themselves, so it is only for this run.
pub fn speed_up() {
    cortex_m::interrupt::free(|_| set_read_mode());
}

/// In RAM, as the flash cannot be read halfway through. So this may not call anything either, which
/// `scripts/build-uf2.sh` checks.
#[unsafe(link_section = ".data.ram_func")]
#[unsafe(no_mangle)]
#[inline(never)]
extern "C" fn set_read_mode() {
    const FLASH_UNCACHED: *const u32 = 0x1400_0000 as *const u32;

    /// 150 MHz / 2, sampled two half cycles later, and select stays on for a moment after a read.
    const TIMING: u32 = 1 << 30 | 2 << 8 | 2;
    const QUAD_READ: u32 = 0xEB;
    /// Has the flash take the next read without a command.
    const CONTINUOUS: u32 = 0xA0;
    const PREFIX: u32 = 1 << 12;
    /// Four lines for all but the command, eight bits of mode and four cycles to wait.
    const FORMAT: u32 = 4 << 16 | 2 << 14 | 2 << 8 | 2 << 6 | 2 << 4 | 2 << 2;

    let qmi = pac::QMI.mem(0);
    // Otherwise the boot ROM found that this flash cannot do it.
    if qmi.rcmd().read().0 & 0xFF != QUAD_READ || qmi.rfmt().read().0 != FORMAT | PREFIX {
        return;
    }
    qmi.timing().write_value(Timing(TIMING));
    qmi.rcmd().write_value(Rcmd(CONTINUOUS << 8 | QUAD_READ));
    qmi.rfmt().write_value(Rfmt(FORMAT | PREFIX));
    cortex_m::asm::dsb();
    // The one with the command.
    // SAFETY: the start of the flash can always be read.
    unsafe { read_volatile(FLASH_UNCACHED) };
    qmi.rfmt().write_value(Rfmt(FORMAT));
    cortex_m::asm::dsb();
}
