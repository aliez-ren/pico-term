//! The 4 KiB of memory that the USB controller has for its packets, which nothing here uses it for. `memory.x`
//! says where it is, and `pico_term_core::work` has all of it.

#![expect(unsafe_code, reason = "it changes how the processor uses a part of the memory")]

use cortex_m::asm::{dsb, isb};
use cortex_m::peripheral::MPU;
use embassy_rp::pac;

const START: u32 = 0x5010_0000;
const LAST: u32 = START + 0xFFF;

/// To be called on Core 0, before anything uses that memory and before Core 1 starts.
pub fn start() {
    // `embassy_rp::init` does the same, but only as long as its clock for USB is on.
    pac::RESETS.reset().modify(|peripherals| peripherals.set_usbctrl(false));
    while !pac::RESETS.reset_done().read().usbctrl() {}
    map();
}

/// Has this core treat it as memory. Otherwise it is a device, where all that is not aligned is a fault, and
/// even copying bytes may use words that are not. Each core has to do this by itself.
pub fn map() {
    /// Memory without a cache.
    const NORMAL: u32 = 0x44;
    /// To read and write, and not to run.
    const DATA: u32 = 1 << 1 | 1;
    const REGION_ON: u32 = 1;
    /// On, and all that is in no region stays as it is without this.
    const ON: u32 = 1 << 2 | 1;

    // SAFETY: these are the registers of this core, which nobody else uses. Only this region changes.
    unsafe {
        let mpu = &*MPU::PTR;
        dsb();
        mpu.mair[0].write(NORMAL);
        mpu.rnr.write(0);
        mpu.rbar.write(START | DATA);
        mpu.rlar.write(LAST & !0x1F | REGION_ON);
        mpu.ctrl.write(ON);
    }
    dsb();
    isb();
}
