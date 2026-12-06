//! PCI AHCI controller matching and safe BAR discovery.
//!
//! This stage deliberately does not touch AHCI MMIO registers or enable DMA.
//! Those operations require a verified physical-to-virtual mapping and
//! DMA-safe command-list/FIS/table allocations, which are implemented later.

use crate::driver::{self, DriverDescriptor, DriverError, ProbeResult};
use crate::pci::{self, BarKind, PciDevice};

pub const AHCI_CLASS: u8 = 0x01;
pub const AHCI_SUBCLASS: u8 = 0x06;
pub const AHCI_PROGRAMMING_INTERFACE: u8 = 0x01;
const AHCI_REGISTER_BAR: u8 = 5;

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
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AhciController {
    pub pci_address: crate::pci::PciAddress,
    pub register_base: u64,
    pub register_bar: u8,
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

fn probe(device: &PciDevice) -> ProbeResult {
    if !is_ahci_device(device) {
        return ProbeResult::Unsupported;
    }

    match discover(device) {
        Ok(_) => ProbeResult::Bound,
        Err(_) => ProbeResult::Failed,
    }
}
