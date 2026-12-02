use core::ptr::addr_of;

const LIMINE_MEMORY_MAP_REQUEST_ID: [u64; 4] = [
    0xc7b1_dd30_df4c_8b88,
    0x0a82_e883_a194_f07b,
    0x67cf_3d9d_378a_806f,
    0xe304_acdf_c50c_3c62,
];

const LIMINE_MEMMAP_USABLE: u64 = 0;
const MAX_MEMORY_MAP_ENTRIES: u64 = 16_384;

#[repr(C)]
struct MemoryMapRequest {
    id: [u64; 4],
    revision: u64,
    response: *mut MemoryMapResponse,
}

#[repr(C)]
struct MemoryMapResponse {
    revision: u64,
    entry_count: u64,
    entries: *mut *mut MemoryMapEntry,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MemoryMapEntry {
    base: u64,
    length: u64,
    entry_type: u64,
}

#[used]
#[unsafe(link_section = ".limine_requests")]
static mut MEMORY_MAP_REQUEST: MemoryMapRequest = MemoryMapRequest {
    id: LIMINE_MEMORY_MAP_REQUEST_ID,
    revision: 0,
    response: core::ptr::null_mut(),
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MemoryMapSummary {
    pub entry_count: u64,
    pub usable_region_count: u64,
    pub total_usable_bytes: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemoryMapError {
    MissingResponse,
    MissingEntries,
    EmptyMap,
    TooManyEntries,
    NullEntry,
    EmptyRegion,
    AddressOverflow,
    UsableMemoryOverflow,
    NoUsableMemory,
    EmptyRange,
    RangeOverflow,
    RangeNotDescribed,
}

/// Reads and validates the memory map supplied by Limine.
///
/// The bootloader owns the response and entry storage; this function only reads it.
pub fn initialize() -> Result<MemoryMapSummary, MemoryMapError> {
    let (entry_count, entries) = memory_map_entries()?;

    let mut usable_region_count = 0_u64;
    let mut total_usable_bytes = 0_u64;

    for index in 0..entry_count as usize {
        let entry = read_entry(entries, index)?;

        if entry.length == 0 {
            return Err(MemoryMapError::EmptyRegion);
        }

        if entry.base.checked_add(entry.length).is_none() {
            return Err(MemoryMapError::AddressOverflow);
        }

        if entry.entry_type == LIMINE_MEMMAP_USABLE {
            usable_region_count += 1;
            total_usable_bytes = total_usable_bytes
                .checked_add(entry.length)
                .ok_or(MemoryMapError::UsableMemoryOverflow)?;
        }
    }

    if usable_region_count == 0 || total_usable_bytes == 0 {
        return Err(MemoryMapError::NoUsableMemory);
    }

    Ok(MemoryMapSummary {
        entry_count,
        usable_region_count,
        total_usable_bytes,
    })
}

/// Validates that a non-empty physical range is fully described by one memory-map entry.
///
/// This accepts usable and reserved regions. It validates address provenance, not
/// whether the region is safe to allocate from or write to.
pub fn validate_physical_range(
    physical_base: u64,
    length: u64,
) -> Result<(), MemoryMapError> {
    if length == 0 {
        return Err(MemoryMapError::EmptyRange);
    }

    let range_end = physical_base
        .checked_add(length)
        .ok_or(MemoryMapError::RangeOverflow)?;

    let (entry_count, entries) = memory_map_entries()?;

    for index in 0..entry_count as usize {
        let entry = read_entry(entries, index)?;

        if entry.length == 0 {
            return Err(MemoryMapError::EmptyRegion);
        }

        let entry_end = entry
            .base
            .checked_add(entry.length)
            .ok_or(MemoryMapError::AddressOverflow)?;

        if physical_base >= entry.base && range_end <= entry_end {
            return Ok(());
        }
    }

    Err(MemoryMapError::RangeNotDescribed)
}

fn memory_map_entries() -> Result<(u64, *mut *mut MemoryMapEntry), MemoryMapError> {
    // SAFETY: Limine writes the response pointer before transferring control to the kernel.
    let response_ptr = unsafe { addr_of!(MEMORY_MAP_REQUEST.response).read_volatile() };

    if response_ptr.is_null() {
        return Err(MemoryMapError::MissingResponse);
    }

    // SAFETY: A non-null response pointer is provided by the Limine memory-map protocol.
    let entry_count = unsafe { addr_of!((*response_ptr).entry_count).read_volatile() };
    // SAFETY: The response pointer references the protocol-defined response structure.
    let entries = unsafe { addr_of!((*response_ptr).entries).read_volatile() };

    if entry_count == 0 {
        return Err(MemoryMapError::EmptyMap);
    }

    if entry_count > MAX_MEMORY_MAP_ENTRIES {
        return Err(MemoryMapError::TooManyEntries);
    }

    if entries.is_null() {
        return Err(MemoryMapError::MissingEntries);
    }

    Ok((entry_count, entries))
}

fn read_entry(
    entries: *mut *mut MemoryMapEntry,
    index: usize,
) -> Result<MemoryMapEntry, MemoryMapError> {
    // SAFETY: The validated Limine response declares an entries array of entry_count elements.
    let entry_ptr = unsafe { entries.add(index).read_volatile() };

    if entry_ptr.is_null() {
        return Err(MemoryMapError::NullEntry);
    }

    // SAFETY: Each non-null array element points to a protocol-defined memory-map entry.
    Ok(unsafe { entry_ptr.read_volatile() })
}
