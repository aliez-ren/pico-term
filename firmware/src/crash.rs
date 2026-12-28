//! Restarts after a panic or a fault, and keeps what happened in memory that the restart does not
//! clear, for the next start to show.

use core::fmt::{self, Write};
use core::mem::MaybeUninit;
use core::panic::PanicInfo;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{
    AtomicU8,
    Ordering::{Relaxed, Release},
    compiler_fence,
};

use cortex_m_rt::ExceptionFrame;

/// Unlikely to be in memory after power-on.
const UNREAD: u32 = 0xC4A5_4ED1;

struct Report {
    /// [`UNREAD`] until someone has seen it.
    state: u32,
    len: usize,
    text: [u8; 500],
}

#[unsafe(link_section = ".uninit.CRASH_REPORT")]
static mut REPORT: MaybeUninit<Report> = MaybeUninit::uninit();

fn report() -> *mut Report {
    (&raw mut REPORT).cast()
}

/// Cuts off what does not fit.
struct Writer<'a> {
    text: &'a mut [u8],
    len: usize,
}

impl Write for Writer<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for ch in s.chars() {
            let room = self.text.get_mut(self.len..self.len + ch.len_utf8()).ok_or(fmt::Error)?;
            self.len += ch.encode_utf8(room).len();
        }
        Ok(())
    }
}

/// Where the memory starts, and with flip-link the stack of Core 0 ends.
const STACK_END: usize = 0x2000_0000;

/// Has a stack overflow of Core 0 fault at once, whatever is below the memory. `embassy-rp` does so
/// for Core 1.
pub fn guard_stack() {
    unsafe { cortex_m::register::msplim::write(STACK_END as u32) }
}

/// What the last run crashed with, until [`mark_read`].
pub fn unread() -> Option<&'static str> {
    unsafe {
        if read_volatile(&raw const (*report()).state) != UNREAD {
            return None;
        }
        let Report { len, text, .. } = &*report();
        core::str::from_utf8(text.get(..*len)?).ok()
    }
}

pub fn mark_read() {
    unsafe { write_volatile(&raw mut (*report()).state, 0) }
}

fn crash(what: fmt::Arguments) -> ! {
    /// The core that crashed first, or `NOBODY`.
    static CRASHED: AtomicU8 = AtomicU8::new(NOBODY);
    const NOBODY: u8 = u8::MAX;

    cortex_m::interrupt::disable();
    let this_core = embassy_rp::multicore::current_core() as u8;
    let first = CRASHED.compare_exchange(NOBODY, this_core, Relaxed, Relaxed);
    // The other core is about to restart, once its report is complete. It may be why this one
    // crashed, as it takes memory of the heap for that.
    while first.is_err_and(|first| first != this_core) {
        cortex_m::asm::wfi();
    }
    // A crash in here keeps what there is of the first one.
    if first.is_ok() {
        if unread().is_some() {
            // Nobody has seen the last report yet, so starting again would only end here again.
            loop {
                cortex_m::asm::wfi();
            }
        }
        let mut writer = Writer { text: unsafe { &mut (*report()).text }, len: 0 };
        let _ = writer.write_fmt(what);
        let len = writer.len;
        unsafe {
            write_volatile(&raw mut (*report()).len, len);
            compiler_fence(Release);
            write_volatile(&raw mut (*report()).state, UNREAD);
        }
    }
    restart()
}

/// Restarts all of the chip but its oscillators, as the Pico SDK's `watchdog_reboot` does. The
/// memory keeps its contents. Inline, as `update` needs it in RAM.
#[inline(always)]
#[allow(clippy::inline_always)]
pub fn restart() -> ! {
    const PSM_WDSEL: *mut u32 = 0x4001_8008 as *mut u32;
    const ALL_BUT_ROSC_AND_XOSC: u32 = 0x01FF_FFF3;
    const WATCHDOG_CTRL: *mut u32 = 0x400D_8000 as *mut u32;
    const TRIGGER: u32 = 1 << 31;
    /// Not 0 would have the boot ROM start something else.
    const WATCHDOG_SCRATCH4: *mut u32 = 0x400D_801C as *mut u32;

    cortex_m::asm::dsb();
    unsafe {
        write_volatile(WATCHDOG_SCRATCH4, 0);
        write_volatile(PSM_WDSEL, ALL_BUT_ROSC_AND_XOSC);
        write_volatile(WATCHDOG_CTRL, TRIGGER);
    }
    loop {
        cortex_m::asm::nop();
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    match info.location() {
        Some(at) => {
            // `pico-term-core/src/app.rs` of the whole path.
            let file = at.file();
            let file = file.rmatch_indices('/').nth(2).map_or(file, |(i, _)| &file[i + 1..]);
            crash(format_args!("{file}:{}\n{}", at.line(), info.message()))
        }
        None => crash(format_args!("{}", info.message())),
    }
}

/// The stack may be what is broken, so this takes the start of the heap, which nothing needs again.
#[unsafe(naked)]
#[unsafe(export_name = "HardFault")]
#[unsafe(link_section = ".HardFault.user")]
unsafe extern "C" fn hard_fault() -> ! {
    core::arch::naked_asm!(
        "mov r0, sp",
        "movs r1, #0",
        "msr MSPLIM, r1",
        "movw r1, #:lower16:({heap} + {size})",
        "movt r1, #:upper16:({heap} + {size})",
        "bic r1, r1, #7",
        "mov sp, r1",
        "b {fault}",
        heap = sym crate::heap::MEMORY,
        size = const 8 * 1024,
        fault = sym fault,
    )
}

/// `frame` is where the stack pointer was.
extern "C" fn fault(frame: *const ExceptionFrame) -> ! {
    const CFSR: *const u32 = 0xE000_ED28 as *const u32;
    const BFAR: *const u32 = 0xE000_ED38 as *const u32;
    const STKOF: u32 = 1 << 20;
    const BFARVALID: u32 = 1 << 15;
    const MEMORY: core::ops::Range<usize> = STACK_END..0x2008_2000;

    let (cfsr, address) = unsafe { (read_volatile(CFSR), read_volatile(BFAR)) };
    if cfsr & STKOF != 0 || !MEMORY.contains(&frame.addr()) {
        crash(format_args!("Stack overflow"));
    }
    let (pc, lr) = unsafe { ((*frame).pc(), (*frame).lr()) };
    if cfsr & BFARVALID == 0 {
        crash(format_args!("Fault at {pc:#010x}, called from {lr:#010x}\nCFSR {cfsr:#010x}"));
    }
    crash(format_args!(
        "Fault at {pc:#010x}, called from {lr:#010x}\nCFSR {cfsr:#010x}, address {address:#010x}"
    ))
}
