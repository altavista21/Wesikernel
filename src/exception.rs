use core::arch::asm;
use core::fmt::Write;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::serial;

const LEGACY_IRQ_COUNT: usize = 16;
const LEGACY_IRQ_VECTOR_BASE: u64 = 32;
const APIC_VECTOR_LIMIT: u64 = 0xff;

static VECTOR_HANDLERS: [AtomicUsize; 256] = [const { AtomicUsize::new(0) }; 256];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IrqRegistrationError {
    InterruptsEnabled,
    InvalidIrq,
    InvalidVector,
    AlreadyRegistered,
}

fn ensure_interrupts_disabled() -> Result<(), IrqRegistrationError> {
    let flags: u64;
    // SAFETY: PUSHFQ reads RFLAGS without changing CPU state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) flags, options(nomem, preserves_flags));
    }
    if flags & (1 << 9) != 0 {
        return Err(IrqRegistrationError::InterruptsEnabled);
    }
    Ok(())
}

/// Registers a legacy IRQ callback. It receives the IRQ number (0..15).
pub fn register_irq_handler(
    irq: u8,
    handler: extern "C" fn(u8),
) -> Result<(), IrqRegistrationError> {
    if usize::from(irq) >= LEGACY_IRQ_COUNT {
        return Err(IrqRegistrationError::InvalidIrq);
    }
    register_vector_handler((LEGACY_IRQ_VECTOR_BASE as u8) + irq, handler)
}

/// Registers an APIC vector callback while maskable interrupts are disabled.
///
/// The callback receives the interrupt vector. It must be short, non-blocking,
/// and must not enable interrupts. Vector 0xFF is reserved for APIC spurious
/// delivery and cannot be registered here.
pub fn register_vector_handler(
    vector: u8,
    handler: extern "C" fn(u8),
) -> Result<(), IrqRegistrationError> {
    ensure_interrupts_disabled()?;
    if u64::from(vector) < LEGACY_IRQ_VECTOR_BASE || u64::from(vector) >= APIC_VECTOR_LIMIT {
        return Err(IrqRegistrationError::InvalidVector);
    }

    VECTOR_HANDLERS[usize::from(vector)]
        .compare_exchange(0, handler as usize, Ordering::Release, Ordering::Relaxed)
        .map(|_| ())
        .map_err(|_| IrqRegistrationError::AlreadyRegistered)
}

fn exception_name(vector: u64) -> &'static str {
    match vector {
        0 => "divide error",
        1 => "debug",
        2 => "non-maskable interrupt",
        3 => "breakpoint",
        4 => "overflow",
        5 => "bound range",
        6 => "invalid opcode",
        7 => "device not available",
        8 => "double fault",
        10 => "invalid TSS",
        11 => "segment not present",
        12 => "stack-segment fault",
        13 => "general protection fault",
        14 => "page fault",
        16 => "x87 floating-point",
        17 => "alignment check",
        18 => "machine check",
        19 => "SIMD floating-point",
        20 => "virtualization",
        21 => "control protection",
        28 => "hypervisor injection",
        29 => "VMM communication",
        30 => "security exception",
        31 => "reserved exception",
        _ => "unknown exception",
    }
}

fn read_fault_address() -> u64 {
    let address: u64;
    // SAFETY: Reading CR2 is valid in ring 0 and does not alter processor state.
    unsafe {
        asm!("mov {}, cr2", out(reg) address, options(nomem, nostack, preserves_flags));
    }
    address
}

fn fatal_unhandled_interrupt(vector: u64, error_code: u64) -> ! {
    let mut writer = serial::EmergencyWriter;
    let _ = writeln!(
        writer,
        "FATAL UNHANDLED INTERRUPT: vector={} error={:#018x}",
        vector, error_code
    );

    loop {
        // SAFETY: An unhandled interrupt is fatal until a device-specific handler is registered.
        unsafe {
            asm!("cli", "hlt", options(nomem, nostack));
        }
    }
}

