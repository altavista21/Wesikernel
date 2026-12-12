use core::ptr::addr_of;

use crate::hhdm;
use crate::memory;

const LIMINE_RSDP_REQUEST_ID: [u64; 4] = [
    0xc7b1_dd30_df4c_8b88,
    0x0a82_e883_a194_f07b,
    0xc5e7_7b6b_397e_7b43,
    0x2763_7845_accd_cf3c,
];

const RSDP_SIGNATURE: &[u8; 8] = b"RSD PTR ";
const SDT_HEADER_SIZE: u64 = 36;
const MADT_FIXED_SIZE: u64 = 44;
const MAX_ACPI_TABLE_SIZE: u64 = 1024 * 1024;
const MAX_RSDP_SIZE: u64 = 4096;
const MAX_ROOT_TABLE_ENTRIES: u64 = 4096;

#[repr(C)]
struct RsdpRequest {
    id: [u64; 4],
    revision: u64,
    response: *mut RsdpResponse,
}

#[repr(C)]
struct RsdpResponse {
    revision: u64,
    address: *const u8,
}

#[used]
#[unsafe(link_section = ".limine_requests")]
static mut RSDP_REQUEST: RsdpRequest = RsdpRequest {
    id: LIMINE_RSDP_REQUEST_ID,
    revision: 0,
    response: core::ptr::null_mut(),
};

