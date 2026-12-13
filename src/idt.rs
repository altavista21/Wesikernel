use core::arch::asm;
use core::arch::global_asm;
use core::mem::size_of;
use core::ptr::{addr_of, addr_of_mut};

const IDT_ENTRIES: usize = 256;
const KERNEL_CODE_SELECTOR: u16 = 0x08;
const INTERRUPT_GATE_ATTRIBUTES: u8 = 0x8e;

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    attributes: u8,
    offset_middle: u16,
    offset_high: u32,
    reserved: u32,
}

impl IdtEntry {
    const fn missing() -> Self {
        Self {
            offset_low: 0,
            selector: 0,
            ist: 0,
            attributes: 0,
            offset_middle: 0,
            offset_high: 0,
            reserved: 0,
        }
    }

    fn interrupt_gate(handler: u64) -> Self {
        Self {
            offset_low: handler as u16,
            selector: KERNEL_CODE_SELECTOR,
            ist: 0,
            attributes: INTERRUPT_GATE_ATTRIBUTES,
            offset_middle: (handler >> 16) as u16,
            offset_high: (handler >> 32) as u32,
            reserved: 0,
        }
    }

    fn user_interrupt_gate(handler: u64) -> Self {
        Self {
            offset_low: handler as u16,
            selector: KERNEL_CODE_SELECTOR,
            ist: 0,
            attributes: 0xee,
            offset_middle: (handler >> 16) as u16,
            offset_high: (handler >> 32) as u32,
            reserved: 0,
        }
    }
}

#[repr(C, packed)]
struct IdtPointer {
    limit: u16,
    base: u64,
}

#[repr(C)]
pub struct InterruptFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error_code: u64,
    pub instruction_pointer: u64,
    pub code_segment: u64,
    pub rflags: u64,
}

/// Complete processor frame created when an exception crosses from Ring 3 to Ring 0.
/// The trailing RSP and SS fields are present only for a privilege transition.
#[repr(C)]
pub struct UserExceptionFrame {
    pub common: InterruptFrame,
    pub user_stack_pointer: u64,
    pub user_stack_segment: u64,
}

const _: () = {
    assert!(size_of::<UserExceptionFrame>() == 176);
    assert!(core::mem::offset_of!(UserExceptionFrame, user_stack_pointer) == 160);
    assert!(core::mem::offset_of!(UserExceptionFrame, user_stack_segment) == 168);
};

impl InterruptFrame {
    /// Returns whether the interrupted code was running in ring 0.
    pub const fn originated_in_kernel(&self) -> bool {
        self.code_segment & 0x3 == 0
    }

    /// Checks that the saved frame agrees with the dispatcher arguments.
    pub const fn matches_interrupt(&self, vector: u64, error_code: u64) -> bool {
        self.vector == vector && self.error_code == error_code
    }

    /// Identifies a Local APIC timer interrupt received in kernel mode.
    pub const fn is_kernel_timer_interrupt(&self) -> bool {
        self.vector == crate::timer::LAPIC_TIMER_VECTOR as u64
            && self.error_code == 0
            && self.originated_in_kernel()
    }

    /// Returns the interrupted RSP for a ring-0 interrupt frame.
    ///
    /// In ring 0, the CPU pushes only RIP, CS, and RFLAGS. The stub then
    /// pushes the vector, error code, and 15 general-purpose registers.
    /// User-mode frames also contain the old RSP and SS and are not yet
    /// supported by this kernel's interrupt-frame representation.
    pub fn interrupted_stack_pointer(&self) -> Option<u64> {
        if self.originated_in_kernel() {
            Some((self as *const Self as u64) + size_of::<Self>() as u64)
        } else {
            None
        }
    }
}

