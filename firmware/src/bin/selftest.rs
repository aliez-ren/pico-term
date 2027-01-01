//! Runs the tests of `pico-term-core` and `pico-term-vt` on the board, with the firmware's heap and
//! PSRAM driver, and prints the results to UART0. `scripts/test.sh` runs it in picocalc-sim, several
//! times at once: each one asks on UART0 which part of the tests it should run.

#![no_std]
#![no_main]

extern crate alloc;

#[path = "../clear.rs"]
mod clear;
#[expect(dead_code, reason = "`stop` is for updates")]
#[path = "../core1.rs"]
mod core1;
#[path = "selftest/curve.rs"]
mod curve;
#[path = "../heap.rs"]
mod heap;
#[path = "../psram.rs"]
mod psram;
#[expect(dead_code, reason = "the tests need only some of it")]
#[path = "../shared.rs"]
mod shared;
#[path = "../usb_ram.rs"]
mod usb_ram;

use alloc::rc::Rc;
use core::cell::RefCell;
use core::fmt::Write;
use core::pin::pin;
use core::sync::atomic::{AtomicU32, Ordering};

use cortex_m_rt::entry;
use embassy_futures::join::join;
use embassy_rp::block::ImageDef;
use embassy_rp::interrupt;
use embassy_rp::interrupt::{InterruptExt, Priority, SWI_IRQ_0, SWI_IRQ_1};
use embassy_rp::multicore::{CoreId, current_core};
use embassy_rp::pac;
use embassy_rp::peripherals::PIO1;
use embassy_rp::pio::{InterruptHandler, Pio};
use embassy_rp::uart::Uart;
use embassy_time::Instant;
use pico_term_core::font::FontSize;
use pico_term_core::prediction::Prediction;
use pico_term_core::psram::PsramStore;
use pico_term_core::renderer::{DisplaySink, Frame, StripRenderer, TextHistory};
use pico_term_core::selftest::{BOARD_TESTS, Board, TESTS};
use pico_term_vt::num::to_u8;
use pico_term_vt::{Rgb, Terminal};

#[expect(unsafe_code, reason = "the linker has to put it there")]
#[unsafe(link_section = ".start_block")]
#[used]
pub static IMAGE_DEF: ImageDef = ImageDef::secure_exe();

embassy_rp::bind_interrupts!(struct Irqs {
    PIO1_IRQ_0 => InterruptHandler<PIO1>;
});

/// UART0, once `main` has set it up. It works after a crash too, whatever the crash was in.
struct Console;

impl Write for Console {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        for byte in text.bytes() {
            while pac::UART0.uartfr().read().txff() {}
            pac::UART0.uartdr().write(|data| data.set_data(byte));
        }
        Ok(())
    }
}

/// Where the stack ends, see `flip-link`.
const STACK_END: *mut u32 = 0x2000_0000 as *mut u32;
const UNUSED: u32 = 0x5AFE_57AC;

/// How many words are between the end of the stack and what is in use now.
#[inline(never)]
fn free_stack() -> usize {
    // Some more is for the caller, and for interrupts.
    (cortex_m::register::msp::read() as usize - STACK_END as usize) / 4 - 256
}

/// Has [`used_stack`] tell what is used from now on.
#[expect(unsafe_code, reason = "nothing in Rust has this memory")]
fn mark_stack() {
    for word in 0..free_stack() {
        // SAFETY: it is a part of the stack that is not in use.
        unsafe { STACK_END.add(word).write_volatile(UNUSED) };
    }
}

/// The most bytes in use so far.
#[expect(unsafe_code, reason = "nothing in Rust has this memory")]
fn used_stack() -> usize {
    let free = free_stack();
    // SAFETY: `mark_stack` wrote it.
    let is_unused = |word: &usize| unsafe { STACK_END.add(*word).read_volatile() } == UNUSED;
    (free - (0..free).take_while(is_unused).count()) * 4
}

