use crate::capability::{
    self, CapabilityError, CapabilityHandle, CapabilityObjectKind, CapabilityRights,
};
use crate::pci::{PciAddress, PciDevice};
use crate::scheduler::TaskId;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const MAX_BROKER_DEVICES: usize = 128;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeviceObjectId(u64);

impl DeviceObjectId {
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    pub const fn from_raw(raw: u64) -> Option<Self> {
        if raw == 0 || raw > MAX_BROKER_DEVICES as u64 {
            None
        } else {
            Some(Self(raw))
        }
    }

    const fn index(self) -> usize {
        (self.0 - 1) as usize
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeviceSnapshot {
    pub object_id: DeviceObjectId,
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub class_code: u8,
    pub subclass: u8,
    pub programming_interface: u8,
    pub revision: u8,
    pub interrupt_line: u8,
    pub interrupt_pin: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrokerError {
    RegistryFull,
    InvalidDevice,
    InvalidCapability,
    Capability(CapabilityError),
    DeviceNotBound,
    InvalidTransfer,
    UnsupportedOperation,
    Block(crate::block::BlockError),
    Protocol(crate::driver_protocol::DriverProtocolError),
    SelfCheckMetadata,
    SelfCheckRights,
    SelfCheckRevocation,
    SelfCheckDmaPolicy,
    SelfCheckRequestLock,
    SelfCheckWriteDenied,
    SelfCheckProtocol(crate::driver_protocol::DriverProtocolError),
}

struct DeviceRecord {
    present: AtomicBool,
    address: AtomicU64,
    identity: AtomicU64,
    class: AtomicU64,
    interrupt: AtomicU64,
    block_device_id: AtomicU64,
    block_request_locked: AtomicBool,
}

impl DeviceRecord {
    const fn new() -> Self {
        Self {
            present: AtomicBool::new(false),
            address: AtomicU64::new(0),
            identity: AtomicU64::new(0),
            class: AtomicU64::new(0),
            interrupt: AtomicU64::new(0),
            block_device_id: AtomicU64::new(0),
            block_request_locked: AtomicBool::new(false),
        }
    }
}

struct BlockRequestGuard<'a> {
    lock: &'a AtomicBool,
    restore_interrupts: bool,
}

impl<'a> BlockRequestGuard<'a> {
    fn acquire(lock: &'a AtomicBool) -> Self {
        let flags: u64;
        // SAFETY: Save the caller's interrupt state before attempting the lock.
        unsafe {
            asm!("pushfq", "pop {}", "cli", out(reg) flags);
        }
        let restore_interrupts = flags & (1 << 9) != 0;

        loop {
            if lock
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                // The lock is held, so normal task preemption is safe. No IRQ
                // handler calls the broker; only the short lock transition is
                // protected against local interrupt re-entry.
                if restore_interrupts {
                    unsafe {
                        asm!("sti", options(nomem, nostack));
                    }
                }
                return Self {
                    lock,
                    restore_interrupts,
                };
            }

            if restore_interrupts {
                // Do not spin with interrupts disabled: the lock owner may be
                // a task on this CPU that needs a timer tick to resume.
                unsafe {
                    asm!("sti", options(nomem, nostack));
                }
            }
            core::hint::spin_loop();
            unsafe {
                asm!("cli", options(nomem, nostack));
            }
        }
    }
}

impl Drop for BlockRequestGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: Keep the release atomic with respect to local interrupt
        // re-entry, then restore the caller's original interrupt state.
        unsafe {
            asm!("cli", options(nomem, nostack));
        }
        self.lock.store(false, Ordering::Release);
        if self.restore_interrupts {
            unsafe {
                asm!("sti", options(nomem, nostack));
            }
        }
    }
}

static DEVICES: [DeviceRecord; MAX_BROKER_DEVICES] =
    [const { DeviceRecord::new() }; MAX_BROKER_DEVICES];
static REGISTRY_LOCKED: AtomicBool = AtomicBool::new(false);

struct RegistryGuard {
    restore_interrupts: bool,
}