// The common IRQ stub pushes registers in reverse declaration order, then
// vector/error code, followed by the CPU-pushed RIP/CS/RFLAGS ring-0 frame.
const _: () = {
    assert!(core::mem::offset_of!(InterruptFrame, r15) == 0);
    assert!(core::mem::offset_of!(InterruptFrame, r14) == 8);
    assert!(core::mem::offset_of!(InterruptFrame, r13) == 16);
    assert!(core::mem::offset_of!(InterruptFrame, r12) == 24);
    assert!(core::mem::offset_of!(InterruptFrame, r11) == 32);
    assert!(core::mem::offset_of!(InterruptFrame, r10) == 40);
    assert!(core::mem::offset_of!(InterruptFrame, r9) == 48);
    assert!(core::mem::offset_of!(InterruptFrame, r8) == 56);
    assert!(core::mem::offset_of!(InterruptFrame, rbp) == 64);
    assert!(core::mem::offset_of!(InterruptFrame, rdi) == 72);
    assert!(core::mem::offset_of!(InterruptFrame, rsi) == 80);
    assert!(core::mem::offset_of!(InterruptFrame, rdx) == 88);
    assert!(core::mem::offset_of!(InterruptFrame, rcx) == 96);
    assert!(core::mem::offset_of!(InterruptFrame, rbx) == 104);
    assert!(core::mem::offset_of!(InterruptFrame, rax) == 112);
    assert!(core::mem::offset_of!(InterruptFrame, vector) == 120);
    assert!(core::mem::offset_of!(InterruptFrame, error_code) == 128);
    assert!(core::mem::offset_of!(InterruptFrame, instruction_pointer) == 136);
    assert!(core::mem::offset_of!(InterruptFrame, code_segment) == 144);
    assert!(core::mem::offset_of!(InterruptFrame, rflags) == 152);
    assert!(size_of::<InterruptFrame>() == 160);
};

static mut IDT: [IdtEntry; IDT_ENTRIES] = [IdtEntry::missing(); IDT_ENTRIES];

