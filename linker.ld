ENTRY(_start)

KERNEL_BASE = 0xffffffff80000000;

PHDRS
{
    text    PT_LOAD FLAGS(5);
    rodata  PT_LOAD FLAGS(4);
    data    PT_LOAD FLAGS(6);
}

SECTIONS
{
    . = KERNEL_BASE;

    .text : ALIGN(4K)
    {
        KEEP(*(.text._start))
        *(.text .text.*)
    } :text

    .rodata.ap_trampoline : ALIGN(4K)
    {
        KEEP(*(.rodata.ap_trampoline))
    } :rodata

    .rodata : ALIGN(4K)
    {
        *(.rodata .rodata.*)
    } :rodata

    .limine_requests : ALIGN(4K)
    {
        KEEP(*(.limine_requests_start))
        KEEP(*(.limine_requests))
        KEEP(*(.limine_requests_end))
    } :data

    .data : ALIGN(4K)
    {
        *(.data .data.*)
    } :data

    .bss : ALIGN(4K)
    {
        *(COMMON)
        *(.bss .bss.*)
    } :data

    /DISCARD/ :
    {
        *(.eh_frame .eh_frame.*)
        *(.comment)
    }
}