pub const MAX_IO_APICS: usize = 8;
pub const MAX_INTERRUPT_OVERRIDES: usize = 32;
pub const MAX_LOCAL_APIC_CPUS: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IoApicInfo {
    pub id: u8,
    pub physical_address: u64,
    pub global_system_interrupt_base: u32,
}
impl IoApicInfo {
    const EMPTY: Self = Self {
        id: 0,
        physical_address: 0,
        global_system_interrupt_base: 0,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InterruptOverride {
    pub bus: u8,
    pub source_irq: u8,
    pub global_system_interrupt: u32,
    pub flags: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterruptPolarity {
    ActiveHigh,
    ActiveLow,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterruptTrigger {
    Edge,
    Level,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InterruptSignal {
    pub polarity: InterruptPolarity,
    pub trigger: InterruptTrigger,
}

impl InterruptOverride {
    const EMPTY: Self = Self {
        bus: 0,
        source_irq: 0,
        global_system_interrupt: 0,
        flags: 0,
    };

    /// Resolves MADT flags for the ISA-compatible bus (bus 0).
    /// Conforming ISA defaults are active-high and edge-triggered.
    pub fn signal(&self) -> Result<InterruptSignal, AcpiError> {
        if self.bus != 0 || self.source_irq >= 16 || self.flags & !0x000f != 0 {
            return Err(AcpiError::InvalidInterruptOverride);
        }

        let polarity = match self.flags & 0b11 {
            0 | 1 => InterruptPolarity::ActiveHigh,
            3 => InterruptPolarity::ActiveLow,
            _ => return Err(AcpiError::InvalidInterruptOverride),
        };

        let trigger = match (self.flags >> 2) & 0b11 {
            0 | 1 => InterruptTrigger::Edge,
            3 => InterruptTrigger::Level,
            _ => return Err(AcpiError::InvalidInterruptOverride),
        };

        Ok(InterruptSignal { polarity, trigger })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalApicCpuKind {
    XApic,
    X2Apic,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalApicCpuInfo {
    pub apic_id: u32,
    pub processor_uid: u32,
    pub flags: u32,
    pub kind: LocalApicCpuKind,
}

impl LocalApicCpuInfo {
    const EMPTY: Self = Self {
        apic_id: 0,
        processor_uid: 0,
        flags: 0,
        kind: LocalApicCpuKind::XApic,
    };

    pub const fn is_enabled(&self) -> bool {
        self.flags & 1 != 0
    }

    pub const fn is_online_capable(&self) -> bool {
        self.flags & 2 != 0
    }
}

pub const MAX_DMAR_UNITS: usize = 8;
pub const MAX_DMAR_RESERVED_REGIONS: usize = 16;
pub const MAX_DMAR_DEVICE_SCOPES: usize = 64;
pub const MAX_DMAR_PCI_PATH: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DmarPciPath {
    pub device: u8,
    pub function: u8,
}

impl DmarPciPath {
    const EMPTY: Self = Self {
        device: 0,
        function: 0,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DmarDeviceScope {
    pub scope_type: u8,
    pub enumeration_id: u8,
    pub start_bus: u8,
    pub segment: u16,
    pub remapping_unit_index: u8,
    pub rmrr_region_index: Option<u8>,
    pub path: [DmarPciPath; MAX_DMAR_PCI_PATH],
    pub path_count: u8,
}

impl DmarDeviceScope {
    const EMPTY: Self = Self {
        scope_type: 0,
        enumeration_id: 0,
        start_bus: 0,
        segment: 0,
        remapping_unit_index: 0,
        rmrr_region_index: None,
        path: [DmarPciPath::EMPTY; MAX_DMAR_PCI_PATH],
        path_count: 0,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DmarRemappingUnit {
    pub register_base: u64,
    pub segment: u16,
    pub include_all: bool,
    pub device_scope_count: u16,
}

impl DmarRemappingUnit {
    const EMPTY: Self = Self {
        register_base: 0,
        segment: 0,
        include_all: false,
        device_scope_count: 0,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DmarReservedRegion {
    pub base: u64,
    pub limit_inclusive: u64,
    pub segment: u16,
    pub device_scope_count: u16,
}

impl DmarReservedRegion {
    const EMPTY: Self = Self {
        base: 0,
        limit_inclusive: 0,
        segment: 0,
        device_scope_count: 0,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DmarSummary {
    pub host_address_width: u8,
    pub flags: u8,
    pub remapping_units: [DmarRemappingUnit; MAX_DMAR_UNITS],
    pub remapping_unit_count: usize,
    pub device_scopes: [DmarDeviceScope; MAX_DMAR_DEVICE_SCOPES],
    pub device_scope_count: usize,
    pub reserved_regions: [DmarReservedRegion; MAX_DMAR_RESERVED_REGIONS],
    pub reserved_region_count: usize,
}

impl DmarSummary {
    const EMPTY: Self = Self {
        host_address_width: 0,
        flags: 0,
        remapping_units: [DmarRemappingUnit::EMPTY; MAX_DMAR_UNITS],
        remapping_unit_count: 0,
        device_scopes: [DmarDeviceScope::EMPTY; MAX_DMAR_DEVICE_SCOPES],
        device_scope_count: 0,
        reserved_regions: [DmarReservedRegion::EMPTY; MAX_DMAR_RESERVED_REGIONS],
        reserved_region_count: 0,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AcpiSummary {
    pub rsdp_revision: u8,
    pub root_table_signature: [u8; 4],
    pub root_table_count: u32,
    pub dmar: Option<DmarSummary>,
    pub madt_found: bool,
    pub local_apic_address: u64,
    pub io_apics: [IoApicInfo; MAX_IO_APICS],
    pub io_apic_count: usize,
    pub interrupt_overrides: [InterruptOverride; MAX_INTERRUPT_OVERRIDES],
    pub interrupt_override_count: usize,
    pub local_apic_cpus: [LocalApicCpuInfo; MAX_LOCAL_APIC_CPUS],
    pub local_apic_cpu_count: usize,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AcpiError {
    MissingRsdpResponse,
    NullRsdpAddress,
    InvalidRsdpAddress,
    InvalidRsdpSignature,
    InvalidRsdpLength,
    RsdpChecksum,
    MissingRootTable,
    InvalidRootTableAddress,
    InvalidRootTableSignature,
    InvalidRootTableLength,
    RootTableChecksum,
    TooManyRootEntries,
    TooManyIoApics,
    TooManyInterruptOverrides,
    InvalidInterruptOverride,
    TooManyLocalApicCpus,
    InvalidLocalApicCpu,
    DuplicateLocalApicCpu,
    InvalidChildTableAddress,
    InvalidChildTableLength,
    ChildTableChecksum,
    MissingMadt,
    DuplicateMadt,
    DuplicateDmar,
    InvalidDmarLength,
    InvalidDmarFlags,
    InvalidDmarAddressWidth,
    InvalidDmarStructure,
    TooManyDmarUnits,
    TooManyDmarReservedRegions,
    InvalidDmarDeviceScope,
    InvalidMadtLength,
    InvalidMadtEntry,
    AddressOverflow,
    MemoryMap(memory::MemoryMapError),
}

impl From<memory::MemoryMapError> for AcpiError {
    fn from(error: memory::MemoryMapError) -> Self {
        Self::MemoryMap(error)
    }
}

/// Discovers and validates ACPI root tables and the MADT using Limine's RSDP response.
///
/// This routine only discovers topology. It does not map hardware, program an APIC,
/// or enable CPU interrupts.
pub fn initialize() -> Result<AcpiSummary, AcpiError> {
    // SAFETY: Limine fills the request response pointer before entering the kernel.
    let response = unsafe { addr_of!(RSDP_REQUEST.response).read_volatile() };
    if response.is_null() {
        return Err(AcpiError::MissingRsdpResponse);
    }

    // SAFETY: A non-null response pointer references the Limine RSDP response structure.
    let rsdp_address = unsafe { addr_of!((*response).address).read_volatile() };
    if rsdp_address.is_null() {
        return Err(AcpiError::NullRsdpAddress);
    }

    let rsdp_virtual = rsdp_address as u64;
    let hhdm_offset = hhdm::offset().ok_or(AcpiError::InvalidRsdpAddress)?;
    let rsdp_physical = rsdp_virtual
        .checked_sub(hhdm_offset)
        .ok_or(AcpiError::InvalidRsdpAddress)?;

    memory::validate_hhdm_range(rsdp_physical, 20)?;
    let rsdp = rsdp_address;

    if !bytes_equal(rsdp, 0, RSDP_SIGNATURE) {
        return Err(AcpiError::InvalidRsdpSignature);
    }

    if checksum(rsdp, 20)? != 0 {
        return Err(AcpiError::RsdpChecksum);
    }

    // SAFETY: The RSDP's revision byte is inside the validated 20-byte legacy structure.
    let revision = unsafe { rsdp.add(15).read_volatile() };

    let (root_physical, root_signature, entry_size) = if revision >= 2 {
        memory::validate_hhdm_range(rsdp_physical, 36)?;
        // SAFETY: The RSDP extended length field is within the validated 36-byte prefix.
        let length = unsafe { read_u32(rsdp, 20)? as u64 };
        if !(36..=MAX_RSDP_SIZE).contains(&length) {
            return Err(AcpiError::InvalidRsdpLength);
        }
        memory::validate_hhdm_range(rsdp_physical, length)?;
        if checksum(rsdp, length)? != 0 {
            return Err(AcpiError::RsdpChecksum);
        }

        // SAFETY: XSDT address is part of the validated extended RSDP structure.
        let xsdt = unsafe { read_u64(rsdp, 24)? };
        if xsdt != 0 {
            (xsdt, *b"XSDT", 8_u64)
        } else {
            // SAFETY: RSDT address is part of the validated legacy RSDP structure.
            let rsdt = unsafe { read_u32(rsdp, 16)? as u64 };
            (rsdt, *b"RSDT", 4_u64)
        }
    } else {
        // SAFETY: RSDT address is part of the validated legacy RSDP structure.
        let rsdt = unsafe { read_u32(rsdp, 16)? as u64 };
        (rsdt, *b"RSDT", 4_u64)
    };

    if root_physical == 0 {
        return Err(AcpiError::MissingRootTable);
    }

    let root_virtual = hhdm::physical_range_to_virtual(root_physical, SDT_HEADER_SIZE)
        .map_err(|_| AcpiError::InvalidRootTableAddress)? as *const u8;
    let root_length = unsafe { read_u32(root_virtual, 4)? as u64 };
    if !(SDT_HEADER_SIZE..=MAX_ACPI_TABLE_SIZE).contains(&root_length)
        || (root_length - SDT_HEADER_SIZE) % entry_size != 0
    {
        return Err(AcpiError::InvalidRootTableLength);
    }
    let root_virtual = hhdm::physical_range_to_virtual(root_physical, root_length)
        .map_err(|_| AcpiError::InvalidRootTableAddress)? as *const u8;

    let expected_root = if root_signature == *b"XSDT" {
        *b"XSDT"
    } else {
        *b"RSDT"
    };
    if !bytes_equal(root_virtual, 0, &expected_root) {
        return Err(AcpiError::InvalidRootTableSignature);
    }
    if checksum(root_virtual, root_length)? != 0 {
        return Err(AcpiError::RootTableChecksum);
    }

    let root_count = (root_length - SDT_HEADER_SIZE) / entry_size;
    if root_count > MAX_ROOT_TABLE_ENTRIES {
        return Err(AcpiError::TooManyRootEntries);
    }

    let mut summary = AcpiSummary {
        rsdp_revision: revision,
        root_table_signature: root_signature,
        root_table_count: root_count as u32,
        dmar: None,
        madt_found: false,
        local_apic_address: 0,
        io_apics: [IoApicInfo::EMPTY; MAX_IO_APICS],
        io_apic_count: 0,
        interrupt_overrides: [InterruptOverride::EMPTY; MAX_INTERRUPT_OVERRIDES],
        interrupt_override_count: 0,
        local_apic_cpus: [LocalApicCpuInfo::EMPTY; MAX_LOCAL_APIC_CPUS],
        local_apic_cpu_count: 0,
    };

    for index in 0..root_count {
        let offset = SDT_HEADER_SIZE + index * entry_size;
        // SAFETY: Entry offsets are bounded by the validated root table length.
        let child_physical = unsafe {
            if entry_size == 8 {
                read_u64(root_virtual, offset)?
            } else {
                read_u32(root_virtual, offset)? as u64
            }
        };
        if child_physical == 0 {
            return Err(AcpiError::InvalidChildTableAddress);
        }

        let child_header = hhdm::physical_range_to_virtual(child_physical, SDT_HEADER_SIZE)
            .map_err(|_| AcpiError::InvalidChildTableAddress)?
            as *const u8;
        // SAFETY: SDT length is located in the validated 36-byte common header.
        let child_length = unsafe { read_u32(child_header, 4)? as u64 };
        if !(SDT_HEADER_SIZE..=MAX_ACPI_TABLE_SIZE).contains(&child_length) {
            return Err(AcpiError::InvalidChildTableLength);
        }

        let child = hhdm::physical_range_to_virtual(child_physical, child_length)
            .map_err(|_| AcpiError::InvalidChildTableAddress)? as *const u8;
        if checksum(child, child_length)? != 0 {
            return Err(AcpiError::ChildTableChecksum);
        }

        if bytes_equal(child, 0, b"APIC") {
            if summary.madt_found {
                return Err(AcpiError::DuplicateMadt);
            }
            parse_madt(child, child_length, &mut summary)?;
            summary.madt_found = true;
        } else if bytes_equal(child, 0, b"DMAR") {
            if summary.dmar.is_some() {
                return Err(AcpiError::DuplicateDmar);
            }
            summary.dmar = Some(parse_dmar(child, child_length)?);
        }
    }

    if !summary.madt_found {
        return Err(AcpiError::MissingMadt);
    }

    Ok(summary)
}

/// Exercises the bounded DMAR parser with synthetic DRHD/RMRR records and
/// verifies malformed structure lengths, PCI paths, and reserved ranges fail closed.
pub fn dmar_parser_self_check() -> bool {
    let mut table = [0_u8; 104];
    table[36] = 47;
    table[48..50].copy_from_slice(&0_u16.to_le_bytes());
    table[50..52].copy_from_slice(&24_u16.to_le_bytes());
    table[52] = 1;
    table[56..64].copy_from_slice(&0xfee0_0000_u64.to_le_bytes());

    table[64] = 1;
    table[65] = 8;
    table[70] = 0;
    table[71] = 0;

    table[72..74].copy_from_slice(&1_u16.to_le_bytes());
    table[74..76].copy_from_slice(&32_u16.to_le_bytes());
    table[80..88].copy_from_slice(&0x0010_0000_u64.to_le_bytes());
    table[88..96].copy_from_slice(&0x0010_0fff_u64.to_le_bytes());
    table[96] = 1;
    table[97] = 8;
    table[102] = 0;
    table[103] = 0;

    let parsed = match parse_dmar(table.as_ptr(), table.len() as u64) {
        Ok(summary) => summary,
        Err(_) => return false,
    };
    if parsed.host_address_width != 48
        || parsed.remapping_unit_count != 1
        || parsed.reserved_region_count != 1
        || parsed.remapping_units[0].register_base != 0xfee0_0000
        || parsed.remapping_units[0].device_scope_count != 1
        || parsed.device_scope_count != 2
        || parsed.reserved_regions[0].device_scope_count != 1
        || parsed.device_scopes[0].scope_type != 1
        || parsed.device_scopes[0].segment != 0
        || parsed.device_scopes[0].start_bus != 0
        || parsed.device_scopes[0].path_count != 1
        || parsed.device_scopes[0].path[0].device != 0
        || parsed.device_scopes[0].path[0].function != 0
        || parsed.device_scopes[0].rmrr_region_index.is_some()
        || parsed.device_scopes[1].rmrr_region_index != Some(0)
        || parsed.device_scopes[1].remapping_unit_index != u8::MAX
        || parsed.device_scopes[1].path_count != 1
        || parsed.reserved_regions[0].base != 0x0010_0000
    {
        return false;
    }

    let mut malformed = table;
    malformed[50..52].copy_from_slice(&3_u16.to_le_bytes());
    if parse_dmar(malformed.as_ptr(), malformed.len() as u64).is_ok() {
        return false;
    }

    malformed = table;
    malformed[70] = 32;
    if parse_dmar(malformed.as_ptr(), malformed.len() as u64)
        != Err(AcpiError::InvalidDmarDeviceScope)
    {
        return false;
    }

    malformed = table;
    malformed[88..96].copy_from_slice(&0x000f_ffff_u64.to_le_bytes());
    parse_dmar(malformed.as_ptr(), malformed.len() as u64).is_err()
}

fn parse_dmar(table: *const u8, table_length: u64) -> Result<DmarSummary, AcpiError> {
    const DMAR_FIXED_SIZE: u64 = 48;
    const PAGE_MASK: u64 = 0xfff;

    if table_length < DMAR_FIXED_SIZE {
        return Err(AcpiError::InvalidDmarLength);
    }

    // SAFETY: The fixed DMAR header is contained in the validated ACPI table.
    let host_address_width = unsafe { table.add(36).read_volatile() }.saturating_add(1);
    let flags = unsafe { table.add(37).read_volatile() };
    if !(32..=64).contains(&host_address_width) {
        return Err(AcpiError::InvalidDmarAddressWidth);
    }
    if flags & !0x07 != 0 {
        return Err(AcpiError::InvalidDmarFlags);
    }
    for offset in 38..DMAR_FIXED_SIZE {
        // SAFETY: Reserved bytes are within the fixed DMAR header.
        if unsafe { table.add(offset as usize).read_volatile() } != 0 {
            return Err(AcpiError::InvalidDmarStructure);
        }
    }

    let mut summary = DmarSummary {
        host_address_width,
        flags,
        ..DmarSummary::EMPTY
    };
    let mut offset = DMAR_FIXED_SIZE;

    while offset < table_length {
        if table_length - offset < 4 {
            return Err(AcpiError::InvalidDmarStructure);
        }

        // SAFETY: The structure header is within the remaining DMAR table.
        let structure_type = unsafe { read_u16(table, offset)? };
        let structure_length = u64::from(unsafe { read_u16(table, offset + 2)? });
        if structure_length < 4 || structure_length > table_length - offset {
            return Err(AcpiError::InvalidDmarStructure);
        }

        match structure_type {
            0 => {
                if structure_length < 16 {
                    return Err(AcpiError::InvalidDmarStructure);
                }
                if summary.remapping_unit_count == MAX_DMAR_UNITS {
                    return Err(AcpiError::TooManyDmarUnits);
                }
                // SAFETY: A DRHD structure of at least 16 bytes contains these fields.
                let unit_flags = unsafe { table.add(offset as usize + 4).read_volatile() };
                let reserved = unsafe { table.add(offset as usize + 5).read_volatile() };
                let segment = unsafe { read_u16(table, offset + 6)? };
                let register_base = unsafe { read_u64(table, offset + 8)? };
                if unit_flags & !1 != 0
                    || reserved != 0
                    || register_base == 0
                    || register_base & PAGE_MASK != 0
                    || !physical_address_fits(register_base, host_address_width)
                {
                    return Err(AcpiError::InvalidDmarStructure);
                }
                let unit_index = summary.remapping_unit_count;
                let scope_count = parse_dmar_device_scopes(
                    table,
                    offset + 16,
                    offset + structure_length,
                    segment,
                    Some((unit_index, false, &mut summary)),
                )?;
                summary.remapping_units[unit_index] = DmarRemappingUnit {
                    register_base,
                    segment,
                    include_all: unit_flags & 1 != 0,
                    device_scope_count: scope_count,
                };
                summary.remapping_unit_count += 1;
            }
            1 => {
                if structure_length < 24 {
                    return Err(AcpiError::InvalidDmarStructure);
                }
                if summary.reserved_region_count == MAX_DMAR_RESERVED_REGIONS {
                    return Err(AcpiError::TooManyDmarReservedRegions);
                }
                // SAFETY: An RMRR structure of at least 24 bytes contains these fields.
                let reserved = unsafe { read_u16(table, offset + 4)? };
                let segment = unsafe { read_u16(table, offset + 6)? };
                let base = unsafe { read_u64(table, offset + 8)? };
                let limit_inclusive = unsafe { read_u64(table, offset + 16)? };
                if reserved != 0
                    || base > limit_inclusive
                    || base & PAGE_MASK != 0
                    || limit_inclusive & PAGE_MASK != PAGE_MASK
                    || !physical_address_fits(base, host_address_width)
                    || !physical_address_fits(limit_inclusive, host_address_width)
                {
                    return Err(AcpiError::InvalidDmarStructure);
                }
                let region_index = summary.reserved_region_count;
                let scope_count = parse_dmar_device_scopes(
                    table,
                    offset + 24,
                    offset + structure_length,
                    segment,
                    Some((region_index, true, &mut summary)),
                )?;
                summary.reserved_regions[summary.reserved_region_count] = DmarReservedRegion {
                    base,
                    limit_inclusive,
                    segment,
                    device_scope_count: scope_count,
                };
                summary.reserved_region_count += 1;
            }
            _ => {}
        }

        offset += structure_length;
    }

    if summary.remapping_unit_count == 0 {
        return Err(AcpiError::InvalidDmarStructure);
    }
    Ok(summary)
}

fn parse_dmar_device_scopes(
    table: *const u8,
    mut offset: u64,
    end: u64,
    segment: u16,
    mut capture: Option<(usize, bool, &mut DmarSummary)>,
) -> Result<u16, AcpiError> {
    let mut count = 0_u16;
    while offset < end {
        if end - offset < 6 {
            return Err(AcpiError::InvalidDmarDeviceScope);
        }

        // SAFETY: The scope header is within the validated remapping structure.
        let scope_type = unsafe { table.add(offset as usize).read_volatile() };
        let scope_length = u64::from(unsafe { table.add(offset as usize + 1).read_volatile() });
        if !(6..=end - offset).contains(&scope_length) || !(1..=5).contains(&scope_type) {
            return Err(AcpiError::InvalidDmarDeviceScope);
        }
        // SAFETY: The two reserved scope-header bytes are inside the validated header.
        if unsafe { read_u16(table, offset + 2)? } != 0 {
            return Err(AcpiError::InvalidDmarDeviceScope);
        }

        // SAFETY: Enumeration ID and start bus are part of the six-byte scope header.
        let enumeration_id = unsafe { table.add(offset as usize + 4).read_volatile() };
        let start_bus = unsafe { table.add(offset as usize + 5).read_volatile() };
        let mut path = [DmarPciPath::EMPTY; MAX_DMAR_PCI_PATH];
        let mut path_count = 0_usize;

        if scope_type != 5 {
            let path_length = scope_length - 6;
            if path_length < 2 || path_length & 1 != 0 || path_length / 2 > MAX_DMAR_PCI_PATH as u64
            {
                return Err(AcpiError::InvalidDmarDeviceScope);
            }
            let mut path_offset = offset + 6;
            while path_offset < offset + scope_length {
                // SAFETY: Each PCI path element consists of two bytes inside this scope.
                let device = unsafe { table.add(path_offset as usize).read_volatile() };
                let function = unsafe { table.add(path_offset as usize + 1).read_volatile() };
                if device >= 32 || function >= 8 {
                    return Err(AcpiError::InvalidDmarDeviceScope);
                }
                path[path_count] = DmarPciPath { device, function };
                path_count += 1;
                path_offset += 2;
            }
        }

        if let Some((owner_index, is_rmrr, summary)) = capture.as_mut() {
            if summary.device_scope_count == MAX_DMAR_DEVICE_SCOPES {
                return Err(AcpiError::InvalidDmarDeviceScope);
            }
            let (remapping_unit_index, rmrr_region_index) = if *is_rmrr {
                (
                    u8::MAX,
                    Some(
                        u8::try_from(*owner_index)
                            .map_err(|_| AcpiError::InvalidDmarDeviceScope)?,
                    ),
                )
            } else {
                (
                    u8::try_from(*owner_index)
                        .map_err(|_| AcpiError::InvalidDmarDeviceScope)?,
                    None,
                )
            };
            summary.device_scopes[summary.device_scope_count] = DmarDeviceScope {
                scope_type,
                enumeration_id,
                start_bus,
                segment,
                remapping_unit_index,
                rmrr_region_index,
                path,
                path_count: u8::try_from(path_count)
                    .map_err(|_| AcpiError::InvalidDmarDeviceScope)?,
            };
            summary.device_scope_count += 1;
        }

        count = count
            .checked_add(1)
            .ok_or(AcpiError::InvalidDmarDeviceScope)?;
        offset += scope_length;
    }
    Ok(count)
}

fn physical_address_fits(address: u64, width: u8) -> bool {
    width == 64 || address >> width == 0
}

fn parse_madt(
    table: *const u8,
    table_length: u64,
    summary: &mut AcpiSummary,
) -> Result<(), AcpiError> {
    if table_length < MADT_FIXED_SIZE {
        return Err(AcpiError::InvalidMadtLength);
    }

    // SAFETY: The fixed MADT fields are within the validated table length.
    summary.local_apic_address = unsafe { read_u32(table, 36)? as u64 };

    let mut offset = MADT_FIXED_SIZE;
    while offset < table_length {
        if table_length - offset < 2 {
            return Err(AcpiError::InvalidMadtEntry);
        }

        // SAFETY: At least two bytes remain for the MADT entry header.
        let entry_type = unsafe { table.add(offset as usize).read_volatile() };
        // SAFETY: The entry length byte is within the remaining table range.
        let entry_length = unsafe { table.add(offset as usize + 1).read_volatile() } as u64;

        if entry_length < 2 || entry_length > table_length - offset {
            return Err(AcpiError::InvalidMadtEntry);
        }

        match entry_type {
            1 => {
                if entry_length < 12 {
                    return Err(AcpiError::InvalidMadtEntry);
                }
                if summary.io_apic_count == MAX_IO_APICS {
                    return Err(AcpiError::TooManyIoApics);
                }
                // SAFETY: The entry length check guarantees all IO APIC fields are present.
                let info = unsafe {
                    IoApicInfo {
                        id: table.add(offset as usize + 2).read_volatile(),
                        physical_address: read_u32(table, offset + 4)? as u64,
                        global_system_interrupt_base: read_u32(table, offset + 8)?,
                    }
                };
                if info.physical_address == 0 || info.physical_address & 0xfff != 0 {
                    return Err(AcpiError::InvalidMadtEntry);
                }
                summary.io_apics[summary.io_apic_count] = info;
                summary.io_apic_count += 1;
            }
            2 => {
                if entry_length < 10 {
                    return Err(AcpiError::InvalidMadtEntry);
                }
                if summary.interrupt_override_count == MAX_INTERRUPT_OVERRIDES {
                    return Err(AcpiError::TooManyInterruptOverrides);
                }
                // SAFETY: The entry length check guarantees all override fields are present.
                let info = unsafe {
                    InterruptOverride {
                        bus: table.add(offset as usize + 2).read_volatile(),
                        source_irq: table.add(offset as usize + 3).read_volatile(),
                        global_system_interrupt: read_u32(table, offset + 4)?,
                        flags: read_u16(table, offset + 8)?,
                    }
                };
                info.signal()?;
                if summary.interrupt_overrides[..summary.interrupt_override_count]
                    .iter()
                    .any(|existing| {
                        existing.bus == info.bus && existing.source_irq == info.source_irq
                    })
                {
                    return Err(AcpiError::InvalidInterruptOverride);
                }
                summary.interrupt_overrides[summary.interrupt_override_count] = info;
                summary.interrupt_override_count += 1;
            }
            5 => {
                if entry_length < 12 {
                    return Err(AcpiError::InvalidMadtEntry);
                }
                // SAFETY: The 64-bit LAPIC address override occupies bytes 4..12 of this entry.
                let override_address = unsafe { read_u64(table, offset + 4)? };
                summary.local_apic_address = override_address;
            }
            0 => {
                if entry_length < 8 {
                    return Err(AcpiError::InvalidMadtEntry);
                }
                // SAFETY: The entry length check guarantees all Local APIC fields are present.
                let info = unsafe {
                    LocalApicCpuInfo {
                        processor_uid: u32::from(table.add(offset as usize + 2).read_volatile()),
                        apic_id: u32::from(table.add(offset as usize + 3).read_volatile()),
                        flags: read_u32(table, offset + 4)?,
                        kind: LocalApicCpuKind::XApic,
                    }
                };
                push_local_apic_cpu(summary, info)?;
            }
            9 => {
                if entry_length < 16 {
                    return Err(AcpiError::InvalidMadtEntry);
                }
                // The two reserved bytes in the x2APIC structure must be zero.
                if unsafe { read_u16(table, offset + 2)? } != 0 {
                    return Err(AcpiError::InvalidMadtEntry);
                }
                // SAFETY: The entry length check guarantees all x2APIC fields are present.
                let info = unsafe {
                    LocalApicCpuInfo {
                        apic_id: read_u32(table, offset + 4)?,
                        flags: read_u32(table, offset + 8)?,
                        processor_uid: read_u32(table, offset + 12)?,
                        kind: LocalApicCpuKind::X2Apic,
                    }
                };
                push_local_apic_cpu(summary, info)?;
            }
            _ => {}
        }

        offset += entry_length;
    }

    Ok(())
}

fn push_local_apic_cpu(summary: &mut AcpiSummary, info: LocalApicCpuInfo) -> Result<(), AcpiError> {
    // MADT processor flags define only Enabled (bit 0) and Online Capable (bit 1).
    if info.flags & !0b11 != 0 {
        return Err(AcpiError::InvalidLocalApicCpu);
    }
    if summary.local_apic_cpu_count == MAX_LOCAL_APIC_CPUS {
        return Err(AcpiError::TooManyLocalApicCpus);
    }

    let existing = &summary.local_apic_cpus[..summary.local_apic_cpu_count];
    if existing
        .iter()
        .any(|cpu| cpu.apic_id == info.apic_id || cpu.processor_uid == info.processor_uid)
    {
        return Err(AcpiError::DuplicateLocalApicCpu);
    }

    summary.local_apic_cpus[summary.local_apic_cpu_count] = info;
    summary.local_apic_cpu_count += 1;
    Ok(())
}

impl AcpiSummary {
    pub fn enabled_cpu_count(&self) -> usize {
        self.local_apic_cpus[..self.local_apic_cpu_count]
            .iter()
            .filter(|cpu| cpu.is_enabled())
            .count()
    }

    pub fn online_capable_cpu_count(&self) -> usize {
        self.local_apic_cpus[..self.local_apic_cpu_count]
            .iter()
            .filter(|cpu| cpu.is_online_capable())
            .count()
    }

    pub fn cpu_by_apic_id(&self, apic_id: u32) -> Option<&LocalApicCpuInfo> {
        self.local_apic_cpus[..self.local_apic_cpu_count]
            .iter()
            .find(|cpu| cpu.apic_id == apic_id)
    }
}

fn bytes_equal(base: *const u8, offset: u64, expected: &[u8]) -> bool {
    for (index, expected_byte) in expected.iter().enumerate() {
        // SAFETY: Callers ensure the compared byte range is within a validated ACPI structure.
        let actual = unsafe { base.add(offset as usize + index).read_volatile() };
        if actual != *expected_byte {
            return false;
        }
    }
    true
}

fn checksum(base: *const u8, length: u64) -> Result<u8, AcpiError> {
    let mut sum = 0_u8;
    for index in 0..length {
        // SAFETY: Callers validate the full structure range before computing its checksum.
        sum = sum.wrapping_add(unsafe { base.add(index as usize).read_volatile() });
    }
    Ok(sum)
}

unsafe fn read_u16(base: *const u8, offset: u64) -> Result<u16, AcpiError> {
    let pointer = base.wrapping_add(offset as usize).cast::<u16>();
    // SAFETY: The caller guarantees two bytes are within the validated ACPI structure.
    Ok(unsafe { pointer.read_unaligned() })
}

unsafe fn read_u32(base: *const u8, offset: u64) -> Result<u32, AcpiError> {
    let pointer = base.wrapping_add(offset as usize).cast::<u32>();
    // SAFETY: The caller guarantees four bytes are within the validated ACPI structure.
    Ok(unsafe { pointer.read_unaligned() })
}

unsafe fn read_u64(base: *const u8, offset: u64) -> Result<u64, AcpiError> {
    let pointer = base.wrapping_add(offset as usize).cast::<u64>();
    // SAFETY: The caller guarantees eight bytes are within the validated ACPI structure.
    Ok(unsafe { pointer.read_unaligned() })
}
