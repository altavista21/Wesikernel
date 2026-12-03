.section .rodata.ap_trampoline,"a",@progbits
.balign 16
.global ap_trampoline_start
.global ap_trampoline_end
.type ap_trampoline_start,@object

.code16
ap_trampoline_start:
    cli
    cld
1:
    hlt
    jmp 1b
ap_trampoline_end:

.size ap_trampoline_start, ap_trampoline_end - ap_trampoline_start
