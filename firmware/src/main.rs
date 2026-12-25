//! RP2350 (Pico 2 W / PicoCalc) firmware skeleton verifying end-to-end static
//! linking of `libghostty-vt` + `pico-rex-core` inside 520 KB SRAM / 4 MB Flash.

#![no_std]
#![no_main]

extern crate alloc;

use core::mem::MaybeUninit;
use cortex_m_rt::entry;
use embedded_alloc::LlffHeap as Heap;
use panic_halt as _;

use pico_rex_core::renderer::{
    CELL_H, CELL_W, DisplaySink, StripRenderer, TERM_COLS, TERM_ROWS,
};
use pico_rex_core::snapshot_stream::SnapshotAssembler;
use pico_rex_vt::{RenderState, Terminal};

#[global_allocator]
static HEAP: Heap = Heap::empty();

/// 192 KiB heap reserved for libghostty-vt + protocol JSON buffers.
const HEAP_SIZE: usize = 192 * 1024;
static mut HEAP_MEM: [MaybeUninit<u8>; HEAP_SIZE] = [MaybeUninit::uninit(); HEAP_SIZE];

struct DummySink;
impl DisplaySink for DummySink {
    fn push_strip(&mut self, y: u16, height: u16, rgb565: &[u16]) {
        core::hint::black_box((y, height, rgb565.first().copied()));
    }
}

#[entry]
fn main() -> ! {
    unsafe {
        let heap_ptr = core::ptr::addr_of_mut!(HEAP_MEM) as *mut MaybeUninit<u8>;
        HEAP.init(heap_ptr as usize, HEAP_SIZE);
    }

    let mut term = Terminal::new(TERM_COLS, TERM_ROWS).unwrap();
    term.vt_write(b"Hello PicoCalc RP2350!\r\n");
    let _ = term.resize(TERM_COLS, TERM_ROWS, CELL_W as u32, CELL_H as u32);

    let mut rs = RenderState::new().unwrap();
    let _ = rs.update(&term);

    let mut renderer = StripRenderer::new();
    let mut sink = DummySink;
    let _ = renderer.draw_terminal(&mut sink, &mut rs, true);
    renderer.draw_status_bar(&mut sink, "pico-rex RP2350", "LINK OK");

    let mut assembler = SnapshotAssembler::new(64 * 1024, Some(0));
    let _ = assembler.push(b"GHOSTSNP\x01\x00");

    loop {
        cortex_m::asm::wfi();
    }
}
