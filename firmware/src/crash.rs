//! Restarts after a panic or a fault, and keeps what happened in memory that the restart does not
//! clear, for the next start to show.

#![expect(
    unsafe_code,
    reason = "the report is in memory that Rust does not set, and a fault starts without a stack"
)]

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
use embassy_rp::pac;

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
pub const STACK_END: usize = 0x2000_0000;

/// What the last run crashed with, until [`mark_read`].
pub fn unread() -> Option<&'static str> {
    // SAFETY: any bytes make a `Report`. While it is `UNREAD`, nobody writes to the rest of it.
    let Report { len, text, .. } = unsafe {
        if read_volatile(&raw const (*report()).state) != UNREAD {
            return None;
        }
        &*report()
    };
    core::str::from_utf8(text.get(..*len)?).ok()
}

pub fn mark_read() {
    // SAFETY: it is always there, and what `unread` returned does not have this part.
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
    // crashed, as it takes memory of others for that.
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
        // SAFETY: only the first core that crashes gets here, and there is no report to be read.
        let mut writer = Writer { text: unsafe { &mut (*report()).text }, len: 0 };
        let _ = writer.write_fmt(what);
        let len = writer.len;
        // SAFETY: as above.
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
pub fn restart() -> ! {
    const ALL_BUT_ROSC_AND_XOSC: u32 = 0x01FF_FFF3;

    cortex_m::asm::dsb();
    // Not 0 would have the boot ROM start something else.
    pac::WATCHDOG.scratch4().write_value(0);
    pac::PSM.wdsel().write_value(pac::psm::regs::Wdsel(ALL_BUT_ROSC_AND_XOSC));
    pac::WATCHDOG.ctrl().write(|ctrl| ctrl.set_trigger(true));
    loop {
        cortex_m::asm::nop();
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    match info.location() {
        Some(at) => {
            // `pico-term-core/src/app/pages.rs` of the whole path.
            let file = at.file();
            let start = file
                .rfind("/src/")
                .and_then(|src| file[..src].rfind('/'))
                .map_or(0, |slash| slash + 1);
            let file = &file[start..];
            crash(format_args!("{file}:{}\n{}", at.line(), info.message()))
        }
        None => crash(format_args!("{}", info.message())),
    }
}

/// The stack may be what is broken, so this takes the start of a large room, which nothing needs again.
#[unsafe(naked)]
#[unsafe(export_name = "HardFault")]
#[unsafe(link_section = ".HardFault.user")]
extern "C" fn hard_fault() -> ! {
    core::arch::naked_asm!(
        "mov r0, sp",
        "movs r1, #0",
        "msr MSPLIM, r1",
        "movw r1, #:lower16:({room} + {size})",
        "movt r1, #:upper16:({room} + {size})",
        "bic r1, r1, #7",
        "mov sp, r1",
        "b {fault}",
        room = sym crate::room::ALONE,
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

    // SAFETY: every Cortex-M33 has these registers, and reading them changes nothing.
    let (cfsr, address) = unsafe { (read_volatile(CFSR), read_volatile(BFAR)) };
    if cfsr & STKOF != 0 || !MEMORY.contains(&frame.addr()) {
        crash(format_args!("Stack overflow"));
    }
    // SAFETY: it is in the memory, where the processor put it.
    let (pc, lr) = unsafe { ((*frame).pc(), (*frame).lr()) };
    if cfsr & BFARVALID == 0 {
        crash(format_args!("Fault at {pc:#010x}, called from {lr:#010x}\nCFSR {cfsr:#010x}"));
    }
    crash(format_args!(
        "Fault at {pc:#010x}, called from {lr:#010x}\nCFSR {cfsr:#010x}, address {address:#010x}"
    ))
}
