.intel_syntax noprefix
.section .rodata.ap_trampoline,"a",@progbits
.balign 16
.global ap_trampoline_start
.global ap_trampoline_end
.type ap_trampoline_start,@object

.set AP_TRAMPOLINE_GDT_OFFSET, gdt_start - ap_trampoline_start
.set AP_TRAMPOLINE_PM_ENTRY_OFFSET, protected_mode_entry - ap_trampoline_start

.code16
ap_trampoline_start:
    cli
    cld

    // SIPI enters with CS:IP pointing at the physical trampoline page.
    // Keep DS based on CS so all template data references are position-relative.
    mov ax, cs
    mov ds, ax

    // Patch the GDT descriptor with its physical base address.
    movzx eax, ax
    shl eax, 4
    add eax, AP_TRAMPOLINE_GDT_OFFSET
    mov dword ptr [gdt_descriptor + 2], eax

    // Patch a 16:32 far pointer to the protected-mode entry.
    mov ax, cs
    movzx eax, ax
    shl eax, 4
    add eax, AP_TRAMPOLINE_PM_ENTRY_OFFSET
    mov dword ptr [protected_mode_far_pointer], eax

    lgdt [gdt_descriptor]

    // Enter 32-bit protected mode. The far pointer uses a flat code segment.
    mov eax, cr0
    or eax, 1
    mov cr0, eax
    jmp fword ptr [protected_mode_far_pointer]

.balign 8
gdt_start:
    .quad 0x0000000000000000
    .quad 0x00cf9a000000ffff
    .quad 0x00cf92000000ffff
    .quad 0x00af9a000000ffff
gdt_end:

gdt_descriptor:
    .word gdt_end - gdt_start - 1
    .long 0

protected_mode_far_pointer:
    .long 0
    .word 0x08

.code32
protected_mode_entry:
    cli
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax

1:
    hlt
    jmp 1b

ap_trampoline_end:

.size ap_trampoline_start, ap_trampoline_end - ap_trampoline_start
