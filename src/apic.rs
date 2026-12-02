use core::arch::asm;
use core::arch::x86_64::__cpuid;

use crate::acpi::AcpiSummary;

const IA32_APIC_BASE_MSR: u32 = 0x1b;
const APIC_BASE_ADDRESS_MASK: u64 = 0x0000_000f_ffff_f000;
const APIC_BASE_BSP: u64 = 1 << 8;
const APIC_BASE_X2APIC_ENABLE: u64 = 1 << 10;
const APIC_BASE_GLOBAL_ENABLE: u64 = 1 << 11;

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
