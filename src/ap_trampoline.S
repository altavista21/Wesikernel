.intel_syntax noprefix
.section .rodata.ap_trampoline,"a",@progbits
.balign 16
.global ap_trampoline_start
.global ap_trampoline_end
.type ap_trampoline_start,@object

.set AP_PARAMETERS_OFFSET, 0x0f00
.set AP_PARAMETERS_MAGIC_LOW, 0x41503031
.set AP_PARAMETERS_MAGIC_HIGH, 0x57455349
.set AP_PARAMETERS_VERSION, 1
.set AP_PARAMETERS_SIZE, 56

.code16
ap_trampoline_start:
    cli
    mov dx, 0xe9
    mov al, 0x41
    out dx, al
    cld

    // SIPI starts at CS:0000. Keep all real-mode data accesses segment-relative.
    mov ax, cs
    mov ds, ax
    // AP startup leaves SS:SP undefined. Establish a private real-mode stack
    // in the unused tail of this page before CALL pushes its return address.
    mov ss, ax
    mov sp, 0x0e00
    mov dx, 0xe9
    mov al, 0x53
    out dx, al

    // Obtain the runtime instruction pointer without an absolute relocation.
    call .Ltrampoline_return
.Ltrampoline_return:
    pop si
    mov dx, 0xe9
    mov al, 0x52
    out dx, al
    lea di, [si + AP_GDT_FROM_RETURN]

    // Preserve the physical trampoline page base for later parameter access.
    mov ax, cs
    movzx ebp, ax
    shl ebp, 4

    // Patch the physical GDT base and protected-mode far pointer.
    movzx eax, ax
    shl eax, 4
    movzx ebx, di
    add eax, ebx
    mov dword ptr [di + AP_GDT_DESCRIPTOR_OFFSET + 2], eax

    mov ebx, offset AP_PROTECTED_ENTRY_OFFSET
    mov eax, ebx
    out dx, al
    shr eax, 8
    out dx, al
    shr eax, 8
    out dx, al
    shr eax, 8
    out dx, al
    mov eax, dword ptr [di + AP_GDT_DESCRIPTOR_OFFSET + 2]
    add ebx, eax
    mov dword ptr [di + AP_FAR_POINTER_OFFSET], ebx

    // Patch the long-mode far pointer while paging is still disabled.
    mov ebx, offset AP_LONG_MODE_ENTRY_OFFSET
    add ebx, ebp
    mov dword ptr [di + AP_LONG_MODE_POINTER_FROM_GDT], ebx
    mov dx, 0xe9
    mov al, 0x47
    out dx, al

    lgdt [di + AP_GDT_DESCRIPTOR_OFFSET]
    mov dx, 0xe9
    mov al, 0x4c
    out dx, al
    mov eax, dword ptr [di + AP_GDT_DESCRIPTOR_OFFSET + 2]
    out dx, al
    shr eax, 8
    out dx, al
    shr eax, 8
    out dx, al
    shr eax, 8
    out dx, al
    mov eax, dword ptr [di + AP_FAR_POINTER_OFFSET]
    out dx, al
    shr eax, 8
    out dx, al
    shr eax, 8
    out dx, al
    shr eax, 8
    out dx, al
    mov ax, word ptr [di + AP_FAR_POINTER_OFFSET + 4]
    out dx, al
    shr ax, 8
    out dx, al

    mov eax, cr0
    or eax, 1
    mov cr0, eax
    mov dx, 0xe9
    mov al, 0x4a
    out dx, al
    jmp fword ptr [di + AP_FAR_POINTER_OFFSET]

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

long_mode_far_pointer:
    .long 0
    .word 0x18

