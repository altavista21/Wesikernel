use crate::scheduler::TaskId;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

pub const MAX_CAPABILITIES: usize = 64;
const SLOT_BITS: u32 = 6;
const SLOT_MASK: u64 = (1_u64 << SLOT_BITS) - 1;
const MAX_GENERATION: u64 = u64::MAX >> SLOT_BITS;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapabilityHandle(u64);

impl CapabilityHandle {
    pub const fn as_raw(self) -> u64 {
        self.0
    }

    pub const fn from_raw(raw: u64) -> Option<Self> {
        if raw >> SLOT_BITS == 0 || (raw & SLOT_MASK) >= MAX_CAPABILITIES as u64 {
            None
        } else {
            Some(Self(raw))
        }
    }

    const fn parts(self) -> (usize, u64) {
        ((self.0 & SLOT_MASK) as usize, self.0 >> SLOT_BITS)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum CapabilityObjectKind {
    Device = 1,
    DmaBuffer = 2,
    Interrupt = 3,
    IpcEndpoint = 4,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapabilityRights(u32);

impl CapabilityRights {
    pub const READ: Self = Self(1 << 0);
    pub const WRITE: Self = Self(1 << 1);
    pub const CONTROL: Self = Self(1 << 2);
    pub const INTERRUPT: Self = Self(1 << 3);
    pub const DMA: Self = Self(1 << 4);
    pub const MAP: Self = Self(1 << 5);
    const ALL: u32 = (1 << 6) - 1;

    pub const fn from_bits(bits: u32) -> Option<Self> {
        if bits == 0 || bits & !Self::ALL != 0 {
            None
        } else {
            Some(Self(bits))
        }
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn contains(self, required: Self) -> bool {
        self.0 & required.0 == required.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapabilityGrant {
    pub handle: CapabilityHandle,
    pub object_id: u64,
    pub object_kind: CapabilityObjectKind,
    pub rights: CapabilityRights,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapabilityError {
    InvalidObject,
    InvalidRights,
    TableFull,
    GenerationExhausted,
    InvalidHandle,
    WrongOwner,
    WrongObjectKind,
    InsufficientRights,
    SelfCheckForgedHandle,
    SelfCheckWrongOwner,
    SelfCheckWrongObjectKind,
    SelfCheckStaleGeneration,
    SelfCheckGenerationReuse,
}

struct CapabilitySlot {
    state: AtomicU8,
    generation: AtomicU64,
    owner: AtomicU64,
    object_id: AtomicU64,
    object_kind: AtomicU8,
    rights: AtomicU32,
}

impl CapabilitySlot {
    const fn new() -> Self {
        Self {
            state: AtomicU8::new(0),
            generation: AtomicU64::new(0),
            owner: AtomicU64::new(0),
            object_id: AtomicU64::new(0),
            object_kind: AtomicU8::new(0),
            rights: AtomicU32::new(0),
        }
    }
}

static CAPABILITIES: [CapabilitySlot; MAX_CAPABILITIES] =
    [const { CapabilitySlot::new() }; MAX_CAPABILITIES];
static TABLE_LOCKED: AtomicBool = AtomicBool::new(false);

struct TableGuard {
    restore_interrupts: bool,
}

impl TableGuard {
    fn acquire() -> Self {
        let flags: u64;
        // SAFETY: Disable local interrupts to prevent same-CPU lock re-entry.
        unsafe {
            asm!("pushfq", "pop {}", "cli", out(reg) flags);
        }
        while TABLE_LOCKED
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

impl Drop for TableGuard {
    fn drop(&mut self) {
        TABLE_LOCKED.store(false, Ordering::Release);
        if self.restore_interrupts {
            // SAFETY: The table lock is released before restoring IF.
            unsafe {
                asm!("sti", options(nomem, nostack));
            }
        }
    }
}

/// Kernel-only grant. The caller must supply a live task and grant only rights
/// whose resource lifetime and isolation guarantees are already established.
pub fn grant(
    owner: TaskId,
    object_id: u64,
    object_kind: CapabilityObjectKind,
    rights: CapabilityRights,
) -> Result<CapabilityHandle, CapabilityError> {
    if object_id == 0 {
        return Err(CapabilityError::InvalidObject);
    }
    if CapabilityRights::from_bits(rights.bits()).is_none() {
        return Err(CapabilityError::InvalidRights);
    }
    let _guard = TableGuard::acquire();
    for (index, slot) in CAPABILITIES.iter().enumerate() {
        if slot.state.load(Ordering::Acquire) != 0 {
            continue;
        }
        let generation = slot
            .generation
            .load(Ordering::Relaxed)
            .checked_add(1)
            .filter(|value| *value <= MAX_GENERATION)
            .ok_or(CapabilityError::GenerationExhausted)?;
        let raw = (generation << SLOT_BITS) | index as u64;
        slot.owner.store(owner.as_u64(), Ordering::Relaxed);
        slot.object_id.store(object_id, Ordering::Relaxed);
        slot.object_kind.store(object_kind as u8, Ordering::Relaxed);
        slot.rights.store(rights.bits(), Ordering::Relaxed);
        slot.generation.store(generation, Ordering::Relaxed);
        slot.state.store(1, Ordering::Release);
        return Ok(CapabilityHandle(raw));
    }
    Err(CapabilityError::TableFull)
}

/// Revokes one capability. A task cannot revoke another task's grant.
pub fn revoke(owner: TaskId, handle: CapabilityHandle) -> Result<(), CapabilityError> {
    let (index, generation) = handle.parts();
    let _guard = TableGuard::acquire();
    let slot = &CAPABILITIES[index];
    if slot.state.load(Ordering::Acquire) == 0
        || slot.generation.load(Ordering::Relaxed) != generation
    {
        return Err(CapabilityError::InvalidHandle);
    }
    if slot.owner.load(Ordering::Relaxed) != owner.as_u64() {
        return Err(CapabilityError::WrongOwner);
    }
    slot.state.store(0, Ordering::Release);
    slot.owner.store(0, Ordering::Relaxed);
    slot.object_id.store(0, Ordering::Relaxed);
    slot.object_kind.store(0, Ordering::Relaxed);
    slot.rights.store(0, Ordering::Relaxed);
    Ok(())
}

/// Revokes every capability owned by a task during teardown.
pub fn revoke_all(owner: TaskId) -> usize {
    let _guard = TableGuard::acquire();
    let mut revoked = 0;
    for slot in CAPABILITIES.iter() {
        if slot.state.load(Ordering::Acquire) != 0
            && slot.owner.load(Ordering::Relaxed) == owner.as_u64()
        {
            slot.state.store(0, Ordering::Release);
            slot.owner.store(0, Ordering::Relaxed);
            slot.object_id.store(0, Ordering::Relaxed);
            slot.object_kind.store(0, Ordering::Relaxed);
            slot.rights.store(0, Ordering::Relaxed);
            revoked += 1;
        }
    }
    revoked
}

/// Executes a short, non-blocking operation while revocation is excluded.
/// The closure must not block, yield, enter IPC, or recursively access this table.
pub fn with_authorized<R>(
    owner: TaskId,
    handle: CapabilityHandle,
    object_kind: CapabilityObjectKind,
    required_rights: CapabilityRights,
    operation: impl FnOnce(CapabilityGrant) -> R,
) -> Result<R, CapabilityError> {
    let (index, generation) = handle.parts();
    let _guard = TableGuard::acquire();
    let slot = &CAPABILITIES[index];
    if slot.state.load(Ordering::Acquire) == 0
        || slot.generation.load(Ordering::Relaxed) != generation
    {
        return Err(CapabilityError::InvalidHandle);
    }
    if slot.owner.load(Ordering::Relaxed) != owner.as_u64() {
        return Err(CapabilityError::WrongOwner);
    }
    if slot.object_kind.load(Ordering::Relaxed) != object_kind as u8 {
        return Err(CapabilityError::WrongObjectKind);
    }
    let rights = CapabilityRights::from_bits(slot.rights.load(Ordering::Relaxed))
        .ok_or(CapabilityError::InvalidRights)?;
    if !rights.contains(required_rights) {
        return Err(CapabilityError::InsufficientRights);
    }
    let grant = CapabilityGrant {
        handle,
        object_id: slot.object_id.load(Ordering::Relaxed),
        object_kind,
        rights,
    };
    Ok(operation(grant))
}

/// Exercises rights enforcement, revocation, and stale-handle rejection.
pub fn self_check(owner: TaskId) -> Result<(), CapabilityError> {
    let handle = grant(
        owner,
        u64::MAX,
        CapabilityObjectKind::Device,
        CapabilityRights::READ,
    )?;
    let object_id = with_authorized(
        owner,
        handle,
        CapabilityObjectKind::Device,
        CapabilityRights::READ,
        |grant| grant.object_id,
    )?;
    if object_id != u64::MAX {
        let _ = revoke(owner, handle);
        return Err(CapabilityError::InvalidObject);
    }
    if with_authorized(
        owner,
        handle,
        CapabilityObjectKind::Device,
        CapabilityRights::WRITE,
        |_| (),
    ) != Err(CapabilityError::InsufficientRights)
    {
        let _ = revoke(owner, handle);
        return Err(CapabilityError::InsufficientRights);
    }
    revoke(owner, handle)?;
    if with_authorized(
        owner,
        handle,
        CapabilityObjectKind::Device,
        CapabilityRights::READ,
        |_| (),
    ) != Err(CapabilityError::InvalidHandle)
    {
        return Err(CapabilityError::InvalidHandle);
    }
    Ok(())
}

/// Exercises forged-handle rejection, owner isolation, and repeated generation reuse.
pub fn adversarial_self_check(
    owner: TaskId,
    attacker: TaskId,
) -> Result<(), CapabilityError> {
    if owner == attacker
        || CapabilityHandle::from_raw(0).is_some()
        || CapabilityHandle::from_raw(1).is_some()
    {
        return Err(CapabilityError::SelfCheckForgedHandle);
    }

    let probe = grant(
        owner,
        1,
        CapabilityObjectKind::Device,
        CapabilityRights::READ,
    )?;
    for generation_mask in 1..=32_u64 {
        let forged_raw = probe.as_raw() ^ (generation_mask << SLOT_BITS);
        if let Some(forged) = CapabilityHandle::from_raw(forged_raw) {
            if with_authorized(
                owner,
                forged,
                CapabilityObjectKind::Device,
                CapabilityRights::READ,
                |_| (),
            ) != Err(CapabilityError::InvalidHandle)
            {
                let _ = revoke(owner, probe);
                return Err(CapabilityError::SelfCheckForgedHandle);
            }
        }
    }
    if with_authorized(
        attacker,
        probe,
        CapabilityObjectKind::Device,
        CapabilityRights::READ,
        |_| (),
    ) != Err(CapabilityError::WrongOwner)
    {
        let _ = revoke(owner, probe);
        return Err(CapabilityError::SelfCheckWrongOwner);
    }
    if with_authorized(
        owner,
        probe,
        CapabilityObjectKind::Interrupt,
        CapabilityRights::READ,
        |_| (),
    ) != Err(CapabilityError::WrongObjectKind)
    {
        let _ = revoke(owner, probe);
        return Err(CapabilityError::SelfCheckWrongObjectKind);
    }
    revoke(owner, probe)?;

    for _ in 0..32 {
        let stale = grant(
            owner,
            2,
            CapabilityObjectKind::Device,
            CapabilityRights::READ,
        )?;
        revoke(owner, stale)?;
        let replacement = grant(
            owner,
            3,
            CapabilityObjectKind::Device,
            CapabilityRights::READ,
        )?;

        if stale.parts().0 != replacement.parts().0
            || stale.parts().1 == replacement.parts().1
        {
            let _ = revoke(owner, replacement);
            return Err(CapabilityError::SelfCheckGenerationReuse);
        }
        if with_authorized(
            owner,
            stale,
            CapabilityObjectKind::Device,
            CapabilityRights::READ,
            |_| (),
        ) != Err(CapabilityError::InvalidHandle)
        {
            let _ = revoke(owner, replacement);
            return Err(CapabilityError::SelfCheckStaleGeneration);
        }
        revoke(owner, replacement)?;
    }

    Ok(())
}
