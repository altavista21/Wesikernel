use core::arch::asm;
use core::arch::x86_64::__cpuid;

use crate::acpi::AcpiSummary;
use crate::hhdm;
use crate::memory::{self, MemoryMapError};
use crate::pat::PatInfo;
use crate::vmm::{self, PageFlags, VmmError};

const IA32_APIC_BASE_MSR: u32 = 0x1b;
const APIC_BASE_ADDRESS_MASK: u64 = 0x0000_000f_ffff_f000;
const APIC_BASE_BSP: u64 = 1 << 8;
const APIC_BASE_X2APIC_ENABLE: u64 = 1 << 10;
const APIC_BASE_GLOBAL_ENABLE: u64 = 1 << 11;
const APIC_MMIO_VIRTUAL_BASE: u64 = 0xffff_fe00_0000_0000;
const PAGE_SIZE: u64 = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalApicInfo {
    pub physical_base: u64,
    pub global_enabled: bool,
    pub x2apic_enabled: bool,
    pub x2apic_supported: bool,
    pub is_bsp: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApicError {
    CpuApicUnsupported,
    CpuMsrUnsupported,
    InvalidMadtAddress,
    InvalidApicBase,
    FirmwareAddressMismatch,
    NoUncachedPatEntry,
    InvalidPatMemoryType,
    CacheAliasConflict,
    MemoryMap(MemoryMapError),
    Hhdm,
    Vmm(VmmError),
}

/// Detects local APIC support and reads its architectural base register.
///
/// This probe does not write an MSR, map MMIO, change APIC mode, or enable
/// interrupts. Hardware programming is deferred until MMIO cache attributes
/// and interrupt-vector handlers are ready.
pub fn probe(acpi: &AcpiSummary) -> Result<LocalApicInfo, ApicError> {
    if acpi.local_apic_address == 0 || acpi.local_apic_address & 0xfff != 0 {
        return Err(ApicError::InvalidMadtAddress);
    }

    // SAFETY: CPUID leaf 1 is supported on x86-64 processors.
    let features = unsafe { __cpuid(1) };
    if features.edx & (1 << 9) == 0 {
        return Err(ApicError::CpuApicUnsupported);
    }
    if features.edx & (1 << 5) == 0 {
        return Err(ApicError::CpuMsrUnsupported);
    }

    // SAFETY: IA32_APIC_BASE is an architectural MSR; CPUID confirmed MSR support.
    let apic_base_msr = unsafe { read_msr(IA32_APIC_BASE_MSR) };
    let physical_base = apic_base_msr & APIC_BASE_ADDRESS_MASK;

    if physical_base == 0 || physical_base & 0xfff != 0 {
        return Err(ApicError::InvalidApicBase);
    }
    if physical_base != acpi.local_apic_address {
        return Err(ApicError::FirmwareAddressMismatch);
    }

    Ok(LocalApicInfo {
        physical_base,
        global_enabled: apic_base_msr & APIC_BASE_GLOBAL_ENABLE != 0,
        x2apic_enabled: apic_base_msr & APIC_BASE_X2APIC_ENABLE != 0,
        x2apic_supported: features.ecx & (1 << 21) != 0,
        is_bsp: apic_base_msr & APIC_BASE_BSP != 0,
    })
}

unsafe fn read_msr(msr: u32) -> u64 {
    let low: u32;
    let high: u32;

    // SAFETY: The caller verifies MSR support and supplies the IA32_APIC_BASE index.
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

/// Maps the local APIC register page with a PAT-selected uncached memory type.
///
/// The routine rejects a conflicting HHDM alias and does not access APIC registers.
pub fn map_mmio(info: &LocalApicInfo, pat: &PatInfo) -> Result<u64, ApicError> {
    let pat_index = pat.uncached_index.ok_or(ApicError::NoUncachedPatEntry)?;
    let memory_type = *pat
        .entries
        .get(pat_index as usize)
        .ok_or(ApicError::InvalidPatMemoryType)?;

    if memory_type != 0 && memory_type != 7 {
        return Err(ApicError::InvalidPatMemoryType);
    }

    match memory::validate_hhdm_range(info.physical_base, PAGE_SIZE) {
        Ok(()) => {
            let alias = hhdm::physical_to_virtual(info.physical_base)
                .map_err(|_| ApicError::Hhdm)?;
            if let Some(alias_index) = vmm::cache_index(alias).map_err(ApicError::Vmm)? {
                let alias_type = *pat
                    .entries
                    .get(alias_index as usize)
                    .ok_or(ApicError::InvalidPatMemoryType)?;
                if alias_type != memory_type {
                    return Err(ApicError::CacheAliasConflict);
                }
            }
        }
        Err(MemoryMapError::RangeNotMapped) => {}
        Err(error) => return Err(ApicError::MemoryMap(error)),
    }

    let flags = PageFlags {
        writable: true,
        user_accessible: false,
        write_through: pat_index & 1 != 0,
        cache_disable: pat_index & 2 != 0,
        pat: pat_index & 4 != 0,
        global: false,
        no_execute: true,
    };

    vmm::map_page(APIC_MMIO_VIRTUAL_BASE, info.physical_base, flags)
        .map_err(ApicError::Vmm)?;

    Ok(APIC_MMIO_VIRTUAL_BASE)
}
