use core::arch::asm;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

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
    RegistryFrozen,
}

pub struct DriverDescriptor {
    pub name: &'static str,
    pub class_code: Option<u8>,
    pub subclass: Option<u8>,
    pub probe: fn(&PciDevice) -> ProbeResult,
}

static DRIVERS: [AtomicPtr<DriverDescriptor>; MAX_DRIVERS] =
    [const { AtomicPtr::new(ptr::null_mut()) }; MAX_DRIVERS];
static REGISTRY_LOCKED: AtomicBool = AtomicBool::new(false);
static REGISTRY_FROZEN: AtomicBool = AtomicBool::new(false);

struct RegistryGuard {
    restore_interrupts: bool,
}

impl RegistryGuard {
    fn acquire() -> Self {
        let flags: u64;
        // SAFETY: Preserve IF and prevent same-CPU interrupt recursion while locking.
        unsafe {
            asm!("pushfq", "pop {}", "cli", out(reg) flags);
        }
        while REGISTRY_LOCKED
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self {
            restore_interrupts: flags & (1 << 9) != 0,
        }
    }
}

impl Drop for RegistryGuard {
    fn drop(&mut self) {
        REGISTRY_LOCKED.store(false, Ordering::Release);
        if self.restore_interrupts {
            // SAFETY: The lock is released before restoring the prior IF state.
            unsafe {
                asm!("sti", options(nomem, nostack));
            }
        }
    }
}

/// Registers a driver with a static lifetime. Drivers are probed in registration order.
pub fn register(driver: &'static DriverDescriptor) -> Result<(), DriverError> {
    let _guard = RegistryGuard::acquire();
    if REGISTRY_FROZEN.load(Ordering::Acquire) {
        return Err(DriverError::RegistryFrozen);
    }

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

/// Permanently closes driver registration after trusted built-in drivers are installed.
/// The registry lock serializes freezing with any concurrent registration attempt.
pub fn freeze_registry() {
    let _guard = RegistryGuard::acquire();
    REGISTRY_FROZEN.store(true, Ordering::Release);
}

/// Finds the first matching driver and invokes its probe routine.
/// Probing is refused until the registry has been frozen.
pub fn probe_device(device: &PciDevice) -> ProbeResult {
    if !REGISTRY_FROZEN.load(Ordering::Acquire) {
        return ProbeResult::Failed;
    }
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
