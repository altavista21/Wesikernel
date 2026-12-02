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
}

#[repr(C, packed)]
struct IdtPointer {
    limit: u16,
    base: u64,
}

static mut IDT: [IdtEntry; IDT_ENTRIES] = [IdtEntry::missing(); IDT_ENTRIES];

global_asm!(
    ".global wesikernel_interrupt_halt_stub",
    ".type wesikernel_interrupt_halt_stub, @function",
    "wesikernel_interrupt_halt_stub:",
    "cli",
    "2:",
    "hlt",
    "jmp 2b",
);

unsafe extern "C" {
    fn wesikernel_interrupt_halt_stub();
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
    }

    let idtr = IdtPointer {
        limit: (size_of::<[IdtEntry; IDT_ENTRIES]>() - 1) as u16,
        base: addr_of!(IDT) as u64,
    };

    // SAFETY: IDTR references the fully initialized, static 256-entry IDT.
    unsafe {
        asm!(
            "lidt [{idtr}]",
            idtr = in(reg) &idtr,
            options(readonly, nostack, preserves_flags),
        );
    }
}