global_asm!(
    ".global wesikernel_interrupt_halt_stub",
    ".type wesikernel_interrupt_halt_stub, @function",
    "wesikernel_interrupt_halt_stub:",
    "    cli",
    "2:",
    "    hlt",
    "    jmp 2b",
    ".global wesikernel_spurious_apic_stub",
    ".type wesikernel_spurious_apic_stub, @function",
    "wesikernel_spurious_apic_stub:",
    "    iretq",
    ".macro ISR_NOERR num",
    "    .global wesikernel_isr_\\num",
    "    .type wesikernel_isr_\\num, @function",
    "wesikernel_isr_\\num:",
    "    push 0",
    "    push \\num",
    "    jmp wesikernel_exception_common",
    ".endm",
    ".macro ISR_IRQ num",
    "    .global wesikernel_isr_\\num",
    "    .type wesikernel_isr_\\num, @function",
    "wesikernel_isr_\\num:",
    "    push 0",
    "    push \\num",
    "    jmp wesikernel_interrupt_common",
    ".endm",
    ".macro ISR_ERR num",
    "    .global wesikernel_isr_\\num",
    "    .type wesikernel_isr_\\num, @function",
    "wesikernel_isr_\\num:",
    "    push \\num",
    "    jmp wesikernel_exception_common",
    ".endm",
    "ISR_NOERR 0",
    "ISR_NOERR 1",
    "ISR_NOERR 2",
    "ISR_NOERR 3",
    "ISR_NOERR 4",
    "ISR_NOERR 5",
    "ISR_NOERR 6",
    "ISR_NOERR 7",
    "ISR_ERR 8",
    "ISR_NOERR 9",
    "ISR_ERR 10",
    "ISR_ERR 11",
    "ISR_ERR 12",
    "ISR_ERR 13",
    "ISR_ERR 14",
    "ISR_NOERR 15",
    "ISR_NOERR 16",
    "ISR_ERR 17",
    "ISR_NOERR 18",
    "ISR_NOERR 19",
    "ISR_NOERR 20",
    "ISR_ERR 21",
    "ISR_NOERR 22",
    "ISR_NOERR 23",
    "ISR_NOERR 24",
    "ISR_NOERR 25",
    "ISR_NOERR 26",
    "ISR_NOERR 27",
    "ISR_NOERR 28",
    "ISR_ERR 29",
    "ISR_ERR 30",
    "ISR_NOERR 31",
    "ISR_IRQ 32",
    "ISR_IRQ 33",
    "ISR_IRQ 34",
    "ISR_IRQ 35",
    "ISR_IRQ 36",
    "ISR_IRQ 37",
    "ISR_IRQ 38",
    "ISR_IRQ 39",
    "ISR_IRQ 40",
    "ISR_IRQ 41",
    "ISR_IRQ 42",
    "ISR_IRQ 43",
    "ISR_IRQ 44",
    "ISR_IRQ 45",
    "ISR_IRQ 46",
    "ISR_IRQ 47",
    "ISR_IRQ 64",
    "ISR_IRQ 65",
    ".global wesikernel_syscall_stub",
    ".type wesikernel_syscall_stub, @function",
    "wesikernel_syscall_stub:",
    "    push 0",
    "    push 128",
    "    jmp wesikernel_syscall_common",
    ".global wesikernel_exception_common",
    ".type wesikernel_exception_common, @function",
    "wesikernel_exception_common:",
    "    cli",
    "    pushfq",
    "    and qword ptr [rsp], -262145",
    "    popfq",
    "    cld",
    "    push rax",
    "    push rbx",
    "    push rcx",
    "    push rdx",
    "    push rsi",
    "    push rdi",
    "    push rbp",
    "    push r8",
    "    push r9",
    "    push r10",
    "    push r11",
    "    push r12",
    "    push r13",
    "    push r14",
    "    push r15",
    "    mov rdi, qword ptr [rsp + 120]",
    "    mov rsi, qword ptr [rsp + 128]",
    "    mov rdx, rsp",
    "    and rsp, -16",
    "    call wesikernel_exception_handler",
    "2:",
    "    cli",
    "    hlt",
    "    jmp 2b",
    ".global wesikernel_interrupt_common",
    ".type wesikernel_interrupt_common, @function",
    "wesikernel_interrupt_common:",
    "    cli",
    "    pushfq",
    "    and qword ptr [rsp], -262145",
    "    popfq",
    "    push rax",
    "    push rbx",
    "    push rcx",
    "    push rdx",
    "    push rsi",
    "    push rdi",
    "    push rbp",
    "    push r8",
    "    push r9",
    "    push r10",
    "    push r11",
    "    push r12",
    "    push r13",
    "    push r14",
    "    push r15",
    "    mov rdi, qword ptr [rsp + 120]",
    "    mov rsi, qword ptr [rsp + 128]",
    "    mov r12, rsp",
    "    lea rdx, [r12]",
    "    and rsp, -16",
    "    cld",
    "    call wesikernel_interrupt_handler",
    "    test rax, rax",
    "    jz 3f",
    "    mov rsp, rax",
    "    pop r15",
    "    pop r14",
    "    pop r13",
    "    pop r12",
    "    pop r11",
    "    pop r10",
    "    pop r9",
    "    pop r8",
    "    pop rbp",
    "    pop rdi",
    "    pop rsi",
    "    pop rdx",
    "    pop rcx",
    "    pop rbx",
    "    pop rax",
    "    add rsp, 16",
    "    iretq",
    "3:",
    "    cli",
    "4:",
    "    hlt",
    "    jmp 4b",
    ".global wesikernel_syscall_common",
    ".type wesikernel_syscall_common, @function",
    "wesikernel_syscall_common:",
    "    cli",
    "    pushfq",
    "    and qword ptr [rsp], -262145",
    "    popfq",
    "    cld",
    "    push rax",
    "    push rbx",
    "    push rcx",
    "    push rdx",
    "    push rsi",
    "    push rdi",
    "    push rbp",
    "    push r8",
    "    push r9",
    "    push r10",
    "    push r11",
    "    push r12",
    "    push r13",
    "    push r14",
    "    push r15",
    "    mov r12, rsp",
    "    mov rdi, r12",
    "    and rsp, -16",
    "    call wesikernel_syscall_handler",
    "    test rax, rax",
    "    jz 5f",
    "    mov rsp, rax",
    "    pop r15",
    "    pop r14",
    "    pop r13",
    "    pop r12",
    "    pop r11",
    "    pop r10",
    "    pop r9",
    "    pop r8",
    "    pop rbp",
    "    pop rdi",
    "    pop rsi",
    "    pop rdx",
    "    pop rcx",
    "    pop rbx",
    "    pop rax",
    "    add rsp, 16",
    "    iretq",
    "5:",
    "    cli",
    "6:",
    "    hlt",
    "    jmp 6b",
);

