use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};

use crate::pci::PciDevice;

pub const MAX_DRIVERS: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProbeResult {
    Bound,
    Unsupported,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DriverError {
    AlreadyRegistered,
    RegistryFull,
}

pub struct DriverDescriptor {
    pub name: &'static str,
    pub class_code: Option<u8>,
    pub subclass: Option<u8>,
    pub probe: fn(&PciDevice) -> ProbeResult,
}

static DRIVERS: [AtomicPtr<DriverDescriptor>; MAX_DRIVERS] =
    [const { AtomicPtr::new(ptr::null_mut()) }; MAX_DRIVERS];

/// Registers a driver with a static lifetime. Drivers are probed in registration order.
pub fn register(driver: &'static DriverDescriptor) -> Result<(), DriverError> {
    let pointer = driver as *const DriverDescriptor as *mut DriverDescriptor;

    for slot in DRIVERS.iter() {
        if slot.load(Ordering::Acquire) == pointer {
            return Err(DriverError::AlreadyRegistered);
        }
    }

    for slot in DRIVERS.iter() {
        if slot
            .compare_exchange(
                ptr::null_mut(),
                pointer,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            return Ok(());
        }
    }

    Err(DriverError::RegistryFull)
}

/// Finds the first matching driver and invokes its probe routine.
pub fn probe_device(device: &PciDevice) -> ProbeResult {
    for slot in DRIVERS.iter() {
        let pointer = slot.load(Ordering::Acquire);
        if pointer.is_null() {
            continue;
        }

        // SAFETY: register() accepts only &'static descriptors and publishes
        // their pointers with Release ordering; descriptors are immutable.
        let driver = unsafe { &*pointer };
        if driver
            .class_code
            .is_some_and(|class| class != device.class_code)
            || driver
                .subclass
                .is_some_and(|subclass| subclass != device.subclass)
        {
            continue;
        }

        let result = (driver.probe)(device);
        if result != ProbeResult::Unsupported {
            return result;
        }
    }
    ProbeResult::Unsupported
}
