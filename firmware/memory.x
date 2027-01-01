MEMORY {
    /* Raspberry Pi Pico 2 W (RP2350A): 4 MB QSPI Flash + 520 KB on-chip SRAM */
    FLASH : ORIGIN = 0x10000000, LENGTH = 2560K
    /* The fonts, and the dictionaries of the tests. They stay where they are when the code changes, so that an
       update over Wi-Fi does not have to write them again. */
    ASSETS : ORIGIN = 0x10280000, LENGTH = 1536K
    RAM   : ORIGIN = 0x20000000, LENGTH = 510K
    /* The end of that, then SRAM8 and SRAM9, two banks of 4 KiB that nothing else uses, so that Core 1
       seldom waits there. */
    SCRATCH : ORIGIN = 0x2007F800, LENGTH = 10K
}

SECTIONS {
    /* Boot ROM info placed immediately after vector table */
    .start_block : ALIGN(4)
    {
        __start_block_addr = .;
        KEEP(*(.start_block));
        KEEP(*(.boot_info));
    } > FLASH
} INSERT AFTER .vector_table;

_stext = ALIGN(ADDR(.start_block) + SIZEOF(.start_block), ALIGNOF(.text));

SECTIONS {
    /* Picotool Binary Info entries */
    .bi_entries : ALIGN(4)
    {
        __bi_entries_start = .;
        KEEP(*(.bi_entries));
        . = ALIGN(4);
        __bi_entries_end = .;
    } > FLASH
} INSERT AFTER .text;

SECTIONS {
    /* The functions that run the most while a program draws all of the screen, or much output scrolls. The cache of
       the flash has 16 KiB, and only two places for each address. Functions that run in turns and want the same ones
       have the processor wait for the flash most of the time. In this order they seldom do. One whose name changes is
       only slower, and all of them may be if the size of one does. `scripts/test-servers/run.sh` notices that, and
       `scripts/hot-functions/run.sh` finds another order. */
    .hot : ALIGN(8) SUBALIGN(8)
    {
        *(.text._RNC*_12pico_term_fw8in_front0*)
        *(.text._RNCNC*_14pico_term_core3app8terminal*10draw_frame*)
        *(.text._R*_12pico_term_fw7display*15PicoCalcDisplay4show)
        *(.text._R*_14pico_term_core8renderer*13StripRenderer11draw_bitmap)
        *(.text._R*_17compiler_builtins3mem6memcpy)
        *(.text._R*_14pico_term_core8renderer8terminal*13StripRenderer10render_row)
        *(.text.terminal.stream_terminal.Handler.vtPrintAscii)
        *(.text._R*_14pico_term_core5stage*5Stage*7move_in*)
        *(.text._R*_11miniz_oxide7inflate4core15decompress_fast)
        *(.text._R*_12pico_term_fw7display*15PicoCalcDisplay6finish)
        *(.text.terminal.sgr.Parser.next)
        *(.text._R*_11miniz_oxide7inflate4core8transfer)
        *(.text._R*_12pico_term_vt*8RowCells9next_cell)
        *(.text.terminal.c.terminal.getTyped__func_1440)
        *(.text._R*_14pico_term_core3app8terminal*7Drawing12prepare_rows)
        *(.text.terminal.Terminal.PrintSliceMixedRow.fillRow__func_554)
        *(.text.terminal.ref_counted_set.RefCountedSet*.addContext__func_391)
        *(.text._R*_12pico_term_vt*8Terminal6screen)
        *(.text.simd.vt.utf8DecodeUntilControlSeq)
        *(.text._R*_8poly13057backend4soft*5State13compute_block)
        *(.text._R*_8chacha20*25try_apply_keystream_inout*)
        *(.text._R*_14pico_term_core4font10font_glyph)
        *(.text.terminal.c.grid_ref.grid_ref_style)
        *(.text.terminal.Screen.manualStyleUpdate)
        *(.text.terminal.Screen.cursorScrollAbove)
        *(.text.terminal.PageList.grow)
        *(.text._RNC*_14pico_term_core3app8terminal*15terminal_output*)
        *(.text.__aeabi_memcpy4)
        *(.text._R*_12pico_term_fw3hal15keep_next_frame)
        *(.text.terminal.c.terminal.getTyped__func_1456)
        *(.text.compiler_rt.addf3.add_f64)
        *(.text.terminal.stream_terminal.Handler.vt__func_687)
        *(.text.terminal.Terminal.printSliceFill__func_541)
        *(.text.terminal.stream_terminal.Handler.vt__func_487)
        *(.text.terminal.stream.Stream*.csiDispatchFinal)
        *(.text._R*_11miniz_oxide7inflate4core9init_tree)
        *(.text.terminal.Terminal.index)
        *(.text.terminal.PageList.pin)
        *(.text._RINvXs8_*_12pico_term_fw6shared*14SharedRawMutex*4lockI*21try_read_with_context0E0*)
        *(.text._R*_10embassy_rp21critical_section_impl*4Impl7acquire)
        *(.text._embassy_time_schedule_wake)
        *(.text.terminal.Terminal.printSlice)
        *(.text.terminal.PageList.Limits.enforce)
        *(.text._R*_14pico_term_core10rex_output*8Inflater*E7inflate*)
        *(.text._R*_12pico_term_fw5psram*8PioPsram*10PsramStore4read)
        *(.text.terminal.c.terminal.vt_write)
        *(.text.terminal.ref_counted_set.RefCountedSet*.insert__func_395)
        *(.text._R*_14pico_term_core8renderer5frame*11FrameWriter10write_cell)
    } > FLASH
} INSERT AFTER .bi_entries;

SECTIONS {
    .assets : ALIGN(4)
    {
        KEEP(*(.assets .assets.*));
        . = ALIGN(4);
    } > ASSETS
} INSERT AFTER .rodata;

SECTIONS {
    .end_block : ALIGN(4)
    {
        __end_block_addr = .;
        KEEP(*(.end_block));
    } > FLASH
} INSERT AFTER .uninit;

SECTIONS {
    .core1_stack (NOLOAD) : ALIGN(32)
    {
        *(.core1_stack .core1_stack.*);
    } > SCRATCH
}

/* The 4 KiB of the USB controller, see src/usb_ram.rs. Not a part of MEMORY, as picotool takes no file with a
   section there. */
usb_ram = 0x50100000;

PROVIDE(start_to_end = __end_block_addr - __start_block_addr);
PROVIDE(end_to_start = __start_block_addr - __end_block_addr);
