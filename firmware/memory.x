MEMORY {
    /* Raspberry Pi Pico 2 W: 4 MB QSPI Flash + 520 KB on-chip SRAM */
    FLASH : ORIGIN = 0x10000000, LENGTH = 4096K
    RAM   : ORIGIN = 0x20000000, LENGTH = 512K
}
