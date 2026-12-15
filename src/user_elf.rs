//! Minimal, allocation-free ELF64 loader for isolated Ring 3 driver images.
//!
//! Only static x86_64 ET_EXEC images with bounded PT_LOAD segments are accepted.
//! Dynamic linking, interpreters, relocations, writable-executable pages, and
//! mappings outside the user half are deliberately unsupported.

use core::ptr;

const ELF_HEADER_SIZE: usize = 64;
const PROGRAM_HEADER_SIZE: usize = 56;
const MAX_PROGRAM_HEADERS: usize = 16;
const MAX_IMAGE_PAGES: usize = 128;
const PAGE_SIZE: u64 = 4096;
const PAGE_MASK: u64 = PAGE_SIZE - 1;
const ELF_PT_NULL: u32 = 0;
const ELF_PT_LOAD: u32 = 1;
const ELF_PT_NOTE: u32 = 4;
const ELF_PT_PHDR: u32 = 6;
const ELF_PT_GNU_EH_FRAME: u32 = 0x6474_e550;
const ELF_PT_GNU_STACK: u32 = 0x6474_e551;
const ELF_PT_GNU_RELRO: u32 = 0x6474_e552;
const ELF_PT_GNU_PROPERTY: u32 = 0x6474_e553;
const ELF_PF_X: u32 = 1;
const ELF_PF_W: u32 = 2;
const ELF_PF_R: u32 = 4;
const ELF_ET_EXEC: u16 = 2;
const ELF_EM_X86_64: u16 = 62;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserElfError {
    Truncated,
    InvalidMagic,
    UnsupportedClass,
    UnsupportedEndian,
    UnsupportedVersion,
    UnsupportedType,
    UnsupportedMachine,
    InvalidHeader,
    InvalidProgramHeader,
    TooManyProgramHeaders,
    UnsupportedSegment,
    SegmentOutOfBounds,
    InvalidSegmentAlignment,
    WritableExecutableSegment,
    UserAddressRange,
    EntryNotExecutable,
    ImageTooLarge,
    OutOfMemory,
    AddressSpace,
    MappingConflict,
    RollbackFailed,
    Hhdm,
}

/// Result of loading one validated static ELF image into a private address space.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LoadedUserImage {
    pub entry: u64,
    pub mapped_pages: usize,
}

