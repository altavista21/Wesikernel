.intel_syntax noprefix
.section .rodata.ap_trampoline,"a",@progbits
.balign 16
.global ap_trampoline_start
.global ap_trampoline_end
.type ap_trampoline_start,@object

.code16
ap_trampoline_start:
    cli
    cld

    // SIPI starts at CS:0000. DS remains based on the trampoline segment.
    mov ax, cs
    mov ds, ax

    // Obtain the current 16-bit IP without creating an absolute relocation.
    call 1f
1:
    pop si
    lea di, [si + (gdt_start - 1b)]

    // Build the physical GDT base: (CS << 4) + the GDT's segment offset.
    mov ax, cs
    movzx eax, ax
    shl eax, 4
    movzx ebx, di
    add eax, ebx
    mov dword ptr [di + (gdt_descriptor - gdt_start) + 2], eax

    // Build the physical 32-bit protected-mode entry pointer.
    movzx ebx, word ptr [si]
    // The entry offset is a link-time constant relative to the GDT start.
    mov ebx, (protected_mode_entry - gdt_start)
    add ebx, eax
    mov dword ptr [di + (protected_mode_far_pointer - gdt_start)], ebx

    lgdt [di + (gdt_descriptor - gdt_start)]

    mov eax, cr0
    or eax, 1
    mov cr0, eax
    jmp fword ptr [di + (protected_mode_far_pointer - gdt_start)]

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
