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


/// Handles an unexpected hardware interrupt before the IRQ routing/EOI path exists.
#[unsafe(no_mangle)]
pub extern "C" fn wesikernel_interrupt_handler(vector: u64, error_code: u64) -> ! {
    let mut writer = serial::EmergencyWriter;
    let _ = writeln!(
        writer,
        "FATAL UNHANDLED INTERRUPT: vector={} error={:#018x}",
        vector, error_code
    );

    loop {
        // SAFETY: IRQ dispatch is intentionally fail-stop until controller routing and EOI exist.
        unsafe {
            asm!("cli", "hlt", options(nomem, nostack));
        }
    }
}
