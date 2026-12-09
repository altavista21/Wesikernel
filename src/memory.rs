use core::ptr::addr_of;
use core::sync::atomic::{AtomicU64, Ordering};

const LIMINE_MEMORY_MAP_REQUEST_ID: [u64; 4] = [
    0xc7b1_dd30_df4c_8b88,
    0x0a82_e883_a194_f07b,
    0x67cf_3d9d_378a_806f,
    0xe304_acdf_c50c_3c62,
];

const LIMINE_MEMMAP_USABLE: u64 = 0;
const LIMINE_MEMMAP_RESERVED: u64 = 1;
const LIMINE_MEMMAP_ACPI_RECLAIMABLE: u64 = 2;
const LIMINE_MEMMAP_ACPI_NVS: u64 = 3;
const LIMINE_MEMMAP_BOOTLOADER_RECLAIMABLE: u64 = 5;
const LIMINE_MEMMAP_EXECUTABLE_AND_MODULES: u64 = 6;
const LIMINE_MEMMAP_FRAMEBUFFER: u64 = 7;
const LIMINE_MEMMAP_RESERVED_MAPPED: u64 = 8;
const MAX_MEMORY_MAP_ENTRIES: u64 = 16_384;
const EMPTY_MEMORY_MAP_ENTRY: MemoryMapEntry = MemoryMapEntry {
    base: 0,
    length: 0,
    entry_type: 0,
};

static MEMORY_MAP_SNAPSHOT_COUNT: AtomicU64 = AtomicU64::new(0);
static mut MEMORY_MAP_SNAPSHOT: [MemoryMapEntry; MAX_MEMORY_MAP_ENTRIES as usize] =
    [EMPTY_MEMORY_MAP_ENTRY; MAX_MEMORY_MAP_ENTRIES as usize];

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
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MemoryMapEntry {
    pub base: u64,
    pub length: u64,
    pub entry_type: u64,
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
    RangeNotMapped,
}

/// Copies and validates Limine's memory map before supervisor protections are enabled.
pub fn initialize() -> Result<MemoryMapSummary, MemoryMapError> {
    let (count, entries) = raw_memory_map_entries()?;
    let mut usable_region_count = 0_u64;
    let mut total_usable_bytes = 0_u64;

    for index in 0..count {
        // SAFETY: Limine provides an array containing count entry pointers during boot.
        let entry_ptr = unsafe { entries.add(index as usize).read_volatile() };
        if entry_ptr.is_null() {
            return Err(MemoryMapError::NullEntry);
        }
        // SAFETY: Each non-null pointer references one Limine memory-map entry.
        let region = unsafe { entry_ptr.read_volatile() };

        if region.length == 0 {
            return Err(MemoryMapError::EmptyRegion);
        }
        region
            .base
            .checked_add(region.length)
            .ok_or(MemoryMapError::AddressOverflow)?;

        // SAFETY: This static snapshot is exclusively populated during single-core boot.
        unsafe {
            addr_of_mut!(MEMORY_MAP_SNAPSHOT)
                .cast::<MemoryMapEntry>()
                .add(index as usize)
                .write(region);
        }

        if region.entry_type == LIMINE_MEMMAP_USABLE {
            usable_region_count += 1;
            total_usable_bytes = total_usable_bytes
                .checked_add(region.length)
                .ok_or(MemoryMapError::UsableMemoryOverflow)?;
        }
    }

    if usable_region_count == 0 || total_usable_bytes == 0 {
        return Err(MemoryMapError::NoUsableMemory);
    }

    MEMORY_MAP_SNAPSHOT_COUNT.store(count, Ordering::Release);

    Ok(MemoryMapSummary {
        entry_count: count,
        usable_region_count,
        total_usable_bytes,
    })
}

/// Returns the validated number of entries in the kernel-owned memory-map snapshot.
pub fn entry_count() -> Result<u64, MemoryMapError> {
    let count = MEMORY_MAP_SNAPSHOT_COUNT.load(Ordering::Acquire);
    if count == 0 {
        return Err(MemoryMapError::MissingResponse);
    }
    Ok(count)
}

