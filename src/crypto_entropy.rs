//! CPU hardware entropy source for cryptographic seeding.
//!
//! This module exposes RDSEED (preferred) and RDRAND (fallback) only when
//! CPUID advertises the corresponding instruction. It does not implement a
//! DRBG and must not be used directly as a general-purpose random generator.
//! A cryptographic library must seed and maintain its own CSPRNG from this
//! source, and fail closed when no hardware source is available.

use core::arch::asm;
use core::arch::x86_64::__cpuid_count;

const RETRY_LIMIT: usize = 10;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntropyError {
    NoHardwareSource,
    SourceUnavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EntropyCapabilities {
    pub rdseed: bool,
    pub rdrand: bool,
}

impl EntropyCapabilities {
    /// Detects entropy instructions using the architectural CPUID feature bits.
    pub fn detect() -> Self {
        // SAFETY: CPUID is available in long mode on supported x86-64 CPUs.
        let basic = unsafe { __cpuid_count(1, 0) };
        let rdrand = basic.ecx & (1 << 30) != 0;

        // RDSEED is enumerated by structured extended feature leaf 7, subleaf 0.
        // SAFETY: Querying an unsupported CPUID leaf returns zeroed feature data.
        let maximum = unsafe { __cpuid_count(0, 0) }.eax;
        let rdseed = if maximum >= 7 {
            // SAFETY: Leaf 7 is present according to the maximum basic leaf.
            unsafe { __cpuid_count(7, 0) }.ebx & (1 << 18) != 0
        } else {
            false
        };

        Self { rdseed, rdrand }
    }
}

/// Reads one 64-bit word from RDSEED, retrying boundedly when the source is busy.
fn rdseed_word() -> Option<u64> {
    for _ in 0..RETRY_LIMIT {
        let value: u64;
        let ready: u8;
        // SAFETY: The caller checks CPUID.RDSEED before executing this instruction.
        unsafe {
            asm!(
                "rdseed {value}",
                "setc {ready}",
                value = out(reg) value,
                ready = out(reg_byte) ready,
                options(nomem, nostack)
            );
        }
        if ready != 0 {
            return Some(value);
        }
        core::hint::spin_loop();
    }
    None
}

/// Reads one 64-bit word from RDRAND, retrying boundedly on carry-clear.
fn rdrand_word() -> Option<u64> {
    for _ in 0..RETRY_LIMIT {
        let value: u64;
        let ready: u8;
        // SAFETY: The caller checks CPUID.RDRAND before executing this instruction.
        unsafe {
            asm!(
                "rdrand {value}",
                "setc {ready}",
                value = out(reg) value,
                ready = out(reg_byte) ready,
                options(nomem, nostack)
            );
        }
        if ready != 0 {
            return Some(value);
        }
        core::hint::spin_loop();
    }
    None
}

/// Fills caller-owned seed material. RDSEED is preferred; RDRAND is fallback.
///
/// This function deliberately has no timestamp, counter, or pseudo-random
/// fallback. Callers must treat an error as fatal to operations requiring
/// cryptographic randomness.
pub fn fill_seed_material(output: &mut [u8]) -> Result<(), EntropyError> {
    if output.is_empty() {
        return Ok(());
    }

    let capabilities = EntropyCapabilities::detect();
    if !capabilities.rdseed && !capabilities.rdrand {
        return Err(EntropyError::NoHardwareSource);
    }

    let mut offset = 0;
    while offset < output.len() {
        let word = if capabilities.rdseed {
            rdseed_word()
        } else {
            None
        }
        .or_else(|| {
            if capabilities.rdrand {
                rdrand_word()
            } else {
                None
            }
        })
        .ok_or(EntropyError::SourceUnavailable)?;

        let bytes = word.to_le_bytes();
        let count = core::cmp::min(bytes.len(), output.len() - offset);
        output[offset..offset + count].copy_from_slice(&bytes[..count]);
        offset += count;
    }

    Ok(())
}
