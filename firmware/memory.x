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

PROVIDE(start_to_end = __end_block_addr - __start_block_addr);
PROVIDE(end_to_start = __start_block_addr - __end_block_addr);
