use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::apic::{self, ApicError, TimerDivider};

pub const LAPIC_TIMER_VECTOR: u8 = 0x40;

const PIT_CHANNEL_2: u16 = 0x42;
const PIT_COMMAND: u16 = 0x43;
const PIT_SPEAKER_PORT: u16 = 0x61;
const PIT_CHANNEL_2_MODE_0: u8 = 0xb0;
const PIT_RELOAD_10MS: u16 = 11_932;
const PIT_INPUT_HZ: u64 = 1_193_182;
const LAPIC_CALIBRATION_INITIAL_COUNT: u32 = u32::MAX;
const CALIBRATION_SPIN_LIMIT: u32 = 100_000_000;
const DEFAULT_TICK_HZ: u64 = 100;

static TICKS: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TimerError {
    CpuInterruptsEnabled,
    PitTimeout,
    CounterDidNotAdvance,
    CounterOutOfRange,
    InvalidTickRate,
    TickCountOutOfRange,
    Apic(ApicError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimerCalibration {
    pub elapsed_lapic_ticks: u32,
    pub ticks_per_second: u64,
    pub pit_reload: u16,
}

fn interrupts_disabled() -> bool {
    let flags: u64;
    // SAFETY: PUSHFQ reads the current RFLAGS without changing CPU state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) flags, options(nomem, preserves_flags));
    }
    flags & (1 << 9) == 0
}

unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: Caller supplies the fixed PIT status port.
    unsafe {
        asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack, preserves_flags));
    }
    value
}

unsafe fn outb(port: u16, value: u8) {
    // SAFETY: Caller supplies the fixed PIT channel and speaker ports.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags));
    }
}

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

/// Starts the calibrated LAPIC timer at the requested periodic tick rate.
pub fn start_periodic(
    calibration: TimerCalibration,
    tick_hz: u64,
) -> Result<(), TimerError> {
    if !interrupts_disabled() {
        return Err(TimerError::CpuInterruptsEnabled);
    }
    if tick_hz == 0 || tick_hz > calibration.ticks_per_second {
        return Err(TimerError::InvalidTickRate);
    }

    let count = calibration.ticks_per_second / tick_hz;
    if count == 0 {
        return Err(TimerError::InvalidTickRate);
    }
    let initial_count =
        u32::try_from(count).map_err(|_| TimerError::TickCountOutOfRange)?;

    apic::start_periodic_timer(
        LAPIC_TIMER_VECTOR,
        TimerDivider::By16,
        initial_count,
    )
    .map_err(TimerError::Apic)
}

/// Starts the default 100 Hz periodic timer after successful calibration.
pub fn start_default_periodic(
    calibration: TimerCalibration,
) -> Result<(), TimerError> {
    start_periodic(calibration, DEFAULT_TICK_HZ)
}

/// Masks and stops the timer after the interrupt-delivery self-check.
pub fn stop() -> Result<(), TimerError> {
    apic::stop_timer().map_err(TimerError::Apic)
}

/// Measures the masked LAPIC down-counter against PIT channel 2 for 10 ms.
///
/// CPU interrupts and the LAPIC timer remain masked throughout calibration.
/// The PIT speaker gate is restored on both success and timeout paths.
pub fn calibrate_with_pit() -> Result<TimerCalibration, TimerError> {
    if !interrupts_disabled() {
        return Err(TimerError::CpuInterruptsEnabled);
    }

    apic::prepare_timer_masked(
        LAPIC_TIMER_VECTOR,
        TimerDivider::By16,
        LAPIC_CALIBRATION_INITIAL_COUNT,
    )
    .map_err(TimerError::Apic)?;

    let original_speaker = unsafe { inb(PIT_SPEAKER_PORT) };
    let quiet_gate = original_speaker & !0x03;

    // Gate low prevents channel 2 from starting before its count is loaded.
    unsafe {
        outb(PIT_SPEAKER_PORT, quiet_gate);
        outb(PIT_COMMAND, PIT_CHANNEL_2_MODE_0);
        outb(PIT_CHANNEL_2, PIT_RELOAD_10MS as u8);
        outb(PIT_CHANNEL_2, (PIT_RELOAD_10MS >> 8) as u8);
    }

    let start = match apic::timer_current_count_masked() {
        Ok(count) => count,
        Err(error) => {
            // Restore channel 2 even if the APIC counter cannot be sampled.
            unsafe {
                outb(PIT_SPEAKER_PORT, original_speaker);
            }
            let _ = apic::stop_timer_masked();
            return Err(TimerError::Apic(error));
        }
    };

    // A low-to-high gate transition starts the one-shot PIT channel.
    unsafe {
        outb(PIT_SPEAKER_PORT, quiet_gate | 0x01);
    }

    let mut completed = false;
    for _ in 0..CALIBRATION_SPIN_LIMIT {
        // PIT channel 2 OUT is exposed on port 0x61 bit 5.
        if unsafe { inb(PIT_SPEAKER_PORT) } & 0x20 != 0 {
            completed = true;
            break;
        }
        core::hint::spin_loop();
    }

    // Restore the speaker/gate state before sampling or returning.
    unsafe {
        outb(PIT_SPEAKER_PORT, original_speaker);
    }

    let measured = if !completed {
        Err(TimerError::PitTimeout)
    } else {
        (|| {
            let end = apic::timer_current_count_masked().map_err(TimerError::Apic)?;
            let elapsed = start
                .checked_sub(end)
                .ok_or(TimerError::CounterOutOfRange)?;
            if elapsed == 0 {
                return Err(TimerError::CounterDidNotAdvance);
            }

            let ticks_per_second = u64::from(elapsed) * PIT_INPUT_HZ / u64::from(PIT_RELOAD_10MS);
            if ticks_per_second == 0 {
                return Err(TimerError::CounterOutOfRange);
            }

            Ok(TimerCalibration {
                elapsed_lapic_ticks: elapsed,
                ticks_per_second,
                pit_reload: PIT_RELOAD_10MS,
            })
        })()
    };

    let stopped = apic::stop_timer_masked().map_err(TimerError::Apic);
    match (measured, stopped) {
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
        (Ok(calibration), Ok(())) => Ok(calibration),
    }
}