/// Waits for a number on UART0, and what ends it.
fn read_number() -> usize {
    let mut number = 0;
    loop {
        while pac::UART0.uartfr().read().rxfe() {}
        let byte = pac::UART0.uartdr().read().data();
        if !byte.is_ascii_digit() {
            return number;
        }
        number = number * 10 + usize::from(byte - b'0');
    }
}

#[entry]
fn main() -> ! {
    heap::init();
    let p = embassy_rp::init(embassy_rp::config::Config::default());
    usb_ram::start();
    let config = embassy_rp::uart::Config::default();
    let _uart = Uart::new_blocking(p.UART0, p.PIN_0, p.PIN_1, config);
    let mut console = Console;
    let _ = writeln!(console, "Which part of the tests, of how many?\r");
    let (part, parts) = (read_number(), read_number());
    assert!(part < parts, "there is no part {part} of {parts}");

    let pio1 = Pio::new(p.PIO1, Irqs);
    let psram = psram::PioPsram::init(
        pio1,
        p.DMA_CH3,
        p.PIN_21,
        p.PIN_20,
        (p.PIN_2, p.PIN_3, p.PIN_4, p.PIN_5),
    );
    let is_quad = psram.is_quad();
    let board = Board { psram: Rc::new(RefCell::new(psram)) };

    let (mut passed, mut all) = (0, 0);
    let mut run = |name: &str, test: &dyn Fn()| {
        all += 1;
        // Those that take long are next to each other.
        if all % parts != part {
            return;
        }
        let _ = write!(console, "{name} ... ");
        let before = heap::usage().0;
        heap::reset_peak();
        mark_stack();
        let start = Instant::now();
        test();
        let ms = start.elapsed().as_millis();
        let stack = used_stack().div_ceil(1024);
        let (after, peak) = heap::usage();
        assert_eq!(after, before, "bytes of heap in use after the test");
        let heap = peak.div_ceil(1024);
        let _ = writeln!(console, "ok ({ms} ms, {heap} KiB of heap, {stack} KiB of stack)\r");
        passed += 1;
    };
    for (name, test) in TESTS.iter().copied().flatten() {
        run(name, test);
    }
    for (name, test) in BOARD_TESTS.iter().copied().flatten() {
        run(name, &|| test(&board));
    }
    run("psram_has_four_bits_per_clock", &|| assert!(is_quad));
    run("psram_takes_any_part_of_the_memory", &|| {
        psram_takes_any_part_of_the_memory(&mut *board.psram.borrow_mut());
    });
    run("the_app_waits_for_what_a_task_has", &the_app_waits_for_what_a_task_has);
    run("only_what_is_to_be_cleared_is", &only_what_is_to_be_cleared_is);
    for (name, test) in curve::TESTS {
        run(name, test);
    }
    core1::start(p.CORE1);
    run("both_cores_have_the_memory_of_usb", &both_cores_have_the_memory_of_usb);
    run("core_1_does_the_work", &core_1_does_the_work);
    run("core_1_takes_turns", &core_1_takes_turns);
    run("core_1_leaves_aside_work", &core_1_leaves_aside_work);
    run("core_1_draws_like_core_0", &core_1_draws_like_core_0);
    let _ = writeln!(console, "All {passed} tests passed, of {all} in all parts\r");
    loop {
        cortex_m::asm::wfi();
    }
}

#[expect(unsafe_code, reason = "the compiler calls it otherwise")]
fn only_what_is_to_be_cleared_is() {
    for start in 0..3 {
        for len in 0..=100 {
            let mut words = [0xEEEE_EEEE_u32; 32];
            // SAFETY: that is at most 27 words, from one of the first three on.
            unsafe { clear::__aeabi_memclr4(words[start..].as_mut_ptr(), len) };
            let bytes = words.iter().flat_map(|word| word.to_le_bytes()).enumerate();
            for (at, byte) in bytes {
                let is_cleared = (start * 4..start * 4 + len).contains(&at);
                assert_eq!(byte, if is_cleared { 0 } else { 0xEE }, "{at} of {len} from {start}");
            }
        }
    }
}

