//! Runs the tests of `pico-rex-core` and `pico-rex-vt` on the board, with the firmware's heap and
//! PSRAM driver, and prints the results to UART0. `scripts/test.sh` runs it in picocalc-sim.

#![no_std]
#![no_main]

extern crate alloc;

#[path = "../psram.rs"]
mod psram;

use alloc::rc::Rc;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::RefCell;
use core::fmt::Write;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use cortex_m_rt::{ExceptionFrame, entry, exception};
use embassy_rp::block::ImageDef;
use embassy_rp::peripherals::{PIN_0, PIO1, UART0};
use embassy_rp::pio::{InterruptHandler, Pio};
use embassy_rp::uart::UartTx;
use embassy_time::Instant;
use embedded_alloc::LlffHeap;
use pico_rex_core::selftest::{BOARD_TESTS, Board, TESTS};

#[unsafe(link_section = ".start_block")]
#[used]
pub static IMAGE_DEF: ImageDef = ImageDef::secure_exe();

embassy_rp::bind_interrupts!(struct Irqs {
    PIO1_IRQ_0 => InterruptHandler<PIO1>;
});

/// The firmware's heap, which also keeps the most bytes in use.
struct Heap {
    heap: LlffHeap,
    peak: AtomicUsize,
}

unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { self.heap.alloc(layout) };
        self.peak.fetch_max(self.heap.used(), Relaxed);
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { self.heap.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static HEAP: Heap = Heap {
    heap: LlffHeap::empty(),
    peak: AtomicUsize::new(0),
};

/// As in `main.rs`.
const HEAP_SIZE: usize = 384 * 1024;
static mut HEAP_MEM: [MaybeUninit<u8>; HEAP_SIZE] = [MaybeUninit::uninit(); HEAP_SIZE];

struct Console(UartTx<'static, embassy_rp::uart::Blocking>);

impl Console {
    /// Works after a crash too, whatever had UART0 before.
    fn new() -> Self {
        let (uart, pin) = unsafe { (UART0::steal(), PIN_0::steal()) };
        Self(UartTx::new_blocking(uart, pin, Default::default()))
    }
}

impl Write for Console {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        self.0.blocking_write(text.as_bytes()).map_err(|_| core::fmt::Error)
    }
}

#[entry]
fn main() -> ! {
    unsafe { HEAP.heap.init(&raw mut HEAP_MEM as usize, HEAP_SIZE) };
    let p = embassy_rp::init(Default::default());
    let mut console = Console::new();

    let pio1 = Pio::new(p.PIO1, Irqs);
    let psram = psram::PioPsram::init(pio1, p.PIN_21, p.PIN_2, p.PIN_3, p.PIN_20);
    let board = Board {
        psram: Rc::new(RefCell::new(psram)),
        heap_use: || (HEAP.heap.used(), HEAP.peak.load(Relaxed)),
        reset_heap_peak: || HEAP.peak.store(HEAP.heap.used(), Relaxed),
    };

    let mut passed = 0;
    let mut run = |name: &str, test: &dyn Fn()| {
        let _ = write!(console, "{name} ... ");
        let before = HEAP.heap.used();
        (board.reset_heap_peak)();
        let start = Instant::now();
        test();
        let ms = start.elapsed().as_millis();
        let (after, peak) = (board.heap_use)();
        assert_eq!(after, before, "bytes of heap in use after the test");
        let _ = writeln!(console, "ok ({ms} ms, {} KiB of heap)\r", peak.div_ceil(1024));
        passed += 1;
    };
    for (name, test) in TESTS.iter().copied().flatten() {
        run(name, test);
    }
    for (name, test) in BOARD_TESTS.iter().copied().flatten() {
        run(name, &|| test(&board));
    }
    let _ = writeln!(console, "All {passed} tests passed\r");
    loop {
        cortex_m::asm::wfi();
    }
}

fn fail(reason: &dyn core::fmt::Display) -> ! {
    cortex_m::interrupt::disable();
    let _ = writeln!(Console::new(), "FAILED\r\n{reason}\r\nTests stopped\r");
    loop {
        cortex_m::asm::wfi();
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    fail(info)
}

#[exception]
unsafe fn HardFault(frame: &ExceptionFrame) -> ! {
    fail(&format_args!("{frame:?}"))
}