impl RegistryGuard {
    fn acquire() -> Self {
        let flags: u64;
        // SAFETY: Prevent local interrupt re-entry while the registry lock is held.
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
            // SAFETY: The lock is released before restoring the prior interrupt state.
            unsafe {
                asm!("sti", options(nomem, nostack));
            }
        }
    }
}

/// Publishes only non-sensitive PCI identity metadata to the kernel broker.
/// BAR addresses, command registers, MMIO, and DMA resources are never exported.
pub fn register_pci_device(device: &PciDevice) -> Result<DeviceObjectId, BrokerError> {
    let _guard = RegistryGuard::acquire();
    for (index, record) in DEVICES.iter().enumerate() {
        if !record.present.load(Ordering::Acquire) {
            let id = DeviceObjectId(index as u64 + 1);
            let address = u64::from(device.address.bus)
                | (u64::from(device.address.device) << 8)
                | (u64::from(device.address.function) << 16);
            let identity = u64::from(device.vendor_id) | (u64::from(device.device_id) << 16);
            let class = u64::from(device.revision)
                | (u64::from(device.programming_interface) << 8)
                | (u64::from(device.subclass) << 16)
                | (u64::from(device.class_code) << 24);
            let interrupt =
                u64::from(device.interrupt_line) | (u64::from(device.interrupt_pin) << 8);

            record.address.store(address, Ordering::Relaxed);
            record.identity.store(identity, Ordering::Relaxed);
            record.class.store(class, Ordering::Relaxed);
            record.interrupt.store(interrupt, Ordering::Relaxed);
            record.present.store(true, Ordering::Release);
            return Ok(id);
        }
    }
    Err(BrokerError::RegistryFull)
}

/// Issues a task-scoped read-only capability for a registered PCI device.
/// Device control, BAR mapping, interrupts, and DMA are intentionally not granted.
pub fn grant_device_read(
    owner: TaskId,
    object_id: DeviceObjectId,
) -> Result<CapabilityHandle, BrokerError> {
    let record = DEVICES
        .get(object_id.index())
        .ok_or(BrokerError::InvalidDevice)?;
    if !record.present.load(Ordering::Acquire) {
        return Err(BrokerError::InvalidDevice);
    }
    capability::grant(
        owner,
        object_id.as_u64(),
        CapabilityObjectKind::Device,
        CapabilityRights::READ,
    )
    .map_err(BrokerError::Capability)
}

/// Returns a sanitized snapshot only after checking task ownership, object type,
/// and READ rights. The snapshot intentionally contains no BAR or MMIO address.
pub fn query_device(
    owner: TaskId,
    handle: CapabilityHandle,
) -> Result<DeviceSnapshot, BrokerError> {
    let object_id = capability::with_authorized(
        owner,
        handle,
        CapabilityObjectKind::Device,
        CapabilityRights::READ,
        |grant| grant.object_id,
    )
    .map_err(BrokerError::Capability)?;
    let id = DeviceObjectId::from_raw(object_id).ok_or(BrokerError::InvalidDevice)?;
    let record = DEVICES.get(id.index()).ok_or(BrokerError::InvalidDevice)?;
    if !record.present.load(Ordering::Acquire) {
        return Err(BrokerError::InvalidDevice);
    }

    let address = record.address.load(Ordering::Acquire);
    let identity = record.identity.load(Ordering::Acquire);
    let class = record.class.load(Ordering::Acquire);
    let interrupt = record.interrupt.load(Ordering::Acquire);
    Ok(DeviceSnapshot {
        object_id: id,
        bus: address as u8,
        device: (address >> 8) as u8,
        function: (address >> 16) as u8,
        vendor_id: identity as u16,
        device_id: (identity >> 16) as u16,
        revision: class as u8,
        programming_interface: (class >> 8) as u8,
        subclass: (class >> 16) as u8,
        class_code: (class >> 24) as u8,
        interrupt_line: interrupt as u8,
        interrupt_pin: (interrupt >> 8) as u8,
    })
}