/// The DMA has only what is aligned there, in pieces, and the rest goes another way.
fn psram_takes_any_part_of_the_memory(psram: &mut dyn PsramStore) {
    const ROOM: usize = 300;
    // Across a page of the chip.
    const ADDR: usize = 1024 - 100;
    let bytes: [u8; ROOM] = core::array::from_fn(|i| to_u8(i * 167 / 8 % 256) ^ 0x5A);
    for start in 0..4 {
        for len in (0..=44).chain(116..=136).chain(236..=264) {
            let part = start..start + len;
            assert!(psram.write(ADDR, &[0xEE; ROOM]));
            assert!(psram.write(ADDR + 5, &bytes[part.clone()]));
            let mut expected = [0xEE; ROOM];
            expected[5..5 + len].copy_from_slice(&bytes[part.clone()]);
            let mut all = [0; ROOM];
            assert!(psram.read(ADDR, &mut all));
            assert!(all == expected, "wrote {len} bytes from {start}");
            // Nothing around it changes.
            let mut expected = [0x11; ROOM];
            expected[part.clone()].copy_from_slice(&bytes[part.clone()]);
            let mut found = [0x11; ROOM];
            assert!(psram.read(ADDR + 5, &mut found[part]));
            assert!(found == expected, "read {len} bytes to {start}");
        }
    }
}

/// The emulator lets a device have what is not aligned, but the board does not. So this looks at whether each core
/// knows that it is memory, too.
#[expect(unsafe_code, reason = "nothing in Rust has this memory")]
fn both_cores_have_the_memory_of_usb() {
    const START: usize = 0x5010_0000;
    let check = || {
        for at in [START, START + 0xFFF] {
            // Bit 16 says that bits 0 to 7 are the region of the MPU, and bit 19 that it can be written.
            assert_eq!(cortex_m::asm::tt(at as *mut u32) & 0x9_00FF, 0x9_0000);
        }
        for at in 0..8 {
            // SAFETY: the tests that use it are over.
            unsafe {
                let word = (START + at) as *mut u32;
                word.write_unaligned(0x0102_0304 << at);
                assert_eq!(word.read_unaligned(), 0x0102_0304 << at);
            }
        }
    };
    check();
    on_core_1(check);
}

/// As the app has Core 1 work, but nothing else runs on this core meanwhile.
#[expect(unsafe_code, reason = "Core 1 borrows what the future does")]
fn on_core_1<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    // SAFETY: `block_on` keeps the future until it is done.
    embassy_futures::block_on(unsafe { core1::run(work) })
}

#[expect(unsafe_code, reason = "Core 1 borrows what the future does")]
fn core_1_does_the_work() {
    assert_eq!(current_core(), CoreId::Core0);
    assert_eq!(on_core_1(current_core), CoreId::Core1);
    // It uses what is ours, and gives us what it allocated.
    let mut sum = 0;
    for n in 0..1000_u32 {
        let text = on_core_1(|| {
            sum += n;
            alloc::format!("{n}")
        });
        assert_eq!(text.parse(), Ok(n));
    }
    assert_eq!(sum, 499_500);
    // Dropped halfway, it is done with what it borrowed.
    let mut done = false;
    {
        // SAFETY: `pin!` drops it at the end of this block.
        let mut work = pin!(unsafe {
            core1::run(|| {
                embassy_time::block_for(embassy_time::Duration::from_millis(20));
                done = true;
            })
        });
        assert!(embassy_futures::poll_once(work.as_mut()).is_pending());
    }
    assert!(done);
}

/// How often the interrupts of the app, and those above it, came.
static CAME: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

#[interrupt]
fn SWI_IRQ_0() {
    CAME[0].fetch_add(1, Ordering::Relaxed);
}

#[interrupt]
fn SWI_IRQ_1() {
    CAME[1].fetch_add(1, Ordering::Relaxed);
}