unsafe extern "C" {
    fn wesikernel_interrupt_halt_stub();
    fn wesikernel_spurious_apic_stub();
    fn wesikernel_isr_0();
    fn wesikernel_isr_1();
    fn wesikernel_isr_2();
    fn wesikernel_isr_3();
    fn wesikernel_isr_4();
    fn wesikernel_isr_5();
    fn wesikernel_isr_6();
    fn wesikernel_isr_7();
    fn wesikernel_isr_8();
    fn wesikernel_isr_9();
    fn wesikernel_isr_10();
    fn wesikernel_isr_11();
    fn wesikernel_isr_12();
    fn wesikernel_isr_13();
    fn wesikernel_isr_14();
    fn wesikernel_isr_15();
    fn wesikernel_isr_16();
    fn wesikernel_isr_17();
    fn wesikernel_isr_18();
    fn wesikernel_isr_19();
    fn wesikernel_isr_20();
    fn wesikernel_isr_21();
    fn wesikernel_isr_22();
    fn wesikernel_isr_23();
    fn wesikernel_isr_24();
    fn wesikernel_isr_25();
    fn wesikernel_isr_26();
    fn wesikernel_isr_27();
    fn wesikernel_isr_28();
    fn wesikernel_isr_29();
    fn wesikernel_isr_30();
    fn wesikernel_isr_31();
    fn wesikernel_isr_32();
    fn wesikernel_isr_33();
    fn wesikernel_isr_34();
    fn wesikernel_isr_35();
    fn wesikernel_isr_36();
    fn wesikernel_isr_37();
    fn wesikernel_isr_38();
    fn wesikernel_isr_39();
    fn wesikernel_isr_40();
    fn wesikernel_isr_41();
    fn wesikernel_isr_42();
    fn wesikernel_isr_43();
    fn wesikernel_isr_44();
    fn wesikernel_isr_45();
    fn wesikernel_isr_46();
    fn wesikernel_isr_47();
    fn wesikernel_isr_64();
    fn wesikernel_isr_65();
    fn wesikernel_syscall_stub();
}