.code32
protected_mode_entry:
    cli
    mov dx, 0xe9
    mov al, 0x50
    out dx, al
    mov eax, ebp
    out dx, al
    shr eax, 8
    out dx, al
    shr eax, 8
    out dx, al
    shr eax, 8
    out dx, al
    mov eax, dword ptr [ebp + AP_PARAMETERS_OFFSET]
    out dx, al
    shr eax, 8
    out dx, al
    shr eax, 8
    out dx, al
    shr eax, 8
    out dx, al
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax

    // Validate the fixed handoff record before touching paging controls.
    cmp dword ptr [ebp + AP_PARAMETERS_OFFSET], AP_PARAMETERS_MAGIC_LOW
    jne .Ltrampoline_halt
    mov al, 0x31
    out dx, al
    cmp dword ptr [ebp + AP_PARAMETERS_OFFSET + 4], AP_PARAMETERS_MAGIC_HIGH
    jne .Ltrampoline_halt
    mov al, 0x32
    out dx, al
    cmp dword ptr [ebp + AP_PARAMETERS_OFFSET + 8], AP_PARAMETERS_VERSION
    jne .Ltrampoline_halt
    mov al, 0x33
    out dx, al
    cmp dword ptr [ebp + AP_PARAMETERS_OFFSET + 12], AP_PARAMETERS_SIZE
    jne .Ltrampoline_halt
    mov al, 0x34
    out dx, al

    // Require CPUID, PAE, and long-mode support before changing control registers.
    mov eax, 1
    cpuid
    test edx, (1 << 6)
    jz .Ltrampoline_halt

    // Reject a SIPI delivered to a CPU other than the AP in the handoff record.
    mov eax, ebx
    shr eax, 24
    cmp eax, dword ptr [ebp + AP_PARAMETERS_OFFSET + 20]
    jne .Ltrampoline_halt

    mov eax, 0x80000000
    cpuid
    cmp eax, 0x80000001
    jb .Ltrampoline_halt

    mov eax, 0x80000001
    cpuid
    test edx, (1 << 29)
    jz .Ltrampoline_halt
    test edx, (1 << 20)
    jz .Ltrampoline_halt

    // The Rust side rejects CR3 roots above 4 GiB; verify rather than truncate.
    cmp dword ptr [ebp + AP_PARAMETERS_OFFSET + 36], 0
    jne .Ltrampoline_halt
    mov eax, dword ptr [ebp + AP_PARAMETERS_OFFSET + 32]
    test eax, 0x0fff
    jnz .Ltrampoline_halt

    // Match the BSP's active four- or five-level paging mode.
    mov ecx, dword ptr [ebp + AP_PARAMETERS_OFFSET + 28]
    cmp ecx, 4
    je .Lpaging_four_levels
    cmp ecx, 5
    jne .Ltrampoline_halt

    // Check the maximum basic CPUID leaf before querying structured features.
    xor eax, eax
    cpuid
    cmp eax, 7
    jb .Ltrampoline_halt

    mov eax, 7
    xor ecx, ecx
    cpuid
    test ecx, (1 << 16)
    jz .Ltrampoline_halt

    mov eax, cr4
    or eax, (1 << 5) | (1 << 12)
    jmp .Lset_cr4

.Lpaging_four_levels:
    mov eax, cr4
    or eax, (1 << 5)
    and eax, ~(1 << 12)

.Lset_cr4:
    mov cr4, eax

    mov eax, dword ptr [ebp + AP_PARAMETERS_OFFSET + 32]
    mov cr3, eax

    // Enable EFER.LME and EFER.NXE before setting CR0.PG.
    mov ecx, 0xc0000080
    rdmsr
    or eax, (1 << 8) | (1 << 11)
    wrmsr

    mov eax, cr0
    or eax, (1 << 31) | 1
    mov cr0, eax

    mov dx, 0xe9
    mov al, 0x44
    out dx, al

    // The target is still in the low identity-mapped trampoline page.
    jmp fword ptr [ebp + AP_LONG_MODE_POINTER_OFFSET]

.Ltrampoline_halt:
    cli
1:
    hlt
    jmp 1b

.code64
long_mode_entry:
    cli
    mov dx, 0xe9
    mov al, 0x45
    out dx, al
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax

    // Install the validated stack and transfer logical CPU ID in the SysV ABI.
    mov rsp, qword ptr [rbp + AP_PARAMETERS_OFFSET + 40]
    and rsp, -16
    sub rsp, 8
    mov edi, dword ptr [rbp + AP_PARAMETERS_OFFSET + 16]
    mov rax, qword ptr [rbp + AP_PARAMETERS_OFFSET + 48]
    test rax, rax
    jz .Llong_mode_halt
    push rax
    mov dx, 0xe9
    mov al, 0x46
    out dx, al
    pop rax
    jmp rax

.Llong_mode_halt:
    cli
2:
    hlt
    jmp 2b

ap_trampoline_end:

.set AP_GDT_FROM_RETURN, gdt_start - .Ltrampoline_return
.set AP_GDT_DESCRIPTOR_OFFSET, gdt_descriptor - gdt_start
.set AP_PROTECTED_ENTRY_OFFSET, protected_mode_entry - gdt_start
.set AP_FAR_POINTER_OFFSET, protected_mode_far_pointer - gdt_start
.set AP_LONG_MODE_ENTRY_OFFSET, long_mode_entry - ap_trampoline_start
.set AP_LONG_MODE_POINTER_FROM_GDT, long_mode_far_pointer - gdt_start
.set AP_LONG_MODE_POINTER_OFFSET, long_mode_far_pointer - ap_trampoline_start

.size ap_trampoline_start, ap_trampoline_end - ap_trampoline_start