/// Returns one copied entry from the kernel-owned memory-map snapshot.
pub fn entry(index: u64) -> Result<MemoryMapEntry, MemoryMapError> {
    let count = entry_count()?;
    if index >= count {
        return Err(MemoryMapError::EmptyMap);
    }

    // SAFETY: initialize() publishes only fully populated entries before the count.
    Ok(unsafe {
        addr_of!(MEMORY_MAP_SNAPSHOT)
            .cast::<MemoryMapEntry>()
            .add(index as usize)
            .read_volatile()
    })
}

/// Validates that a non-empty physical range is fully described by one memory-map entry.
pub fn validate_physical_range(physical_base: u64, length: u64) -> Result<(), MemoryMapError> {
    let region = containing_region(physical_base, length)?;

    if region.length == 0 {
        return Err(MemoryMapError::EmptyRegion);
    }

    Ok(())
}

/// Validates that a physical range is suitable for device MMIO mapping.
///
/// A fully described range must be reserved or reserved-mapped memory. A range
/// not described by the firmware map is accepted as an external MMIO aperture,
/// but any partial overlap or overlap with RAM/ACPI/bad memory is rejected.
pub fn validate_mmio_range(physical_base: u64, length: u64) -> Result<(), MemoryMapError> {
    if length == 0 {
        return Err(MemoryMapError::EmptyRange);
    }

    let range_end = physical_base
        .checked_add(length)
        .ok_or(MemoryMapError::RangeOverflow)?;
    let (count, entries) = memory_map_entries()?;
    for index in 0..count {
        // SAFETY: The Limine response declares an array of count entry pointers.
        let region_ptr = unsafe { entries.add(index as usize).read_volatile() };
        if region_ptr.is_null() {
            return Err(MemoryMapError::NullEntry);
        }
        // SAFETY: Each non-null pointer references a Limine memory-map entry.
        let region = unsafe { region_ptr.read_volatile() };
        if region.length == 0 {
            return Err(MemoryMapError::EmptyRegion);
        }
        let region_end = region
            .base
            .checked_add(region.length)
            .ok_or(MemoryMapError::AddressOverflow)?;

        let overlaps = physical_base < region_end && range_end > region.base;
        if !overlaps {
            continue;
        }

        if physical_base >= region.base && range_end <= region_end {
            if region.entry_type == LIMINE_MEMMAP_RESERVED
                || region.entry_type == LIMINE_MEMMAP_RESERVED_MAPPED
            {
                continue;
            }
            return Err(MemoryMapError::RangeNotMapped);
        }

        return Err(MemoryMapError::RangeNotDescribed);
    }

    Ok(())
}

/// Validates that a physical range is in a region Limine maps into the HHDM.
///
/// Limine base revision 6 maps usable, ACPI reclaimable, ACPI NVS,
/// bootloader reclaimable, executable/modules, framebuffer, and reserved-mapped
/// regions. Reserved and bad-memory regions are deliberately rejected.
pub fn validate_hhdm_range(physical_base: u64, length: u64) -> Result<(), MemoryMapError> {
    let region = containing_region(physical_base, length)?;

    match region.entry_type {
        LIMINE_MEMMAP_USABLE
        | LIMINE_MEMMAP_ACPI_RECLAIMABLE
        | LIMINE_MEMMAP_ACPI_NVS
        | LIMINE_MEMMAP_BOOTLOADER_RECLAIMABLE
        | LIMINE_MEMMAP_EXECUTABLE_AND_MODULES
        | LIMINE_MEMMAP_FRAMEBUFFER
        | LIMINE_MEMMAP_RESERVED_MAPPED => Ok(()),
        _ => Err(MemoryMapError::RangeNotMapped),
    }
}

fn containing_region(physical_base: u64, length: u64) -> Result<MemoryMapEntry, MemoryMapError> {
    if length == 0 {
        return Err(MemoryMapError::EmptyRange);
    }

    let range_end = physical_base
        .checked_add(length)
        .ok_or(MemoryMapError::RangeOverflow)?;

    let count = entry_count()?;

    for index in 0..count {
        let region = entry(index)?;

        if region.length == 0 {
            return Err(MemoryMapError::EmptyRegion);
        }

        let region_end = region
            .base
            .checked_add(region.length)
            .ok_or(MemoryMapError::AddressOverflow)?;

        if physical_base >= region.base && range_end <= region_end {
            return Ok(region);
        }
    }

    Err(MemoryMapError::RangeNotDescribed)
}

fn raw_memory_map_entries() -> Result<(u64, *mut *mut MemoryMapEntry), MemoryMapError> {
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
