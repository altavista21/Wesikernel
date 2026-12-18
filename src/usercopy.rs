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
    SelfCheckFailed,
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
            crate::vmm::VmmError::PermissionDenied | crate::vmm::VmmError::NotUserAccessible => {
                UserCopyError::PermissionDenied
            }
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
        let source = crate::hhdm::physical_range_to_virtual(physical_address, chunk as u64)
            .map_err(|_| UserCopyError::Hhdm)? as *const u8;

        // SAFETY: The address-space mapping and physical frame are pinned by
        // the caller's contract; destination is a valid mutable Rust slice.
        unsafe {
            core::ptr::copy(source, destination.as_mut_ptr().add(copied), chunk);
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
            crate::vmm::VmmError::PermissionDenied | crate::vmm::VmmError::NotUserAccessible => {
                UserCopyError::PermissionDenied
            }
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
        let destination = crate::hhdm::physical_range_to_virtual(physical_address, chunk as u64)
            .map_err(|_| UserCopyError::Hhdm)? as *mut u8;

        // SAFETY: The address-space mapping and physical frame are pinned by
        // the caller's contract; source is a valid shared Rust slice.
        unsafe {
            core::ptr::copy(source.as_ptr().add(copied), destination, chunk);
        }
        copied += chunk;
    }
    Ok(())
}


/// Exercises usercopy page-boundary, mapping, permission, and overflow checks.
pub fn self_check() -> Result<(), UserCopyError> {
    const FIRST_PAGE: u64 = 0x0040_0000;
    const SECOND_PAGE: u64 = FIRST_PAGE + PAGE_SIZE;
    const CROSS_PAGE_POINTER: u64 = FIRST_PAGE + PAGE_SIZE - 4;

    let mut address_space =
        crate::vmm::create_address_space().map_err(|_| UserCopyError::AddressSpace)?;
    let first_frame = crate::pmm::allocate_zeroed_frame_below(u64::MAX)
        .map_err(|_| UserCopyError::AddressSpace)?
        .ok_or(UserCopyError::AddressSpace)?;
    let second_frame = match crate::pmm::allocate_zeroed_frame_below(u64::MAX) {
        Ok(Some(frame)) => frame,
        _ => {
            crate::pmm::free_frame(first_frame).map_err(|_| UserCopyError::AddressSpace)?;
            return Err(UserCopyError::AddressSpace);
        }
    };

    // SAFETY: This self-check owns the new inactive address space and both frames.
    unsafe {
        address_space
            .map_page(FIRST_PAGE, first_frame, crate::vmm::PageFlags::USER_DATA)
            .map_err(|_| UserCopyError::AddressSpace)?;
        address_space
            .map_page(SECOND_PAGE, second_frame, crate::vmm::PageFlags::USER_DATA)
            .map_err(|_| UserCopyError::AddressSpace)?;
    }

    let first = crate::hhdm::physical_range_to_virtual(first_frame, PAGE_SIZE)
        .map_err(|_| UserCopyError::Hhdm)? as *mut u8;
    let second = crate::hhdm::physical_range_to_virtual(second_frame, PAGE_SIZE)
        .map_err(|_| UserCopyError::Hhdm)? as *mut u8;
    let expected = *b"USERCOPY";
    // SAFETY: Both pointers refer to the two exclusively owned mapped test frames.
    unsafe {
        core::ptr::copy_nonoverlapping(expected.as_ptr(), first.add(PAGE_SIZE as usize - 4), 4);
        core::ptr::copy_nonoverlapping(expected.as_ptr().add(4), second, 4);
    }

    let mut actual = [0_u8; 8];
    // SAFETY: The test owns both mappings and frames for the entire copy.
    unsafe { copy_from_user(&address_space, CROSS_PAGE_POINTER, &mut actual)? };
    if actual != expected {
        return Err(UserCopyError::SelfCheckFailed);
    }

    let replacement = *b"BOUNDARY";
    // SAFETY: The test owns both writable mappings and frames for the entire copy.
    unsafe { copy_to_user(&address_space, CROSS_PAGE_POINTER, &replacement)? };
    let mut round_trip = [0_u8; 8];
    // SAFETY: The test owns both mappings and frames for the entire copy.
    unsafe { copy_from_user(&address_space, CROSS_PAGE_POINTER, &mut round_trip)? };
    if round_trip != replacement {
        return Err(UserCopyError::SelfCheckFailed);
    }

    if address_space.validate_user_range(u64::MAX - 3, 8, false, false)
        != Err(crate::vmm::VmmError::AddressOverflow)
    {
        return Err(UserCopyError::SelfCheckFailed);
    }

    // SAFETY: The address space is inactive and the self-check owns its mappings.
    let removed = unsafe { address_space.unmap_page(SECOND_PAGE) }
        .map_err(|_| UserCopyError::AddressSpace)?;
    if removed != second_frame {
        return Err(UserCopyError::SelfCheckFailed);
    }
    let mut across_missing_page = [0_u8; 8];
    // SAFETY: The first page remains mapped and the missing second page must be rejected.
    if unsafe {
        copy_from_user(
            &address_space,
            CROSS_PAGE_POINTER,
            &mut across_missing_page,
        )
    } != Err(UserCopyError::NotMapped)
    {
        return Err(UserCopyError::SelfCheckFailed);
    }

    // SAFETY: The address space is inactive and the test still owns second_frame.
    unsafe {
        address_space
            .map_page(SECOND_PAGE, second_frame, crate::vmm::PageFlags::USER_CODE)
            .map_err(|_| UserCopyError::AddressSpace)?;
    }
    // SAFETY: The destination mapping is intentionally read-only.
    if unsafe { copy_to_user(&address_space, SECOND_PAGE, b"RO") }
        != Err(UserCopyError::PermissionDenied)
    {
        return Err(UserCopyError::SelfCheckFailed);
    }

    // SAFETY: The address space is inactive; the self-check owns both mappings.
    let first_unmapped = unsafe { address_space.unmap_page(FIRST_PAGE) }
        .map_err(|_| UserCopyError::AddressSpace)?;
    let second_unmapped = unsafe { address_space.unmap_page(SECOND_PAGE) }
        .map_err(|_| UserCopyError::AddressSpace)?;
    if first_unmapped != first_frame || second_unmapped != second_frame {
        return Err(UserCopyError::SelfCheckFailed);
    }
    // SAFETY: Both user mappings are removed and the address space is inactive.
    unsafe { address_space.destroy() }.map_err(|_| UserCopyError::AddressSpace)?;
    crate::pmm::free_frame(first_frame).map_err(|_| UserCopyError::AddressSpace)?;
    crate::pmm::free_frame(second_frame).map_err(|_| UserCopyError::AddressSpace)?;
    Ok(())
}
