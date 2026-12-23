/* Casio fx-9860GII (SH7305) linker script for DOOM .g1a add-in.
 *
 * - ROM (flash/XIP) maps at 0x00300200 (immediately after the 512-byte .g1a header).
 * - RAM uses the upper 192 KiB of P1 cached RAM (0x88040000..0x8806FFFF), which is
 *   100% untouched by Casio OS 02.09.0201 (real hardware & ROM emulator) AND below
 *   HLE's 0x88070000 VRAM/heap region (no-ROM HLE mode).
 * - Stack runs in 16 KiB on-chip ILRAM (0xE5200000..0xE5203FF0).
 * - Z_Init dynamically claims the rest of free RAM (up to 0x8807FFF0 on real OS,
 *   or 0x88001000..0x8803FFF0 in HLE) for Doom's Zone heap.
 */

OUTPUT_FORMAT("elf32-sh")
OUTPUT_ARCH(sh)
ENTRY(_start)

MEMORY {
    ROM (rx)  : ORIGIN = 0x00300200, LENGTH = 1536K - 0x200
    RAM (rwx) : ORIGIN = 0x88040000, LENGTH = 192K
}

SECTIONS {
    .text : {
        KEEP(*(.text.start))
        *(.text .text.*)
        . = ALIGN(4);
        *(EXCLUDE_FILE(*doom_iwad.o) .rodata EXCLUDE_FILE(*doom_iwad.o) .rodata.*)
        . = ALIGN(4);
        __data_lma = .;
    } >ROM

    .data : AT(__data_lma) {
        . = ALIGN(4);
        __data_start = .;
        *(.data .data.*)
        . = ALIGN(4);
        __data_end = .;
    } >RAM

    .iwad __data_lma + SIZEOF(.data) : {
        . = ALIGN(4);
        *doom_iwad.o(.rodata .rodata.*)
        . = ALIGN(4);
        __iwad_end = .;
    } >ROM

    ASSERT(__iwad_end <= 0x003C0000, "DOOM.g1a exceeds Casio OS 768 KiB virtual add-in mapping window (0x00300000..0x003BFFFF)")

    .bss (NOLOAD) : {
        . = ALIGN(4);
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        __bss_end = .;
        ___bss_end = .;
    } >RAM

    /DISCARD/ : {
        *(.eh_frame) *(.eh_frame_hdr)
        *(.gcc_except_table*)
        *(.comment) *(.note*)
    }
}
