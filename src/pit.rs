use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

const PIT_CHANNEL_0: u16 = 0x40;
const PIT_COMMAND: u16 = 0x43;
const PIT_MODE_0_LOHI_BINARY: u8 = 0x30;
static INTERRUPT_COUNT: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PitError {
    CpuInterruptsEnabled,
    InvalidReloadValue,
}

/// Programs channel 0 in one-shot mode. The caller keeps IRQ0 masked until
/// the handler is registered and the IOAPIC route is explicitly armed.
pub fn initialize_one_shot(reload: u16) -> Result<(), PitError> {
    if reload == 0 {
        return Err(PitError::InvalidReloadValue);
    }

    let flags: u64;
    // SAFETY: PUSHFQ reads RFLAGS without changing the current interrupt state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) flags, options(nomem, preserves_flags));
    }
    if flags & (1 << 9) != 0 {
        return Err(PitError::CpuInterruptsEnabled);
    }

    // SAFETY: The legacy PIT command/data ports are architectural x86 I/O ports.
    unsafe {
        outb(PIT_COMMAND, PIT_MODE_0_LOHI_BINARY);
        outb(PIT_CHANNEL_0, reload as u8);
        outb(PIT_CHANNEL_0, (reload >> 8) as u8);
    }
    Ok(())
}

/// Minimal IRQ callback: no allocation, logging, locking, or blocking.
pub extern "C" fn interrupt_handler(irq: u8) {
    if irq == 0 {
        INTERRUPT_COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn interrupt_count() -> u64 {
    INTERRUPT_COUNT.load(Ordering::Acquire)
}

unsafe fn outb(port: u16, value: u8) {
    // SAFETY: The caller supplies the fixed PIT ports and byte values.
    unsafe {
        asm!(
            "out dx, al",
            in("dx") port,
            in("al") value,
            options(nomem, nostack, preserves_flags)
        );
    }
}