#[derive(Clone, Copy)]
struct ProgramHeader {
    flags: u32,
    offset: u64,
    virtual_address: u64,
    file_size: u64,
    memory_size: u64,
    alignment: u64,
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, UserElfError> {
    let value = bytes
        .get(offset..offset + 2)
        .ok_or(UserElfError::Truncated)?;
    Ok(u16::from_le_bytes([value[0], value[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, UserElfError> {
    let value = bytes
        .get(offset..offset + 4)
        .ok_or(UserElfError::Truncated)?;
    Ok(u32::from_le_bytes([value[0], value[1], value[2], value[3]]))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, UserElfError> {
    let value = bytes
        .get(offset..offset + 8)
        .ok_or(UserElfError::Truncated)?;
    Ok(u64::from_le_bytes([
        value[0], value[1], value[2], value[3], value[4], value[5], value[6], value[7],
    ]))
}

fn parse_header(bytes: &[u8]) -> Result<(u64, u64, u16), UserElfError> {
    if bytes.len() < ELF_HEADER_SIZE {
        return Err(UserElfError::Truncated);
    }
    if bytes.get(0..4) != Some(b"\x7fELF") {
        return Err(UserElfError::InvalidMagic);
    }
    if bytes[4] != 2 {
        return Err(UserElfError::UnsupportedClass);
    }
    if bytes[5] != 1 {
        return Err(UserElfError::UnsupportedEndian);
    }
    if bytes[6] != 1 || read_u32(bytes, 20)? != 1 {
        return Err(UserElfError::UnsupportedVersion);
    }
    if read_u16(bytes, 16)? != ELF_ET_EXEC {
        return Err(UserElfError::UnsupportedType);
    }
    if read_u16(bytes, 18)? != ELF_EM_X86_64 {
        return Err(UserElfError::UnsupportedMachine);
    }
    if read_u16(bytes, 52)? as usize != ELF_HEADER_SIZE
        || read_u16(bytes, 54)? as usize != PROGRAM_HEADER_SIZE
    {
        return Err(UserElfError::InvalidHeader);
    }

    let entry = read_u64(bytes, 24)?;
    let program_offset = read_u64(bytes, 32)?;
    let program_count = read_u16(bytes, 56)?;
    if program_count == 0 || program_count as usize > MAX_PROGRAM_HEADERS {
        return Err(UserElfError::TooManyProgramHeaders);
    }
    let table_size = u64::from(program_count)
        .checked_mul(PROGRAM_HEADER_SIZE as u64)
        .ok_or(UserElfError::InvalidHeader)?;
    let table_end = program_offset
        .checked_add(table_size)
        .ok_or(UserElfError::InvalidHeader)?;
    if program_offset < ELF_HEADER_SIZE as u64 || table_end > bytes.len() as u64 {
        return Err(UserElfError::InvalidHeader);
    }
    Ok((entry, program_offset, program_count))
}

fn parse_program_header(
    bytes: &[u8],
    offset: usize,
) -> Result<Option<ProgramHeader>, UserElfError> {
    let segment_type = read_u32(bytes, offset)?;
    if segment_type != ELF_PT_LOAD {
        return match segment_type {
            ELF_PT_NULL | ELF_PT_NOTE | ELF_PT_PHDR | ELF_PT_GNU_EH_FRAME | ELF_PT_GNU_RELRO
            | ELF_PT_GNU_PROPERTY => Ok(None),
            ELF_PT_GNU_STACK => {
                let flags = read_u32(bytes, offset + 4)?;
                if flags & ELF_PF_X != 0 {
                    Err(UserElfError::WritableExecutableSegment)
                } else {
                    Ok(None)
                }
            }
            _ => Err(UserElfError::UnsupportedSegment),
        };
    }
    let flags = read_u32(bytes, offset + 4)?;
    let header = ProgramHeader {
        flags,
        offset: read_u64(bytes, offset + 8)?,
        virtual_address: read_u64(bytes, offset + 16)?,
        file_size: read_u64(bytes, offset + 32)?,
        memory_size: read_u64(bytes, offset + 40)?,
        alignment: read_u64(bytes, offset + 48)?,
    };
    if flags & !(ELF_PF_R | ELF_PF_W | ELF_PF_X) != 0
        || flags & ELF_PF_R == 0
        || header.file_size > header.memory_size
        || header.memory_size == 0
    {
        return Err(UserElfError::InvalidProgramHeader);
    }
    if flags & ELF_PF_W != 0 && flags & ELF_PF_X != 0 {
        return Err(UserElfError::WritableExecutableSegment);
    }
    if header.alignment > 1 {
        if !header.alignment.is_power_of_two()
            || header.virtual_address % header.alignment != header.offset % header.alignment
        {
            return Err(UserElfError::InvalidSegmentAlignment);
        }
    }
    let file_end = header
        .offset
        .checked_add(header.file_size)
        .ok_or(UserElfError::SegmentOutOfBounds)?;
    if file_end > bytes.len() as u64 {
        return Err(UserElfError::SegmentOutOfBounds);
    }
    header
        .virtual_address
        .checked_add(header.memory_size)
        .ok_or(UserElfError::UserAddressRange)?;
    Ok(Some(header))
}

fn validate_image(bytes: &[u8]) -> Result<(u64, u64, u16), UserElfError> {
    let (entry, program_offset, program_count) = parse_header(bytes)?;
    let user_limit =
        crate::vmm::user_address_limit().map_err(|_| UserElfError::UserAddressRange)?;
    let mut entry_executable = false;
    let mut total_pages = 0_usize;

    for index in 0..program_count {
        let header_offset = program_offset
            .checked_add(u64::from(index) * PROGRAM_HEADER_SIZE as u64)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or(UserElfError::InvalidHeader)?;
        let Some(segment) = parse_program_header(bytes, header_offset)? else {
            continue;
        };
        let segment_end = segment
            .virtual_address
            .checked_add(segment.memory_size)
            .ok_or(UserElfError::UserAddressRange)?;
        if segment.virtual_address < PAGE_SIZE
            || segment_end > user_limit
            || segment_end <= segment.virtual_address
        {
            return Err(UserElfError::UserAddressRange);
        }
        let first_page = segment.virtual_address & !PAGE_MASK;
        let last_page = segment_end
            .checked_add(PAGE_MASK)
            .ok_or(UserElfError::UserAddressRange)?
            & !PAGE_MASK;
        let pages = usize::try_from((last_page - first_page) / PAGE_SIZE)
            .map_err(|_| UserElfError::ImageTooLarge)?;
        for previous_index in 0..index {
            let previous_offset = program_offset
                .checked_add(u64::from(previous_index) * PROGRAM_HEADER_SIZE as u64)
                .and_then(|value| usize::try_from(value).ok())
                .ok_or(UserElfError::InvalidHeader)?;
            let Some(previous) = parse_program_header(bytes, previous_offset)? else {
                continue;
            };
            let previous_end = previous
                .virtual_address
                .checked_add(previous.memory_size)
                .ok_or(UserElfError::UserAddressRange)?;
            let previous_first_page = previous.virtual_address & !PAGE_MASK;
            let previous_last_page = previous_end
                .checked_add(PAGE_MASK)
                .ok_or(UserElfError::UserAddressRange)?
                & !PAGE_MASK;
            if first_page < previous_last_page && previous_first_page < last_page {
                return Err(UserElfError::MappingConflict);
            }
        }
        total_pages = total_pages
            .checked_add(pages)
            .ok_or(UserElfError::ImageTooLarge)?;
        if total_pages > MAX_IMAGE_PAGES {
            return Err(UserElfError::ImageTooLarge);
        }
        if segment.flags & ELF_PF_X != 0 && entry >= segment.virtual_address && entry < segment_end
        {
            entry_executable = true;
        }
    }
    if !entry_executable {
        return Err(UserElfError::EntryNotExecutable);
    }
    Ok((entry, program_offset, program_count))
}

fn rollback_mappings(
    address_space: &crate::vmm::AddressSpace,
    virtual_pages: &[u64; MAX_IMAGE_PAGES],
    physical_pages: &[u64; MAX_IMAGE_PAGES],
    mapped: usize,
) -> Result<(), UserElfError> {
    for index in (0..mapped).rev() {
        // SAFETY: The loader created each mapping and the image address space
        // must not be active on another CPU during rollback.
        let unmapped = unsafe { address_space.unmap_page(virtual_pages[index]) };
        if unmapped != Ok(physical_pages[index]) {
            return Err(UserElfError::RollbackFailed);
        }
        crate::pmm::free_frame(physical_pages[index]).map_err(|_| UserElfError::RollbackFailed)?;
    }
    Ok(())
}

/// Loads a static ELF64 x86_64 executable into an inactive private address space.
///
/// The caller owns the address space and must keep it inactive on every CPU
/// until loading is complete. The loader owns and rolls back all allocated
/// image frames on failure. A successful image's frames remain mapped and
/// allocated for the address-space lifetime.
pub unsafe fn load(
    bytes: &[u8],
    address_space: &crate::vmm::AddressSpace,
) -> Result<LoadedUserImage, UserElfError> {
    let (entry, program_offset, program_count) = validate_image(bytes)?;
    let mut virtual_pages = [0_u64; MAX_IMAGE_PAGES];
    let mut physical_pages = [0_u64; MAX_IMAGE_PAGES];
    let mut mapped = 0_usize;

    for index in 0..program_count {
        let header_offset = program_offset
            .checked_add(u64::from(index) * PROGRAM_HEADER_SIZE as u64)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or(UserElfError::InvalidHeader)?;
        let segment = match parse_program_header(bytes, header_offset) {
            Ok(Some(value)) => value,
            Ok(None) => continue,
            Err(error) => {
                rollback_mappings(address_space, &virtual_pages, &physical_pages, mapped)?;
                return Err(error);
            }
        };
        let segment_end = segment.virtual_address + segment.memory_size;
        let first_page = segment.virtual_address & !PAGE_MASK;
        let last_page = (segment_end + PAGE_MASK) & !PAGE_MASK;
        let mut page = first_page;

        while page < last_page {
            if mapped == MAX_IMAGE_PAGES {
                rollback_mappings(address_space, &virtual_pages, &physical_pages, mapped)?;
                return Err(UserElfError::ImageTooLarge);
            }
            match address_space.translate(page) {
                Ok(None) => {}
                Ok(Some(_)) => {
                    rollback_mappings(address_space, &virtual_pages, &physical_pages, mapped)?;
                    return Err(UserElfError::MappingConflict);
                }
                Err(_) => {
                    rollback_mappings(address_space, &virtual_pages, &physical_pages, mapped)?;
                    return Err(UserElfError::AddressSpace);
                }
            }
            let physical = match crate::pmm::allocate_zeroed_frame_below(u64::MAX) {
                Ok(Some(value)) => value,
                Ok(None) => {
                    rollback_mappings(address_space, &virtual_pages, &physical_pages, mapped)?;
                    return Err(UserElfError::OutOfMemory);
                }
                Err(_) => {
                    rollback_mappings(address_space, &virtual_pages, &physical_pages, mapped)?;
                    return Err(UserElfError::OutOfMemory);
                }
            };

            let page_end = page + PAGE_SIZE;
            let file_start = segment.virtual_address;
            let file_end = segment.virtual_address + segment.file_size;
            let copy_start = page.max(file_start);
            let copy_end = page_end.min(file_end);
            if copy_start < copy_end {
                let source_offset = segment.offset + (copy_start - segment.virtual_address);
                let source_end = source_offset + (copy_end - copy_start);
                let source = match bytes.get(source_offset as usize..source_end as usize) {
                    Some(value) => value,
                    None => {
                        let _ = crate::pmm::free_frame(physical);
                        rollback_mappings(address_space, &virtual_pages, &physical_pages, mapped)?;
                        return Err(UserElfError::SegmentOutOfBounds);
                    }
                };
                let destination = match crate::hhdm::physical_range_to_virtual(physical, PAGE_SIZE)
                {
                    Ok(value) => value as *mut u8,
                    Err(_) => {
                        let _ = crate::pmm::free_frame(physical);
                        rollback_mappings(address_space, &virtual_pages, &physical_pages, mapped)?;
                        return Err(UserElfError::Hhdm);
                    }
                };
                let page_offset = (copy_start - page) as usize;
                // SAFETY: PMM allocated and zeroed this exclusive frame; source
                // bounds were checked and the destination range is within one page.
                unsafe {
                    ptr::copy_nonoverlapping(
                        source.as_ptr(),
                        destination.add(page_offset),
                        source.len(),
                    );
                }
            }

            let flags = crate::vmm::PageFlags {
                writable: segment.flags & ELF_PF_W != 0,
                user_accessible: true,
                write_through: false,
                cache_disable: false,
                pat: false,
                global: false,
                no_execute: segment.flags & ELF_PF_X == 0,
            };
            // SAFETY: This address space is inactive and the frame is exclusively
            // owned by this loader until the mapping succeeds.
            if unsafe { address_space.map_page(page, physical, flags) }.is_err() {
                let _ = crate::pmm::free_frame(physical);
                rollback_mappings(address_space, &virtual_pages, &physical_pages, mapped)?;
                return Err(UserElfError::AddressSpace);
            }
            virtual_pages[mapped] = page;
            physical_pages[mapped] = physical;
            mapped += 1;
            page += PAGE_SIZE;
        }
    }

    if address_space
        .validate_user_page(entry, false, true)
        .is_err()
    {
        rollback_mappings(address_space, &virtual_pages, &physical_pages, mapped)?;
        return Err(UserElfError::EntryNotExecutable);
    }
    Ok(LoadedUserImage {
        entry,
        mapped_pages: mapped,
    })
}

/// Unmaps and releases every frame owned by a successfully loaded ELF image.
///
/// # Safety
/// The image address space must be inactive on every CPU and no task may
/// retain a reference to it. The caller must have reaped the task first.
pub unsafe fn unload(
    bytes: &[u8],
    address_space: &crate::vmm::AddressSpace,
    image: LoadedUserImage,
) -> Result<(), UserElfError> {
    let (_, program_offset, program_count) = validate_image(bytes)?;
    let mut expected_pages = 0_usize;

    for index in 0..program_count {
        let header_offset = program_offset
            .checked_add(u64::from(index) * PROGRAM_HEADER_SIZE as u64)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or(UserElfError::InvalidHeader)?;
        let segment = match parse_program_header(bytes, header_offset)? {
            Some(value) => value,
            None => continue,
        };
        let segment_end = segment
            .virtual_address
            .checked_add(segment.memory_size)
            .ok_or(UserElfError::InvalidHeader)?;
        let first_page = segment.virtual_address & !PAGE_MASK;
        let last_page = segment_end
            .checked_add(PAGE_MASK)
            .ok_or(UserElfError::InvalidHeader)?
            & !PAGE_MASK;
        let page_count = usize::try_from((last_page - first_page) / PAGE_SIZE)
            .map_err(|_| UserElfError::ImageTooLarge)?;
        expected_pages = expected_pages
            .checked_add(page_count)
            .ok_or(UserElfError::ImageTooLarge)?;
    }
    if expected_pages != image.mapped_pages {
        return Err(UserElfError::AddressSpace);
    }

    let mut released = 0_usize;
    for index in 0..program_count {
        let header_offset = program_offset
            .checked_add(u64::from(index) * PROGRAM_HEADER_SIZE as u64)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or(UserElfError::InvalidHeader)?;
        let segment = match parse_program_header(bytes, header_offset)? {
            Some(value) => value,
            None => continue,
        };
        let segment_end = segment
            .virtual_address
            .checked_add(segment.memory_size)
            .ok_or(UserElfError::InvalidHeader)?;
        let first_page = segment.virtual_address & !PAGE_MASK;
        let last_page = segment_end
            .checked_add(PAGE_MASK)
            .ok_or(UserElfError::InvalidHeader)?
            & !PAGE_MASK;
        let mut page = first_page;

        while page < last_page {
            let physical = unsafe { address_space.unmap_page(page) }
                .map_err(|_| UserElfError::AddressSpace)?;
            crate::pmm::free_frame(physical).map_err(|_| UserElfError::AddressSpace)?;
            released = released.checked_add(1).ok_or(UserElfError::ImageTooLarge)?;
            page = page
                .checked_add(PAGE_SIZE)
                .ok_or(UserElfError::InvalidHeader)?;
        }
    }

    if released != image.mapped_pages {
        return Err(UserElfError::AddressSpace);
    }
    Ok(())
}

/// Validates parser rejection paths without allocating frames or changing page tables.
pub fn self_check() -> Result<(), UserElfError> {
    let mut image = [0_u8; 120];
    image[0..4].copy_from_slice(b"\x7fELF");
    image[4] = 2;
    image[5] = 1;
    image[6] = 1;
    image[16..18].copy_from_slice(&ELF_ET_EXEC.to_le_bytes());
    image[18..20].copy_from_slice(&ELF_EM_X86_64.to_le_bytes());
    image[20..24].copy_from_slice(&1_u32.to_le_bytes());
    image[24..32].copy_from_slice(&0x400000_u64.to_le_bytes());
    image[32..40].copy_from_slice(&64_u64.to_le_bytes());
    image[52..54].copy_from_slice(&(ELF_HEADER_SIZE as u16).to_le_bytes());
    image[54..56].copy_from_slice(&(PROGRAM_HEADER_SIZE as u16).to_le_bytes());
    image[56..58].copy_from_slice(&1_u16.to_le_bytes());
    image[64..68].copy_from_slice(&ELF_PT_LOAD.to_le_bytes());
    image[68..72].copy_from_slice(&(ELF_PF_R | ELF_PF_X).to_le_bytes());
    image[72..80].copy_from_slice(&120_u64.to_le_bytes());
    image[80..88].copy_from_slice(&0x400000_u64.to_le_bytes());
    image[96..104].copy_from_slice(&0_u64.to_le_bytes());
    image[104..112].copy_from_slice(&1_u64.to_le_bytes());
    image[112..120].copy_from_slice(&1_u64.to_le_bytes());

    if parse_header(&image).is_err() {
        return Err(UserElfError::InvalidHeader);
    }
    if !matches!(
        parse_program_header(&image, 64),
        Ok(Some(header))
            if header.flags == (ELF_PF_R | ELF_PF_X)
                && header.offset == 120
                && header.virtual_address == 0x400000
                && header.file_size == 0
                && header.memory_size == 1
                && header.alignment == 1
    ) {
        return Err(UserElfError::InvalidProgramHeader);
    }

    // A conventional non-executable GNU stack descriptor must be accepted.
    let mut with_stack = [0_u8; 176];
    with_stack[..120].copy_from_slice(&image);
    with_stack[56..58].copy_from_slice(&2_u16.to_le_bytes());
    with_stack[120..124].copy_from_slice(&ELF_PT_GNU_STACK.to_le_bytes());
    with_stack[124..128].copy_from_slice(&(ELF_PF_R | ELF_PF_W).to_le_bytes());
    with_stack[168..176].copy_from_slice(&16_u64.to_le_bytes());
    if parse_program_header(&with_stack, 120)?.is_some() {
        return Err(UserElfError::UnsupportedSegment);
    }

    let mut invalid = image;
    invalid[4] = 1;
    if parse_header(&invalid) != Err(UserElfError::UnsupportedClass) {
        return Err(UserElfError::UnsupportedClass);
    }

    invalid = image;
    invalid[68..72].copy_from_slice(&(ELF_PF_R | ELF_PF_W | ELF_PF_X).to_le_bytes());
    if !matches!(
        parse_program_header(&invalid, 64),
        Err(UserElfError::WritableExecutableSegment)
    ) {
        return Err(UserElfError::WritableExecutableSegment);
    }

    invalid = image;
    invalid[56..58].copy_from_slice(&((MAX_PROGRAM_HEADERS + 1) as u16).to_le_bytes());
    if parse_header(&invalid) != Err(UserElfError::TooManyProgramHeaders) {
        return Err(UserElfError::TooManyProgramHeaders);
    }
    Ok(())
}
