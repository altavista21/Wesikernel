use core::arch::asm;
use core::arch::x86_64::__cpuid;

const IA32_PAT_MSR: u32 = 0x277;
const CPUID_PAT: u32 = 1 << 16;
const MEMORY_TYPE_UC: u8 = 0;
const MEMORY_TYPE_UC_MINUS: u8 = 7;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PatInfo {
    pub entries: [u8; 8],
    pub uncached_index: Option<u8>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PatError {
    Unsupported,
    InvalidMemoryType,
    NoUncachedEntry,
}

/// Reads and validates the active IA32_PAT configuration without changing it.
pub fn initialize() -> Result<PatInfo, PatError> {
    // SAFETY: CPUID leaf 1 is supported on x86-64 processors.
    let features = unsafe { __cpuid(1) };
    if features.edx & CPUID_PAT == 0 {
        return Err(PatError::Unsupported);
    }

    // SAFETY: CPUID confirmed PAT support before reading the architectural PAT MSR.
    let value = unsafe { read_msr(IA32_PAT_MSR) };
    let mut entries = [0_u8; 8];
    let mut uncached_index = None;

    for (index, entry) in entries.iter_mut().enumerate() {
        let memory_type = ((value >> (index * 8)) & 0xff) as u8;
        if !matches!(memory_type, 0 | 1 | 4 | 5 | 6 | 7) {
            return Err(PatError::InvalidMemoryType);
        }

        *entry = memory_type;
        if memory_type == MEMORY_TYPE_UC && uncached_index.is_none() {
            uncached_index = Some(index as u8);
        }
    }

    if uncached_index.is_none() {
        uncached_index = entries
            .iter()
            .position(|entry| *entry == MEMORY_TYPE_UC_MINUS)
            .map(|index| index as u8);
    }

    if uncached_index.is_none() {
        return Err(PatError::NoUncachedEntry);
    }

    Ok(PatInfo {
        entries,
        uncached_index,
    })
}

unsafe fn read_msr(msr: u32) -> u64 {
    let low: u32;
    let high: u32;

    // SAFETY: The caller verified PAT support and supplies the IA32_PAT MSR index.
    unsafe {
        asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags)
        );
    }

    (u64::from(high) << 32) | u64::from(low)
}
