use core::arch::asm;
use core::arch::x86_64::__cpuid_count;

const CR0_WRITE_PROTECT: u64 = 1 << 16;
const CR4_SMEP: u64 = 1 << 20;
const CR4_SMAP: u64 = 1 << 21;
const CPUID_SMEP: u32 = 1 << 7;
const CPUID_SMAP: u32 = 1 << 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SecurityError {
    PagingNotInitialized,
    InvalidPageTableRoot,
    WriteProtectUnavailable,
    ProtectionVerificationFailed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SecurityStatus {
    pub write_protect: bool,
    pub smep: bool,
    pub smap: bool,
}

/// Enables baseline supervisor memory protections and verifies the active paging root.
///
/// SMEP and SMAP are enabled only when advertised by CPUID. CR0.WP is mandatory:
/// without it, supervisor writes could bypass read-only page permissions.
pub fn initialize() -> Result<SecurityStatus, SecurityError> {
    let levels = crate::vmm::active_paging_levels()
        .map_err(|_| SecurityError::PagingNotInitialized)?;
    if !(levels == 4 || levels == 5) {
        return Err(SecurityError::PagingNotInitialized);
    }

    let root = crate::vmm::active_root_physical()
        .map_err(|_| SecurityError::InvalidPageTableRoot)?;
    if root == 0 || root & 0xfff != 0 {
        return Err(SecurityError::InvalidPageTableRoot);
    }

    // SAFETY: CPUID leaf 7 subleaf 0 reports architectural supervisor protections.
    let features = unsafe { __cpuid_count(7, 0) };
    let supports_smep = features.ebx & CPUID_SMEP != 0;
    let supports_smap = features.ebx & CPUID_SMAP != 0;

    // SAFETY: CR0 and CR4 are privileged control registers accessed from ring 0.
    let (mut cr0, mut cr4) = unsafe {
        let cr0_value: u64;
        let cr4_value: u64;
        asm!("mov {}, cr0", out(reg) cr0_value, options(nomem, nostack, preserves_flags));
        asm!("mov {}, cr4", out(reg) cr4_value, options(nomem, nostack, preserves_flags));
        (cr0_value, cr4_value)
    };

    cr0 |= CR0_WRITE_PROTECT;
    if supports_smep {
        cr4 |= CR4_SMEP;
    }
    if supports_smap {
        cr4 |= CR4_SMAP;
    }

    // SAFETY: Only architecturally advertised CR4 features are enabled; CR0.WP
    // is supported on x86-64 processors. Existing unrelated control bits are preserved.
    unsafe {
        asm!("mov cr0, {}", in(reg) cr0, options(nomem, nostack, preserves_flags));
        asm!("mov cr4, {}", in(reg) cr4, options(nomem, nostack, preserves_flags));
    }

    // SAFETY: Read back the control registers to verify the protection state.
    let (verified_cr0, verified_cr4) = unsafe {
        let cr0_value: u64;
        let cr4_value: u64;
        asm!("mov {}, cr0", out(reg) cr0_value, options(nomem, nostack, preserves_flags));
        asm!("mov {}, cr4", out(reg) cr4_value, options(nomem, nostack, preserves_flags));
        (cr0_value, cr4_value)
    };

    let status = SecurityStatus {
        write_protect: verified_cr0 & CR0_WRITE_PROTECT != 0,
        smep: verified_cr4 & CR4_SMEP != 0,
        smap: verified_cr4 & CR4_SMAP != 0,
    };
    if !status.write_protect
        || (supports_smep && !status.smep)
        || (supports_smap && !status.smap)
    {
        return Err(SecurityError::ProtectionVerificationFailed);
    }

    Ok(status)
}
