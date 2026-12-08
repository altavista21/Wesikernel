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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AcpiSummary {
    pub rsdp_revision: u8,
    pub root_table_signature: [u8; 4],
    pub root_table_count: u32,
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