#[expect(unsafe_code, reason = "it enables interrupts")]
fn the_app_waits_for_what_a_task_has() {
    let pend = || {
        SWI_IRQ_0.pend();
        SWI_IRQ_1.pend();
        cortex_m::asm::dsb();
        cortex_m::asm::isb();
        CAME.each_ref().map(|came| came.swap(0, Ordering::Relaxed))
    };
    let came_late = || CAME[0].swap(0, Ordering::Relaxed);
    SWI_IRQ_0.set_priority(shared::FRONT_PRIORITY);
    SWI_IRQ_1.set_priority(Priority::P2);
    // SAFETY: they only count.
    unsafe {
        SWI_IRQ_0.enable();
        SWI_IRQ_1.enable();
    }
    assert_eq!(pend(), [1, 1]);

    let (first, second) = (shared::Shared::new(1), shared::Shared::new(2));
    {
        let mut one = first.borrow_mut();
        {
            let two = second.borrow();
            *one += *two;
            assert_eq!(pend(), [0, 1]);
        }
        // The task still has the other one.
        assert_eq!(came_late(), 0);
    }
    assert_eq!((came_late(), *first.borrow()), (1, 3));
    assert_eq!(shared::at_once(pend), [0, 1]);
    assert_eq!(came_late(), 1);
    assert_eq!(pend(), [1, 1]);
    SWI_IRQ_0.disable();
    SWI_IRQ_1.disable();
}

#[expect(unsafe_code, reason = "Core 1 borrows what the future does")]
fn core_1_takes_turns() {
    let mut done = false;
    // SAFETY: `pin!` drops it at the end of this function.
    let mut first = pin!(unsafe {
        core1::run(|| {
            embassy_time::block_for(embassy_time::Duration::from_millis(20));
            current_core()
        })
    });
    assert!(embassy_futures::poll_once(first.as_mut()).is_pending());
    // Who can do it here does not wait, the others do.
    // SAFETY: `block_on` keeps the future until it is done.
    let here = embassy_futures::block_on(unsafe { core1::run_or_do(current_core) });
    assert_eq!(here, CoreId::Core0);
    {
        // SAFETY: `pin!` drops it at the end of this block.
        let mut second = pin!(unsafe { core1::run(|| done = true) });
        assert!(embassy_futures::poll_once(second.as_mut()).is_pending());
        assert_eq!(embassy_futures::block_on(first), CoreId::Core1);
        embassy_futures::block_on(second);
    }
    assert!(done);
    // SAFETY: `block_on` keeps the future until it is done.
    let there = embassy_futures::block_on(unsafe { core1::run_or_do(current_core) });
    assert_eq!(there, CoreId::Core1);
}

/// The start screen moves until something else needs Core 1.
#[expect(unsafe_code, reason = "Core 1 borrows what the future does")]
fn core_1_leaves_aside_work() {
    static ROUNDS: AtomicU32 = AtomicU32::new(0);
    let play = || {
        while !core1::is_wanted() {
            ROUNDS.fetch_add(1, Ordering::Relaxed);
        }
        current_core()
    };
    let mut there = None;
    let other = async {
        while ROUNDS.load(Ordering::Relaxed) == 0 {
            embassy_futures::yield_now().await;
        }
        assert!(!core1::is_working() && !core1::is_free());
        // SAFETY: `block_on` keeps the future until it is done.
        there = Some(unsafe { core1::run(current_core) }.await);
    };
    // SAFETY: as above.
    let aside = async { unsafe { core1::run_aside(play) }.await };
    let (first, ()) = embassy_futures::block_on(join(aside, other));
    assert!(first == CoreId::Core1 && there == Some(CoreId::Core1));
    assert!(core1::is_free() && !core1::is_wanted());

    // It also ends if nobody waits for it any more.
    ROUNDS.store(0, Ordering::Relaxed);
    {
        // SAFETY: the block drops it.
        let mut aside = pin!(unsafe { core1::run_aside(play) });
        assert!(embassy_futures::poll_once(aside.as_mut()).is_pending());
        while ROUNDS.load(Ordering::Relaxed) == 0 {
            core::hint::spin_loop();
        }
    }
    assert!(core1::is_free() && !core1::is_wanted());
}