/// Handles processor exceptions. Faults from a validated Ring 3 task terminate
/// only that task; exceptions in kernel mode remain fatal.
#[unsafe(no_mangle)]
pub extern "C" fn wesikernel_exception_handler(
    vector: u64,
    error_code: u64,
    frame: *const crate::idt::InterruptFrame,
) -> ! {
    if !frame.is_null() {
        // SAFETY: The exception assembly stub passes its normalized register
        // frame, which always contains the common 160-byte prefix.
        let saved = unsafe { &*frame };
        if !saved.originated_in_kernel() {
            if vector < 32 {
                // The scheduler validates the complete privilege-transition
                // frame against the current task's TSS entry stack before
                // reading its trailing user RSP and SS fields.
                crate::scheduler::terminate_current_user_exception(
                    frame.cast::<crate::idt::UserExceptionFrame>(),
                    vector,
                    error_code,
                );
            }
        }
    }

    let mut writer = serial::EmergencyWriter;
    if let Some(saved) = (!frame.is_null()).then(|| unsafe { &*frame }) {
        let _ = writeln!(
            writer,
            "FATAL CPU EXCEPTION: {} vector={} error={:#018x} rip={:#018x} cs={:#x} rflags={:#018x}",
            exception_name(vector),
            vector,
            error_code,
            saved.instruction_pointer,
            saved.code_segment,
            saved.rflags
        );
    } else {
        let _ = writeln!(
            writer,
            "FATAL CPU EXCEPTION: {} vector={} error={:#018x} frame=null",
            exception_name(vector),
            vector,
            error_code
        );
    }
    if vector == 14 {
        let _ = writeln!(
            writer,
            "FATAL PAGE FAULT ADDRESS: {:#018x}",
            read_fault_address()
        );
    }

    loop {
        // SAFETY: Kernel exceptions and invalid exception frames are fatal.
        unsafe {
            asm!("cli", "hlt", options(nomem, nostack));
        }
    }
}

/// Dispatches registered APIC vectors and returns through the saved interrupt frame.
#[unsafe(no_mangle)]
pub extern "C" fn wesikernel_interrupt_handler(
    vector: u64,
    error_code: u64,
    frame: *mut crate::idt::InterruptFrame,
) -> *mut crate::idt::InterruptFrame {
    if error_code != 0 || !(LEGACY_IRQ_VECTOR_BASE..APIC_VECTOR_LIMIT).contains(&vector) {
        crate::apic::end_of_interrupt();
        fatal_unhandled_interrupt(vector, error_code);
    }

    if frame.is_null() {
        crate::apic::end_of_interrupt();
        fatal_unhandled_interrupt(vector, error_code);
    }

    // SAFETY: The assembly entry point passes the address of the normalized
    // register frame that remains on the interrupted CPU's stack.
    let saved_frame = unsafe { &*frame };
    if !saved_frame.matches_interrupt(vector, error_code) {
        crate::apic::end_of_interrupt();
        fatal_unhandled_interrupt(vector, error_code);
    }

    if vector == u64::from(crate::vmm::TLB_SHOOTDOWN_VECTOR) {
        if !crate::vmm::handle_tlb_shootdown_interrupt() {
            crate::apic::end_of_interrupt();
            fatal_unhandled_interrupt(vector, error_code);
        }
        crate::apic::end_of_interrupt();
        return frame;
    }

    let user_origin = !saved_frame.originated_in_kernel();
    if user_origin && vector == crate::timer::LAPIC_TIMER_VECTOR as u64 && error_code == 0 {
        let handler = VECTOR_HANDLERS[vector as usize].load(Ordering::Acquire);
        if handler == 0 {
            crate::apic::end_of_interrupt();
            fatal_unhandled_interrupt(vector, error_code);
        }
        // SAFETY: Registration stores only non-null extern "C" function pointers.
        let callback: extern "C" fn(u8) = unsafe { core::mem::transmute(handler) };
        callback(vector as u8);
        crate::apic::end_of_interrupt();
        return crate::scheduler::preempt_current_user_interrupt(frame);
    }

    if user_origin
        || (vector == crate::timer::LAPIC_TIMER_VECTOR as u64
            && !saved_frame.is_kernel_timer_interrupt())
    {
        crate::apic::end_of_interrupt();
        fatal_unhandled_interrupt(vector, error_code);
    }

    if vector == crate::timer::LAPIC_TIMER_VECTOR as u64 {
        // The scheduler records this frame only when the interrupted stack
        // belongs to a currently running kernel task on this CPU.
        let _ = crate::scheduler::record_current_interrupt_frame(frame);
    }

    let handler = VECTOR_HANDLERS[vector as usize].load(Ordering::Acquire);
    if handler == 0 {
        crate::apic::end_of_interrupt();
        fatal_unhandled_interrupt(vector, error_code);
    }

    // SAFETY: Registration stores only non-null extern "C" function pointers.
    let callback: extern "C" fn(u8) = unsafe { core::mem::transmute(handler) };
    let callback_argument = if vector < LEGACY_IRQ_VECTOR_BASE + LEGACY_IRQ_COUNT as u64 {
        (vector - LEGACY_IRQ_VECTOR_BASE) as u8
    } else {
        vector as u8
    };
    callback(callback_argument);

    // The spurious APIC vector has a separate stub and never reaches this dispatcher.
    crate::apic::end_of_interrupt();

    // Keep the current frame until the scheduler can safely choose another one.
    frame
}
