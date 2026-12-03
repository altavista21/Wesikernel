.intel_syntax noprefix
.section .text.context_switch,"ax",@progbits
.global wesikernel_context_switch
.type wesikernel_context_switch,@function

// void wesikernel_context_switch(Context *old, const Context *new)
wesikernel_context_switch:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15

    mov qword ptr [rdi], rsp
    mov rsp, qword ptr [rsi]

    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret

.size wesikernel_context_switch, . - wesikernel_context_switch
