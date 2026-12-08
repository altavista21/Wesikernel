use core::arch::asm;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

pub const MAX_BLOCK_DEVICES: usize = 16;
pub const MIN_SECTOR_SIZE: u32 = 512;
pub const MAX_SECTOR_SIZE: u32 = 4096;

pub type BlockReadCallback =
    fn(context: usize, lba: u64, sectors: u32, buffer: &mut [u8]) -> Result<(), BlockError>;
pub type BlockWriteCallback =
    fn(context: usize, lba: u64, sectors: u32, buffer: &[u8]) -> Result<(), BlockError>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlockDeviceInfo {
    pub id: usize,
    pub sector_count: u64,
    pub sector_size: u32,
    pub read_only: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlockError {
    InvalidGeometry,
    InvalidDevice,
    RegistryFull,
    AlreadyRegistered,
    ReadOnly,
    OutOfRange,
    BufferSizeMismatch,
    IoFailure,
}

pub struct BlockDeviceDescriptor {
    pub name: &'static str,
    pub sector_count: u64,
    pub sector_size: u32,
    pub read_only: bool,
    pub read: fn(lba: u64, sectors: u32, buffer: &mut [u8]) -> Result<(), BlockError>,
    pub write: fn(lba: u64, sectors: u32, buffer: &[u8]) -> Result<(), BlockError>,
    /// Opaque driver-owned context passed to the context callbacks.
    pub context: usize,
    /// Optional per-device callbacks. Legacy callbacks remain supported.
    pub read_with_context: Option<BlockReadCallback>,
    pub write_with_context: Option<BlockWriteCallback>,
}

static DEVICES: [AtomicPtr<BlockDeviceDescriptor>; MAX_BLOCK_DEVICES] =
    [const { AtomicPtr::new(ptr::null_mut()) }; MAX_BLOCK_DEVICES];
static REGISTRY_LOCKED: AtomicBool = AtomicBool::new(false);

struct RegistryGuard {
    restore_interrupts: bool,
}

fn lock_registry() -> RegistryGuard {
    let interrupt_flags: u64;
    // SAFETY: Preserve the caller's IF state and prevent local interrupt
    // handlers from recursively entering the registry spin lock.
    unsafe {
        asm!("pushfq", "pop {}", "cli", out(reg) interrupt_flags);
    }

    while REGISTRY_LOCKED
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }

    RegistryGuard {
        restore_interrupts: interrupt_flags & (1 << 9) != 0,
    }
}

impl Drop for RegistryGuard {
    fn drop(&mut self) {
        REGISTRY_LOCKED.store(false, Ordering::Release);
        if self.restore_interrupts {
            // SAFETY: The registry lock is released before restoring IF.
            unsafe {
                asm!("sti", options(nomem, nostack));
            }
        }
    }
}

/// Registers a permanently allocated block-device descriptor.
pub fn register(device: &'static BlockDeviceDescriptor) -> Result<usize, BlockError> {
    if device.sector_count == 0
        || !(MIN_SECTOR_SIZE..=MAX_SECTOR_SIZE).contains(&device.sector_size)
        || !device.sector_size.is_power_of_two()
    {
        return Err(BlockError::InvalidGeometry);
    }

    let _guard = lock_registry();
    let pointer = device as *const BlockDeviceDescriptor as *mut BlockDeviceDescriptor;
    for slot in DEVICES.iter() {
        if slot.load(Ordering::Acquire) == pointer {
            return Err(BlockError::AlreadyRegistered);
        }
    }

    for (index, slot) in DEVICES.iter().enumerate() {
        if slot
            .compare_exchange(
                ptr::null_mut(),
                pointer,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            return Ok(index);
        }
    }

    Err(BlockError::RegistryFull)
}

/// Returns immutable geometry for a registered device.
pub fn info(device_id: usize) -> Result<BlockDeviceInfo, BlockError> {
    let device = descriptor(device_id)?;
    Ok(BlockDeviceInfo {
        id: device_id,
        sector_count: device.sector_count,
        sector_size: device.sector_size,
        read_only: device.read_only,
    })
}

/// Reads whole sectors after validating the complete LBA and buffer range.
pub fn read(device_id: usize, lba: u64, sectors: u32, buffer: &mut [u8]) -> Result<(), BlockError> {
    let device = descriptor(device_id)?;
    validate_request(device, lba, sectors, buffer.len())?;
    match device.read_with_context {
        Some(callback) => callback(device.context, lba, sectors, buffer),
        None => (device.read)(lba, sectors, buffer),
    }
}

/// Writes whole sectors after validating geometry and read-only state.
pub fn write(device_id: usize, lba: u64, sectors: u32, buffer: &[u8]) -> Result<(), BlockError> {
    let device = descriptor(device_id)?;
    if device.read_only {
        return Err(BlockError::ReadOnly);
    }
    validate_request(device, lba, sectors, buffer.len())?;
    match device.write_with_context {
        Some(callback) => callback(device.context, lba, sectors, buffer),
        None => (device.write)(lba, sectors, buffer),
    }
}

fn descriptor(device_id: usize) -> Result<&'static BlockDeviceDescriptor, BlockError> {
    let pointer = DEVICES
        .get(device_id)
        .ok_or(BlockError::InvalidDevice)?
        .load(Ordering::Acquire);
    if pointer.is_null() {
        return Err(BlockError::InvalidDevice);
    }

    // SAFETY: Registration accepts only static descriptors and publishes the
    // immutable pointer with Release ordering. Entries are never removed.
    Ok(unsafe { &*pointer })
}

fn validate_request(
    device: &BlockDeviceDescriptor,
    lba: u64,
    sectors: u32,
    buffer_length: usize,
) -> Result<(), BlockError> {
    if sectors == 0 {
        return Err(BlockError::OutOfRange);
    }

    let end_lba = lba
        .checked_add(u64::from(sectors))
        .ok_or(BlockError::OutOfRange)?;
    if end_lba > device.sector_count {
        return Err(BlockError::OutOfRange);
    }

    let expected_length = usize::try_from(sectors)
        .ok()
        .and_then(|count| count.checked_mul(device.sector_size as usize))
        .ok_or(BlockError::BufferSizeMismatch)?;
    if buffer_length != expected_length {
        return Err(BlockError::BufferSizeMismatch);
    }

    Ok(())
}
