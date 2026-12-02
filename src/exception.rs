use core::arch::asm;
use core::fmt::Write;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::serial;

const LEGACY_IRQ_COUNT: usize = 16;
const LEGACY_IRQ_VECTOR_BASE: u64 = 32;

static IRQ_HANDLERS: [AtomicUsize; LEGACY_IRQ_COUNT] =
    [const { AtomicUsize::new(0) }; LEGACY_IRQ_COUNT];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IrqRegistrationError {
    InterruptsEnabled,
    InvalidIrq,
    AlreadyRegistered,
}

/// Registers a legacy IRQ callback while CPU maskable interrupts are disabled.
///
/// The callback must be short, non-blocking, and must not enable interrupts.
/// Registration is intended for early single-core initialization.
pub fn register_irq_handler(
    irq: u8,
    handler: extern "C" fn(u8),
) -> Result<(), IrqRegistrationError> {
    let flags: u64;
    // SAFETY: PUSHFQ reads RFLAGS without changing CPU state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) flags, options(nomem, preserves_flags));
    }
    if flags & (1 << 9) != 0 {
        return Err(IrqRegistrationError::InterruptsEnabled);
    }

    let slot = IRQ_HANDLERS
        .get(irq as usize)
        .ok_or(IrqRegistrationError::InvalidIrq)?;
    slot.compare_exchange(0, handler as usize, Ordering::Release, Ordering::Relaxed)
        .map(|_| ())
        .map_err(|_| IrqRegistrationError::AlreadyRegistered)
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

/// Handles a fatal processor exception and never returns.
#[unsafe(no_mangle)]
pub extern "C" fn wesikernel_exception_handler(vector: u64, error_code: u64) -> ! {
    let mut writer = serial::EmergencyWriter;
    let _ = writeln!(
        writer,
        "FATAL CPU EXCEPTION: vector={} error={:#018x}",
        vector, error_code
    );

    loop {
        // SAFETY: Fatal processor exceptions are not recoverable in this early kernel.
        unsafe {
            asm!("cli", "hlt", options(nomem, nostack));
        }
    }
}

/// Dispatches a legacy APIC IRQ and returns through the saved interrupt frame.
#[unsafe(no_mangle)]
pub extern "C" fn wesikernel_interrupt_handler(vector: u64, error_code: u64) {
    if error_code != 0
        || !(LEGACY_IRQ_VECTOR_BASE..LEGACY_IRQ_VECTOR_BASE + LEGACY_IRQ_COUNT as u64)
            .contains(&vector)
    {
        crate::apic::end_of_interrupt();
        fatal_unhandled_interrupt(vector, error_code);
    }

    let irq = (vector - LEGACY_IRQ_VECTOR_BASE) as usize;
    let handler = IRQ_HANDLERS[irq].load(Ordering::Acquire);
    if handler == 0 {
        crate::apic::end_of_interrupt();
        fatal_unhandled_interrupt(vector, error_code);
    }

    // SAFETY: Registration stores only non-null extern "C" function pointers in this slot.
    let callback: extern "C" fn(u8) = unsafe { core::mem::transmute(handler) };
    callback(irq as u8);

    // The spurious APIC vector has a separate stub and never reaches this dispatcher.
    crate::apic::end_of_interrupt();
}
