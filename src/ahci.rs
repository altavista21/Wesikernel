//! PCI AHCI controller matching and safe BAR discovery.
//!
//! MMIO mapping uses a dedicated uncached virtual window. Bus mastering and
//! controller DMA remain disabled until DMA-safe structures are implemented.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::driver::{self, DriverDescriptor, DriverError, ProbeResult};
use crate::memory::{self, MemoryMapError};
use crate::pat::PatInfo;
use crate::pci::{self, BarKind, PciConfigError, PciDevice};
use crate::vmm::{self, PageFlags, VmmError};

pub const AHCI_CLASS: u8 = 0x01;
pub const AHCI_SUBCLASS: u8 = 0x06;
pub const AHCI_PROGRAMMING_INTERFACE: u8 = 0x01;
const AHCI_REGISTER_BAR: u8 = 5;
const AHCI_REGISTER_WINDOW_SIZE: u64 = 0x1100;
const PAGE_SIZE: u64 = 4096;
const PAGE_MASK: u64 = PAGE_SIZE - 1;
const AHCI_MMIO_VIRTUAL_BASE: u64 = 0xffff_fe00_0002_0000;

static AHCI_MMIO_PHYSICAL_BASE: AtomicU64 = AtomicU64::new(0);

static AHCI_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "ahci",
    class_code: Some(AHCI_CLASS),
    subclass: Some(AHCI_SUBCLASS),
    probe,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AhciError {
    NotAhciController,
    MissingRegisterBar,
    InvalidRegisterBar,
    Driver(DriverError),
    Pci(PciConfigError),
    MemoryMap(MemoryMapError),
    Hhdm,
    Vmm(VmmError),
    NoUncachedPatEntry,
    InvalidPatMemoryType,
    CacheAliasConflict,
    VirtualAddressConflict,
    AddressOverflow,
    AlreadyMappedToDifferentController,
    MappingRollbackFailed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AhciController {
    pub pci_address: crate::pci::PciAddress,
    pub register_base: u64,
    pub register_bar: u8,
}

/// Describes the mapped AHCI register aperture. No register is accessed by mapping it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AhciRegisterWindow {
    pub physical_base: u64,
    pub virtual_base: u64,
    pub length: u64,
}

impl AhciRegisterWindow {
    /// Returns the virtual address of one 32-bit register within the mapped aperture.
    pub fn register_address(&self, offset: u64) -> Result<u64, AhciError> {
        if offset & 3 != 0 || offset.checked_add(4).ok_or(AhciError::AddressOverflow)? > self.length
        {
            return Err(AhciError::AddressOverflow);
        }
        self.virtual_base
            .checked_add(offset)
            .ok_or(AhciError::AddressOverflow)
    }
}

/// Registers the AHCI matcher. It does not initialize the controller.
pub fn register_driver() -> Result<(), DriverError> {
    driver::register(&AHCI_DRIVER)
}

/// Returns true for a standard AHCI PCI programming interface.
pub fn is_ahci_device(device: &PciDevice) -> bool {
    device.class_code == AHCI_CLASS
        && device.subclass == AHCI_SUBCLASS
        && device.programming_interface == AHCI_PROGRAMMING_INTERFACE
}

/// Reads and validates the AHCI ABAR without mapping or dereferencing it.
pub fn discover(device: &PciDevice) -> Result<AhciController, AhciError> {
    if !is_ahci_device(device) {
        return Err(AhciError::NotAhciController);
    }

    let bar = pci::read_bar(device, AHCI_REGISTER_BAR).ok_or(AhciError::MissingRegisterBar)?;
    let valid_memory_bar = matches!(
        bar.kind,
        BarKind::Memory32 { .. } | BarKind::Memory64 { .. }
    );
    if !valid_memory_bar || bar.base == 0 || bar.base & 0x3ff != 0 {
        return Err(AhciError::InvalidRegisterBar);
    }

    Ok(AhciController {
        pci_address: device.address,
        register_base: bar.base,
        register_bar: AHCI_REGISTER_BAR,
    })
}