/// Installs a complete IDT whose entries safely halt on unexpected events.
///
/// This is an early-kernel safety table, not a recoverable exception subsystem.
/// Interrupts remain disabled until a real interrupt controller is configured.
pub fn initialize() {
    let handler = wesikernel_interrupt_halt_stub as *const () as u64;
    let entry = IdtEntry::interrupt_gate(handler);

    // SAFETY: IDT is static writable storage and each entry is initialized before LIDT.
    unsafe {
        let idt_ptr = addr_of_mut!(IDT).cast::<IdtEntry>();
        for index in 0..IDT_ENTRIES {
            idt_ptr.add(index).write(entry);
        }

        let exception_handlers: [u64; 32] = [
            wesikernel_isr_0 as *const () as u64,
            wesikernel_isr_1 as *const () as u64,
            wesikernel_isr_2 as *const () as u64,
            wesikernel_isr_3 as *const () as u64,
            wesikernel_isr_4 as *const () as u64,
            wesikernel_isr_5 as *const () as u64,
            wesikernel_isr_6 as *const () as u64,
            wesikernel_isr_7 as *const () as u64,
            wesikernel_isr_8 as *const () as u64,
            wesikernel_isr_9 as *const () as u64,
            wesikernel_isr_10 as *const () as u64,
            wesikernel_isr_11 as *const () as u64,
            wesikernel_isr_12 as *const () as u64,
            wesikernel_isr_13 as *const () as u64,
            wesikernel_isr_14 as *const () as u64,
            wesikernel_isr_15 as *const () as u64,
            wesikernel_isr_16 as *const () as u64,
            wesikernel_isr_17 as *const () as u64,
            wesikernel_isr_18 as *const () as u64,
            wesikernel_isr_19 as *const () as u64,
            wesikernel_isr_20 as *const () as u64,
            wesikernel_isr_21 as *const () as u64,
            wesikernel_isr_22 as *const () as u64,
            wesikernel_isr_23 as *const () as u64,
            wesikernel_isr_24 as *const () as u64,
            wesikernel_isr_25 as *const () as u64,
            wesikernel_isr_26 as *const () as u64,
            wesikernel_isr_27 as *const () as u64,
            wesikernel_isr_28 as *const () as u64,
            wesikernel_isr_29 as *const () as u64,
            wesikernel_isr_30 as *const () as u64,
            wesikernel_isr_31 as *const () as u64,
        ];

        for (vector, handler) in exception_handlers.iter().enumerate() {
            idt_ptr
                .add(vector)
                .write(IdtEntry::interrupt_gate(*handler));
        }

        let irq_handlers: [u64; 16] = [
            wesikernel_isr_32 as *const () as u64,
            wesikernel_isr_33 as *const () as u64,
            wesikernel_isr_34 as *const () as u64,
            wesikernel_isr_35 as *const () as u64,
            wesikernel_isr_36 as *const () as u64,
            wesikernel_isr_37 as *const () as u64,
            wesikernel_isr_38 as *const () as u64,
            wesikernel_isr_39 as *const () as u64,
            wesikernel_isr_40 as *const () as u64,
            wesikernel_isr_41 as *const () as u64,
            wesikernel_isr_42 as *const () as u64,
            wesikernel_isr_43 as *const () as u64,
            wesikernel_isr_44 as *const () as u64,
            wesikernel_isr_45 as *const () as u64,
            wesikernel_isr_46 as *const () as u64,
            wesikernel_isr_47 as *const () as u64,
        ];

        for (irq, handler) in irq_handlers.iter().enumerate() {
            idt_ptr
                .add(32 + irq)
                .write(IdtEntry::interrupt_gate(*handler));
        }

        // Local APIC timer vector 0x40 has its own interrupt stub.
        idt_ptr.add(0x40).write(IdtEntry::interrupt_gate(
            wesikernel_isr_64 as *const () as u64,
        ));

        // Dedicated TLB shootdown IPI; 0xFF remains reserved for spurious delivery.
        idt_ptr.add(0x41).write(IdtEntry::interrupt_gate(
            wesikernel_isr_65 as *const () as u64,
        ));

        // User-callable software interrupt used as the initial syscall ABI.
        idt_ptr.add(0x80).write(IdtEntry::user_interrupt_gate(
            wesikernel_syscall_stub as *const () as u64,
        ));

        // APIC spurious vector 0xFF must return without sending an EOI.
        idt_ptr.add(0xff).write(IdtEntry::interrupt_gate(
            wesikernel_spurious_apic_stub as *const () as u64,
        ));
    }

    load_current();
}

/// Loads the shared kernel IDT on the current CPU.
///
/// Application processors must call this after entering long mode and before
/// enabling interrupts. The IDT storage is shared by all CPUs.
pub fn load_current() {
    let idtr = IdtPointer {
        limit: (size_of::<[IdtEntry; IDT_ENTRIES]>() - 1) as u16,
        base: addr_of!(IDT) as u64,
    };

    // SAFETY: IDTR references the initialized, static 256-entry IDT.
    unsafe {
        asm!(
            "lidt [{idtr}]",
            idtr = in(reg) &idtr,
            options(readonly, nostack, preserves_flags),
        );
    }
}
