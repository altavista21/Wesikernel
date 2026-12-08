use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::acpi::DmarSummary;
use crate::memory::{self, MemoryMapError};
use crate::pat::PatInfo;
use crate::vmm::{self, PageFlags, VmmError};

const PAGE_SIZE: u64 = 4096;
const PAGE_MASK: u64 = PAGE_SIZE - 1;
const VTD_MMIO_VIRTUAL_BASE: u64 = 0xffff_fe00_0010_0000;
const VTD_REGISTER_WINDOW_SIZE: u64 = PAGE_SIZE;
const REGISTER_VERSION: u64 = 0x00;
const REGISTER_CAPABILITY: u64 = 0x08;
const REGISTER_EXTENDED_CAPABILITY: u64 = 0x10;
const REGISTER_GLOBAL_STATUS: u64 = 0x1c;
const REGISTER_FAULT_STATUS: u64 = 0x34;

static VTD_INITIALIZED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VtdError {
    AlreadyInitialized,
    MissingPat,
    InvalidPatMemoryType,
    InvalidRegisterBase,
    TooManyUnits,
    VirtualAddressConflict,
    MemoryMap(MemoryMapError),
    Hhdm(crate::hhdm::HhdmError),
    Vmm(VmmError),
    InvalidVersion,
    InvalidCapabilities,
}