/// Associates a kernel-owned block device with its enumerated PCI function.
/// The block device remains implemented by the trusted kernel driver.
pub fn bind_block_device(address: PciAddress, block_device_id: usize) -> Result<(), BrokerError> {
    let packed = u64::from(address.bus)
        | (u64::from(address.device) << 8)
        | (u64::from(address.function) << 16);
    let _guard = RegistryGuard::acquire();
    for record in DEVICES.iter() {
        if record.present.load(Ordering::Acquire)
            && record.address.load(Ordering::Acquire) == packed
        {
            record
                .block_device_id
                .store(block_device_id as u64 + 1, Ordering::Release);
            return Ok(());
        }
    }
    Err(BrokerError::InvalidDevice)
}

/// Grants the bounded block protocol rights for a bound device. WRITE is
/// omitted for read-only disks; no CONTROL, MAP, INTERRUPT, or DMA right is given.
pub fn grant_block_access(
    owner: TaskId,
    object_id: DeviceObjectId,
    writable: bool,
) -> Result<CapabilityHandle, BrokerError> {
    let record = DEVICES
        .get(object_id.index())
        .ok_or(BrokerError::InvalidDevice)?;
    if !record.present.load(Ordering::Acquire)
        || record.block_device_id.load(Ordering::Acquire) == 0
    {
        return Err(BrokerError::DeviceNotBound);
    }
    let bits = CapabilityRights::READ.bits()
        | if writable {
            CapabilityRights::WRITE.bits()
        } else {
            0
        };
    let rights = CapabilityRights::from_bits(bits).ok_or(BrokerError::InvalidCapability)?;
    capability::grant(
        owner,
        object_id.as_u64(),
        CapabilityObjectKind::Device,
        rights,
    )
    .map_err(BrokerError::Capability)
}

/// Result of one bounded broker operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BrokerResponse {
    pub request_id: u64,
    pub bytes_transferred: u32,
}

/// Executes a validated block request using a kernel-owned staging buffer.
/// The caller must copy user memory into or out of this buffer with usercopy;
/// no user virtual address is dereferenced by the broker.
pub fn dispatch_block_request(
    owner: TaskId,
    request_bytes: &[u8],
    buffer: &mut [u8],
) -> Result<BrokerResponse, BrokerError> {
    use crate::driver_protocol::{DriverOperation, DriverRequest};

    let request = DriverRequest::decode(request_bytes).map_err(BrokerError::Protocol)?;
    let operation = request.validate().map_err(BrokerError::Protocol)?;
    let required_rights = DriverRequest::required_rights(operation);
    let object_id = capability::with_authorized(
        owner,
        CapabilityHandle::from_raw(request.capability).ok_or(BrokerError::InvalidCapability)?,
        CapabilityObjectKind::Device,
        required_rights,
        |grant| grant.object_id,
    )
    .map_err(BrokerError::Capability)?;
    let id = DeviceObjectId::from_raw(object_id).ok_or(BrokerError::InvalidDevice)?;
    let record = DEVICES.get(id.index()).ok_or(BrokerError::InvalidDevice)?;
    let encoded_block_id = record.block_device_id.load(Ordering::Acquire);
    if encoded_block_id == 0 {
        return Err(BrokerError::DeviceNotBound);
    }
    let block_device_id =
        usize::try_from(encoded_block_id - 1).map_err(|_| BrokerError::InvalidDevice)?;
    // AHCI command lists and controller port state are shared hardware
    // resources. Serialize requests per PCI function across Ring 3 callers.
    let _request_guard = BlockRequestGuard::acquire(&record.block_request_locked);

    // Authorization may have been revoked while this caller waited behind
    // another CPU's in-flight request. Revalidate after acquiring the device
    // lock so a queued request cannot outlive its task-scoped capability.
    capability::with_authorized(
        owner,
        CapabilityHandle::from_raw(request.capability).ok_or(BrokerError::InvalidCapability)?,
        CapabilityObjectKind::Device,
        required_rights,
        |grant| grant.object_id,
    )
    .map_err(BrokerError::Capability)?;

    if !record.present.load(Ordering::Acquire)
        || record.block_device_id.load(Ordering::Acquire) != encoded_block_id
    {
        return Err(BrokerError::DeviceNotBound);
    }

    let info = crate::block::info(block_device_id).map_err(BrokerError::Block)?;

    match operation {
        DriverOperation::Read | DriverOperation::Write => {
            if request.buffer_length as usize != buffer.len()
                || buffer.is_empty()
                || buffer.len() % info.sector_size as usize != 0
            {
                return Err(BrokerError::InvalidTransfer);
            }
            let sectors = u32::try_from(buffer.len() / info.sector_size as usize)
                .map_err(|_| BrokerError::InvalidTransfer)?;
            let end_lba = request
                .lba
                .checked_add(u64::from(sectors))
                .ok_or(BrokerError::InvalidTransfer)?;
            if end_lba > info.sector_count {
                return Err(BrokerError::Block(crate::block::BlockError::OutOfRange));
            }
            match operation {
                DriverOperation::Read => {
                    crate::block::read(block_device_id, request.lba, sectors, buffer)
                        .map_err(BrokerError::Block)?;
                }
                DriverOperation::Write => {
                    if info.read_only {
                        return Err(BrokerError::Block(crate::block::BlockError::ReadOnly));
                    }
                    crate::block::write(block_device_id, request.lba, sectors, buffer)
                        .map_err(BrokerError::Block)?;
                }
                _ => return Err(BrokerError::UnsupportedOperation),
            }
            Ok(BrokerResponse {
                request_id: request.request_id,
                bytes_transferred: request.buffer_length,
            })
        }
        DriverOperation::Flush | DriverOperation::Reset => Err(BrokerError::UnsupportedOperation),
    }
}

