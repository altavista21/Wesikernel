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


.global wesikernel_switch_to_interrupt_frame
.type wesikernel_switch_to_interrupt_frame,@function
// Save the scheduler's callee-saved context, then restore a complete iretq frame.
wesikernel_switch_to_interrupt_frame:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov qword ptr [rdi], rsp
    mov rsp, rsi
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rbp
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rbx
    pop rax
    add rsp, 16
    iretq
.size wesikernel_switch_to_interrupt_frame, . - wesikernel_switch_to_interrupt_frame

.global wesikernel_yield_to_scheduler
.type wesikernel_yield_to_scheduler,@function
// Build an iretq-compatible frame on the task stack, publish it, then resume
// the scheduler context. The frame resumes immediately after this helper call.
wesikernel_yield_to_scheduler:
    push rax
    push rbx
    push rcx
    push rdx
    push rsi
    push rdi
    push rbp
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
    pushfq
    pop rax
    sub rsp, 72
    mov qword ptr [rsp + 24], rax
    mov rax, qword ptr [rsp + 144]
    mov qword ptr [rsp], rax
    mov rax, qword ptr [rsp + 152]
    mov qword ptr [rsp + 8], rax
    mov rax, qword ptr [rsp + 160]
    mov qword ptr [rsp + 16], rax

    // Copy saved registers into the final frame at rsp + 32.
    mov rax, qword ptr [rsp + 72]
    mov qword ptr [rsp + 32], rax
    mov rax, qword ptr [rsp + 80]
    mov qword ptr [rsp + 40], rax
    mov rax, qword ptr [rsp + 88]
    mov qword ptr [rsp + 48], rax
    mov rax, qword ptr [rsp + 96]
    mov qword ptr [rsp + 56], rax
    mov rax, qword ptr [rsp + 104]
    mov qword ptr [rsp + 64], rax
    mov rax, qword ptr [rsp + 112]
    mov qword ptr [rsp + 72], rax
    mov rax, qword ptr [rsp + 120]
    mov qword ptr [rsp + 80], rax
    mov rax, qword ptr [rsp + 128]
    mov qword ptr [rsp + 88], rax
    mov rax, qword ptr [rsp + 136]
    mov qword ptr [rsp + 96], rax
    mov rax, qword ptr [rsp + 144]
    mov qword ptr [rsp + 104], rax
    mov rax, qword ptr [rsp + 152]
    mov qword ptr [rsp + 112], rax
    mov rax, qword ptr [rsp + 160]
    mov qword ptr [rsp + 120], rax
    mov rax, qword ptr [rsp + 168]
    mov qword ptr [rsp + 128], rax
    mov rax, qword ptr [rsp + 176]
    mov qword ptr [rsp + 136], rax
    mov rax, qword ptr [rsp + 184]
    mov qword ptr [rsp + 144], rax

    mov qword ptr [rsp + 152], 0
    mov qword ptr [rsp + 160], 0
    lea rax, [rip + .Lwesikernel_yield_resume]
    mov qword ptr [rsp + 168], rax
    xor eax, eax
    mov ax, cs
    mov qword ptr [rsp + 176], rax
    mov rax, qword ptr [rsp + 24]
    mov qword ptr [rsp + 184], rax

    mov rcx, qword ptr [rsp + 16]
    lea rax, [rsp + 32]
    mov qword ptr [rcx], rax

    mov rdi, qword ptr [rsp]
    mov rsi, qword ptr [rsp + 8]
    mov qword ptr [rdi], rsp
    mov rsp, qword ptr [rsi]
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret

.Lwesikernel_yield_resume:
    ret
.size wesikernel_yield_to_scheduler, . - wesikernel_yield_to_scheduler
