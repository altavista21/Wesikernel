use core::sync::atomic::{AtomicU64, Ordering};

pub const LAPIC_TIMER_VECTOR: u8 = 0x40;

static TICKS: AtomicU64 = AtomicU64::new(0);

/// Minimal Local APIC timer callback. It performs no allocation or blocking.
pub extern "C" fn interrupt_handler(vector: u8) {
    if vector == LAPIC_TIMER_VECTOR {
        TICKS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Returns the number of Local APIC timer interrupts handled on this CPU.
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Acquire)
}