/// Returns the first PCI device with a kernel-owned block backend.
/// The identifier is opaque and grants no rights by itself.
pub fn first_bound_block_device_id() -> Option<DeviceObjectId> {
    first_bound_block_device()
}

fn first_bound_block_device() -> Option<DeviceObjectId> {
    DEVICES.iter().enumerate().find_map(|(index, record)| {
        if record.present.load(Ordering::Acquire)
            && record.block_device_id.load(Ordering::Acquire) != 0
        {
            Some(DeviceObjectId(index as u64 + 1))
        } else {
            None
        }
    })
}

fn encode_block_request(
    operation: u16,
    capability: CapabilityHandle,
    lba: u64,
    buffer_length: u32,
) -> [u8; crate::driver_protocol::DRIVER_REQUEST_SIZE] {
    let mut bytes = [0_u8; crate::driver_protocol::DRIVER_REQUEST_SIZE];
    bytes[0..2].copy_from_slice(&crate::driver_protocol::DRIVER_PROTOCOL_VERSION.to_le_bytes());
    bytes[2..4].copy_from_slice(&operation.to_le_bytes());
    bytes[8..16].copy_from_slice(&capability.as_raw().to_le_bytes());
    bytes[16..24].copy_from_slice(&1_u64.to_le_bytes());
    bytes[24..32].copy_from_slice(&lba.to_le_bytes());
    bytes[32..40].copy_from_slice(&0x1000_u64.to_le_bytes());
    bytes[40..44].copy_from_slice(&buffer_length.to_le_bytes());
    bytes
}

