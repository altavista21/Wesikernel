use core::arch::asm;
use core::fmt::Write;

use crate::serial;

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

/// Handles an unexpected hardware interrupt and acknowledges its APIC delivery.
#[unsafe(no_mangle)]
pub extern "C" fn wesikernel_interrupt_handler(vector: u64, error_code: u64) -> ! {
    // Acknowledge the in-service APIC interrupt before entering the fail-stop path.
    // The spurious APIC vector has its own IDT stub and never reaches this handler.
    crate::apic::end_of_interrupt();

    let mut writer = serial::EmergencyWriter;
    let _ = writeln!(
        writer,
        "FATAL UNHANDLED INTERRUPT: vector={} error={:#018x}",
        vector, error_code
    );

    loop {
        // SAFETY: Unexpected IRQs remain fail-stop until a registered dispatcher and safe routing exist.
        unsafe {
            asm!("cli", "hlt", options(nomem, nostack));
        }
    }
}
