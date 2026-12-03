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
    PitTimeout,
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

/// Waits using PIT channel 2 without enabling CPU interrupts.
///
/// The one-shot count is bounded to the channel's 16-bit range. The original
/// speaker/gate state is restored on both completion and timeout.
pub fn delay_microseconds(microseconds: u32) -> Result<(), PitError> {
    const INPUT_HZ: u64 = 1_193_182;
    const MAX_SPIN_ITERATIONS: u32 = 100_000_000;

    if microseconds == 0 {
        return Ok(());
    }

    let reload = (INPUT_HZ * u64::from(microseconds)).div_ceil(1_000_000);
    if reload == 0 || reload > u64::from(u16::MAX) {
        return Err(PitError::InvalidReloadValue);
    }

    // SAFETY: The PIT and speaker ports are architectural legacy I/O ports.
    let original_speaker = unsafe { inb(PIT_SPEAKER_PORT) };
    let quiet_gate = original_speaker & !0x03;

    // Keep channel 2 gated while programming its one-shot count.
    unsafe {
        outb(PIT_SPEAKER_PORT, quiet_gate);
        outb(PIT_COMMAND, PIT_CHANNEL_2_MODE_0);
        outb(PIT_CHANNEL_2, reload as u8);
        outb(PIT_CHANNEL_2, (reload >> 8) as u8);
        // A low-to-high gate transition starts the one-shot countdown.
        outb(PIT_SPEAKER_PORT, quiet_gate | 0x01);
    }

    let mut completed = false;
    for _ in 0..MAX_SPIN_ITERATIONS {
        // Channel 2 OUT is exposed through bit 5 of port 0x61.
        if unsafe { inb(PIT_SPEAKER_PORT) } & 0x20 != 0 {
            completed = true;
            break;
        }
        core::hint::spin_loop();
    }

    // Restore the caller's speaker and gate configuration before returning.
    unsafe {
        outb(PIT_SPEAKER_PORT, original_speaker);
    }

    if completed {
        Ok(())
    } else {
        Err(PitError::PitTimeout)
    }
}

unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: Caller supplies the fixed PIT status port.
    unsafe {
        asm!(
            "in al, dx",
            in("dx") port,
            out("al") value,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}

unsafe fn outb(port: u16, value: u8) {
    // SAFETY: Caller supplies the fixed PIT channel and speaker ports.
    unsafe {
        asm!(
            "out dx, al",
            in("dx") port,
            in("al") value,
            options(nomem, nostack, preserves_flags)
        );
    }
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