/// Maps the HBA register aperture with the PAT-selected uncached memory type.
///
/// This validates the complete physical aperture, rejects RAM overlaps and
/// cache-type aliases, enables PCI memory decoding only, and never enables
/// bus mastering or accesses an AHCI register.
pub fn map_registers(
    controller: &AhciController,
    pat: &PatInfo,
) -> Result<AhciRegisterWindow, AhciError> {
    let existing = AHCI_MMIO_PHYSICAL_BASE.load(Ordering::Acquire);
    if existing != 0 {
        if existing != controller.register_base {
            return Err(AhciError::AlreadyMappedToDifferentController);
        }
        let page_offset = controller.register_base & PAGE_MASK;
        return Ok(AhciRegisterWindow {
            physical_base: controller.register_base,
            virtual_base: AHCI_MMIO_VIRTUAL_BASE + page_offset,
            length: AHCI_REGISTER_WINDOW_SIZE,
        });
    }

    let pat_index = pat.uncached_index.ok_or(AhciError::NoUncachedPatEntry)?;
    let memory_type = *pat
        .entries
        .get(pat_index as usize)
        .ok_or(AhciError::InvalidPatMemoryType)?;
    if memory_type != 0 && memory_type != 7 {
        return Err(AhciError::InvalidPatMemoryType);
    }

    let page_base = controller.register_base & !PAGE_MASK;
    let page_offset = controller.register_base & PAGE_MASK;
    let covered_length = page_offset
        .checked_add(AHCI_REGISTER_WINDOW_SIZE)
        .ok_or(AhciError::AddressOverflow)?;
    let mapped_length = covered_length
        .checked_add(PAGE_MASK)
        .ok_or(AhciError::AddressOverflow)?
        & !PAGE_MASK;
    let page_count = mapped_length / PAGE_SIZE;

    if page_count == 0 || page_count > 2 {
        return Err(AhciError::AddressOverflow);
    }

    pci::enable_decoding(controller.pci_address, false, true).map_err(AhciError::Pci)?;

    for page_index in 0..page_count {
        let physical_page = page_base
            .checked_add(page_index * PAGE_SIZE)
            .ok_or(AhciError::AddressOverflow)?;
        memory::validate_mmio_range(physical_page, PAGE_SIZE).map_err(AhciError::MemoryMap)?;

        match memory::validate_hhdm_range(physical_page, PAGE_SIZE) {
            Ok(()) => {
                let alias =
                    crate::hhdm::physical_to_virtual(physical_page).map_err(|_| AhciError::Hhdm)?;
                if let Some(alias_index) = vmm::cache_index(alias).map_err(AhciError::Vmm)? {
                    let alias_type = *pat
                        .entries
                        .get(alias_index as usize)
                        .ok_or(AhciError::InvalidPatMemoryType)?;
                    if alias_type != memory_type {
                        return Err(AhciError::CacheAliasConflict);
                    }
                }
            }
            Err(MemoryMapError::RangeNotMapped | MemoryMapError::RangeNotDescribed) => {}
            Err(error) => return Err(AhciError::MemoryMap(error)),
        }

        let virtual_page = AHCI_MMIO_VIRTUAL_BASE
            .checked_add(page_index * PAGE_SIZE)
            .ok_or(AhciError::AddressOverflow)?;
        if vmm::translate(virtual_page)
            .map_err(AhciError::Vmm)?
            .is_some()
        {
            return Err(AhciError::VirtualAddressConflict);
        }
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

    let mut mapped_pages = 0_u64;
    for page_index in 0..page_count {
        let physical_page = page_base + page_index * PAGE_SIZE;
        let virtual_page = AHCI_MMIO_VIRTUAL_BASE + page_index * PAGE_SIZE;
        if let Err(error) = vmm::map_page(virtual_page, physical_page, flags) {
            for rollback_index in (0..mapped_pages).rev() {
                let rollback_address = AHCI_MMIO_VIRTUAL_BASE + rollback_index * PAGE_SIZE;
                match vmm::unmap_page(rollback_address) {
                    Ok(_) => {}
                    Err(_) => return Err(AhciError::MappingRollbackFailed),
                }
            }
            return Err(AhciError::Vmm(error));
        }
        mapped_pages += 1;
    }

    AHCI_MMIO_PHYSICAL_BASE.store(controller.register_base, Ordering::Release);
    Ok(AhciRegisterWindow {
        physical_base: controller.register_base,
        virtual_base: AHCI_MMIO_VIRTUAL_BASE + page_offset,
        length: AHCI_REGISTER_WINDOW_SIZE,
    })
}

fn probe(device: &PciDevice) -> ProbeResult {
    if !is_ahci_device(device) {
        return ProbeResult::Unsupported;
    }

    match discover(device) {
        Ok(_) => ProbeResult::Bound,
        Err(_) => ProbeResult::Failed,
    }
}
