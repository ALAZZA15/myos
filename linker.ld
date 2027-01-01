/* linker.ld — Kernel low boot stub dan higher-half image */

ENTRY(_start)

SECTIONS
{
    . = 1M;

    .boot : ALIGN(4K)
    {
        KEEP(*(.multiboot))
        *(.boot.text)
        *(.boot.data)
        *(.boot.bss)
    }

    __boot_phys_end = LOADADDR(.boot) + SIZEOF(.boot);
    KERNEL_VIRTUAL_BASE = 0xFFFFFFFF80000000;
    . = KERNEL_VIRTUAL_BASE + ALIGN(__boot_phys_end, 4K);

    _kernel_virtual_start = .;
    .text ALIGN(4K) : AT(ADDR(.text) - KERNEL_VIRTUAL_BASE)
    {
        *(.text.entry)
        *(.text .text.*)
    }

    .rodata ALIGN(4K) : AT(ADDR(.rodata) - KERNEL_VIRTUAL_BASE)
    {
        *(.rodata .rodata.*)
    }

    .data ALIGN(4K) : AT(ADDR(.data) - KERNEL_VIRTUAL_BASE)
    {
        *(.data .data.*)
    }

    .bss ALIGN(4K) (NOLOAD) : AT(ADDR(.bss) - KERNEL_VIRTUAL_BASE)
    {
        *(COMMON)
        *(.bss .bss.*)
    }

    _kernel_phys_start = LOADADDR(.text);
    _kernel_virtual_end = .;
    _kernel_phys_end = LOADADDR(.bss) + SIZEOF(.bss);
    _end = _kernel_phys_end;
}
