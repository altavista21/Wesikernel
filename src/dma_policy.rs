use crate::capability::{CapabilityError, CapabilityHandle};
use crate::scheduler::TaskId;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DmaPolicyError {
    IommuUnavailable,
    InvalidBuffer,
    Capability(CapabilityError),
}

/// No IOMMU backend is initialized in this kernel build. This value is
/// deliberately constant-false so user DMA cannot be enabled accidentally.
pub const fn user_dma_isolation_active() -> bool {
    false
}

/// Fails closed until an IOMMU backend can prove that the device is confined
/// to the exact pinned pages represented by the supplied buffer object.
/// The current implementation never issues DMA rights to user tasks.
pub fn grant_user_dma(
    _owner: TaskId,
    _buffer_object_id: u64,
) -> Result<CapabilityHandle, DmaPolicyError> {
    Err(DmaPolicyError::IommuUnavailable)
}

/// Confirms the kernel-owned bounce-buffer policy remains the only supported
/// AHCI DMA path. This does not claim that an IOMMU protects arbitrary devices.
pub const fn kernel_bounce_buffers_required() -> bool {
    true
}

/// Runtime self-check: user DMA must remain unavailable in the absence of
/// verified IOMMU translation and device-domain isolation.
pub const fn self_check() -> bool {
    !user_dma_isolation_active() && kernel_bounce_buffers_required()
}