fn block_dispatch_self_check(owner: TaskId) -> Result<(), BrokerError> {
    let object_id = first_bound_block_device().ok_or(BrokerError::DeviceNotBound)?;
    let encoded_block_id = DEVICES[object_id.index()]
        .block_device_id
        .load(Ordering::Acquire);
    let block_id = usize::try_from(encoded_block_id - 1).map_err(|_| BrokerError::InvalidDevice)?;
    let info = crate::block::info(block_id).map_err(BrokerError::Block)?;
    let length = info.sector_size as usize;
    let handle = grant_block_access(owner, object_id, false)?;
    let request = encode_block_request(1, handle, 0, info.sector_size);
    let mut buffer = [0_u8; crate::driver_protocol::MAX_DRIVER_TRANSFER as usize];
    if let Err(error) = dispatch_block_request(owner, &request, &mut buffer[..length]) {
        let _ = capability::revoke(owner, handle);
        return Err(error);
    }

    // Reject a request whose LBA range overflows before reaching the block layer.
    let overflow_request = encode_block_request(1, handle, u64::MAX, info.sector_size);
    if dispatch_block_request(owner, &overflow_request, &mut buffer[..length])
        != Err(BrokerError::InvalidTransfer)
    {
        let _ = capability::revoke(owner, handle);
        return Err(BrokerError::InvalidTransfer);
    }

    // The protocol length must match the kernel-owned staging buffer exactly.
    if dispatch_block_request(owner, &request, &mut buffer[..length - 1])
        != Err(BrokerError::InvalidTransfer)
    {
        let _ = capability::revoke(owner, handle);
        return Err(BrokerError::InvalidTransfer);
    }

    let write_request = encode_block_request(2, handle, 0, info.sector_size);
    match dispatch_block_request(owner, &write_request, &mut buffer[..length]) {
        Err(BrokerError::Capability(CapabilityError::InsufficientRights)) => {}
        Err(error) => {
            let _ = capability::revoke(owner, handle);
            return Err(error);
        }
        Ok(_) => {
            let _ = capability::revoke(owner, handle);
            return Err(BrokerError::SelfCheckWriteDenied);
        }
    }
    capability::revoke(owner, handle).map_err(BrokerError::Capability)?;
    if dispatch_block_request(owner, &request, &mut buffer[..length])
        != Err(BrokerError::Capability(CapabilityError::InvalidHandle))
    {
        return Err(BrokerError::SelfCheckRevocation);
    }
    Ok(())
}

/// Reads the current local interrupt-enable flag without changing it.
fn local_interrupts_enabled() -> bool {
    let flags: u64;
    // SAFETY: PUSHFQ reads the current flags register without side effects.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) flags, options(nomem));
    }
    flags & (1 << 9) != 0
}

/// Verifies lock lifecycle and preservation of the caller's interrupt state.
fn block_request_lock_self_check() -> bool {
    let lock = AtomicBool::new(false);
    let interrupts_before = local_interrupts_enabled();
    {
        let _guard = BlockRequestGuard::acquire(&lock);
        if !lock.load(Ordering::Acquire) || local_interrupts_enabled() != interrupts_before {
            return false;
        }
    }
    !lock.load(Ordering::Acquire) && local_interrupts_enabled() == interrupts_before
}

/// Exercises the broker's read-only grant, metadata filtering, rights check,
/// and stale-handle rejection against the first enumerated PCI function.
pub fn self_check(owner: TaskId) -> Result<(), BrokerError> {
    let object_id = DeviceObjectId(1);
    let handle = grant_device_read(owner, object_id)?;
    let snapshot = query_device(owner, handle)?;
    if snapshot.object_id != object_id || snapshot.vendor_id == u16::MAX {
        let _ = capability::revoke(owner, handle);
        return Err(BrokerError::SelfCheckMetadata);
    }
    if capability::with_authorized(
        owner,
        handle,
        CapabilityObjectKind::Device,
        CapabilityRights::CONTROL,
        |_| (),
    ) != Err(CapabilityError::InsufficientRights)
    {
        let _ = capability::revoke(owner, handle);
        return Err(BrokerError::SelfCheckRights);
    }
    capability::revoke(owner, handle).map_err(BrokerError::Capability)?;
    if query_device(owner, handle) != Err(BrokerError::Capability(CapabilityError::InvalidHandle)) {
        return Err(BrokerError::SelfCheckRevocation);
    }
    if !block_request_lock_self_check() {
        return Err(BrokerError::SelfCheckRequestLock);
    }
    if !crate::dma_policy::self_check() {
        return Err(BrokerError::SelfCheckDmaPolicy);
    }
    crate::driver_protocol::self_check().map_err(BrokerError::SelfCheckProtocol)?;
    block_dispatch_self_check(owner)?;
    Ok(())
}
