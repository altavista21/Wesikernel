//! Checked copies between kernel buffers and user virtual memory.
//!
//! Copies use the HHDM alias of each translated physical page. This avoids
//! temporarily switching CR3 and keeps the copy independent of the active
//! address space on the current CPU.

const PAGE_SIZE: u64 = 4096;
const PAGE_MASK: u64 = PAGE_SIZE - 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserCopyError {
    EmptyRange,
    AddressOverflow,
    PermissionDenied,
    NotMapped,
    AddressSpace,
    Hhdm,
}

/// Copies bytes from a user virtual range into a valid kernel slice.
///
/// # Safety
/// The caller must prevent the address space and its mapped frames from being
/// unmapped, remapped, or freed for the entire copy operation. The destination
/// must not be concurrently accessed in a way that violates Rust aliasing rules.
pub unsafe fn copy_from_user(
    address_space: &crate::vmm::AddressSpace,
    user_source: u64,
    destination: &mut [u8],
) -> Result<(), UserCopyError> {
    if destination.is_empty() {
        return Err(UserCopyError::EmptyRange);
    }
    let length = u64::try_from(destination.len()).map_err(|_| UserCopyError::AddressOverflow)?;
    address_space
        .validate_user_range(user_source, length, false, false)
        .map_err(|error| match error {
            crate::vmm::VmmError::NotMapped => UserCopyError::NotMapped,
            crate::vmm::VmmError::PermissionDenied
            | crate::vmm::VmmError::NotUserAccessible => UserCopyError::PermissionDenied,
            crate::vmm::VmmError::AddressOverflow => UserCopyError::AddressOverflow,
            _ => UserCopyError::AddressSpace,
        })?;

    let mut copied = 0_usize;
    while copied < destination.len() {
        let virtual_address = user_source
            .checked_add(copied as u64)
            .ok_or(UserCopyError::AddressOverflow)?;
        let physical_address = address_space
            .translate(virtual_address)
            .map_err(|_| UserCopyError::AddressSpace)?
            .ok_or(UserCopyError::NotMapped)?;
        let page_remaining = (PAGE_SIZE - (virtual_address & PAGE_MASK)) as usize;
        let chunk = core::cmp::min(page_remaining, destination.len() - copied);
        let source = crate::hhdm::physical_range_to_virtual(
            physical_address,
            chunk as u64,
        )
        .map_err(|_| UserCopyError::Hhdm)? as *const u8;

        // SAFETY: The address-space mapping and physical frame are pinned by
        // the caller's contract; destination is a valid mutable Rust slice.
        unsafe {
            core::ptr::copy(
                source,
                destination.as_mut_ptr().add(copied),
                chunk,
            );
        }
        copied += chunk;
    }
    Ok(())
}

/// Copies bytes from a kernel slice into a writable user virtual range.
///
/// # Safety
/// The caller must prevent the address space and its mapped frames from being
/// unmapped, remapped, or freed for the entire copy operation. The source must
/// not be concurrently mutated in a way that violates Rust aliasing rules.
pub unsafe fn copy_to_user(
    address_space: &crate::vmm::AddressSpace,
    user_destination: u64,
    source: &[u8],
) -> Result<(), UserCopyError> {
    if source.is_empty() {
        return Err(UserCopyError::EmptyRange);
    }
    let length = u64::try_from(source.len()).map_err(|_| UserCopyError::AddressOverflow)?;
    address_space
        .validate_user_range(user_destination, length, true, false)
        .map_err(|error| match error {
            crate::vmm::VmmError::NotMapped => UserCopyError::NotMapped,
            crate::vmm::VmmError::PermissionDenied
            | crate::vmm::VmmError::NotUserAccessible => UserCopyError::PermissionDenied,
            crate::vmm::VmmError::AddressOverflow => UserCopyError::AddressOverflow,
            _ => UserCopyError::AddressSpace,
        })?;

    let mut copied = 0_usize;
    while copied < source.len() {
        let virtual_address = user_destination
            .checked_add(copied as u64)
            .ok_or(UserCopyError::AddressOverflow)?;
        let physical_address = address_space
            .translate(virtual_address)
            .map_err(|_| UserCopyError::AddressSpace)?
            .ok_or(UserCopyError::NotMapped)?;
        let page_remaining = (PAGE_SIZE - (virtual_address & PAGE_MASK)) as usize;
        let chunk = core::cmp::min(page_remaining, source.len() - copied);
        let destination = crate::hhdm::physical_range_to_virtual(
            physical_address,
            chunk as u64,
        )
        .map_err(|_| UserCopyError::Hhdm)? as *mut u8;

        // SAFETY: The address-space mapping and physical frame are pinned by
        // the caller's contract; source is a valid shared Rust slice.
        unsafe {
            core::ptr::copy(
                source.as_ptr().add(copied),
                destination,
                chunk,
            );
        }
        copied += chunk;
    }
    Ok(())
}