/// Also shows `scripts/test.sh` how much stack that takes.
#[expect(unsafe_code, reason = "Core 1 borrows what the future does")]
fn core_1_draws_like_core_0() {
    const OUTPUT: &str = "\x1b[1;4;38;2;1;2;3;48;5;77mbold\x1b[0;2;7;9mfaint\x1b[8mhidden\x1b[m \
        \x1b]8;;https://example.com/\x1b\\link\x1b]8;;\x1b\\ \u{4E2D}\u{6587} e\u{301} \u{2764}\u{FE0F} \
        \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} \u{2502}\u{E0B0} \u{3C0}\x1b(0lqk\x1b(B\r\n";

    for font in [FontSize::Px8, FontSize::Px10] {
        let mut term = Terminal::new(font.cols(), font.rows()).unwrap();
        let mut renderer = StripRenderer::new();
        renderer.set_font(font);
        let prediction = Prediction::default();
        let mut frame = alloc::boxed::Box::new(Frame::new());
        for shape in 1..=6 {
            term.vt_write(alloc::format!("\x1b[{shape} q").as_bytes());
            for color in 0..50 {
                term.vt_write(alloc::format!("\x1b[48;5;{}m{shape}", color * shape).as_bytes());
                term.vt_write(OUTPUT.as_bytes());
            }
            term.vt_write(b"\x1b[5;5H");
            let mut pixels = Pixels(0);
            renderer.draw_terminal(&mut pixels, &mut frame, &term, &prediction, true).unwrap();
            // Core 1 draws what Core 0 still writes, which waits for room, and drops the rest.
            let (writer, mut reader) = frame.start(font, &term, &prediction, true);
            let mut writer = Some(writer);
            let renderer = &mut renderer;
            let work = async {
                // SAFETY: `block_on` keeps the future until it is done.
                unsafe {
                    core1::run(move || {
                        let mut pixels = Pixels(0);
                        renderer.draw_frame(&mut pixels, &mut reader, true);
                        pixels.0
                    })
                }
                .await
            };
            let write = async {
                while writer.as_mut().unwrap().write_row(&term.screen(), &prediction).unwrap() {
                    embassy_futures::yield_now().await;
                }
                writer = None;
            };
            let (drawn, ()) = embassy_futures::block_on(join(work, write));
            assert_eq!(drawn, pixels.0);
        }
        let mut draw = || {
            let mut pixels = Pixels(0);
            let mut history = TextHistory::new((Rgb::WHITE, Rgb::BLACK), true);
            for row in 0..font.rows().into() {
                let line = OUTPUT.trim_end();
                renderer.draw_text_history(&mut pixels, &mut history, line, row, &(9..12));
            }
            pixels.0
        };
        let expected = draw();
        assert_eq!(on_core_1(draw), expected);
    }
}

/// A hash of all that was drawn.
struct Pixels(u64);

impl DisplaySink for Pixels {
    fn push_strip(&mut self, y: u16, _height: u16, rgb565: &[u16]) {
        self.0 = rgb565.iter().fold(self.0 ^ u64::from(y), |hash, &pixel| {
            (hash ^ u64::from(pixel)).wrapping_mul(0x100_0000_01B3)
        });
    }
}

fn fail(reason: &dyn core::fmt::Display) -> ! {
    cortex_m::interrupt::disable();
    let _ = writeln!(Console, "FAILED\r\n{reason}\r\nTests stopped\r");
    loop {
        cortex_m::asm::wfi();
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    fail(info)
}

/// On its own, as `exception` makes two functions of it, only one of which is unsafe.
#[expect(unsafe_code, reason = "`cortex-m-rt` asks for it")]
mod fault {
    use cortex_m_rt::{ExceptionFrame, exception};

    #[exception]
    unsafe fn HardFault(frame: &ExceptionFrame) -> ! {
        super::fail(&format_args!("{frame:?}"))
    }
}