impl From<MemoryMapError> for VtdError {
    fn from(error: MemoryMapError) -> Self {
        Self::MemoryMap(error)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VtdCapabilities {
    pub domain_count: u32,
    pub sagaw_mask: u8,
    pub maximum_guest_address_width: u8,
    pub queued_invalidation: bool,
    pub interrupt_remapping: bool,
    pub coherent: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VtdUnitInfo {
    pub register_base: u64,
    pub virtual_base: u64,
    pub version: u32,
    pub capability: u64,
    pub extended_capability: u64,
    pub global_status: u32,
    pub fault_status: u32,
    pub capabilities: VtdCapabilities,
}

impl VtdUnitInfo {
    const EMPTY: Self = Self {
        register_base: 0,
        virtual_base: 0,
        version: 0,
        capability: 0,
        extended_capability: 0,
        global_status: 0,
        fault_status: 0,
        capabilities: VtdCapabilities {
            domain_count: 0,
            sagaw_mask: 0,
            maximum_guest_address_width: 0,
            queued_invalidation: false,
            interrupt_remapping: false,
            coherent: false,
        },
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VtdSummary {
    pub units: [VtdUnitInfo; crate::acpi::MAX_DMAR_UNITS],
    pub unit_count: usize,
}

/// Maps each firmware-described VT-d register page uncached and reads only
/// identification/capability/status registers. No remapping or DMA state is changed.
pub fn initialize(
    dmar: Option<&DmarSummary>,
    pat: &PatInfo,
) -> Result<Option<VtdSummary>, VtdError> {
    let Some(dmar) = dmar else {
        return Ok(None);
    };

    if VTD_INITIALIZED.load(Ordering::Acquire) {
        return Err(VtdError::AlreadyInitialized);
    }

    let pat_index = pat.uncached_index.ok_or(VtdError::MissingPat)?;
    let memory_type = *pat
        .entries
        .get(pat_index as usize)
        .ok_or(VtdError::InvalidPatMemoryType)?;
    if memory_type != 0 && memory_type != 7 {
        return Err(VtdError::InvalidPatMemoryType);
    }

    let mut summary = VtdSummary {
        units: [VtdUnitInfo::EMPTY; crate::acpi::MAX_DMAR_UNITS],
        unit_count: 0,
    };

    for (index, unit) in dmar
        .remapping_units
        .iter()
        .take(dmar.remapping_unit_count)
        .enumerate()
    {
        if unit.register_base == 0 || unit.register_base & PAGE_MASK != 0 {
            rollback_mappings(&summary)?;
            return Err(VtdError::InvalidRegisterBase);
        }
        if index >= summary.units.len() {
            rollback_mappings(&summary)?;
            return Err(VtdError::TooManyUnits);
        }

        let physical_page = unit.register_base;
        memory::validate_mmio_range(physical_page, VTD_REGISTER_WINDOW_SIZE)?;

        match memory::validate_hhdm_range(physical_page, VTD_REGISTER_WINDOW_SIZE) {
            Ok(()) => {
                let alias = crate::hhdm::physical_to_virtual(physical_page)
                    .map_err(VtdError::Hhdm)?;
                if let Some(alias_index) = vmm::cache_index(alias).map_err(VtdError::Vmm)? {
                    let alias_type = *pat
                        .entries
                        .get(alias_index as usize)
                        .ok_or(VtdError::InvalidPatMemoryType)?;
                    if alias_type != memory_type {
                        rollback_mappings(&summary)?;
                        return Err(VtdError::InvalidPatMemoryType);
                    }
                }
            }
            Err(MemoryMapError::RangeNotMapped | MemoryMapError::RangeNotDescribed) => {}
            Err(error) => {
                rollback_mappings(&summary)?;
                return Err(VtdError::MemoryMap(error));
            }
        }

        let virtual_page = VTD_MMIO_VIRTUAL_BASE
            .checked_add((index as u64) * PAGE_SIZE)
            .ok_or(VtdError::InvalidRegisterBase)?;
        if vmm::translate(virtual_page)
            .map_err(VtdError::Vmm)?
            .is_some()
        {
            rollback_mappings(&summary)?;
            return Err(VtdError::VirtualAddressConflict);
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
        if let Err(error) = vmm::map_page(virtual_page, physical_page, flags) {
            rollback_mappings(&summary)?;
            return Err(VtdError::Vmm(error));
        }

        let version = read_u32(virtual_page + REGISTER_VERSION);
        let capability = read_u64(virtual_page + REGISTER_CAPABILITY);
        let extended_capability = read_u64(virtual_page + REGISTER_EXTENDED_CAPABILITY);
        let global_status = read_u32(virtual_page + REGISTER_GLOBAL_STATUS);
        let fault_status = read_u32(virtual_page + REGISTER_FAULT_STATUS);

        let decoded = match decode_capabilities(
            version,
            capability,
            extended_capability,
            dmar.host_address_width,
        ) {
            Ok(decoded) => decoded,
            Err(error) => {
                let _ = vmm::unmap_page(virtual_page);
                rollback_mappings(&summary)?;
                return Err(error);
            }
        };

        summary.units[index] = VtdUnitInfo {
            register_base: physical_page,
            virtual_base: virtual_page,
            version,
            capability,
            extended_capability,
            global_status,
            fault_status,
            capabilities: decoded,
        };
        summary.unit_count += 1;
    }

    if summary.unit_count == 0 {
        return Err(VtdError::InvalidCapabilities);
    }

    VTD_INITIALIZED.store(true, Ordering::Release);
    Ok(Some(summary))
}

fn decode_capabilities(
    version: u32,
    capability: u64,
    extended_capability: u64,
    host_address_width: u8,
) -> Result<VtdCapabilities, VtdError> {
    if version & 0xffff_ff00 != 0 || (version >> 4) & 0x0f == 0 {
        return Err(VtdError::InvalidVersion);
    }

    let domain_encoding = (capability & 0x7) as u32;
    let domain_count = 1_u32
        .checked_shl(domain_encoding + 4)
        .ok_or(VtdError::InvalidCapabilities)?;
    let sagaw_mask = ((capability >> 8) & 0x1f) as u8;
    let maximum_guest_address_width = (((capability >> 16) & 0x3f) as u8)
        .checked_add(1)
        .ok_or(VtdError::InvalidCapabilities)?;

    if sagaw_mask == 0
        || !(30..=64).contains(&maximum_guest_address_width)
        || maximum_guest_address_width > host_address_width
    {
        return Err(VtdError::InvalidCapabilities);
    }

    Ok(VtdCapabilities {
        domain_count,
        sagaw_mask,
        maximum_guest_address_width,
        coherent: extended_capability & 1 != 0,
        queued_invalidation: extended_capability & (1 << 1) != 0,
        interrupt_remapping: extended_capability & (1 << 3) != 0,
    })
}

/// Pure parser regression test for representative VT-d capability registers.
pub fn self_check() -> bool {
    let version = 0x10;
    let capability = 3_u64 | (0b00101_u64 << 8) | (47_u64 << 16);
    let extended_capability = 1 | (1 << 1) | (1 << 3);

    let decoded = match decode_capabilities(version, capability, extended_capability, 48) {
        Ok(decoded) => decoded,
        Err(_) => return false,
    };

    if decoded.domain_count != 128
        || decoded.sagaw_mask != 0b00101
        || decoded.maximum_guest_address_width != 48
        || !decoded.coherent
        || !decoded.queued_invalidation
        || !decoded.interrupt_remapping
    {
        return false;
    }

    if decode_capabilities(0, capability, extended_capability, 48).is_ok() {
        return false;
    }
    if decode_capabilities(version, 3_u64 | (47_u64 << 16), extended_capability, 48).is_ok() {
        return false;
    }
    decode_capabilities(version, capability, extended_capability, 39).is_err()
}

fn rollback_mappings(summary: &VtdSummary) -> Result<(), VtdError> {
    for unit in summary.units.iter().take(summary.unit_count) {
        vmm::unmap_page(unit.virtual_base).map_err(VtdError::Vmm)?;
    }
    Ok(())
}

#[inline]
fn read_u32(address: u64) -> u32 {
    // SAFETY: The caller mapped the VT-d register page as uncached device MMIO.
    unsafe { ptr::read_volatile(address as *const u32) }
}

#[inline]
fn read_u64(address: u64) -> u64 {
    // SAFETY: The caller mapped the VT-d register page as uncached device MMIO.
    unsafe { ptr::read_volatile(address as *const u64) }
}
