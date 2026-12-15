use core::fmt::Write;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::acpi::DmarSummary;
use crate::memory::{self, MemoryMapError};
use crate::pat::PatInfo;
use crate::vmm::{self, PageFlags, VmmError};

const PAGE_SIZE: u64 = 4096;
const PAGE_MASK: u64 = PAGE_SIZE - 1;
const VTD_MMIO_VIRTUAL_BASE: u64 = 0xffff_fe00_0010_0000;
const VTD_REGISTER_WINDOW_SIZE: u64 = PAGE_SIZE;
const REGISTER_VERSION: u64 = 0x00;
const REGISTER_CAPABILITY: u64 = 0x08;
const REGISTER_EXTENDED_CAPABILITY: u64 = 0x10;
const REGISTER_GLOBAL_COMMAND: u64 = 0x18;
const REGISTER_GLOBAL_STATUS: u64 = 0x1c;
const REGISTER_ROOT_TABLE_ADDRESS: u64 = 0x20;
const REGISTER_FAULT_STATUS: u64 = 0x34;
const REGISTER_QI_HEAD: u64 = 0x80;
const REGISTER_QI_TAIL: u64 = 0x88;
const REGISTER_QI_ADDRESS: u64 = 0x90;
const QI_POINTER_MASK: u64 = 0x0007_fff0;
const QI_ADDRESS_MASK: u64 = 0x000f_ffff_ffff_f000;
const QI_ADDRESS_RESERVED_MASK: u64 = !(QI_ADDRESS_MASK | (1 << 11) | 0x7);

static VTD_INITIALIZED: AtomicBool = AtomicBool::new(false);
static VTD_DMA_MAPPING_LOCK: AtomicBool = AtomicBool::new(false);
static VTD_QI_LOCK: AtomicBool = AtomicBool::new(false);
static VTD_QI_SEQUENCE: AtomicU64 = AtomicU64::new(1);
static CPU_CACHE_LINE_SIZE: AtomicU64 = AtomicU64::new(0);
static VTD_UNIT_VIRTUAL_BASES: [AtomicU64; crate::acpi::MAX_DMAR_UNITS] =
    [const { AtomicU64::new(0) }; crate::acpi::MAX_DMAR_UNITS];
static VTD_DOMAIN_CAPACITIES: [AtomicU64; crate::acpi::MAX_DMAR_UNITS] =
    [const { AtomicU64::new(0) }; crate::acpi::MAX_DMAR_UNITS];
static VTD_HOST_ADDRESS_WIDTHS: [AtomicU64; crate::acpi::MAX_DMAR_UNITS] =
    [const { AtomicU64::new(0) }; crate::acpi::MAX_DMAR_UNITS];
static VTD_SECOND_LEVEL_ADDRESS_WIDTHS: [AtomicU64; crate::acpi::MAX_DMAR_UNITS] =
    [const { AtomicU64::new(0) }; crate::acpi::MAX_DMAR_UNITS];
static VTD_QI_COMPLETION_PAGES: [AtomicU64; crate::acpi::MAX_DMAR_UNITS] =
    [const { AtomicU64::new(0) }; crate::acpi::MAX_DMAR_UNITS];
static VTD_QI_ACTIVE: [AtomicBool; crate::acpi::MAX_DMAR_UNITS] =
    [const { AtomicBool::new(false) }; crate::acpi::MAX_DMAR_UNITS];
static VTD_UNIT_COHERENT: [AtomicBool; crate::acpi::MAX_DMAR_UNITS] =
    [const { AtomicBool::new(false) }; crate::acpi::MAX_DMAR_UNITS];
static VTD_TRANSLATION_ACTIVE: [AtomicBool; crate::acpi::MAX_DMAR_UNITS] =
    [const { AtomicBool::new(false) }; crate::acpi::MAX_DMAR_UNITS];
static VTD_REQUESTER_INVENTORY_COMPLETE: AtomicBool = AtomicBool::new(false);
static VTD_REQUESTER_INVENTORY_COUNT: AtomicU64 = AtomicU64::new(0);
static VTD_REQUESTER_INVENTORY_UNRESOLVED: AtomicU64 = AtomicU64::new(0);
static VTD_ROOT_TABLES: [AtomicU64; crate::acpi::MAX_DMAR_UNITS] =
    [const { AtomicU64::new(0) }; crate::acpi::MAX_DMAR_UNITS];
static VTD_CONTEXT_TABLES: [[AtomicU64; 256]; crate::acpi::MAX_DMAR_UNITS] =
    [const { [const { AtomicU64::new(0) }; 256] }; crate::acpi::MAX_DMAR_UNITS];
const MAX_DEVICE_DOMAINS: usize = 64;
const MAX_DMA_MAPPINGS: usize = 256;
const QI_QUEUE_ENTRIES: usize = 256;
const QI_COMPLETION_STATUS_DATA: u32 = 0x5149_0001;
const QI_COMPLETION_STATUS_PENDING: u32 = !QI_COMPLETION_STATUS_DATA;
static VTD_DEVICE_DOMAINS: [[AtomicU64; MAX_DEVICE_DOMAINS]; crate::acpi::MAX_DMAR_UNITS] =
    [const { [const { AtomicU64::new(0) }; MAX_DEVICE_DOMAINS] }; crate::acpi::MAX_DMAR_UNITS];
static VTD_QI_QUEUES: [AtomicU64; crate::acpi::MAX_DMAR_UNITS] =
    [const { AtomicU64::new(0) }; crate::acpi::MAX_DMAR_UNITS];
static VTD_SECOND_LEVEL_ROOTS: [[AtomicU64; MAX_DEVICE_DOMAINS]; crate::acpi::MAX_DMAR_UNITS] =
    [const { [const { AtomicU64::new(0) }; MAX_DEVICE_DOMAINS] }; crate::acpi::MAX_DMAR_UNITS];
const MAX_SECOND_LEVEL_TABLE_PAGES: usize = 32;
static VTD_SECOND_LEVEL_TABLE_PAGES: [[[AtomicU64; MAX_SECOND_LEVEL_TABLE_PAGES];
    MAX_DEVICE_DOMAINS]; crate::acpi::MAX_DMAR_UNITS] = [const {
    [const { [const { AtomicU64::new(0) }; MAX_SECOND_LEVEL_TABLE_PAGES] }; MAX_DEVICE_DOMAINS]
}; crate::acpi::MAX_DMAR_UNITS];
static VTD_DMA_MAPPINGS: [AtomicU64; MAX_DMA_MAPPINGS] =
    [const { AtomicU64::new(0) }; MAX_DMA_MAPPINGS];
static VTD_DMA_MAPPING_IOVAS: [AtomicU64; MAX_DMA_MAPPINGS] =
    [const { AtomicU64::new(0) }; MAX_DMA_MAPPINGS];
static VTD_DMA_MAPPING_DOMAINS: [AtomicU64; MAX_DMA_MAPPINGS] =
    [const { AtomicU64::new(0) }; MAX_DMA_MAPPINGS];

const MAX_RMRR_BINDINGS: usize = crate::acpi::MAX_DMAR_RESERVED_REGIONS * MAX_DEVICE_DOMAINS;
static VTD_RMRR_BINDING_COUNT: AtomicU64 = AtomicU64::new(0);
static VTD_RMRR_BINDING_UNITS: [AtomicU64; MAX_RMRR_BINDINGS] =
    [const { AtomicU64::new(0) }; MAX_RMRR_BINDINGS];
static VTD_RMRR_BINDING_DOMAINS: [AtomicU64; MAX_RMRR_BINDINGS] =
    [const { AtomicU64::new(0) }; MAX_RMRR_BINDINGS];
static VTD_RMRR_BINDING_BASES: [AtomicU64; MAX_RMRR_BINDINGS] =
    [const { AtomicU64::new(0) }; MAX_RMRR_BINDINGS];
static VTD_RMRR_BINDING_ENDS: [AtomicU64; MAX_RMRR_BINDINGS] =
    [const { AtomicU64::new(0) }; MAX_RMRR_BINDINGS];

/// Reports whether the complete supported PCI requester inventory has one
/// prepared domain per function and every discovered DRHD is on segment zero.
pub fn requester_inventory_complete() -> bool {
    VTD_INITIALIZED.load(Ordering::Acquire)
        && VTD_REQUESTER_INVENTORY_COMPLETE.load(Ordering::Acquire)
}

fn audit_requester_inventory(summary: &VtdSummary) {
    let mut requester_count = 0_u64;
    let mut unresolved_count = summary
        .units
        .iter()
        .take(summary.unit_count)
        .filter(|unit| unit.segment != 0)
        .count() as u64;
    crate::pci::scan(|device| {
        requester_count = requester_count.saturating_add(1);
        let requester = PciRequesterId {
            segment: 0,
            bus: device.address.bus,
            device: device.address.device,
            function: device.address.function,
        };
        match registered_domain_owner(requester) {
            Ok(Some((unit_index, domain_id)))
                if unit_index < summary.unit_count && domain_id != 0 => {}
            Ok(Some(_)) | Ok(None) | Err(_) => {
                unresolved_count = unresolved_count.saturating_add(1);
            }
        }
    });

    for unit in summary.units.iter().take(summary.unit_count) {
        unresolved_count =
            unresolved_count.saturating_add(unit.unresolved_endpoint_scope_count as u64);
    }

    let complete = requester_count != 0 && unresolved_count == 0;
    VTD_REQUESTER_INVENTORY_COUNT.store(requester_count, Ordering::Release);
    VTD_REQUESTER_INVENTORY_UNRESOLVED.store(unresolved_count, Ordering::Release);
    VTD_REQUESTER_INVENTORY_COMPLETE.store(complete, Ordering::Release);
    let _ = writeln!(
        crate::serial::EmergencyWriter,
        "[VT-d] requester inventory: {} PCI functions, {} unresolved; domains_prepared={}",
        requester_count,
        unresolved_count,
        complete
    );
    if complete {
        let _ = crate::serial::write_emergency(
            "[OK] VT-d requester inventory complete: all enumerated PCI functions have unique prepared domains\n",
        );
    } else {
        let _ = writeln!(
            crate::serial::EmergencyWriter,
            "[WARN] VT-d requester inventory incomplete: {} PCI function(s) unresolved",
            unresolved_count
        );
    }
}

/// Returns the persistent root-table physical address for a discovered unit.
pub fn root_table_physical(unit_index: usize) -> Option<u64> {
    let physical = VTD_ROOT_TABLES.get(unit_index)?.load(Ordering::Acquire);
    if physical == 0 { None } else { Some(physical) }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PciRequesterId {
    pub segment: u16,
    pub bus: u8,
    pub device: u8,
    pub function: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DmarScopeResolveError {
    UnsupportedSegment,
    InvalidPath,
    MissingFunction,
    InvalidBridge,
    InvalidBusNumbers,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VtdError {
    AlreadyInitialized,
    MissingPat,
    InvalidPatMemoryType,
    InvalidRegisterBase,
    TooManyUnits,
    VirtualAddressConflict,
    MemoryMap(MemoryMapError),
    Hhdm(crate::hhdm::HhdmError),
    Vmm(VmmError),
    InvalidVersion,
    InvalidCapabilities,
    TableAddressWidth,
    TableAllocation,
    DomainRegistryFull,
    InvalidRequester,
    InvalidDomainCapacity,
    ContextTableMissing,
    ContextTemplateMismatch,
    ContextTableVerification,
    InvalidQiDescriptor,
    QiHardwareBusy,
    QiQueueFull,
    QiQueueEmpty,
    QiQueueRollback,
    QiCompletionTimeout,
    QiCompletionMismatch,
    InvalidSecondLevelEntry,
    DmaDomainUnavailable,
    DmaMappingExists,
    DmaMappingMissing,
    DmaMappingRegistryFull,
    Pmm(crate::pmm::PmmError),
}

impl From<MemoryMapError> for VtdError {
    fn from(error: MemoryMapError) -> Self {
        Self::MemoryMap(error)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VtdCapabilities {
    pub domain_count: u32,
    pub sagaw_mask: u8,
    pub maximum_guest_address_width: u8,
    pub queued_invalidation: bool,
    pub interrupt_remapping: bool,
    pub coherent: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VtdUnitInfo {
    pub segment: u16,
    pub register_base: u64,
    pub virtual_base: u64,
    pub version: u32,
    pub capability: u64,
    pub extended_capability: u64,
    pub global_status: u32,
    pub fault_status: u32,
    pub capabilities: VtdCapabilities,
    pub root_table_physical: u64,
    pub context_table_count: usize,
    pub endpoint_domain_count: usize,
    pub unresolved_endpoint_scope_count: usize,
    pub second_level_aw: u8,
    pub qi_queue_physical: u64,
    pub qi_queue_entries: usize,
    pub qi_completion_physical: u64,
    pub qi_hardware_head: u64,
    pub qi_hardware_tail: u64,
    pub qi_hardware_address: u64,
    pub qi_descriptor_staging_verified: bool,
}

impl VtdUnitInfo {
    const EMPTY: Self = Self {
        segment: 0,
        register_base: 0,
        virtual_base: 0,
        version: 0,
        capability: 0,
        extended_capability: 0,
        global_status: 0,
        fault_status: 0,
        capabilities: VtdCapabilities {
            domain_count: 0,
            sagaw_mask: 0,
            maximum_guest_address_width: 0,
            queued_invalidation: false,
            interrupt_remapping: false,
            coherent: false,
        },
        root_table_physical: 0,
        context_table_count: 0,
        endpoint_domain_count: 0,
        unresolved_endpoint_scope_count: 0,
        second_level_aw: 0,
        qi_queue_physical: 0,
        qi_queue_entries: 0,
        qi_completion_physical: 0,
        qi_hardware_head: 0,
        qi_hardware_tail: 0,
        qi_hardware_address: 0,
        qi_descriptor_staging_verified: false,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VtdSummary {
    pub units: [VtdUnitInfo; crate::acpi::MAX_DMAR_UNITS],
    pub unit_count: usize,
}

/// Maps each firmware-described VT-d register page uncached and reads only
/// identification/capability/status registers. No remapping or DMA state is changed.
pub fn initialize(
    dmar: Option<&DmarSummary>,
    pat: &PatInfo,
) -> Result<Option<VtdSummary>, VtdError> {
    let Some(dmar) = dmar else {
        return Ok(None);
    };

    if VTD_INITIALIZED.load(Ordering::Acquire) {
        return Err(VtdError::AlreadyInitialized);
    }
    VTD_RMRR_BINDING_COUNT.store(0, Ordering::Release);
    VTD_REQUESTER_INVENTORY_COMPLETE.store(false, Ordering::Release);
    VTD_REQUESTER_INVENTORY_COUNT.store(0, Ordering::Release);
    VTD_REQUESTER_INVENTORY_UNRESOLVED.store(0, Ordering::Release);

    let pat_index = pat.uncached_index.ok_or(VtdError::MissingPat)?;
    let memory_type = *pat
        .entries
        .get(pat_index as usize)
        .ok_or(VtdError::InvalidPatMemoryType)?;
    if memory_type != 0 && memory_type != 7 {
        return Err(VtdError::InvalidPatMemoryType);
    }

    let _ = crate::serial::write_emergency("[VT-d DEBUG] beginning remapping-unit discovery\n");
    let mut summary = VtdSummary {
        units: [VtdUnitInfo::EMPTY; crate::acpi::MAX_DMAR_UNITS],
        unit_count: 0,
    };

    for (index, unit) in dmar
        .remapping_units
        .iter()
        .take(dmar.remapping_unit_count)
        .enumerate()
    {
        if index >= summary.units.len() {
            rollback_mappings(&summary)?;
            return Err(VtdError::TooManyUnits);
        }

        let _ = writeln!(
            crate::serial::EmergencyWriter,
            "[VT-d DEBUG] mapping unit {} at {:#x}",
            index,
            unit.register_base
        );
        match map_and_read_unit(unit.register_base, index, pat, dmar.host_address_width) {
            Ok(mut info) => {
                let _ = writeln!(
                    crate::serial::EmergencyWriter,
                    "[VT-d DEBUG] unit {} registers read; preparing tables",
                    index
                );
                info.segment = unit.segment;
                summary.units[index] = info;
                summary.unit_count += 1;
            }
            Err(error) => {
                rollback_mappings(&summary)?;
                return Err(error);
            }
        }
    }

    if summary.unit_count == 0 {
        return Err(VtdError::InvalidCapabilities);
    }

    let _ = crate::serial::write_emergency("[VT-d DEBUG] allocating root/context tables\n");
    if let Err(error) = prepare_translation_tables(&mut summary, dmar.host_address_width) {
        rollback_translation_tables(&summary);
        rollback_mappings(&summary)?;
        return Err(error);
    }
    if let Err(error) = prepare_qi_queues(&mut summary, dmar.host_address_width) {
        rollback_translation_tables(&summary);
        rollback_mappings(&summary)?;
        return Err(error);
    }
    if let Err(error) = prepare_endpoint_domains(dmar, &mut summary) {
        rollback_translation_tables(&summary);
        rollback_mappings(&summary)?;
        return Err(error);
    }
    if let Err(error) = verify_translation_tables(&summary, dmar.host_address_width) {
        rollback_translation_tables(&summary);
        rollback_mappings(&summary)?;
        return Err(error);
    }
    if let Err(error) = stage_qi_software_descriptors(&mut summary, dmar.host_address_width) {
        rollback_translation_tables(&summary);
        rollback_mappings(&summary)?;
        return Err(error);
    }
    if let Err(error) = verify_second_level_path_allocation(&summary, dmar.host_address_width, dmar)
    {
        rollback_translation_tables(&summary);
        rollback_mappings(&summary)?;
        return Err(error);
    }

    // Install the pinned root tables while translation and interrupt remapping
    // are still disabled. Context entries remain non-present at this stage.
    activate_root_tables(&mut summary, dmar.host_address_width)?;

    // Queue and completion pages are pinned before QI can reference them.
    // QI activation does not enable DMA translation.
    activate_qi_queues(&mut summary, dmar.host_address_width)?;

    // Publish readiness only after RMRR validation, second-level table checks,
    // root-table installation, and QI completion fencing have all succeeded.
    // Non-zero PCI segments are explicitly unsupported by the legacy CF8/CFC
    // configuration backend and therefore keep the inventory fail-closed.
    audit_requester_inventory(&summary);

    let _ = crate::serial::write_emergency("[VT-d DEBUG] root/context table verification passed\n");
    for (index, unit) in summary.units.iter().take(summary.unit_count).enumerate() {
        VTD_ROOT_TABLES[index].store(unit.root_table_physical, Ordering::Release);
        VTD_UNIT_VIRTUAL_BASES[index].store(unit.virtual_base, Ordering::Release);
        VTD_DOMAIN_CAPACITIES[index]
            .store(u64::from(unit.capabilities.domain_count), Ordering::Release);
        VTD_HOST_ADDRESS_WIDTHS[index].store(u64::from(dmar.host_address_width), Ordering::Release);
        VTD_SECOND_LEVEL_ADDRESS_WIDTHS[index]
            .store(u64::from(unit.second_level_aw), Ordering::Release);
        VTD_QI_COMPLETION_PAGES[index].store(unit.qi_completion_physical, Ordering::Release);
        VTD_QI_ACTIVE[index].store(
            read_u32(unit.virtual_base + REGISTER_GLOBAL_STATUS) & (1 << 26) != 0,
            Ordering::Release,
        );
        VTD_UNIT_COHERENT[index].store(unit.capabilities.coherent, Ordering::Release);
    }
    VTD_INITIALIZED.store(true, Ordering::Release);
    Ok(Some(summary))
}

/// Loads each prepared root table and waits for the hardware RTPS acknowledgement.
/// This does not enable DMA translation: every requester context remains non-present
/// and GCMD.TE / GCMD.IRE are deliberately left clear.
fn activate_root_tables(summary: &mut VtdSummary, host_address_width: u8) -> Result<(), VtdError> {
    const GCMD_SRTP: u32 = 1 << 30;
    const GSTS_RTPS: u32 = 1 << 30;
    const GSTS_TES: u32 = 1 << 31;
    const GSTS_IRES: u32 = 1 << 25;
    const GSTS_QIES: u32 = 1 << 26;
    const ROOT_TABLE_LOAD_TIMEOUT_ITERATIONS: usize = 1_000_000;

    if !(39..=52).contains(&host_address_width) {
        return Err(VtdError::TableAddressWidth);
    }
    let address_limit = 1_u64
        .checked_shl(u32::from(host_address_width))
        .ok_or(VtdError::TableAddressWidth)?;

    // Preflight all units before changing any hardware state.
    for unit in summary.units.iter().take(summary.unit_count) {
        let root = unit.root_table_physical;
        let status = read_u32(unit.virtual_base + REGISTER_GLOBAL_STATUS);
        if root == 0
            || root & PAGE_MASK != 0
            || root >= address_limit
            || root & !0x000f_ffff_ffff_f000 != 0
            || !crate::pmm::is_frame_pinned(root).map_err(VtdError::Pmm)?
            || status & (GSTS_RTPS | GSTS_TES | GSTS_IRES | GSTS_QIES) != 0
        {
            return Err(VtdError::QiHardwareBusy);
        }
    }

    for (unit_index, unit) in summary.units.iter().take(summary.unit_count).enumerate() {
        let root = unit.root_table_physical;
        let register_base = unit.virtual_base;
        write_u64(register_base + REGISTER_ROOT_TABLE_ADDRESS, root);
        core::sync::atomic::fence(Ordering::SeqCst);
        if read_u64(register_base + REGISTER_ROOT_TABLE_ADDRESS) != root {
            return Err(VtdError::TableAllocation);
        }

        // SRTP is a command bit, not a persistent enable bit. Do not echo GSTS
        // bits into GCMD and never request TES or IRES here.
        write_u32(register_base + REGISTER_GLOBAL_COMMAND, GCMD_SRTP);
        let mut loaded = false;
        for _ in 0..ROOT_TABLE_LOAD_TIMEOUT_ITERATIONS {
            let status = read_u32(register_base + REGISTER_GLOBAL_STATUS);
            if status & (GSTS_TES | GSTS_IRES | GSTS_QIES) != 0 {
                return Err(VtdError::QiHardwareBusy);
            }
            if status & GSTS_RTPS != 0 {
                loaded = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !loaded || read_u64(register_base + REGISTER_ROOT_TABLE_ADDRESS) != root {
            let _ = writeln!(
                crate::serial::EmergencyWriter,
                "[VT-d ERROR] root table load failed on unit {}; root frame remains pinned and translation stays disabled",
                unit_index
            );
            return Err(VtdError::QiCompletionTimeout);
        }
        VTD_ROOT_TABLES[unit_index].store(root, Ordering::Release);
        let _ = writeln!(
            crate::serial::EmergencyWriter,
            "[OK] VT-d root table installed on unit {}; requester contexts remain non-present",
            unit_index
        );
    }
    Ok(())
}

fn map_and_read_unit(
    physical_page: u64,
    index: usize,
    pat: &PatInfo,
    host_address_width: u8,
) -> Result<VtdUnitInfo, VtdError> {
    let pat_index = pat.uncached_index.ok_or(VtdError::MissingPat)?;
    let memory_type = *pat
        .entries
        .get(pat_index as usize)
        .ok_or(VtdError::InvalidPatMemoryType)?;
    if physical_page == 0 || physical_page & PAGE_MASK != 0 {
        return Err(VtdError::InvalidRegisterBase);
    }
    memory::validate_mmio_range(physical_page, VTD_REGISTER_WINDOW_SIZE)?;
    let _ = crate::serial::write_emergency("[VT-d DEBUG] MMIO range validated\n");

    match memory::validate_hhdm_range(physical_page, VTD_REGISTER_WINDOW_SIZE) {
        Ok(()) => {
            let alias = crate::hhdm::physical_to_virtual(physical_page).map_err(VtdError::Hhdm)?;
            if let Some(alias_index) = vmm::cache_index(alias).map_err(VtdError::Vmm)? {
                let alias_type = *pat
                    .entries
                    .get(alias_index as usize)
                    .ok_or(VtdError::InvalidPatMemoryType)?;
                if alias_type != memory_type {
                    return Err(VtdError::InvalidPatMemoryType);
                }
            }
        }
        Err(MemoryMapError::RangeNotMapped | MemoryMapError::RangeNotDescribed) => {}
        Err(error) => return Err(VtdError::MemoryMap(error)),
    }

    let virtual_page = VTD_MMIO_VIRTUAL_BASE
        .checked_add((index as u64) * PAGE_SIZE)
        .ok_or(VtdError::InvalidRegisterBase)?;
    if vmm::translate(virtual_page)
        .map_err(VtdError::Vmm)?
        .is_some()
    {
        return Err(VtdError::VirtualAddressConflict);
    }

    let flags = PageFlags {
        writable: true,
        user_accessible: false,
        write_through: pat_index & 1 != 0,
        cache_disable: pat_index & 2 != 0,
        pat: pat_index & 4 != 0,
        global: false,
        no_execute: true,
    };
    vmm::map_page(virtual_page, physical_page, flags).map_err(VtdError::Vmm)?;
    let _ = crate::serial::write_emergency("[VT-d DEBUG] register page mapped\n");

    let version = read_u32(virtual_page + REGISTER_VERSION);
    let capability = read_u64(virtual_page + REGISTER_CAPABILITY);
    let extended_capability = read_u64(virtual_page + REGISTER_EXTENDED_CAPABILITY);
    let global_status = read_u32(virtual_page + REGISTER_GLOBAL_STATUS);
    let fault_status = read_u32(virtual_page + REGISTER_FAULT_STATUS);
    let (qi_hardware_head, qi_hardware_tail, qi_hardware_address) =
        if extended_capability & (1 << 1) != 0 {
            let head = read_u64(virtual_page + REGISTER_QI_HEAD);
            let tail = read_u64(virtual_page + REGISTER_QI_TAIL);
            let address = read_u64(virtual_page + REGISTER_QI_ADDRESS);
            if head & !QI_POINTER_MASK != 0
                || tail & !QI_POINTER_MASK != 0
                || address & QI_ADDRESS_RESERVED_MASK != 0
            {
                vmm::unmap_page(virtual_page).map_err(VtdError::Vmm)?;
                return Err(VtdError::InvalidCapabilities);
            }
            let qi_enabled = global_status & (1 << 26) != 0;
            let qi_error = fault_status & ((1 << 4) | (1 << 6)) != 0;
            if qi_enabled || qi_error || head != 0 || tail != 0 || address != 0 {
                vmm::unmap_page(virtual_page).map_err(VtdError::Vmm)?;
                return Err(VtdError::QiHardwareBusy);
            }
            (head, tail, address)
        } else {
            (0, 0, 0)
        };
    let _ = crate::serial::write_emergency("[VT-d DEBUG] register reads completed\n");

    let capabilities =
        match decode_capabilities(version, capability, extended_capability, host_address_width) {
            Ok(value) => value,
            Err(error) => {
                vmm::unmap_page(virtual_page).map_err(VtdError::Vmm)?;
                return Err(error);
            }
        };

    let second_level_aw = match select_second_level_aw(&capabilities, host_address_width) {
        Ok(value) => value,
        Err(error) => {
            vmm::unmap_page(virtual_page).map_err(VtdError::Vmm)?;
            return Err(error);
        }
    };

    Ok(VtdUnitInfo {
        segment: 0,
        register_base: physical_page,
        virtual_base: virtual_page,
        version,
        capability,
        extended_capability,
        global_status,
        fault_status,
        capabilities,
        root_table_physical: 0,
        context_table_count: 0,
        endpoint_domain_count: 0,
        unresolved_endpoint_scope_count: 0,
        second_level_aw,
        qi_queue_physical: 0,
        qi_queue_entries: 0,
        qi_completion_physical: 0,
        qi_hardware_head,
        qi_hardware_tail,
        qi_hardware_address,
        qi_descriptor_staging_verified: false,
    })
}

fn select_second_level_aw(
    capabilities: &VtdCapabilities,
    host_address_width: u8,
) -> Result<u8, VtdError> {
    const WIDTHS: [u8; 4] = [0, 39, 48, 57];
    let maximum_width = host_address_width.min(capabilities.maximum_guest_address_width);
    for index in (1..WIDTHS.len()).rev() {
        if WIDTHS[index] <= maximum_width && capabilities.sagaw_mask & (1 << index) != 0 {
            return Ok(index as u8);
        }
    }
    Err(VtdError::InvalidCapabilities)
}

fn encode_nonpresent_context_high(domain_id: u16, address_width: u8) -> Result<u64, VtdError> {
    if domain_id == 0 || !(1..=3).contains(&address_width) {
        return Err(VtdError::InvalidCapabilities);
    }
    Ok((u64::from(domain_id) << 8) | u64::from(address_width))
}

fn requester_key(requester: PciRequesterId) -> Result<u64, VtdError> {
    if requester.segment != 0 || requester.device >= 32 || requester.function >= 8 {
        return Err(VtdError::InvalidRequester);
    }
    Ok(((u64::from(requester.bus) << 8)
        | (u64::from(requester.device) << 3)
        | u64::from(requester.function))
        + 1)
}

/// Returns the unique reserved VT-d domain for a PCI requester, if one exists.
pub fn domain_for_pci_requester(address: crate::pci::PciAddress) -> Option<(usize, u16)> {
    if !VTD_INITIALIZED.load(Ordering::Acquire) {
        return None;
    }
    let key = requester_key(PciRequesterId {
        segment: 0,
        bus: address.bus,
        device: address.device,
        function: address.function,
    })
    .ok()?;

    let mut found = None;
    for unit_index in 0..crate::acpi::MAX_DMAR_UNITS {
        let capacity = VTD_DOMAIN_CAPACITIES[unit_index].load(Ordering::Acquire);
        if capacity == 0 {
            continue;
        }
        for domain_index in 0..MAX_DEVICE_DOMAINS {
            if VTD_DEVICE_DOMAINS[unit_index][domain_index].load(Ordering::Acquire) != key {
                continue;
            }
            let domain_id = u16::try_from(domain_index + 1).ok()?;
            if u64::from(domain_id) >= capacity || found.is_some() {
                return None;
            }
            found = Some((unit_index, domain_id));
        }
    }
    found
}

fn write_nonpresent_context_template(
    unit_index: usize,
    requester: PciRequesterId,
    domain_id: u16,
    address_width: u8,
) -> Result<(), VtdError> {
    requester_key(requester)?;
    let context_physical = VTD_CONTEXT_TABLES
        .get(unit_index)
        .and_then(|tables| tables.get(usize::from(requester.bus)))
        .ok_or(VtdError::TableAllocation)?
        .load(Ordering::Acquire);
    if context_physical == 0 {
        return Err(VtdError::ContextTableMissing);
    }
    let context_virtual = crate::hhdm::physical_range_to_virtual(context_physical, PAGE_SIZE)
        .map_err(VtdError::Hhdm)? as *mut u64;
    let entry_index = usize::from(requester.device) * 8 + usize::from(requester.function);
    let high = encode_nonpresent_context_high(domain_id, address_width)?;
    let low_entry = unsafe { context_virtual.add(entry_index * 2) };
    let high_entry = unsafe { context_virtual.add(entry_index * 2 + 1) };

    // SAFETY: The context page is exclusively owned by this VT-d unit and Present stays zero.
    unsafe {
        ptr::write_volatile(low_entry, 0);
        ptr::write_volatile(high_entry, high);
    }

    // SAFETY: Read back the same exclusively owned, non-present context entry.
    let (actual_low, actual_high) = unsafe {
        (
            ptr::read_volatile(low_entry),
            ptr::read_volatile(high_entry),
        )
    };
    if actual_low != 0 || actual_high != high {
        return Err(VtdError::ContextTemplateMismatch);
    }
    Ok(())
}

fn expected_context_high(
    unit_index: usize,
    bus: u8,
    device: u8,
    function: u8,
    address_width: u8,
) -> Result<u64, VtdError> {
    for (slot, record) in VTD_DEVICE_DOMAINS[unit_index].iter().enumerate() {
        let stored = record.load(Ordering::Acquire);
        if stored == 0 {
            continue;
        }
        let encoded = stored - 1;
        if ((encoded >> 8) & 0xff) == u64::from(bus)
            && ((encoded >> 3) & 0x1f) == u64::from(device)
            && (encoded & 0x7) == u64::from(function)
        {
            return encode_nonpresent_context_high((slot + 1) as u16, address_width);
        }
    }
    Ok(0)
}

fn decode_capabilities(
    version: u32,
    capability: u64,
    extended_capability: u64,
    host_address_width: u8,
) -> Result<VtdCapabilities, VtdError> {
    if version & 0xffff_ff00 != 0 || (version >> 4) & 0x0f == 0 {
        return Err(VtdError::InvalidVersion);
    }

    let domain_encoding = (capability & 0x7) as u32;
    let domain_count = 1_u32
        .checked_shl(domain_encoding + 4)
        .ok_or(VtdError::InvalidCapabilities)?;
    let sagaw_mask = ((capability >> 8) & 0x1f) as u8;
    let maximum_guest_address_width = (((capability >> 16) & 0x3f) as u8)
        .checked_add(1)
        .ok_or(VtdError::InvalidCapabilities)?;

    if sagaw_mask == 0
        || !(30..=64).contains(&maximum_guest_address_width)
        || maximum_guest_address_width > host_address_width
    {
        return Err(VtdError::InvalidCapabilities);
    }

    Ok(VtdCapabilities {
        domain_count,
        sagaw_mask,
        maximum_guest_address_width,
        coherent: extended_capability & 1 != 0,
        queued_invalidation: extended_capability & (1 << 1) != 0,
        interrupt_remapping: extended_capability & (1 << 3) != 0,
    })
}

/// Enables QI, submits the staged context/IOTLB invalidations, and waits for
/// the hardware completion descriptor. Translation and interrupt remapping stay disabled.
fn activate_qi_queues(summary: &mut VtdSummary, host_address_width: u8) -> Result<(), VtdError> {
    const GSTS_QI_ENABLE_STATUS: u32 = 1 << 26;
    const FSTS_QI_ERROR: u32 = (1 << 4) | (1 << 6);
    const QI_ENABLE_TIMEOUT_ITERATIONS: usize = 1_000_000;
    const QI_SUBMISSION_TIMEOUT_ITERATIONS: usize = 100_000;
    const QI_INITIAL_BATCH_ENTRIES: usize = 3;

    CPU_CACHE_LINE_SIZE.store(
        detect_cpu_cache_line_size().unwrap_or(0) as u64,
        Ordering::Release,
    );

    // Preflight every unit before writing any unit, avoiding predictable partial setup.
    for unit_index in 0..summary.unit_count {
        let unit = &summary.units[unit_index];
        if unit.qi_queue_physical == 0 {
            continue;
        }
        if !unit.capabilities.coherent && CPU_CACHE_LINE_SIZE.load(Ordering::Acquire) == 0 {
            let _ = writeln!(
                crate::serial::EmergencyWriter,
                "[WARN] VT-d unit {} QI activation skipped: non-coherent queue memory and CPU cache flush support unavailable; DMA translation remains disabled",
                unit_index
            );
            continue;
        }
        let global_status = read_u32(unit.virtual_base + REGISTER_GLOBAL_STATUS);
        let fault_status = read_u32(unit.virtual_base + REGISTER_FAULT_STATUS);
        let hardware_head = read_u64(unit.virtual_base + REGISTER_QI_HEAD);
        let hardware_tail = read_u64(unit.virtual_base + REGISTER_QI_TAIL);
        let hardware_address = read_u64(unit.virtual_base + REGISTER_QI_ADDRESS);
        let _ = writeln!(
            crate::serial::EmergencyWriter,
            "[VT-d DEBUG] QI preflight unit {}: coherent={} QI={} cache-line={} GSTS={:#010x} FSTS={:#010x} IQH={:#018x} IQT={:#018x} IQA={:#018x} staged={}",
            unit_index,
            unit.capabilities.coherent,
            unit.capabilities.queued_invalidation,
            CPU_CACHE_LINE_SIZE.load(Ordering::Acquire),
            global_status,
            fault_status,
            hardware_head,
            hardware_tail,
            hardware_address,
            unit.qi_descriptor_staging_verified
        );
        if let Err(error) = validate_qi_submission_preconditions(
            &unit.capabilities,
            global_status,
            fault_status,
            hardware_head,
            hardware_tail,
            hardware_address,
            unit.qi_queue_physical,
            unit.qi_completion_physical,
            unit.qi_descriptor_staging_verified,
            host_address_width,
        ) {
            let _ = writeln!(
                crate::serial::EmergencyWriter,
                "[VT-d DEBUG] QI preflight rejected unit {}: {:?}, queue={:#x}, completion={:#x}, host-width={}",
                unit_index,
                error,
                unit.qi_queue_physical,
                unit.qi_completion_physical,
                host_address_width
            );
            return Err(error);
        }
        let _ = encode_qi_enable_command(global_status, fault_status)?;
        if unit.qi_queue_entries != QI_QUEUE_ENTRIES {
            return Err(VtdError::InvalidQiDescriptor);
        }
    }

    for unit_index in 0..summary.unit_count {
        let unit = &mut summary.units[unit_index];
        if unit.qi_queue_physical == 0
            || (!unit.capabilities.coherent && CPU_CACHE_LINE_SIZE.load(Ordering::Acquire) == 0)
        {
            continue;
        }

        let global_status = read_u32(unit.virtual_base + REGISTER_GLOBAL_STATUS);
        let fault_status = read_u32(unit.virtual_base + REGISTER_FAULT_STATUS);
        let command = encode_qi_enable_command(global_status, fault_status)?;
        let queue_address = encode_qi_address(unit.qi_queue_physical, host_address_width.min(52))?;

        if !unit.capabilities.coherent {
            let queue_virtual =
                crate::hhdm::physical_range_to_virtual(unit.qi_queue_physical, PAGE_SIZE)
                    .map_err(VtdError::Hhdm)?;
            let completion_virtual =
                crate::hhdm::physical_range_to_virtual(unit.qi_completion_physical, PAGE_SIZE)
                    .map_err(VtdError::Hhdm)?;
            flush_cache_range(queue_virtual, PAGE_SIZE as usize)?;
            flush_cache_range(completion_virtual, core::mem::size_of::<u32>())?;
        }

        write_u64(unit.virtual_base + REGISTER_QI_TAIL, 0);
        let initial_tail = read_u64(unit.virtual_base + REGISTER_QI_TAIL);
        if initial_tail != 0 {
            let _ = writeln!(
                crate::serial::EmergencyWriter,
                "[VT-d DEBUG] QI unit {} rejected IQT reset: readback={:#x}",
                unit_index,
                initial_tail
            );
            return Err(VtdError::QiHardwareBusy);
        }
        // IQA is programmed before QIE; some hardware exposes its effective
        // value only after QI is enabled, so verify it after GSTS.QIES is set.
        write_u64(unit.virtual_base + REGISTER_QI_ADDRESS, queue_address);

        core::sync::atomic::fence(Ordering::SeqCst);
        write_u32(unit.virtual_base + REGISTER_GLOBAL_COMMAND, command);

        let mut enabled_status = 0;
        let mut enabled = false;
        for _ in 0..QI_ENABLE_TIMEOUT_ITERATIONS {
            enabled_status = read_u32(unit.virtual_base + REGISTER_GLOBAL_STATUS);
            let current_faults = read_u32(unit.virtual_base + REGISTER_FAULT_STATUS);
            if current_faults & FSTS_QI_ERROR != 0 {
                let _ = recover_qi_unit(unit.virtual_base);
                return Err(VtdError::QiHardwareBusy);
            }
            if enabled_status & GSTS_QI_ENABLE_STATUS != 0 {
                enabled = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !enabled {
            let _ = writeln!(
                crate::serial::EmergencyWriter,
                "[VT-d DEBUG] QI unit {} enable timed out: GSTS={:#x} FSTS={:#x}",
                unit_index,
                enabled_status,
                read_u32(unit.virtual_base + REGISTER_FAULT_STATUS)
            );
            let _ = recover_qi_unit(unit.virtual_base);
            return Err(VtdError::QiCompletionTimeout);
        }

        let final_fault_status = read_u32(unit.virtual_base + REGISTER_FAULT_STATUS);
        if let Err(error) =
            validate_qi_enable_result(global_status, enabled_status, final_fault_status)
        {
            let _ = writeln!(
                crate::serial::EmergencyWriter,
                "[VT-d DEBUG] QI unit {} enable result rejected: before={:#x} after={:#x} FSTS={:#x}",
                unit_index,
                global_status,
                enabled_status,
                final_fault_status
            );
            return Err(error);
        }
        let initial_head = read_u64(unit.virtual_base + REGISTER_QI_HEAD);
        let initial_tail = read_u64(unit.virtual_base + REGISTER_QI_TAIL);
        let initial_address = read_u64(unit.virtual_base + REGISTER_QI_ADDRESS);
        if initial_head != 0 || initial_tail != 0 || initial_address != queue_address {
            let _ = writeln!(
                crate::serial::EmergencyWriter,
                "[VT-d DEBUG] QI unit {} initial register mismatch: IQH={:#x} IQT={:#x} IQA={:#x}",
                unit_index,
                initial_head,
                initial_tail,
                initial_address
            );
            let _ = recover_qi_unit(unit.virtual_base);
            return Err(VtdError::QiHardwareBusy);
        }

        // The staged batch is context invalidation, IOTLB invalidation, then a
        // fenced status-write descriptor. Publish only after all memory writes.
        let published_tail = validate_qi_batch_tail_transition(0, 0, QI_INITIAL_BATCH_ENTRIES)?;
        core::sync::atomic::fence(Ordering::SeqCst);
        write_u64(unit.virtual_base + REGISTER_QI_TAIL, published_tail);
        let published_tail_readback = read_u64(unit.virtual_base + REGISTER_QI_TAIL);
        if published_tail_readback != published_tail {
            let _ = writeln!(
                crate::serial::EmergencyWriter,
                "[VT-d DEBUG] QI unit {} rejected initial tail publish: expected={:#x} readback={:#x}",
                unit_index,
                published_tail,
                published_tail_readback
            );
            let _ = recover_qi_unit(unit.virtual_base);
            return Err(VtdError::QiHardwareBusy);
        }

        let completion_virtual =
            crate::hhdm::physical_range_to_virtual(unit.qi_completion_physical, PAGE_SIZE)
                .map_err(VtdError::Hhdm)? as *const u32;
        let mut completed = false;
        for _ in 0..QI_SUBMISSION_TIMEOUT_ITERATIONS {
            let current_faults = read_u32(unit.virtual_base + REGISTER_FAULT_STATUS);
            if current_faults & FSTS_QI_ERROR != 0 {
                let _ = recover_qi_unit(unit.virtual_base);
                return Err(VtdError::QiHardwareBusy);
            }
            // SAFETY: The completion page is pinned and hardware-owned for this
            // published wait descriptor; volatile read observes its status write.
            if !unit.capabilities.coherent
                && flush_cache_range(completion_virtual as u64, core::mem::size_of::<u32>())
                    .is_err()
            {
                let _ = recover_qi_unit(unit.virtual_base);
                return Err(VtdError::QiHardwareBusy);
            }
            let completion = unsafe { ptr::read_volatile(completion_virtual) };
            if completion == QI_COMPLETION_STATUS_DATA {
                completed = true;
                break;
            }
            if completion != QI_COMPLETION_STATUS_PENDING {
                let _ = recover_qi_unit(unit.virtual_base);
                return Err(VtdError::QiCompletionMismatch);
            }
            core::hint::spin_loop();
        }
        if !completed {
            let _ = recover_qi_unit(unit.virtual_base);
            return Err(VtdError::QiCompletionTimeout);
        }

        let final_fault_status = read_u32(unit.virtual_base + REGISTER_FAULT_STATUS);
        let hardware_head = read_u64(unit.virtual_base + REGISTER_QI_HEAD);
        let hardware_tail = read_u64(unit.virtual_base + REGISTER_QI_TAIL);
        if final_fault_status & FSTS_QI_ERROR != 0
            || hardware_head != published_tail
            || hardware_tail != published_tail
        {
            let _ = recover_qi_unit(unit.virtual_base);
            return Err(VtdError::QiCompletionMismatch);
        }

        unit.global_status = read_u32(unit.virtual_base + REGISTER_GLOBAL_STATUS);
        unit.fault_status = final_fault_status;
        unit.qi_hardware_head = hardware_head;
        unit.qi_hardware_tail = hardware_tail;
        unit.qi_hardware_address = queue_address;
        let _ = writeln!(
            crate::serial::EmergencyWriter,
            "[OK] VT-d QI submission completed on unit {}; context and IOTLB invalidations fenced",
            unit_index
        );
    }

    Ok(())
}

/// Best-effort bounded recovery. Queue and completion pages are deliberately
/// retained by the caller on every error because hardware may still reference them.
fn recover_qi_unit(register_base: u64) -> Result<(), VtdError> {
    const GSTS_QI_ENABLE_STATUS: u32 = 1 << 26;
    const RECOVERY_TIMEOUT_ITERATIONS: usize = 100_000;

    let status = read_u32(register_base + REGISTER_GLOBAL_STATUS);
    if status & GSTS_QI_ENABLE_STATUS == 0 {
        return Ok(());
    }

    // Clear only GCMD.QIE. Never touch TES or IRES.
    write_u32(register_base + REGISTER_GLOBAL_COMMAND, 0);
    for _ in 0..RECOVERY_TIMEOUT_ITERATIONS {
        let current = read_u32(register_base + REGISTER_GLOBAL_STATUS);
        if current & GSTS_QI_ENABLE_STATUS == 0 {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err(VtdError::QiCompletionTimeout)
}

/// Submits a domain-scoped IOTLB invalidation and waits for the hardware fence.
/// The caller must keep the domain's device context non-present or quiesce the
/// device before using this as part of an unmap/reclamation sequence.
fn submit_domain_iotlb_invalidation(
    unit_index: usize,
    domain_id: u16,
    invalidate_context: bool,
) -> Result<(), VtdError> {
    const GSTS_QI_ENABLE_STATUS: u32 = 1 << 26;
    const FSTS_QI_ERROR: u32 = (1 << 4) | (1 << 6);
    const SUBMISSION_TIMEOUT_ITERATIONS: usize = 100_000;

    let _guard = QiSubmissionGuard::acquire();
    let register_base = VTD_UNIT_VIRTUAL_BASES
        .get(unit_index)
        .ok_or(VtdError::InvalidRegisterBase)?
        .load(Ordering::Acquire);
    let queue_physical = VTD_QI_QUEUES
        .get(unit_index)
        .ok_or(VtdError::InvalidRegisterBase)?
        .load(Ordering::Acquire);
    let completion_physical = VTD_QI_COMPLETION_PAGES
        .get(unit_index)
        .ok_or(VtdError::InvalidRegisterBase)?
        .load(Ordering::Acquire);
    let domain_capacity = VTD_DOMAIN_CAPACITIES
        .get(unit_index)
        .ok_or(VtdError::InvalidRegisterBase)?
        .load(Ordering::Acquire);
    let host_address_width = VTD_HOST_ADDRESS_WIDTHS
        .get(unit_index)
        .ok_or(VtdError::InvalidRegisterBase)?
        .load(Ordering::Acquire) as u8;

    if register_base == 0
        || queue_physical == 0
        || completion_physical == 0
        || !VTD_QI_ACTIVE[unit_index].load(Ordering::Acquire)
        || domain_id == 0
        || u64::from(domain_id) >= domain_capacity
    {
        return Err(VtdError::DmaDomainUnavailable);
    }

    let global_status = read_u32(register_base + REGISTER_GLOBAL_STATUS);
    let fault_status = read_u32(register_base + REGISTER_FAULT_STATUS);
    if global_status & GSTS_QI_ENABLE_STATUS == 0 || fault_status & FSTS_QI_ERROR != 0 {
        let _ = writeln!(
            crate::serial::EmergencyWriter,
            "[VT-d QI ERROR] pre-submit: domain={} GSTS={:#010x} FSTS={:#010x}",
            domain_id,
            global_status,
            fault_status
        );
        VTD_QI_ACTIVE[unit_index].store(false, Ordering::Release);
        return Err(VtdError::QiHardwareBusy);
    }
    let queue_address = encode_qi_address(queue_physical, host_address_width.min(52))?;
    let actual_queue_address = read_u64(register_base + REGISTER_QI_ADDRESS);
    if actual_queue_address != queue_address {
        let _ = writeln!(
            crate::serial::EmergencyWriter,
            "[VT-d QI ERROR] IQA mismatch: expected={:#018x} actual={:#018x}",
            queue_address,
            actual_queue_address
        );
        VTD_QI_ACTIVE[unit_index].store(false, Ordering::Release);
        return Err(VtdError::QiHardwareBusy);
    }

    let hardware_head = read_u64(register_base + REGISTER_QI_HEAD);
    let hardware_tail = read_u64(register_base + REGISTER_QI_TAIL);
    let decode_slot = |offset: u64| -> Result<usize, VtdError> {
        if offset & 0xf != 0 || offset >= (QI_QUEUE_ENTRIES as u64 * 16) {
            return Err(VtdError::InvalidQiDescriptor);
        }
        usize::try_from(offset / 16).map_err(|_| VtdError::InvalidQiDescriptor)
    };
    let mut cursor = QiQueueCursor {
        head: decode_slot(hardware_head)?,
        tail: decode_slot(hardware_tail)?,
    };
    let current_tail = hardware_tail;
    let sequence = VTD_QI_SEQUENCE.fetch_add(1, Ordering::AcqRel) as u32;
    let completion_data = QI_COMPLETION_STATUS_DATA.wrapping_add(sequence);
    let pending_data = !completion_data;
    let completion_virtual = crate::hhdm::physical_range_to_virtual(completion_physical, PAGE_SIZE)
        .map_err(VtdError::Hhdm)? as *mut u32;
    let coherent = VTD_UNIT_COHERENT[unit_index].load(Ordering::Acquire);
    // SAFETY: The completion word belongs to this VT-d unit and no other QI
    // submission can use it while QiSubmissionGuard is held.
    unsafe {
        ptr::write_volatile(completion_virtual, pending_data);
        core::sync::atomic::fence(Ordering::Release);
    }
    if !coherent {
        flush_cache_range(completion_virtual as u64, core::mem::size_of::<u32>())?;
    }

    // Invalidate the domain's context-cache state before its IOTLB state.
    // The final wait descriptor fences both operations before the caller may
    // treat the invalidation as complete.
    let context = encode_context_invalidation(Some(domain_id), domain_capacity as u32)?;
    let iotlb = encode_iotlb_invalidation(Some(domain_id), domain_capacity as u32)?;
    let wait = encode_invalidation_wait(
        completion_physical,
        completion_data,
        host_address_width.min(52),
    )?;
    let descriptors = if invalidate_context {
        [context, iotlb, wait]
    } else {
        [iotlb, wait, QiDescriptor::ZERO]
    };
    let descriptor_count = if invalidate_context { 3 } else { 2 };
    let staged = enqueue_qi_batch(
        &mut cursor,
        &descriptors[..descriptor_count],
        |slot, descriptor| stage_qi_descriptor(queue_physical, slot, descriptor),
        |slot| clear_qi_descriptor(queue_physical, slot),
    )?;
    if staged != descriptor_count {
        return Err(VtdError::InvalidQiDescriptor);
    }
    if !coherent {
        let queue_virtual = crate::hhdm::physical_range_to_virtual(queue_physical, PAGE_SIZE)
            .map_err(VtdError::Hhdm)?;
        flush_cache_range(queue_virtual, PAGE_SIZE as usize)?;
    }

    let published_tail =
        validate_qi_batch_tail_transition(hardware_head, current_tail, descriptor_count)?;
    core::sync::atomic::fence(Ordering::SeqCst);
    write_u64(register_base + REGISTER_QI_TAIL, published_tail);
    let actual_tail = read_u64(register_base + REGISTER_QI_TAIL);
    if actual_tail != published_tail {
        let _ = writeln!(
            crate::serial::EmergencyWriter,
            "[VT-d QI ERROR] IQT mismatch: expected={:#x} actual={:#x}",
            published_tail,
            actual_tail
        );
        let _ = recover_qi_unit(register_base);
        VTD_QI_ACTIVE[unit_index].store(false, Ordering::Release);
        return Err(VtdError::QiHardwareBusy);
    }

    let completion = wait_for_qi_completion(
        completion_data,
        pending_data,
        SUBMISSION_TIMEOUT_ITERATIONS,
        || {
            // SAFETY: The hardware completion descriptor owns this word until
            // it writes the unique completion value for this submission.
            if !coherent
                && flush_cache_range(completion_virtual as u64, core::mem::size_of::<u32>())
                    .is_err()
            {
                return pending_data;
            }
            unsafe { ptr::read_volatile(completion_virtual) }
        },
    );
    if let Err(error) = completion {
        let _ = recover_qi_unit(register_base);
        VTD_QI_ACTIVE[unit_index].store(false, Ordering::Release);
        return Err(error);
    }

    core::sync::atomic::fence(Ordering::Acquire);
    let mut head_completed = false;
    for _ in 0..SUBMISSION_TIMEOUT_ITERATIONS {
        let current_faults = read_u32(register_base + REGISTER_FAULT_STATUS);
        if current_faults & FSTS_QI_ERROR != 0 {
            let _ = writeln!(
                crate::serial::EmergencyWriter,
                "[VT-d QI ERROR] completion fault: domain={} GSTS={:#010x} FSTS={:#010x} IQH={:#x} IQT={:#x}",
                domain_id,
                read_u32(register_base + REGISTER_GLOBAL_STATUS),
                current_faults,
                read_u64(register_base + REGISTER_QI_HEAD),
                read_u64(register_base + REGISTER_QI_TAIL)
            );
            let _ = recover_qi_unit(register_base);
            VTD_QI_ACTIVE[unit_index].store(false, Ordering::Release);
            return Err(VtdError::QiHardwareBusy);
        }
        if read_u64(register_base + REGISTER_QI_HEAD) == published_tail {
            head_completed = true;
            break;
        }
        core::hint::spin_loop();
    }
    let final_fault_status = read_u32(register_base + REGISTER_FAULT_STATUS);
    let final_tail = read_u64(register_base + REGISTER_QI_TAIL);
    if !head_completed || final_fault_status & FSTS_QI_ERROR != 0 || final_tail != published_tail {
        let _ = recover_qi_unit(register_base);
        VTD_QI_ACTIVE[unit_index].store(false, Ordering::Release);
        return Err(VtdError::QiCompletionMismatch);
    }

    Ok(())
}

/// Stages context-cache and IOTLB invalidations in each software-owned QI
/// queue using transactional software cursors. Nothing is published to hardware.
fn stage_qi_software_descriptors(
    summary: &mut VtdSummary,
    host_address_width: u8,
) -> Result<(), VtdError> {
    for unit_index in 0..summary.unit_count {
        let queue_physical = summary.units[unit_index].qi_queue_physical;
        if queue_physical == 0 {
            continue;
        }
        let domain_capacity = summary.units[unit_index].capabilities.domain_count;
        let context = encode_context_invalidation(None, domain_capacity)?;
        let iotlb = encode_iotlb_invalidation(None, domain_capacity)?;
        let completion = encode_invalidation_wait(
            summary.units[unit_index].qi_completion_physical,
            QI_COMPLETION_STATUS_DATA,
            host_address_width.min(52),
        )?;
        let mut cursor = QiQueueCursor::EMPTY;
        let descriptors = [context, iotlb, completion];
        let staged = enqueue_qi_batch(
            &mut cursor,
            &descriptors,
            |slot, descriptor| stage_qi_descriptor(queue_physical, slot, descriptor),
            |slot| clear_qi_descriptor(queue_physical, slot),
        )?;
        if staged != descriptors.len() || cursor.pending() != descriptors.len() {
            return Err(VtdError::InvalidQiDescriptor);
        }
        summary.units[unit_index].qi_descriptor_staging_verified = true;
    }
    Ok(())
}

/// Resolves an ACPI DMAR PCI endpoint or sub-hierarchy scope to its final BDF.
/// PCI configuration mechanism #1 supports segment zero only.
pub fn resolve_device_scope(
    scope: &crate::acpi::DmarDeviceScope,
) -> Result<Option<PciRequesterId>, DmarScopeResolveError> {
    resolve_device_scope_with(scope, crate::pci::read_config)
}

fn resolve_device_scope_with<F>(
    scope: &crate::acpi::DmarDeviceScope,
    mut read_config: F,
) -> Result<Option<PciRequesterId>, DmarScopeResolveError>
where
    F: FnMut(crate::pci::PciAddress, u8) -> Option<u32>,
{
    if scope.scope_type != 1 && scope.scope_type != 2 {
        return Ok(None);
    }
    if scope.segment != 0 {
        return Err(DmarScopeResolveError::UnsupportedSegment);
    }
    let path_count = usize::from(scope.path_count);
    if path_count == 0 || path_count > scope.path.len() {
        return Err(DmarScopeResolveError::InvalidPath);
    }

    let mut bus = scope.start_bus;
    let mut parent_subordinate = u8::MAX;
    let mut requester = PciRequesterId {
        segment: scope.segment,
        bus,
        device: 0,
        function: 0,
    };

    for (index, path) in scope.path.iter().take(path_count).enumerate() {
        if bus > parent_subordinate {
            return Err(DmarScopeResolveError::InvalidBusNumbers);
        }
        let address = crate::pci::PciAddress {
            bus,
            device: path.device,
            function: path.function,
        };
        let identity = read_config(address, 0).ok_or(DmarScopeResolveError::MissingFunction)?;
        if identity as u16 == 0xffff || identity as u16 == 0 {
            return Err(DmarScopeResolveError::MissingFunction);
        }

        requester = PciRequesterId {
            segment: scope.segment,
            bus,
            device: path.device,
            function: path.function,
        };

        if index + 1 < path_count {
            let class = read_config(address, 8).ok_or(DmarScopeResolveError::InvalidBridge)?;
            let base_class = (class >> 24) as u8;
            let subclass = (class >> 16) as u8;
            if base_class != 0x06 || subclass != 0x04 {
                return Err(DmarScopeResolveError::InvalidBridge);
            }

            let buses =
                read_config(address, 0x18).ok_or(DmarScopeResolveError::InvalidBusNumbers)?;
            let primary = buses as u8;
            let secondary = (buses >> 8) as u8;
            let subordinate = (buses >> 16) as u8;
            if primary != bus
                || secondary == 0
                || secondary == bus
                || subordinate < secondary
                || subordinate > parent_subordinate
            {
                return Err(DmarScopeResolveError::InvalidBusNumbers);
            }
            parent_subordinate = subordinate;
            bus = secondary;
        }
    }

    Ok(Some(requester))
}

/// Reserves one bounded domain ID for a PCI requester without activating its context.
fn reserve_domain_slot(
    records: &[AtomicU64; MAX_DEVICE_DOMAINS],
    requester: PciRequesterId,
    domain_capacity: u32,
) -> Result<u16, VtdError> {
    if requester.segment != 0 || requester.device >= 32 || requester.function >= 8 {
        return Err(VtdError::InvalidRequester);
    }
    if domain_capacity < 2 {
        return Err(VtdError::InvalidDomainCapacity);
    }
    let key = requester_key(requester)?;

    for (index, record) in records.iter().enumerate() {
        if record.load(Ordering::Acquire) == key {
            return u16::try_from(index + 1).map_err(|_| VtdError::DomainRegistryFull);
        }
    }

    for (index, record) in records.iter().enumerate() {
        let domain_id = index + 1;
        if domain_id > MAX_DEVICE_DOMAINS || domain_id as u32 >= domain_capacity {
            return Err(VtdError::DomainRegistryFull);
        }
        if record
            .compare_exchange(0, key, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return u16::try_from(domain_id).map_err(|_| VtdError::DomainRegistryFull);
        }
    }
    Err(VtdError::DomainRegistryFull)
}

fn validate_qi_queue_address(physical: u64, address_width: u8) -> Result<u64, VtdError> {
    if physical == 0 || physical & PAGE_MASK != 0 || address_width == 0 || address_width > 52 {
        return Err(VtdError::TableAddressWidth);
    }
    let limit = 1_u64
        .checked_shl(u32::from(address_width))
        .ok_or(VtdError::TableAddressWidth)?;
    if physical >= limit || physical & !0x000f_ffff_ffff_f000 != 0 {
        return Err(VtdError::TableAddressWidth);
    }
    Ok(physical)
}

/// Encodes the IQA register for one 4-KiB page containing 256 legacy
/// 128-bit descriptors. QS=0 selects one page and DW=0 selects 128-bit entries.
fn encode_qi_address(queue_physical: u64, address_width: u8) -> Result<u64, VtdError> {
    let physical = validate_qi_queue_address(queue_physical, address_width)?;
    let register_value = physical;
    if register_value & ((1 << 11) | (0x7 << 3) | 0x7) != 0 {
        return Err(VtdError::InvalidQiDescriptor);
    }
    Ok(register_value)
}

fn validate_qi_address(register_value: u64, address_width: u8) -> Result<u64, VtdError> {
    if register_value & !QI_ADDRESS_MASK != 0 {
        return Err(VtdError::InvalidQiDescriptor);
    }
    validate_qi_queue_address(register_value, address_width)
}

/// Verifies that a VT-d unit is safe to enter the guarded QI activation path.
/// A non-coherent unit requires verified CPU cache-flush support and an idle queue.
fn validate_qi_submission_preconditions(
    capabilities: &VtdCapabilities,
    global_status: u32,
    fault_status: u32,
    hardware_head: u64,
    hardware_tail: u64,
    hardware_address: u64,
    queue_physical: u64,
    completion_physical: u64,
    descriptor_staging_verified: bool,
    host_address_width: u8,
) -> Result<(), VtdError> {
    const GSTS_QI_ENABLE_STATUS: u32 = 1 << 26;
    const FSTS_QI_ERROR: u32 = (1 << 4) | (1 << 6);

    if !capabilities.queued_invalidation
        || (!capabilities.coherent && CPU_CACHE_LINE_SIZE.load(Ordering::Acquire) == 0)
        || global_status & GSTS_QI_ENABLE_STATUS != 0
        || fault_status & FSTS_QI_ERROR != 0
        || hardware_head != 0
        || hardware_tail != 0
        || hardware_address != 0
        || !descriptor_staging_verified
    {
        return Err(VtdError::QiHardwareBusy);
    }
    validate_qi_queue_address(queue_physical, host_address_width.min(52))?;
    validate_qi_queue_address(completion_physical, host_address_width.min(52))?;
    Ok(())
}

/// Builds the only GCMD command permitted by the first QI activation path.
/// Translation and interrupt-remapping enable bits are never echoed from GSTS.
fn encode_qi_enable_command(global_status: u32, fault_status: u32) -> Result<u32, VtdError> {
    const GSTS_TES: u32 = 1 << 31;
    const GSTS_IRES: u32 = 1 << 25;
    const GSTS_QIES: u32 = 1 << 26;
    const FSTS_QI_ERROR: u32 = (1 << 4) | (1 << 6);

    if global_status & (GSTS_TES | GSTS_IRES | GSTS_QIES) != 0 || fault_status & FSTS_QI_ERROR != 0
    {
        return Err(VtdError::QiHardwareBusy);
    }
    Ok(1 << 26)
}

/// Accepts only a QI enable transition. TES and IRES must remain disabled.
fn validate_qi_enable_result(before: u32, after: u32, fault_status: u32) -> Result<(), VtdError> {
    const GSTS_TES: u32 = 1 << 31;
    const GSTS_IRES: u32 = 1 << 25;
    const GSTS_QIES: u32 = 1 << 26;
    const FSTS_QI_ERROR: u32 = (1 << 4) | (1 << 6);

    if before & (GSTS_TES | GSTS_IRES | GSTS_QIES) != 0
        || after & GSTS_QIES == 0
        || after & (GSTS_TES | GSTS_IRES) != 0
        || fault_status & FSTS_QI_ERROR != 0
    {
        return Err(VtdError::QiHardwareBusy);
    }
    Ok(())
}

fn prepare_qi_queues(summary: &mut VtdSummary, host_address_width: u8) -> Result<(), VtdError> {
    let address_width = host_address_width.min(52);
    let address_limit = 1_u64
        .checked_shl(u32::from(address_width))
        .ok_or(VtdError::TableAddressWidth)?;
    for unit_index in 0..summary.unit_count {
        if !summary.units[unit_index].capabilities.queued_invalidation {
            continue;
        }
        let queue_physical = crate::pmm::allocate_zeroed_frame_below(address_limit)
            .map_err(VtdError::Pmm)?
            .ok_or(VtdError::TableAllocation)?;
        if let Err(error) = crate::pmm::pin_frame(queue_physical) {
            let _ = release_vtd_frame(queue_physical);
            return Err(VtdError::Pmm(error));
        }
        if let Err(error) = validate_qi_queue_address(queue_physical, address_width) {
            let _ = release_vtd_frame(queue_physical);
            return Err(error);
        }

        let completion_physical = match crate::pmm::allocate_zeroed_frame_below(address_limit) {
            Ok(Some(physical)) => physical,
            Ok(None) => {
                let _ = release_vtd_frame(queue_physical);
                return Err(VtdError::TableAllocation);
            }
            Err(error) => {
                let _ = release_vtd_frame(queue_physical);
                return Err(VtdError::Pmm(error));
            }
        };
        if let Err(error) = crate::pmm::pin_frame(completion_physical) {
            let _ = release_vtd_frame(completion_physical);
            let _ = release_vtd_frame(queue_physical);
            return Err(VtdError::Pmm(error));
        }
        if let Err(error) = validate_qi_queue_address(completion_physical, address_width) {
            let _ = release_vtd_frame(completion_physical);
            let _ = release_vtd_frame(queue_physical);
            return Err(error);
        }

        let completion_virtual =
            match crate::hhdm::physical_range_to_virtual(completion_physical, PAGE_SIZE) {
                Ok(address) => address as *mut u32,
                Err(error) => {
                    let _ = release_vtd_frame(completion_physical);
                    let _ = release_vtd_frame(queue_physical);
                    return Err(VtdError::Hhdm(error));
                }
            };
        // SAFETY: The freshly allocated completion page is exclusively owned by
        // this VT-d unit and is not visible to hardware while QI remains disabled.
        unsafe {
            ptr::write_volatile(completion_virtual, QI_COMPLETION_STATUS_PENDING);
            core::sync::atomic::fence(Ordering::Release);
        }
        // SAFETY: Read back the status word in the exclusively owned page.
        if unsafe { ptr::read_volatile(completion_virtual) } != QI_COMPLETION_STATUS_PENDING {
            let _ = release_vtd_frame(completion_physical);
            let _ = release_vtd_frame(queue_physical);
            return Err(VtdError::TableAllocation);
        }

        VTD_QI_QUEUES[unit_index].store(queue_physical, Ordering::Release);
        summary.units[unit_index].qi_queue_physical = queue_physical;
        summary.units[unit_index].qi_queue_entries = QI_QUEUE_ENTRIES;
        summary.units[unit_index].qi_completion_physical = completion_physical;
    }
    Ok(())
}

const SECOND_LEVEL_READ: u64 = 1 << 0;
const SECOND_LEVEL_WRITE: u64 = 1 << 1;
const SECOND_LEVEL_PERMISSION_MASK: u64 = SECOND_LEVEL_READ | SECOND_LEVEL_WRITE;

/// Encodes a 4 KiB VT-d second-level leaf. Execute permission is deliberately
/// left clear for device DMA mappings.
fn encode_second_level_leaf(
    physical: u64,
    host_address_width: u8,
    readable: bool,
    writable: bool,
) -> Result<u64, VtdError> {
    if !(39..=52).contains(&host_address_width)
        || physical == 0
        || physical & PAGE_MASK != 0
        || (!readable && !writable)
    {
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    let limit = 1_u64
        .checked_shl(u32::from(host_address_width))
        .ok_or(VtdError::InvalidSecondLevelEntry)?;
    if physical >= limit {
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    let mut entry = physical;
    if readable {
        entry |= SECOND_LEVEL_READ;
    }
    if writable {
        entry |= SECOND_LEVEL_WRITE;
    }
    validate_second_level_leaf(entry, host_address_width)?;
    Ok(entry)
}

fn validate_second_level_leaf(entry: u64, host_address_width: u8) -> Result<(), VtdError> {
    if !(39..=52).contains(&host_address_width) {
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    let limit = 1_u64
        .checked_shl(u32::from(host_address_width))
        .ok_or(VtdError::InvalidSecondLevelEntry)?;
    let address_mask = (limit - 1) & !PAGE_MASK;
    if entry & !(address_mask | SECOND_LEVEL_PERMISSION_MASK) != 0
        || entry & SECOND_LEVEL_PERMISSION_MASK == 0
    {
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    Ok(())
}

/// Encodes a non-leaf second-level entry pointing to a lower-level table.
/// Read and write are both enabled here so the leaf entry remains the
/// authority for the effective DMA permissions.
fn encode_second_level_table_pointer(
    physical: u64,
    host_address_width: u8,
) -> Result<u64, VtdError> {
    if !(39..=52).contains(&host_address_width) || physical == 0 || physical & PAGE_MASK != 0 {
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    let limit = 1_u64
        .checked_shl(u32::from(host_address_width))
        .ok_or(VtdError::InvalidSecondLevelEntry)?;
    if physical >= limit {
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    let entry = physical | SECOND_LEVEL_PERMISSION_MASK;
    validate_second_level_table_pointer(entry, host_address_width)?;
    Ok(entry)
}

fn validate_second_level_table_pointer(entry: u64, host_address_width: u8) -> Result<(), VtdError> {
    if !(39..=52).contains(&host_address_width) {
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    let limit = 1_u64
        .checked_shl(u32::from(host_address_width))
        .ok_or(VtdError::InvalidSecondLevelEntry)?;
    let address_mask = (limit - 1) & !PAGE_MASK;
    if entry & !(address_mask | SECOND_LEVEL_PERMISSION_MASK) != 0
        || entry & SECOND_LEVEL_PERMISSION_MASK != SECOND_LEVEL_PERMISSION_MASK
    {
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    Ok(())
}

fn second_level_page_walk_levels(address_width: u8) -> Result<u8, VtdError> {
    match address_width {
        1 => Ok(3),
        2 => Ok(4),
        3 => Ok(5),
        _ => Err(VtdError::InvalidCapabilities),
    }
}

/// Returns the 9-bit index for one level, counting level 1 from the 4-KiB leaf.
fn second_level_table_index(
    io_virtual_address: u64,
    address_width: u8,
    level_from_leaf: u8,
) -> Result<usize, VtdError> {
    let levels = second_level_page_walk_levels(address_width)?;
    if level_from_leaf == 0 || level_from_leaf > levels {
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    let address_bits = 12_u32 + 9_u32 * u32::from(levels);
    let address_limit = 1_u64
        .checked_shl(address_bits)
        .ok_or(VtdError::InvalidSecondLevelEntry)?;
    if io_virtual_address >= address_limit {
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    let shift = 12_u32 + 9_u32 * u32::from(level_from_leaf - 1);
    Ok(((io_virtual_address >> shift) & 0x1ff) as usize)
}

/// Resolves an IOVA into page-table indices ordered from root to leaf.
/// Unused entries in the fixed-size array remain zero.
fn second_level_table_path(
    io_virtual_address: u64,
    address_width: u8,
) -> Result<([usize; 5], u8), VtdError> {
    let levels = second_level_page_walk_levels(address_width)?;
    let mut indices = [0_usize; 5];
    for depth in 0..levels {
        let level_from_leaf = levels - depth;
        indices[usize::from(depth)] =
            second_level_table_index(io_virtual_address, address_width, level_from_leaf)?;
    }
    Ok((indices, levels))
}

/// Records ownership of a second-level page before it can be linked into a table.
fn register_second_level_table_page(
    unit_index: usize,
    domain_index: usize,
    physical: u64,
) -> Result<(), VtdError> {
    if physical == 0 || physical & PAGE_MASK != 0 {
        return Err(VtdError::TableAddressWidth);
    }
    let pages = VTD_SECOND_LEVEL_TABLE_PAGES
        .get(unit_index)
        .and_then(|domains| domains.get(domain_index))
        .ok_or(VtdError::DomainRegistryFull)?;
    for slot in pages {
        let current = slot.load(Ordering::Acquire);
        if current == physical {
            return Err(VtdError::TableAllocation);
        }
    }
    for slot in pages {
        if slot
            .compare_exchange(0, physical, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return Ok(());
        }
    }
    Err(VtdError::DomainRegistryFull)
}

/// Removes a page from the ownership registry after a failed publication.
fn unregister_second_level_table_page(
    unit_index: usize,
    domain_index: usize,
    physical: u64,
) -> Result<(), VtdError> {
    let pages = VTD_SECOND_LEVEL_TABLE_PAGES
        .get(unit_index)
        .and_then(|domains| domains.get(domain_index))
        .ok_or(VtdError::DomainRegistryFull)?;
    for slot in pages {
        if slot
            .compare_exchange(physical, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return Ok(());
        }
    }
    Err(VtdError::TableAllocation)
}

/// Ensures every non-leaf table on an IOVA path exists.
///
/// Newly allocated pages are registered before any parent entry is published.
/// If allocation, registration, or read-back fails, published links are cleared
/// in reverse order and every page allocated by this call is released.
fn ensure_second_level_path(
    unit_index: usize,
    domain_index: usize,
    io_virtual_address: u64,
    address_width: u8,
    host_address_width: u8,
) -> Result<usize, VtdError> {
    let (indices, levels) = second_level_table_path(io_virtual_address, address_width)?;
    let physical_limit = 1_u64
        .checked_shl(u32::from(host_address_width.min(52)))
        .ok_or(VtdError::TableAddressWidth)?;
    let root = VTD_SECOND_LEVEL_ROOTS
        .get(unit_index)
        .and_then(|roots| roots.get(domain_index))
        .ok_or(VtdError::DomainRegistryFull)?
        .load(Ordering::Acquire);
    if root == 0 || root & PAGE_MASK != 0 {
        return Err(VtdError::TableAllocation);
    }

    let mut new_pages = [0_u64; 4];
    let mut new_page_count = 0_usize;
    let mut parent_pages = [0_u64; 4];
    let mut parent_indices = [0_usize; 4];
    let mut child_pages = [0_u64; 4];
    let mut published_count = 0_usize;
    let mut parent_physical = root;

    for depth in 0..usize::from(levels - 1) {
        let parent_virtual =
            match crate::hhdm::physical_range_to_virtual(parent_physical, PAGE_SIZE) {
                Ok(address) => address as *mut u64,
                Err(error) => {
                    rollback_second_level_path(
                        unit_index,
                        domain_index,
                        &new_pages,
                        new_page_count,
                        &parent_pages,
                        &parent_indices,
                        published_count,
                    );
                    return Err(VtdError::Hhdm(error));
                }
            };
        let index = indices[depth];
        // SAFETY: The parent page is owned by this inactive domain hierarchy.
        let existing = unsafe { ptr::read_volatile(parent_virtual.add(index)) };
        if existing != 0 {
            if validate_second_level_table_pointer(existing, host_address_width).is_err() {
                rollback_second_level_path(
                    unit_index,
                    domain_index,
                    &new_pages,
                    new_page_count,
                    &parent_pages,
                    &parent_indices,
                    published_count,
                );
                return Err(VtdError::InvalidSecondLevelEntry);
            }
            let child = existing & !PAGE_MASK;
            let owned = VTD_SECOND_LEVEL_TABLE_PAGES
                .get(unit_index)
                .and_then(|domains| domains.get(domain_index))
                .is_some_and(|pages| {
                    pages
                        .iter()
                        .any(|page| page.load(Ordering::Acquire) == child)
                });
            if !owned {
                rollback_second_level_path(
                    unit_index,
                    domain_index,
                    &new_pages,
                    new_page_count,
                    &parent_pages,
                    &parent_indices,
                    published_count,
                );
                return Err(VtdError::TableAllocation);
            }
            parent_physical = child;
            continue;
        }

        let child = match crate::pmm::allocate_zeroed_frame_below(physical_limit) {
            Ok(Some(value)) => value,
            Ok(None) => {
                rollback_second_level_path(
                    unit_index,
                    domain_index,
                    &new_pages,
                    new_page_count,
                    &parent_pages,
                    &parent_indices,
                    published_count,
                );
                return Err(VtdError::TableAllocation);
            }
            Err(error) => {
                rollback_second_level_path(
                    unit_index,
                    domain_index,
                    &new_pages,
                    new_page_count,
                    &parent_pages,
                    &parent_indices,
                    published_count,
                );
                return Err(VtdError::Pmm(error));
            }
        };
        if let Err(error) = crate::pmm::pin_frame(child) {
            let _ = release_vtd_frame(child);
            rollback_second_level_path(
                unit_index,
                domain_index,
                &new_pages,
                new_page_count,
                &parent_pages,
                &parent_indices,
                published_count,
            );
            return Err(VtdError::Pmm(error));
        }
        if child == 0 || child & PAGE_MASK != 0 || child >= physical_limit {
            let _ = release_vtd_frame(child);
            rollback_second_level_path(
                unit_index,
                domain_index,
                &new_pages,
                new_page_count,
                &parent_pages,
                &parent_indices,
                published_count,
            );
            return Err(VtdError::TableAddressWidth);
        }
        let child_virtual = match crate::hhdm::physical_range_to_virtual(child, PAGE_SIZE) {
            Ok(address) => address as *const u64,
            Err(error) => {
                let _ = release_vtd_frame(child);
                rollback_second_level_path(
                    unit_index,
                    domain_index,
                    &new_pages,
                    new_page_count,
                    &parent_pages,
                    &parent_indices,
                    published_count,
                );
                return Err(VtdError::Hhdm(error));
            }
        };
        let zeroed = (0..(PAGE_SIZE as usize / core::mem::size_of::<u64>()))
            .all(|entry| unsafe { ptr::read_volatile(child_virtual.add(entry)) } == 0);
        if !zeroed {
            let _ = release_vtd_frame(child);
            rollback_second_level_path(
                unit_index,
                domain_index,
                &new_pages,
                new_page_count,
                &parent_pages,
                &parent_indices,
                published_count,
            );
            return Err(VtdError::TableAllocation);
        }
        if let Err(error) = register_second_level_table_page(unit_index, domain_index, child) {
            let _ = release_vtd_frame(child);
            rollback_second_level_path(
                unit_index,
                domain_index,
                &new_pages,
                new_page_count,
                &parent_pages,
                &parent_indices,
                published_count,
            );
            return Err(error);
        }

        new_pages[new_page_count] = child;
        parent_pages[new_page_count] = parent_physical;
        parent_indices[new_page_count] = index;
        child_pages[new_page_count] = child;
        new_page_count += 1;
        parent_physical = child;
    }

    for index in 0..new_page_count {
        let parent_virtual =
            match crate::hhdm::physical_range_to_virtual(parent_pages[index], PAGE_SIZE) {
                Ok(address) => address as *mut u64,
                Err(error) => {
                    rollback_second_level_path(
                        unit_index,
                        domain_index,
                        &new_pages,
                        new_page_count,
                        &parent_pages,
                        &parent_indices,
                        published_count,
                    );
                    return Err(VtdError::Hhdm(error));
                }
            };
        let entry = match encode_second_level_table_pointer(child_pages[index], host_address_width)
        {
            Ok(value) => value,
            Err(error) => {
                rollback_second_level_path(
                    unit_index,
                    domain_index,
                    &new_pages,
                    new_page_count,
                    &parent_pages,
                    &parent_indices,
                    published_count,
                );
                return Err(error);
            }
        };
        // SAFETY: Parent and child pages are exclusively owned and remain inactive.
        unsafe { ptr::write_volatile(parent_virtual.add(parent_indices[index]), entry) };
        // SAFETY: Read back the entry just written to this owned inactive page.
        if unsafe { ptr::read_volatile(parent_virtual.add(parent_indices[index])) } != entry {
            rollback_second_level_path(
                unit_index,
                domain_index,
                &new_pages,
                new_page_count,
                &parent_pages,
                &parent_indices,
                published_count + 1,
            );
            return Err(VtdError::TableAllocation);
        }
        published_count += 1;
    }

    Ok(indices[usize::from(levels - 1)])
}

struct DmaMappingGuard;

struct QiSubmissionGuard;

impl QiSubmissionGuard {
    fn acquire() -> Self {
        while VTD_QI_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self
    }
}

impl Drop for QiSubmissionGuard {
    fn drop(&mut self) {
        VTD_QI_LOCK.store(false, Ordering::Release);
    }
}

impl DmaMappingGuard {
    fn acquire() -> Self {
        while VTD_DMA_MAPPING_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self
    }
}

impl Drop for DmaMappingGuard {
    fn drop(&mut self) {
        VTD_DMA_MAPPING_LOCK.store(false, Ordering::Release);
    }
}

/// Finds a free registry slot while rejecting physical-frame aliases.
/// The caller must hold DmaMappingGuard while using the returned slot.
fn find_dma_mapping_slot(physical_address: u64) -> Result<usize, VtdError> {
    if physical_address == 0 || physical_address & PAGE_MASK != 0 {
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    let mut free_slot = None;
    for (index, record) in VTD_DMA_MAPPINGS.iter().enumerate() {
        let current = record.load(Ordering::Acquire);
        if current == physical_address {
            return Err(VtdError::DmaMappingExists);
        }
        if current == 0 && free_slot.is_none() {
            free_slot = Some(index);
        }
    }
    free_slot.ok_or(VtdError::DmaMappingRegistryFull)
}

fn dma_mapping_domain_key(unit_index: usize, domain_id: u16) -> u64 {
    ((unit_index as u64) << 32) | u64::from(domain_id)
}

fn find_dma_mapping_entry_for_iova(
    unit_index: usize,
    domain_id: u16,
    io_virtual_address: u64,
) -> Result<usize, VtdError> {
    find_dma_mapping_entry_for_iova_in(
        &VTD_DMA_MAPPINGS,
        &VTD_DMA_MAPPING_IOVAS,
        &VTD_DMA_MAPPING_DOMAINS,
        unit_index,
        domain_id,
        io_virtual_address,
    )
}

fn find_dma_mapping_entry_for_iova_in(
    physical_records: &[AtomicU64; MAX_DMA_MAPPINGS],
    iova_records: &[AtomicU64; MAX_DMA_MAPPINGS],
    domain_records: &[AtomicU64; MAX_DMA_MAPPINGS],
    unit_index: usize,
    domain_id: u16,
    io_virtual_address: u64,
) -> Result<usize, VtdError> {
    let domain_key = dma_mapping_domain_key(unit_index, domain_id);
    physical_records
        .iter()
        .enumerate()
        .find(|(index, physical)| {
            physical.load(Ordering::Acquire) != 0
                && iova_records[*index].load(Ordering::Relaxed) == io_virtual_address
                && domain_records[*index].load(Ordering::Relaxed) == domain_key
        })
        .map(|(index, _)| index)
        .ok_or(VtdError::DmaMappingMissing)
}

fn dma_mapping_registry_self_check() -> bool {
    let records: [AtomicU64; MAX_DMA_MAPPINGS] = [const { AtomicU64::new(0) }; MAX_DMA_MAPPINGS];
    let first = find_dma_mapping_slot_in(&records, 0x1000);
    if first != Ok(0) {
        return false;
    }
    records[0].store(0x1000, Ordering::Release);
    if find_dma_mapping_slot_in(&records, 0x1000) != Err(VtdError::DmaMappingExists)
        || find_dma_mapping_slot_in(&records, 0x2000) != Ok(1)
    {
        return false;
    }
    for (index, record) in records.iter().enumerate().skip(1) {
        record.store((index as u64 + 1) * PAGE_SIZE, Ordering::Release);
    }
    let iovas: [AtomicU64; MAX_DMA_MAPPINGS] = [const { AtomicU64::new(0) }; MAX_DMA_MAPPINGS];
    let domains: [AtomicU64; MAX_DMA_MAPPINGS] = [const { AtomicU64::new(0) }; MAX_DMA_MAPPINGS];
    iovas[0].store(0x4000, Ordering::Relaxed);
    domains[0].store(dma_mapping_domain_key(2, 7), Ordering::Relaxed);
    find_dma_mapping_slot_in(&records, 0x20_0000) == Err(VtdError::DmaMappingRegistryFull)
        && find_dma_mapping_entry_in(&records, 0x1000) == Ok(0)
        && find_dma_mapping_entry_in(&records, 0xdead_0000) == Err(VtdError::DmaMappingMissing)
        && find_dma_mapping_entry_for_iova_in(&records, &iovas, &domains, 2, 7, 0x4000) == Ok(0)
        && find_dma_mapping_entry_for_iova_in(&records, &iovas, &domains, 2, 8, 0x4000).is_err()
        && find_dma_mapping_entry_for_iova_in(&records, &iovas, &domains, 3, 7, 0x4000).is_err()
        && find_dma_mapping_entry_for_iova_in(&records, &iovas, &domains, 2, 7, 0x5000).is_err()
        && find_dma_mapping_slot_in(&records, 0).is_err()
        && find_dma_mapping_slot_in(&records, 0x1001).is_err()
}

fn find_dma_mapping_slot_in(
    records: &[AtomicU64; MAX_DMA_MAPPINGS],
    physical_address: u64,
) -> Result<usize, VtdError> {
    if physical_address == 0 || physical_address & PAGE_MASK != 0 {
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    let mut free_slot = None;
    for (index, record) in records.iter().enumerate() {
        let current = record.load(Ordering::Acquire);
        if current == physical_address {
            return Err(VtdError::DmaMappingExists);
        }
        if current == 0 && free_slot.is_none() {
            free_slot = Some(index);
        }
    }
    free_slot.ok_or(VtdError::DmaMappingRegistryFull)
}

fn find_dma_mapping_entry_in(
    records: &[AtomicU64; MAX_DMA_MAPPINGS],
    physical_address: u64,
) -> Result<usize, VtdError> {
    records
        .iter()
        .position(|record| record.load(Ordering::Acquire) == physical_address)
        .ok_or(VtdError::DmaMappingMissing)
}

/// Resolves a leaf slot and verifies that every traversed table belongs to the domain.
fn second_level_leaf_slot(
    unit_index: usize,
    domain_index: usize,
    io_virtual_address: u64,
    address_width: u8,
    host_address_width: u8,
) -> Result<*mut u64, VtdError> {
    let (indices, levels) = second_level_table_path(io_virtual_address, address_width)?;
    let root = VTD_SECOND_LEVEL_ROOTS
        .get(unit_index)
        .and_then(|roots| roots.get(domain_index))
        .ok_or(VtdError::DomainRegistryFull)?
        .load(Ordering::Acquire);
    if root == 0 || root & PAGE_MASK != 0 {
        return Err(VtdError::TableAllocation);
    }

    let mut table_physical = root;
    for depth in 0..usize::from(levels - 1) {
        let table_virtual = crate::hhdm::physical_range_to_virtual(table_physical, PAGE_SIZE)
            .map_err(VtdError::Hhdm)? as *const u64;
        // SAFETY: This page is the domain root or a validated owned child table.
        let entry = unsafe { ptr::read_volatile(table_virtual.add(indices[depth])) };
        validate_second_level_table_pointer(entry, host_address_width)?;
        let child = entry & !PAGE_MASK;
        let owned = VTD_SECOND_LEVEL_TABLE_PAGES
            .get(unit_index)
            .and_then(|domains| domains.get(domain_index))
            .is_some_and(|pages| {
                pages
                    .iter()
                    .any(|page| page.load(Ordering::Acquire) == child)
            });
        if !owned {
            return Err(VtdError::TableAllocation);
        }
        table_physical = child;
    }

    let leaf_virtual = crate::hhdm::physical_range_to_virtual(table_physical, PAGE_SIZE)
        .map_err(VtdError::Hhdm)? as *mut u64;
    // SAFETY: The leaf table was reached only through domain-owned table links.
    Ok(unsafe { leaf_virtual.add(indices[usize::from(levels - 1)]) })
}

/// Stages one 4 KiB DMA page in a reserved, non-present device domain.
///
/// This only prepares the second-level page tables. Device contexts remain
/// non-present, so the device cannot use the mapping until a separately
/// verified activation and invalidation path is implemented. The caller must
/// keep the physical frame allocated and pinned for the entire mapping lifetime.
pub fn stage_dma_page_mapping(
    unit_index: usize,
    domain_id: u16,
    io_virtual_address: u64,
    physical_address: u64,
    address_width: u8,
    host_address_width: u8,
    readable: bool,
    writable: bool,
) -> Result<(), VtdError> {
    if !VTD_INITIALIZED.load(Ordering::Acquire)
        || domain_id == 0
        || io_virtual_address == 0
        || io_virtual_address & PAGE_MASK != 0
        || physical_address == 0
        || physical_address & PAGE_MASK != 0
    {
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    let domain_index = usize::from(domain_id - 1);
    let record = VTD_DEVICE_DOMAINS
        .get(unit_index)
        .and_then(|domains| domains.get(domain_index))
        .ok_or(VtdError::DomainRegistryFull)?;
    if record.load(Ordering::Acquire) == 0
        || VTD_SECOND_LEVEL_ROOTS[unit_index][domain_index].load(Ordering::Acquire) == 0
        || !VTD_QI_ACTIVE[unit_index].load(Ordering::Acquire)
        || VTD_TRANSLATION_ACTIVE[unit_index].load(Ordering::Acquire)
    {
        return Err(VtdError::DmaDomainUnavailable);
    }
    if !crate::pmm::is_frame_pinned(physical_address).map_err(VtdError::Pmm)? {
        return Err(VtdError::DmaDomainUnavailable);
    }

    let _guard = DmaMappingGuard::acquire();
    if VTD_TRANSLATION_ACTIVE[unit_index].load(Ordering::Acquire) {
        return Err(VtdError::DmaDomainUnavailable);
    }
    if find_dma_mapping_entry_for_iova(unit_index, domain_id, io_virtual_address).is_ok() {
        return Err(VtdError::DmaMappingExists);
    }
    let registry_slot = find_dma_mapping_slot(physical_address)?;
    let leaf_index = ensure_second_level_path(
        unit_index,
        domain_index,
        io_virtual_address,
        address_width,
        host_address_width,
    )?;
    let leaf = second_level_leaf_slot(
        unit_index,
        domain_index,
        io_virtual_address,
        address_width,
        host_address_width,
    )?;
    // SAFETY: The leaf slot belongs to this domain and is serialized by the mapping lock.
    if unsafe { ptr::read_volatile(leaf) } != 0 {
        return Err(VtdError::DmaMappingExists);
    }
    let entry = encode_second_level_leaf(physical_address, host_address_width, readable, writable)?;
    // SAFETY: This mapping is staged under a non-present context; publish only after validation.
    unsafe {
        ptr::write_volatile(leaf, entry);
        core::sync::atomic::fence(Ordering::Release);
    }
    // SAFETY: Verify the exact leaf value after publication.
    if unsafe { ptr::read_volatile(leaf) } != entry {
        // SAFETY: The device context is non-present, so no hardware walker can consume this slot.
        unsafe { ptr::write_volatile(leaf, 0) };
        if unsafe { ptr::read_volatile(leaf) } != 0 {
            return Err(VtdError::TableAllocation);
        }
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    VTD_DMA_MAPPING_IOVAS[registry_slot].store(io_virtual_address, Ordering::Relaxed);
    VTD_DMA_MAPPING_DOMAINS[registry_slot].store(
        dma_mapping_domain_key(unit_index, domain_id),
        Ordering::Relaxed,
    );
    VTD_DMA_MAPPINGS[registry_slot].store(physical_address, Ordering::Release);

    if !VTD_UNIT_COHERENT[unit_index].load(Ordering::Acquire) {
        if let Err(error) = flush_cache_range(leaf as u64, core::mem::size_of::<u64>()) {
            rollback_unpublished_dma_mapping(unit_index, leaf, registry_slot)?;
            return Err(error);
        }
    }
    if let Err(error) = submit_domain_iotlb_invalidation(unit_index, domain_id, true) {
        rollback_unpublished_dma_mapping(unit_index, leaf, registry_slot)?;
        return Err(error);
    }
    let _ = leaf_index;
    Ok(())
}

/// Adds a DMA page to an already active requester domain while the device is
/// hardware-quiesced. The quiescence proof is checked before and after the
/// page-table update and IOTLB completion fence. The caller retains ownership
/// of the pinned frame and must keep it pinned until a separately fenced unmap.
pub fn map_dma_page_after_quiesce(
    token: &crate::ahci::AhciQuiesceToken,
    io_virtual_address: u64,
    physical_address: u64,
    readable: bool,
    writable: bool,
) -> Result<(), VtdError> {
    if !VTD_INITIALIZED.load(Ordering::Acquire)
        || io_virtual_address == 0
        || io_virtual_address & PAGE_MASK != 0
        || physical_address == 0
        || physical_address & PAGE_MASK != 0
        || (!readable && !writable)
        || !token.is_still_quiesced()
    {
        return Err(VtdError::DmaDomainUnavailable);
    }

    let requester = token.requester();
    let (unit_index, domain_id) =
        domain_for_pci_requester(requester).ok_or(VtdError::DmaDomainUnavailable)?;
    let address_width =
        u8::try_from(VTD_SECOND_LEVEL_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire))
            .map_err(|_| VtdError::InvalidCapabilities)?;
    let host_address_width =
        u8::try_from(VTD_HOST_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire))
            .map_err(|_| VtdError::TableAddressWidth)?;
    let domain_index = usize::from(domain_id - 1);

    if !VTD_TRANSLATION_ACTIVE[unit_index].load(Ordering::Acquire)
        || !VTD_QI_ACTIVE[unit_index].load(Ordering::Acquire)
        || VTD_DEVICE_DOMAINS[unit_index][domain_index].load(Ordering::Acquire) == 0
        || VTD_SECOND_LEVEL_ROOTS[unit_index][domain_index].load(Ordering::Acquire) == 0
        || !crate::pmm::is_frame_pinned(physical_address).map_err(VtdError::Pmm)?
        || !token.is_still_quiesced()
    {
        return Err(VtdError::DmaDomainUnavailable);
    }

    let _guard = DmaMappingGuard::acquire();
    if !VTD_TRANSLATION_ACTIVE[unit_index].load(Ordering::Acquire)
        || !VTD_QI_ACTIVE[unit_index].load(Ordering::Acquire)
        || !token.is_still_quiesced()
    {
        return Err(VtdError::DmaDomainUnavailable);
    }
    if find_dma_mapping_entry_for_iova(unit_index, domain_id, io_virtual_address).is_ok() {
        return Err(VtdError::DmaMappingExists);
    }

    let registry_slot = find_dma_mapping_slot(physical_address)?;
    ensure_second_level_path(
        unit_index,
        domain_index,
        io_virtual_address,
        address_width,
        host_address_width,
    )?;
    let leaf = second_level_leaf_slot(
        unit_index,
        domain_index,
        io_virtual_address,
        address_width,
        host_address_width,
    )?;
    // SAFETY: The active domain's pinned page tables are serialized by the
    // DMA mapping guard, and the requester is proven quiescent.
    if unsafe { ptr::read_volatile(leaf) } != 0 {
        return Err(VtdError::DmaMappingExists);
    }
    let entry = encode_second_level_leaf(physical_address, host_address_width, readable, writable)?;
    // SAFETY: The requester remains quiesced while the new leaf is published.
    unsafe {
        ptr::write_volatile(leaf, entry);
        core::sync::atomic::fence(Ordering::Release);
    }
    if unsafe { ptr::read_volatile(leaf) } != entry {
        // Retain the pinned frame and do not recycle a possibly visible table.
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    VTD_DMA_MAPPING_IOVAS[registry_slot].store(io_virtual_address, Ordering::Relaxed);
    VTD_DMA_MAPPING_DOMAINS[registry_slot].store(
        dma_mapping_domain_key(unit_index, domain_id),
        Ordering::Relaxed,
    );
    VTD_DMA_MAPPINGS[registry_slot].store(physical_address, Ordering::Release);

    if !VTD_UNIT_COHERENT[unit_index].load(Ordering::Acquire) {
        flush_cache_range(leaf as u64, core::mem::size_of::<u64>())?;
    }
    // A failed fence leaves the page pinned and registered. Never roll back or
    // free memory while the hardware may retain a translation.
    submit_domain_iotlb_invalidation(unit_index, domain_id, false)?;
    if !token.is_still_quiesced() {
        return Err(VtdError::DmaDomainUnavailable);
    }
    Ok(())
}

/// Maps one explicitly owned, pinned page into an active PCI requester domain.
/// The caller must stop the specific device engine/queue that will use this IOVA
/// and must not expose the new IOVA until this function returns after its IOTLB
/// completion fence. Independent queues belonging to the same PCI requester may
/// remain active; the IOMMU domain is shared by the PCI function.
pub(crate) fn map_dma_page_for_requester(
    requester: crate::pci::PciAddress,
    io_virtual_address: u64,
    physical_address: u64,
    readable: bool,
    writable: bool,
) -> Result<(), VtdError> {
    if !VTD_INITIALIZED.load(Ordering::Acquire)
        || io_virtual_address == 0
        || io_virtual_address & PAGE_MASK != 0
        || physical_address == 0
        || physical_address & PAGE_MASK != 0
        || (!readable && !writable)
    {
        return Err(VtdError::DmaDomainUnavailable);
    }

    let (unit_index, domain_id) =
        domain_for_pci_requester(requester).ok_or(VtdError::DmaDomainUnavailable)?;
    let address_width =
        u8::try_from(VTD_SECOND_LEVEL_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire))
            .map_err(|_| VtdError::InvalidCapabilities)?;
    let host_address_width =
        u8::try_from(VTD_HOST_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire))
            .map_err(|_| VtdError::TableAddressWidth)?;
    let domain_index = usize::from(domain_id - 1);

    if !VTD_TRANSLATION_ACTIVE[unit_index].load(Ordering::Acquire)
        || !VTD_QI_ACTIVE[unit_index].load(Ordering::Acquire)
        || VTD_DEVICE_DOMAINS[unit_index][domain_index].load(Ordering::Acquire) == 0
        || VTD_SECOND_LEVEL_ROOTS[unit_index][domain_index].load(Ordering::Acquire) == 0
        || !crate::pmm::is_frame_pinned(physical_address).map_err(VtdError::Pmm)?
    {
        return Err(VtdError::DmaDomainUnavailable);
    }

    let _guard = DmaMappingGuard::acquire();
    if !VTD_TRANSLATION_ACTIVE[unit_index].load(Ordering::Acquire)
        || !VTD_QI_ACTIVE[unit_index].load(Ordering::Acquire)
    {
        return Err(VtdError::DmaDomainUnavailable);
    }
    if find_dma_mapping_entry_for_iova(unit_index, domain_id, io_virtual_address).is_ok() {
        return Err(VtdError::DmaMappingExists);
    }

    let registry_slot = find_dma_mapping_slot(physical_address)?;
    ensure_second_level_path(
        unit_index,
        domain_index,
        io_virtual_address,
        address_width,
        host_address_width,
    )?;
    let leaf = second_level_leaf_slot(
        unit_index,
        domain_index,
        io_virtual_address,
        address_width,
        host_address_width,
    )?;
    // SAFETY: The active domain's page tables are serialized by the DMA guard.
    if unsafe { ptr::read_volatile(leaf) } != 0 {
        return Err(VtdError::DmaMappingExists);
    }
    let entry = encode_second_level_leaf(physical_address, host_address_width, readable, writable)?;
    // SAFETY: Publish only this pinned page with the caller's exact permissions.
    unsafe {
        ptr::write_volatile(leaf, entry);
        core::sync::atomic::fence(Ordering::Release);
    }
    if unsafe { ptr::read_volatile(leaf) } != entry {
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    VTD_DMA_MAPPING_IOVAS[registry_slot].store(io_virtual_address, Ordering::Relaxed);
    VTD_DMA_MAPPING_DOMAINS[registry_slot].store(
        dma_mapping_domain_key(unit_index, domain_id),
        Ordering::Relaxed,
    );
    VTD_DMA_MAPPINGS[registry_slot].store(physical_address, Ordering::Release);

    if !VTD_UNIT_COHERENT[unit_index].load(Ordering::Acquire) {
        flush_cache_range(leaf as u64, core::mem::size_of::<u64>())?;
    }
    submit_domain_iotlb_invalidation(unit_index, domain_id, false)?;
    Ok(())
}
/// Removes a newly staged mapping when the requester context is still non-present
/// and translation has not been enabled. The frame remains pinned and owned by
/// the caller. A failed cache flush leaves the registry record intact for diagnosis.
fn rollback_unpublished_dma_mapping(
    unit_index: usize,
    leaf: *mut u64,
    registry_slot: usize,
) -> Result<(), VtdError> {
    if VTD_TRANSLATION_ACTIVE
        .get(unit_index)
        .ok_or(VtdError::DmaDomainUnavailable)?
        .load(Ordering::Acquire)
    {
        return Err(VtdError::DmaDomainUnavailable);
    }

    // SAFETY: This mapping is not reachable from a present requester context.
    unsafe {
        ptr::write_volatile(leaf, 0);
        core::sync::atomic::fence(Ordering::SeqCst);
    }
    // SAFETY: Verify that the staged leaf is no longer published.
    if unsafe { ptr::read_volatile(leaf) } != 0 {
        return Err(VtdError::TableAllocation);
    }
    if !VTD_UNIT_COHERENT[unit_index].load(Ordering::Acquire) {
        flush_cache_range(leaf as u64, core::mem::size_of::<u64>())?;
    }

    VTD_DMA_MAPPINGS[registry_slot].store(0, Ordering::Release);
    VTD_DMA_MAPPING_IOVAS[registry_slot].store(0, Ordering::Relaxed);
    VTD_DMA_MAPPING_DOMAINS[registry_slot].store(0, Ordering::Relaxed);
    Ok(())
}

/// Stages all four pinned AHCI DMA pages in the requester's reserved domain.
/// The pages use identity IOVAs and remain inaccessible until a Present context
/// is installed and the translation engine is explicitly activated.
pub fn stage_requester_dma_pages(
    requester: crate::pci::PciAddress,
    pages: [(u64, bool, bool); 4],
) -> Result<bool, VtdError> {
    if !VTD_INITIALIZED.load(Ordering::Acquire) {
        return Ok(false);
    }
    let (unit_index, domain_id) =
        domain_for_pci_requester(requester).ok_or(VtdError::DmaDomainUnavailable)?;
    let address_width =
        u8::try_from(VTD_SECOND_LEVEL_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire))
            .map_err(|_| VtdError::InvalidCapabilities)?;
    let host_address_width =
        u8::try_from(VTD_HOST_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire))
            .map_err(|_| VtdError::TableAddressWidth)?;

    let mut staged = 0_usize;
    while staged < pages.len() {
        let (physical, readable, writable) = pages[staged];
        if let Err(error) = stage_dma_page_mapping(
            unit_index,
            domain_id,
            physical,
            physical,
            address_width,
            host_address_width,
            readable,
            writable,
        ) {
            while staged > 0 {
                staged -= 1;
                let rollback = remove_staged_dma_page_mapping(
                    unit_index,
                    domain_id,
                    pages[staged].0,
                    address_width,
                    host_address_width,
                );
                if rollback.is_err() {
                    return Err(VtdError::TableAllocation);
                }
            }
            return Err(error);
        }
        staged += 1;
    }
    Ok(true)
}
/// Removes one staged 4 KiB DMA page from a non-present device domain.
///
/// Because the context is deliberately non-present, no device transaction can
/// be in flight through this mapping. The leaf is cleared and the domain IOTLB
/// completion is verified before the mapping record is removed. The returned
/// frame remains pinned; its owner releases the pin after all references end.
/// Removes a staged mapping only while its device context is non-present.
pub fn remove_staged_dma_page_mapping(
    unit_index: usize,
    domain_id: u16,
    io_virtual_address: u64,
    address_width: u8,
    host_address_width: u8,
) -> Result<u64, VtdError> {
    remove_staged_dma_page_mapping_inner(
        unit_index,
        domain_id,
        io_virtual_address,
        address_width,
        host_address_width,
        false,
        false,
        None,
    )
}

/// Revokes one AHCI requester context after a fresh hardware quiescence check,
/// then removes its mapping. The proof is bound to the requester's BDF and
/// revalidated both before context revocation and before frame ownership changes.
pub fn remove_dma_page_mapping_after_quiesce(
    token: &crate::ahci::AhciQuiesceToken,
    unit_index: usize,
    domain_id: u16,
    io_virtual_address: u64,
    address_width: u8,
    host_address_width: u8,
) -> Result<u64, VtdError> {
    let _guard = DmaMappingGuard::acquire();
    if !token.is_still_quiesced() {
        return Err(VtdError::DmaDomainUnavailable);
    }
    let address = token.requester();
    let owner = domain_for_pci_requester(address).ok_or(VtdError::DmaDomainUnavailable)?;
    if owner != (unit_index, domain_id) {
        return Err(VtdError::DmaDomainUnavailable);
    }

    revoke_requester_context_locked(token, unit_index, domain_id)?;
    if !token.is_still_quiesced() {
        return Err(VtdError::DmaDomainUnavailable);
    }
    remove_staged_dma_page_mapping_inner(
        unit_index,
        domain_id,
        io_virtual_address,
        address_width,
        host_address_width,
        true,
        true,
        Some(token),
    )
}

/// Removes every supplied requester IOVA after hardware quiescence.
/// The requester context is revoked once, then each leaf is cleared and fenced.
/// Returned mappings no longer reference device-visible frames; callers must
/// still retain their PMM pins until they have completed all CPU-side use.
pub fn teardown_requester_dma_mappings_after_quiesce(
    token: &crate::ahci::AhciQuiesceToken,
    io_virtual_addresses: &[u64],
) -> Result<usize, VtdError> {
    if !token.is_still_quiesced() {
        return Err(VtdError::DmaDomainUnavailable);
    }
    if io_virtual_addresses.is_empty() || !VTD_INITIALIZED.load(Ordering::Acquire) {
        return Err(VtdError::DmaDomainUnavailable);
    }

    let _guard = DmaMappingGuard::acquire();
    let requester = token.requester();
    let (unit_index, domain_id) =
        domain_for_pci_requester(requester).ok_or(VtdError::DmaDomainUnavailable)?;
    if !VTD_TRANSLATION_ACTIVE[unit_index].load(Ordering::Acquire)
        || !VTD_QI_ACTIVE[unit_index].load(Ordering::Acquire)
    {
        return Err(VtdError::DmaDomainUnavailable);
    }
    let address_width =
        u8::try_from(VTD_SECOND_LEVEL_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire))
            .map_err(|_| VtdError::InvalidCapabilities)?;
    let host_address_width =
        u8::try_from(VTD_HOST_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire))
            .map_err(|_| VtdError::TableAddressWidth)?;

    if VTD_TRANSLATION_ACTIVE[unit_index].load(Ordering::Acquire) {
        revoke_requester_context_locked(token, unit_index, domain_id)?;
    }

    let mut removed = 0_usize;
    for (index, io_virtual_address) in io_virtual_addresses.iter().copied().enumerate() {
        if io_virtual_address == 0
            || io_virtual_address & PAGE_MASK != 0
            || io_virtual_addresses[..index].contains(&io_virtual_address)
        {
            return Err(VtdError::InvalidSecondLevelEntry);
        }
        let _physical_address = remove_staged_dma_page_mapping_inner(
            unit_index,
            domain_id,
            io_virtual_address,
            address_width,
            host_address_width,
            true,
            true,
            Some(token),
        )?;
        removed = removed
            .checked_add(1)
            .ok_or(VtdError::DmaMappingRegistryFull)?;
    }

    if removed != io_virtual_addresses.len() || !token.is_still_quiesced() {
        return Err(VtdError::DmaDomainUnavailable);
    }
    Ok(removed)
}

/// Consumes an AHCI hardware-quiescence proof and invalidates its requester
/// context and domain IOTLB before the caller may retire any associated DMA state.
/// No VT-d state is touched when this kernel did not initialize a remapping unit.
pub fn revoke_requester_context_after_quiesce(
    token: &crate::ahci::AhciQuiesceToken,
) -> Result<bool, VtdError> {
    if !token.is_still_quiesced() {
        return Err(VtdError::DmaDomainUnavailable);
    }
    if !VTD_INITIALIZED.load(Ordering::Acquire) {
        return Ok(false);
    }
    let _guard = DmaMappingGuard::acquire();
    let address = token.requester();
    let (unit_index, domain_id) =
        domain_for_pci_requester(address).ok_or(VtdError::DmaDomainUnavailable)?;
    revoke_requester_context_locked(token, unit_index, domain_id)?;
    Ok(true)
}

fn revoke_requester_context_locked(
    token: &crate::ahci::AhciQuiesceToken,
    unit_index: usize,
    domain_id: u16,
) -> Result<(), VtdError> {
    if !token.is_still_quiesced()
        || !VTD_QI_ACTIVE
            .get(unit_index)
            .ok_or(VtdError::DmaDomainUnavailable)?
            .load(Ordering::Acquire)
    {
        return Err(VtdError::DmaDomainUnavailable);
    }
    let address = token.requester();
    let context_physical = VTD_CONTEXT_TABLES
        .get(unit_index)
        .and_then(|tables| tables.get(usize::from(address.bus)))
        .ok_or(VtdError::ContextTableMissing)?
        .load(Ordering::Acquire);
    if context_physical == 0 {
        return Err(VtdError::ContextTableMissing);
    }
    let context_virtual = crate::hhdm::physical_range_to_virtual(context_physical, PAGE_SIZE)
        .map_err(VtdError::Hhdm)? as *mut u64;
    let entry_index = usize::from(address.device) * 8 + usize::from(address.function);
    let low_entry = unsafe { context_virtual.add(entry_index * 2) };
    let high_entry = unsafe { context_virtual.add(entry_index * 2 + 1) };
    let expected_high = expected_context_high(
        unit_index,
        address.bus,
        address.device,
        address.function,
        VTD_SECOND_LEVEL_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire) as u8,
    )?;
    if expected_high == 0 {
        return Err(VtdError::ContextTemplateMismatch);
    }

    // SAFETY: The context page is owned by this VT-d unit; access is serialized
    // by the DMA mapping guard while the requester is hardware-quiesced.
    let (low, high) = unsafe {
        (
            ptr::read_volatile(low_entry),
            ptr::read_volatile(high_entry),
        )
    };
    if high != expected_high || (low != 0 && low & 1 == 0) {
        return Err(VtdError::ContextTemplateMismatch);
    }
    if low & 1 != 0 {
        // Clear Present before invalidating context-cache and IOTLB state.
        unsafe {
            ptr::write_volatile(low_entry, 0);
            core::sync::atomic::fence(Ordering::SeqCst);
        }
        if unsafe { ptr::read_volatile(low_entry) } != 0 {
            return Err(VtdError::ContextTemplateMismatch);
        }
        if !VTD_UNIT_COHERENT[unit_index].load(Ordering::Acquire) {
            flush_cache_range(low_entry as u64, core::mem::size_of::<u64>())?;
        }
    }
    submit_domain_iotlb_invalidation(unit_index, domain_id, true)?;
    if !token.is_still_quiesced() {
        return Err(VtdError::DmaDomainUnavailable);
    }
    Ok(())
}

fn remove_staged_dma_page_mapping_inner(
    unit_index: usize,
    domain_id: u16,
    io_virtual_address: u64,
    address_width: u8,
    host_address_width: u8,
    allow_active_translation: bool,
    mapping_guard_held: bool,
    quiesce_token: Option<&crate::ahci::AhciQuiesceToken>,
) -> Result<u64, VtdError> {
    if !VTD_INITIALIZED.load(Ordering::Acquire)
        || domain_id == 0
        || io_virtual_address == 0
        || io_virtual_address & PAGE_MASK != 0
    {
        return Err(VtdError::InvalidSecondLevelEntry);
    }
    let domain_index = usize::from(domain_id - 1);
    let record = VTD_DEVICE_DOMAINS
        .get(unit_index)
        .and_then(|domains| domains.get(domain_index))
        .ok_or(VtdError::DomainRegistryFull)?;
    if record.load(Ordering::Acquire) == 0
        || VTD_SECOND_LEVEL_ROOTS[unit_index][domain_index].load(Ordering::Acquire) == 0
    {
        return Err(VtdError::DmaDomainUnavailable);
    }

    if VTD_TRANSLATION_ACTIVE
        .get(unit_index)
        .ok_or(VtdError::DmaDomainUnavailable)?
        .load(Ordering::Acquire)
        && !allow_active_translation
    {
        return Err(VtdError::DmaDomainUnavailable);
    }
    let _guard = if mapping_guard_held {
        None
    } else {
        Some(DmaMappingGuard::acquire())
    };
    if VTD_TRANSLATION_ACTIVE[unit_index].load(Ordering::Acquire) && !allow_active_translation {
        return Err(VtdError::DmaDomainUnavailable);
    }
    let leaf = second_level_leaf_slot(
        unit_index,
        domain_index,
        io_virtual_address,
        address_width,
        host_address_width,
    )?;
    // SAFETY: The leaf slot belongs to this domain and is serialized by the mapping lock.
    let entry = unsafe { ptr::read_volatile(leaf) };
    let registry_slot = find_dma_mapping_entry_for_iova(unit_index, domain_id, io_virtual_address)?;
    let physical_address = VTD_DMA_MAPPINGS[registry_slot].load(Ordering::Acquire);
    if physical_address == 0 {
        return Err(VtdError::DmaMappingMissing);
    }
    if entry != 0 {
        validate_second_level_leaf(entry, host_address_width)?;
        if entry & !PAGE_MASK != physical_address {
            return Err(VtdError::DmaMappingMissing);
        }
    }
    // SAFETY: The leaf belongs to this domain. Clear it before requesting a
    // domain-wide IOTLB invalidation; retain the pin if the hardware fence fails.
    if entry != 0 {
        unsafe {
            ptr::write_volatile(leaf, 0);
            core::sync::atomic::fence(Ordering::SeqCst);
        }
        if unsafe { ptr::read_volatile(leaf) } != 0 {
            return Err(VtdError::TableAllocation);
        }
    }
    if !VTD_UNIT_COHERENT[unit_index].load(Ordering::Acquire) {
        flush_cache_range(leaf as u64, core::mem::size_of::<u64>())?;
    }
    if VTD_QI_ACTIVE[unit_index].load(Ordering::Acquire) {
        submit_domain_iotlb_invalidation(unit_index, domain_id, false)?;
    } else if VTD_TRANSLATION_ACTIVE[unit_index].load(Ordering::Acquire) {
        return Err(VtdError::DmaDomainUnavailable);
    }
    // Revalidate the hardware proof after the final invalidation fence and
    // before retiring the mapping record or returning its still-pinned frame.
    if quiesce_token.is_some_and(|token| !token.is_still_quiesced()) {
        return Err(VtdError::DmaDomainUnavailable);
    }
    VTD_DMA_MAPPINGS[registry_slot].store(0, Ordering::Release);
    VTD_DMA_MAPPING_IOVAS[registry_slot].store(0, Ordering::Relaxed);
    VTD_DMA_MAPPING_DOMAINS[registry_slot].store(0, Ordering::Relaxed);
    Ok(physical_address)
}

/// Exercises runtime 4-KiB map/unmap operations against a reserved endpoint
/// domain. The device context remains non-present; QI performs real domain
/// invalidations, but no device is authorized to issue DMA.
pub fn runtime_dma_mapping_self_check() -> bool {
    const TEST_IOVA: u64 = 0x0000_0012_3456_7000;

    for unit_index in 0..crate::acpi::MAX_DMAR_UNITS {
        if !VTD_QI_ACTIVE[unit_index].load(Ordering::Acquire) {
            continue;
        }
        let address_width =
            VTD_SECOND_LEVEL_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire) as u8;
        let host_address_width = VTD_HOST_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire) as u8;
        if address_width == 0 || host_address_width == 0 {
            return false;
        }
        let mut tested_domain = false;
        for (domain_index, record) in VTD_DEVICE_DOMAINS[unit_index].iter().enumerate() {
            if record.load(Ordering::Acquire) == 0 {
                continue;
            }
            tested_domain = true;
            let domain_id = (domain_index + 1) as u16;
            let permissions = [(true, false), (false, true), (true, true)];
            for (page_index, (readable, writable)) in permissions.iter().copied().enumerate() {
                let io_virtual_address = TEST_IOVA + ((page_index as u64 + 1) * PAGE_SIZE);
                if !verify_runtime_dma_page(
                    unit_index,
                    domain_id,
                    io_virtual_address,
                    address_width,
                    host_address_width,
                    readable,
                    writable,
                ) {
                    return false;
                }
            }
            return true;
        }
        if tested_domain {
            return false;
        }
    }
    false
}

fn verify_runtime_dma_page(
    unit_index: usize,
    domain_id: u16,
    io_virtual_address: u64,
    address_width: u8,
    host_address_width: u8,
    readable: bool,
    writable: bool,
) -> bool {
    let physical_limit = match 1_u64.checked_shl(u32::from(host_address_width.min(52))) {
        Some(limit) => limit,
        None => return false,
    };
    let physical_address = match crate::pmm::allocate_zeroed_frame_below(physical_limit) {
        Ok(Some(physical)) => physical,
        _ => return false,
    };
    if crate::pmm::pin_frame(physical_address).is_err() {
        let _ = release_vtd_frame(physical_address);
        return false;
    }

    if stage_dma_page_mapping(
        unit_index,
        domain_id,
        io_virtual_address,
        physical_address,
        address_width,
        host_address_width,
        readable,
        writable,
    )
    .is_err()
    {
        match find_dma_mapping_entry_for_iova(unit_index, domain_id, io_virtual_address) {
            Ok(slot) if VTD_DMA_MAPPINGS[slot].load(Ordering::Acquire) == physical_address => {
                let _ = remove_staged_dma_page_mapping(
                    unit_index,
                    domain_id,
                    io_virtual_address,
                    address_width,
                    host_address_width,
                );
                if find_dma_mapping_entry_for_iova(unit_index, domain_id, io_virtual_address)
                    .is_err()
                {
                    let _ = release_vtd_frame(physical_address);
                }
            }
            Ok(_) => {
                let _ = crate::pmm::unpin_frame(physical_address);
                let _ = release_vtd_frame(physical_address);
            }
            Err(_) => {
                let _ = crate::pmm::unpin_frame(physical_address);
                let _ = release_vtd_frame(physical_address);
            }
        }
        return false;
    }

    let leaf = match second_level_leaf_slot(
        unit_index,
        usize::from(domain_id - 1),
        io_virtual_address,
        address_width,
        host_address_width,
    ) {
        Ok(leaf) => leaf,
        Err(_) => {
            let _ = cleanup_runtime_dma_page(
                unit_index,
                domain_id,
                io_virtual_address,
                address_width,
                host_address_width,
            );
            return false;
        }
    };
    let expected =
        match encode_second_level_leaf(physical_address, host_address_width, readable, writable) {
            Ok(entry) => entry,
            Err(_) => {
                let _ = cleanup_runtime_dma_page(
                    unit_index,
                    domain_id,
                    io_virtual_address,
                    address_width,
                    host_address_width,
                );
                return false;
            }
        };
    // SAFETY: The leaf belongs to this inactive domain and the mapping lock
    // has serialized the self-check's map and unmap operations.
    if unsafe { ptr::read_volatile(leaf) } != expected {
        let _ = cleanup_runtime_dma_page(
            unit_index,
            domain_id,
            io_virtual_address,
            address_width,
            host_address_width,
        );
        return false;
    }

    match remove_staged_dma_page_mapping(
        unit_index,
        domain_id,
        io_virtual_address,
        address_width,
        host_address_width,
    ) {
        Ok(removed) if removed == physical_address => release_vtd_frame(physical_address).is_ok(),
        _ => false,
    }
}

fn cleanup_runtime_dma_page(
    unit_index: usize,
    domain_id: u16,
    io_virtual_address: u64,
    address_width: u8,
    host_address_width: u8,
) -> bool {
    match remove_staged_dma_page_mapping(
        unit_index,
        domain_id,
        io_virtual_address,
        address_width,
        host_address_width,
    ) {
        Ok(physical_address) => release_vtd_frame(physical_address).is_ok(),
        Err(_) => false,
    }
}

/// Installs and removes a temporary leaf mapping in an inactive domain.
///
/// The mapped frame is allocated by the PMM and is released only after the
/// leaf entry has been cleared and verified. No device context is made present.
fn verify_second_level_leaf_mapping(
    unit_index: usize,
    domain_index: usize,
    io_virtual_address: u64,
    address_width: u8,
    host_address_width: u8,
) -> Result<(), VtdError> {
    let physical_limit = 1_u64
        .checked_shl(u32::from(host_address_width))
        .ok_or(VtdError::TableAddressWidth)?;
    let physical = crate::pmm::allocate_zeroed_frame_below(physical_limit)
        .map_err(VtdError::Pmm)?
        .ok_or(VtdError::TableAllocation)?;
    let result = (|| {
        let (indices, levels) = second_level_table_path(io_virtual_address, address_width)?;
        let root = VTD_SECOND_LEVEL_ROOTS
            .get(unit_index)
            .and_then(|roots| roots.get(domain_index))
            .ok_or(VtdError::DomainRegistryFull)?
            .load(Ordering::Acquire);
        if root == 0 || root & PAGE_MASK != 0 {
            return Err(VtdError::TableAllocation);
        }

        let mut table_physical = root;
        for depth in 0..usize::from(levels - 1) {
            let table_virtual = crate::hhdm::physical_range_to_virtual(table_physical, PAGE_SIZE)
                .map_err(VtdError::Hhdm)? as *const u64;
            // SAFETY: The root and every traversed child are owned inactive tables.
            let entry = unsafe { ptr::read_volatile(table_virtual.add(indices[depth])) };
            validate_second_level_table_pointer(entry, host_address_width)?;
            let child = entry & !PAGE_MASK;
            let owned = VTD_SECOND_LEVEL_TABLE_PAGES
                .get(unit_index)
                .and_then(|domains| domains.get(domain_index))
                .is_some_and(|pages| {
                    pages
                        .iter()
                        .any(|page| page.load(Ordering::Acquire) == child)
                });
            if !owned {
                return Err(VtdError::TableAllocation);
            }
            table_physical = child;
        }

        let leaf_virtual = crate::hhdm::physical_range_to_virtual(table_physical, PAGE_SIZE)
            .map_err(VtdError::Hhdm)? as *mut u64;
        let leaf = unsafe { leaf_virtual.add(indices[usize::from(levels - 1)]) };
        // SAFETY: The leaf table is an owned inactive page and this slot is inspected first.
        if unsafe { ptr::read_volatile(leaf) } != 0 {
            return Err(VtdError::InvalidSecondLevelEntry);
        }
        let entry = encode_second_level_leaf(physical, host_address_width, true, true)?;
        // SAFETY: The leaf table is owned by this inactive domain hierarchy.
        unsafe { ptr::write_volatile(leaf, entry) };
        // SAFETY: Read back the leaf entry just published above.
        if unsafe { ptr::read_volatile(leaf) } != entry {
            // SAFETY: Clear only the entry written by this verification attempt.
            unsafe { ptr::write_volatile(leaf, 0) };
            if unsafe { ptr::read_volatile(leaf) } != 0 {
                return Err(VtdError::TableAllocation);
            }
            return Err(VtdError::InvalidSecondLevelEntry);
        }

        // SAFETY: Remove the exact temporary mapping from the inactive leaf table.
        unsafe { ptr::write_volatile(leaf, 0) };
        // SAFETY: Verify that the temporary mapping is no longer present.
        if unsafe { ptr::read_volatile(leaf) } != 0 {
            return Err(VtdError::TableAllocation);
        }
        Ok(())
    })();

    if result.is_ok() {
        release_vtd_frame(physical).map_err(VtdError::Pmm)?;
        let _ = writeln!(
            crate::serial::EmergencyWriter,
            "[OK] VT-d second-level leaf: temporary IOVA mapping installed, verified, and removed for unit {}, domain {}",
            unit_index,
            domain_index + 1
        );
        Ok(())
    } else {
        // A failed cleanup may leave a leaf entry referring to this frame.
        // Keep the frame allocated rather than risk a dangling translation.
        result
    }
}

/// Exercises allocation and reuse of an inactive IOVA path for one reserved
/// endpoint domain. The test address is selected outside every firmware RMRR.
fn verify_second_level_path_allocation(
    summary: &VtdSummary,
    host_address_width: u8,
    dmar: &DmarSummary,
) -> Result<(), VtdError> {
    const TEST_IOVA_BASE: u64 = 0x1000_0000;
    const TEST_IOVA_STRIDE: u64 = 0x1_0000_0000;
    const TEST_IOVA_CANDIDATES: u64 = 32;

    for (unit_index, unit) in summary.units.iter().take(summary.unit_count).enumerate() {
        for (domain_index, record) in VTD_DEVICE_DOMAINS[unit_index].iter().enumerate() {
            if record.load(Ordering::Acquire) == 0
                || VTD_SECOND_LEVEL_ROOTS[unit_index][domain_index].load(Ordering::Acquire) == 0
            {
                continue;
            }

            let mut test_iova = None;
            for candidate_index in 0..TEST_IOVA_CANDIDATES {
                let candidate = TEST_IOVA_BASE
                    .checked_add(candidate_index * TEST_IOVA_STRIDE)
                    .ok_or(VtdError::TableAddressWidth)?;
                let mut reserved = false;
                for region in dmar
                    .reserved_regions
                    .iter()
                    .take(dmar.reserved_region_count)
                {
                    let (base, end) = rmrr_identity_page_range(
                        region.base,
                        region.limit_inclusive,
                        dmar.host_address_width,
                    )?;
                    if candidate >= base && candidate < end {
                        reserved = true;
                        break;
                    }
                }
                if !reserved && second_level_table_path(candidate, unit.second_level_aw).is_ok() {
                    test_iova = Some(candidate);
                    break;
                }
            }
            let test_iova = test_iova.ok_or(VtdError::TableAllocation)?;
            let (_, levels) = second_level_table_path(test_iova, unit.second_level_aw)?;
            let registered_before = VTD_SECOND_LEVEL_TABLE_PAGES[unit_index][domain_index]
                .iter()
                .filter(|page| page.load(Ordering::Acquire) != 0)
                .count();
            let leaf_index = ensure_second_level_path(
                unit_index,
                domain_index,
                test_iova,
                unit.second_level_aw,
                host_address_width,
            )?;
            let registered_after_allocation = VTD_SECOND_LEVEL_TABLE_PAGES[unit_index]
                [domain_index]
                .iter()
                .filter(|page| page.load(Ordering::Acquire) != 0)
                .count();
            if registered_after_allocation < registered_before
                || registered_after_allocation > registered_before + usize::from(levels - 1)
            {
                return Err(VtdError::TableAllocation);
            }

            let reused_leaf_index = ensure_second_level_path(
                unit_index,
                domain_index,
                test_iova,
                unit.second_level_aw,
                host_address_width,
            )?;
            let registered_after_reuse = VTD_SECOND_LEVEL_TABLE_PAGES[unit_index][domain_index]
                .iter()
                .filter(|page| page.load(Ordering::Acquire) != 0)
                .count();
            if reused_leaf_index != leaf_index
                || registered_after_reuse != registered_after_allocation
            {
                return Err(VtdError::TableAllocation);
            }

            let _ = writeln!(
                crate::serial::EmergencyWriter,
                "[OK] VT-d second-level path: unit {}, domain {}, {} levels allocated and reused",
                unit_index,
                domain_index + 1,
                levels
            );
            verify_second_level_leaf_mapping(
                unit_index,
                domain_index,
                test_iova,
                unit.second_level_aw,
                host_address_width,
            )?;
            return Ok(());
        }
    }

    let _ = crate::serial::write_emergency(
        "[INFO] VT-d second-level path allocation skipped: no reserved endpoint domain\n",
    );
    Ok(())
}

/// Reverses newly published links, unregisters their pages, and frees them.
fn rollback_second_level_path(
    unit_index: usize,
    domain_index: usize,
    new_pages: &[u64; 4],
    new_page_count: usize,
    parent_pages: &[u64; 4],
    parent_indices: &[usize; 4],
    published_count: usize,
) {
    for index in (0..published_count.min(new_page_count)).rev() {
        if let Ok(address) = crate::hhdm::physical_range_to_virtual(parent_pages[index], PAGE_SIZE)
        {
            // SAFETY: This link was published by this transaction into an owned page.
            unsafe { ptr::write_volatile((address as *mut u64).add(parent_indices[index]), 0) };
        }
    }
    for physical in new_pages.iter().take(new_page_count).rev() {
        let _ = unregister_second_level_table_page(unit_index, domain_index, *physical);
        let _ = release_vtd_frame(*physical);
    }
}

fn prepare_second_level_root(
    unit_index: usize,
    domain_id: u16,
    address_width: u8,
    host_address_width: u8,
) -> Result<(), VtdError> {
    let _levels = second_level_page_walk_levels(address_width)?;
    let slot = usize::from(domain_id)
        .checked_sub(1)
        .ok_or(VtdError::InvalidDomainCapacity)?;
    let root_slot = VTD_SECOND_LEVEL_ROOTS
        .get(unit_index)
        .and_then(|roots| roots.get(slot))
        .ok_or(VtdError::DomainRegistryFull)?;
    if root_slot.load(Ordering::Acquire) != 0 {
        return Ok(());
    }
    let physical_limit = 1_u64
        .checked_shl(u32::from(host_address_width.min(52)))
        .ok_or(VtdError::TableAddressWidth)?;
    let physical = crate::pmm::allocate_zeroed_frame_below(physical_limit)
        .map_err(VtdError::Pmm)?
        .ok_or(VtdError::TableAllocation)?;
    if let Err(error) = crate::pmm::pin_frame(physical) {
        let _ = release_vtd_frame(physical);
        return Err(VtdError::Pmm(error));
    }
    if physical == 0 || physical & PAGE_MASK != 0 || physical >= physical_limit {
        let _ = release_vtd_frame(physical);
        return Err(VtdError::TableAddressWidth);
    }
    let virtual_address = match crate::hhdm::physical_range_to_virtual(physical, PAGE_SIZE) {
        Ok(address) => address as *const u64,
        Err(error) => {
            let _ = release_vtd_frame(physical);
            return Err(VtdError::Hhdm(error));
        }
    };
    for entry in 0..(PAGE_SIZE as usize / core::mem::size_of::<u64>()) {
        // SAFETY: This zeroed page is exclusively owned by this inactive domain root.
        if unsafe { ptr::read_volatile(virtual_address.add(entry)) } != 0 {
            let _ = release_vtd_frame(physical);
            return Err(VtdError::TableAllocation);
        }
    }
    let domain_index = slot;
    if let Err(error) = register_second_level_table_page(unit_index, domain_index, physical) {
        let _ = release_vtd_frame(physical);
        return Err(error);
    }
    match root_slot.compare_exchange(0, physical, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => Ok(()),
        Err(existing) => {
            let _ = unregister_second_level_table_page(unit_index, domain_index, physical);
            let _ = release_vtd_frame(physical);
            if existing == 0 {
                Err(VtdError::TableAllocation)
            } else {
                Ok(())
            }
        }
    }
}

/// Validates an inclusive, page-aligned RMRR range and returns its exclusive end.
/// Intel VT-d RMRR base and limit fields describe complete 4-KiB pages; silently
/// rounding malformed firmware ranges would grant DMA access to unreserved memory.
fn rmrr_identity_page_range(
    base: u64,
    limit_inclusive: u64,
    host_address_width: u8,
) -> Result<(u64, u64), VtdError> {
    if !(39..=52).contains(&host_address_width)
        || base == 0
        || base > limit_inclusive
        || base & PAGE_MASK != 0
        || limit_inclusive & PAGE_MASK != PAGE_MASK
    {
        return Err(VtdError::TableAddressWidth);
    }
    let address_limit = 1_u64
        .checked_shl(u32::from(host_address_width))
        .ok_or(VtdError::TableAddressWidth)?;
    if base >= address_limit || limit_inclusive >= address_limit {
        return Err(VtdError::TableAddressWidth);
    }
    let end = limit_inclusive
        .checked_add(1)
        .ok_or(VtdError::TableAddressWidth)?;
    if end <= base || end > address_limit || end & PAGE_MASK != 0 {
        return Err(VtdError::TableAddressWidth);
    }
    Ok((base, end))
}

const MAX_RMRR_IDENTITY_PAGES: u64 = 262_144;

/// Deterministic model of RMRR staging. It validates the complete range before
/// publishing any leaf, so invalid/conflicting input and injected preflight
/// failures leave the model unchanged. Existing identical leaves are idempotent.
fn stage_rmrr_identity_model(
    entries: &mut [u64],
    model_base: u64,
    base: u64,
    end_exclusive: u64,
    fail_preflight_at: Option<usize>,
) -> Result<usize, VtdError> {
    if model_base == 0
        || model_base & PAGE_MASK != 0
        || base < model_base
        || base & PAGE_MASK != 0
        || end_exclusive <= base
        || end_exclusive & PAGE_MASK != 0
    {
        return Err(VtdError::TableAddressWidth);
    }
    let model_end = model_base
        .checked_add(entries.len() as u64 * PAGE_SIZE)
        .ok_or(VtdError::TableAddressWidth)?;
    if end_exclusive > model_end {
        return Err(VtdError::TableAllocation);
    }
    let pages = (end_exclusive - base) / PAGE_SIZE;
    if pages == 0 || pages > MAX_RMRR_IDENTITY_PAGES {
        return Err(VtdError::TableAllocation);
    }
    let first_index =
        usize::try_from((base - model_base) / PAGE_SIZE).map_err(|_| VtdError::TableAllocation)?;

    let mut new_pages = 0_usize;
    for index in 0..pages as usize {
        if fail_preflight_at == Some(index) {
            return Err(VtdError::TableAllocation);
        }
        let physical = base + index as u64 * PAGE_SIZE;
        let slot = first_index + index;
        let expected = physical | SECOND_LEVEL_READ | SECOND_LEVEL_WRITE;
        match entries[slot] {
            0 => new_pages += 1,
            existing if existing == expected => {}
            _ => return Err(VtdError::DmaMappingExists),
        }
    }

    for index in 0..pages as usize {
        let physical = base + index as u64 * PAGE_SIZE;
        let slot = first_index + index;
        if entries[slot] == 0 {
            entries[slot] = physical | SECOND_LEVEL_READ | SECOND_LEVEL_WRITE;
        }
    }
    Ok(new_pages)
}

/// Records the exact RMRR range required by one requester domain. Duplicate
/// firmware scopes for the same domain/range share one verification record.
fn register_rmrr_binding(
    unit_index: usize,
    domain_id: u16,
    base: u64,
    end_exclusive: u64,
) -> Result<(), VtdError> {
    if unit_index >= crate::acpi::MAX_DMAR_UNITS || domain_id == 0 {
        return Err(VtdError::DmaDomainUnavailable);
    }
    let count = usize::try_from(VTD_RMRR_BINDING_COUNT.load(Ordering::Acquire))
        .map_err(|_| VtdError::DomainRegistryFull)?;
    if count > MAX_RMRR_BINDINGS {
        return Err(VtdError::DomainRegistryFull);
    }
    for index in 0..count {
        if VTD_RMRR_BINDING_UNITS[index].load(Ordering::Acquire)
            == u64::try_from(unit_index).map_err(|_| VtdError::DomainRegistryFull)?
            && VTD_RMRR_BINDING_DOMAINS[index].load(Ordering::Acquire) == u64::from(domain_id)
            && VTD_RMRR_BINDING_BASES[index].load(Ordering::Acquire) == base
            && VTD_RMRR_BINDING_ENDS[index].load(Ordering::Acquire) == end_exclusive
        {
            return Ok(());
        }
    }
    if count == MAX_RMRR_BINDINGS {
        return Err(VtdError::DomainRegistryFull);
    }
    VTD_RMRR_BINDING_UNITS[count].store(
        u64::try_from(unit_index).map_err(|_| VtdError::DomainRegistryFull)?,
        Ordering::Relaxed,
    );
    VTD_RMRR_BINDING_DOMAINS[count].store(u64::from(domain_id), Ordering::Relaxed);
    VTD_RMRR_BINDING_BASES[count].store(base, Ordering::Relaxed);
    VTD_RMRR_BINDING_ENDS[count].store(end_exclusive, Ordering::Relaxed);
    VTD_RMRR_BINDING_COUNT.store((count + 1) as u64, Ordering::Release);
    Ok(())
}

/// Rechecks every required firmware-reserved identity leaf immediately before
/// publishing requester contexts. A missing, altered, or conflicting leaf
/// prevents VT-d translation activation.
fn verify_rmrr_identity_bindings() -> Result<usize, VtdError> {
    let count = usize::try_from(VTD_RMRR_BINDING_COUNT.load(Ordering::Acquire))
        .map_err(|_| VtdError::DomainRegistryFull)?;
    if count > MAX_RMRR_BINDINGS {
        return Err(VtdError::DomainRegistryFull);
    }
    let mut verified_pages = 0_usize;
    for index in 0..count {
        let unit_index = usize::try_from(VTD_RMRR_BINDING_UNITS[index].load(Ordering::Acquire))
            .map_err(|_| VtdError::DmaDomainUnavailable)?;
        let domain_id = u16::try_from(VTD_RMRR_BINDING_DOMAINS[index].load(Ordering::Acquire))
            .map_err(|_| VtdError::DmaDomainUnavailable)?;
        let base = VTD_RMRR_BINDING_BASES[index].load(Ordering::Acquire);
        let end_exclusive = VTD_RMRR_BINDING_ENDS[index].load(Ordering::Acquire);
        if unit_index >= crate::acpi::MAX_DMAR_UNITS
            || domain_id == 0
            || base == 0
            || base & PAGE_MASK != 0
            || end_exclusive <= base
            || end_exclusive & PAGE_MASK != 0
        {
            return Err(VtdError::DmaDomainUnavailable);
        }
        let domain_index = usize::from(domain_id - 1);
        if VTD_DEVICE_DOMAINS[unit_index]
            .get(domain_index)
            .is_none_or(|record| record.load(Ordering::Acquire) == 0)
        {
            return Err(VtdError::DmaDomainUnavailable);
        }
        let host_width = u8::try_from(VTD_HOST_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire))
            .map_err(|_| VtdError::TableAddressWidth)?;
        let address_width =
            u8::try_from(VTD_SECOND_LEVEL_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire))
                .map_err(|_| VtdError::InvalidCapabilities)?;
        let _guard = DmaMappingGuard::acquire();
        for physical in (base..end_exclusive).step_by(PAGE_SIZE as usize) {
            let leaf = second_level_leaf_slot(
                unit_index,
                domain_index,
                physical,
                address_width,
                host_width,
            )?;
            let expected = encode_second_level_leaf(physical, host_width, true, true)?;
            // SAFETY: The domain tree is pinned and the mapping guard serializes
            // software updates while the requester contexts are still inactive.
            if unsafe { ptr::read_volatile(leaf) } != expected {
                return Err(VtdError::InvalidSecondLevelEntry);
            }
            verified_pages = verified_pages
                .checked_add(1)
                .ok_or(VtdError::TableAllocation)?;
        }
    }
    Ok(verified_pages)
}

/// Stages one firmware-reserved identity-mapped range in a requester's inactive
/// second-level domain. Existing identical RW leaves are accepted so overlapping
/// RMRRs for the same requester remain idempotent; conflicting leaves fail closed.
fn stage_rmrr_identity_mapping(
    unit_index: usize,
    domain_id: u16,
    base: u64,
    end_exclusive: u64,
    address_width: u8,
    host_address_width: u8,
    coherent: bool,
) -> Result<(), VtdError> {
    if domain_id == 0
        || base == 0
        || base & PAGE_MASK != 0
        || end_exclusive <= base
        || end_exclusive & PAGE_MASK != 0
    {
        return Err(VtdError::TableAddressWidth);
    }
    let page_count = (end_exclusive - base) / PAGE_SIZE;
    if page_count == 0 || page_count > MAX_RMRR_IDENTITY_PAGES {
        return Err(VtdError::TableAllocation);
    }
    let domain_index = usize::from(domain_id - 1);
    let domain_record = VTD_DEVICE_DOMAINS
        .get(unit_index)
        .and_then(|domains| domains.get(domain_index))
        .ok_or(VtdError::DmaDomainUnavailable)?;
    if domain_record.load(Ordering::Acquire) == 0
        || VTD_SECOND_LEVEL_ROOTS[unit_index][domain_index].load(Ordering::Acquire) == 0
        || VTD_TRANSLATION_ACTIVE[unit_index].load(Ordering::Acquire)
    {
        return Err(VtdError::DmaDomainUnavailable);
    }
    let address_limit = 1_u64
        .checked_shl(u32::from(
            12 + 9 * u32::from(second_level_page_walk_levels(address_width)?),
        ))
        .ok_or(VtdError::TableAddressWidth)?;
    if end_exclusive > address_limit {
        return Err(VtdError::TableAddressWidth);
    }

    let _guard = DmaMappingGuard::acquire();
    if VTD_TRANSLATION_ACTIVE[unit_index].load(Ordering::Acquire) {
        return Err(VtdError::DmaDomainUnavailable);
    }

    // Preflight the complete range before publishing the first leaf. This
    // prevents a later conflict or page-table allocation failure from leaving
    // a partially installed RMRR range. The contexts remain non-present here.
    for physical in (base..end_exclusive).step_by(PAGE_SIZE as usize) {
        let _ = ensure_second_level_path(
            unit_index,
            domain_index,
            physical,
            address_width,
            host_address_width,
        )?;
        let leaf = second_level_leaf_slot(
            unit_index,
            domain_index,
            physical,
            address_width,
            host_address_width,
        )?;
        let expected = encode_second_level_leaf(physical, host_address_width, true, true)?;
        // SAFETY: The leaf belongs to this inactive domain and the mapping lock
        // serializes updates. No requester context is present during preparation.
        let existing = unsafe { ptr::read_volatile(leaf) };
        if existing != 0 && existing != expected {
            return Err(VtdError::DmaMappingExists);
        }
        if !coherent {
            flush_cache_range(leaf as u64, core::mem::size_of::<u64>())?;
        }
    }

    // All leaves and paths are now known to be valid. Commit only absent
    // entries; identical entries from an overlapping RMRR remain untouched.
    for physical in (base..end_exclusive).step_by(PAGE_SIZE as usize) {
        let leaf = second_level_leaf_slot(
            unit_index,
            domain_index,
            physical,
            address_width,
            host_address_width,
        )?;
        let expected = encode_second_level_leaf(physical, host_address_width, true, true)?;
        // SAFETY: The inactive domain is exclusively protected by the mapping
        // guard, and preflight established that each leaf is zero or identical.
        if unsafe { ptr::read_volatile(leaf) } == 0 {
            unsafe {
                ptr::write_volatile(leaf, expected);
                core::sync::atomic::fence(Ordering::Release);
            }
            if unsafe { ptr::read_volatile(leaf) } != expected {
                return Err(VtdError::InvalidSecondLevelEntry);
            }
            if !coherent {
                flush_cache_range(leaf as u64, core::mem::size_of::<u64>())?;
            }
        }
    }
    // Translation is disabled and every requester context is non-present at
    // this point, so no hardware page walk can cache these staged entries.
    Ok(())
}

/// Applies every firmware RMRR to the unique reserved domain of each scoped
/// requester. All mappings remain behind non-present contexts and disabled TES.
fn prepare_rmrr_identity_mappings(
    dmar: &DmarSummary,
    summary: &VtdSummary,
) -> Result<usize, VtdError> {
    let mut mapped_scope_count = 0_usize;
    let mut requesters = [PciRequesterId {
        segment: 0,
        bus: 0,
        device: 0,
        function: 0,
    }; MAX_DEVICE_DOMAINS];

    for scope in dmar.device_scopes.iter().take(dmar.device_scope_count) {
        let Some(region_index) = scope.rmrr_region_index else {
            continue;
        };
        let region = dmar
            .reserved_regions
            .get(usize::from(region_index))
            .filter(|_| usize::from(region_index) < dmar.reserved_region_count)
            .ok_or(VtdError::DmaDomainUnavailable)?;
        if scope.segment != region.segment {
            return Err(VtdError::DmaDomainUnavailable);
        }
        validate_rmrr_scope_type(scope.scope_type)?;
        let (base, end_exclusive) =
            rmrr_identity_page_range(region.base, region.limit_inclusive, dmar.host_address_width)?;
        let requester_count =
            resolve_device_scope_requesters_with(scope, crate::pci::read_config, &mut requesters)
                .map_err(|_| VtdError::DmaDomainUnavailable)?;
        if requester_count == 0 {
            return Err(VtdError::DmaDomainUnavailable);
        }

        for requester in requesters.iter().take(requester_count) {
            let (unit_index, domain_id) =
                registered_domain_owner(*requester)?.ok_or(VtdError::DmaDomainUnavailable)?;
            let unit = summary
                .units
                .get(unit_index)
                .filter(|_| unit_index < summary.unit_count)
                .ok_or(VtdError::DmaDomainUnavailable)?;
            if dmar.remapping_units[unit_index].segment != requester.segment
                || unit.root_table_physical == 0
            {
                return Err(VtdError::DmaDomainUnavailable);
            }
            stage_rmrr_identity_mapping(
                unit_index,
                domain_id,
                base,
                end_exclusive,
                unit.second_level_aw,
                dmar.host_address_width,
                unit.capabilities.coherent,
            )?;
            register_rmrr_binding(unit_index, domain_id, base, end_exclusive)?;
            mapped_scope_count = mapped_scope_count
                .checked_add(1)
                .ok_or(VtdError::DomainRegistryFull)?;
        }
    }
    Ok(mapped_scope_count)
}

/// Resolves an ACPI DMAR scope into its covered PCI requester IDs.
/// Endpoint scopes yield one BDF; sub-hierarchy scopes enumerate every present
/// function on buses routed below the terminal PCI-to-PCI bridge.
fn resolve_device_scope_requesters_with<F>(
    scope: &crate::acpi::DmarDeviceScope,
    mut read_config: F,
    requesters: &mut [PciRequesterId; MAX_DEVICE_DOMAINS],
) -> Result<usize, DmarScopeResolveError>
where
    F: FnMut(crate::pci::PciAddress, u8) -> Option<u32>,
{
    if scope.scope_type == 1 {
        let requester = resolve_device_scope_with(scope, read_config)?
            .ok_or(DmarScopeResolveError::InvalidPath)?;
        requesters[0] = requester;
        return Ok(1);
    }
    if scope.scope_type != 2 {
        return Ok(0);
    }
    if scope.segment != 0 {
        return Err(DmarScopeResolveError::UnsupportedSegment);
    }

    let path_count = usize::from(scope.path_count);
    if path_count == 0 || path_count > scope.path.len() {
        return Err(DmarScopeResolveError::InvalidPath);
    }

    let mut bus = scope.start_bus;
    let mut parent_subordinate = u8::MAX;
    let mut bridge = crate::pci::PciAddress {
        bus,
        device: 0,
        function: 0,
    };

    for (index, path) in scope.path.iter().take(path_count).enumerate() {
        if bus > parent_subordinate {
            return Err(DmarScopeResolveError::InvalidBusNumbers);
        }
        bridge = crate::pci::PciAddress {
            bus,
            device: path.device,
            function: path.function,
        };
        let identity = read_config(bridge, 0).ok_or(DmarScopeResolveError::MissingFunction)?;
        if identity as u16 == 0xffff || identity as u16 == 0 {
            return Err(DmarScopeResolveError::MissingFunction);
        }
        let class = read_config(bridge, 8).ok_or(DmarScopeResolveError::InvalidBridge)?;
        if (class >> 24) as u8 != 0x06 || (class >> 16) as u8 != 0x04 {
            return Err(DmarScopeResolveError::InvalidBridge);
        }
        let buses = read_config(bridge, 0x18).ok_or(DmarScopeResolveError::InvalidBusNumbers)?;
        let primary = buses as u8;
        let secondary = (buses >> 8) as u8;
        let subordinate = (buses >> 16) as u8;
        if primary != bus
            || secondary == 0
            || secondary == bus
            || subordinate < secondary
            || subordinate > parent_subordinate
        {
            return Err(DmarScopeResolveError::InvalidBusNumbers);
        }
        parent_subordinate = subordinate;
        if index + 1 < path_count {
            bus = secondary;
        } else {
            let mut count = 0_usize;
            for downstream_bus in secondary..=subordinate {
                for device in 0..32_u8 {
                    let function_zero = crate::pci::PciAddress {
                        bus: downstream_bus,
                        device,
                        function: 0,
                    };
                    let identity = match read_config(function_zero, 0) {
                        Some(value) if value as u16 != 0xffff && value as u16 != 0 => value,
                        _ => continue,
                    };
                    let header = read_config(function_zero, 0x0c)
                        .ok_or(DmarScopeResolveError::MissingFunction)?;
                    let function_limit = if ((header >> 16) as u8 & 0x80) != 0 {
                        8
                    } else {
                        1
                    };
                    for function in 0..function_limit {
                        let address = crate::pci::PciAddress {
                            bus: downstream_bus,
                            device,
                            function,
                        };
                        let function_identity = if function == 0 {
                            Some(identity)
                        } else {
                            read_config(address, 0)
                        };
                        let Some(function_identity) = function_identity else {
                            continue;
                        };
                        if function_identity as u16 == 0xffff || function_identity as u16 == 0 {
                            continue;
                        }
                        if count == requesters.len() {
                            return Err(DmarScopeResolveError::InvalidPath);
                        }
                        requesters[count] = PciRequesterId {
                            segment: scope.segment,
                            bus: downstream_bus,
                            device,
                            function,
                        };
                        count += 1;
                    }
                }
            }
            return Ok(count);
        }
    }

    let _ = bridge;
    Err(DmarScopeResolveError::InvalidPath)
}

/// RMRR endpoint and sub-hierarchy scopes are supported by bounded PCI enumeration.
fn validate_rmrr_scope_type(scope_type: u8) -> Result<(), VtdError> {
    if scope_type == 1 || scope_type == 2 {
        Ok(())
    } else {
        Err(VtdError::DmaDomainUnavailable)
    }
}

/// Resolves every PCI requester named by an RMRR to exactly one DRHD unit.
/// This is a preflight only: it deliberately does not install identity mappings.
fn validate_rmrr_requester_ownership(dmar: &DmarSummary) -> Result<usize, VtdError> {
    let mut resolved_count = 0_usize;
    let mut rmrr_requesters = [PciRequesterId {
        segment: 0,
        bus: 0,
        device: 0,
        function: 0,
    }; MAX_DEVICE_DOMAINS];
    let mut drhd_requesters = [PciRequesterId {
        segment: 0,
        bus: 0,
        device: 0,
        function: 0,
    }; MAX_DEVICE_DOMAINS];

    for scope in dmar.device_scopes.iter().take(dmar.device_scope_count) {
        let Some(region_index) = scope.rmrr_region_index else {
            continue;
        };
        let region = dmar
            .reserved_regions
            .get(usize::from(region_index))
            .filter(|_| usize::from(region_index) < dmar.reserved_region_count)
            .ok_or(VtdError::DmaDomainUnavailable)?;
        if scope.segment != region.segment {
            return Err(VtdError::DmaDomainUnavailable);
        }
        validate_rmrr_scope_type(scope.scope_type)?;
        let _identity_range =
            rmrr_identity_page_range(region.base, region.limit_inclusive, dmar.host_address_width)?;
        let requester_count = resolve_device_scope_requesters_with(
            scope,
            crate::pci::read_config,
            &mut rmrr_requesters,
        )
        .map_err(|_| VtdError::DmaDomainUnavailable)?;
        if requester_count == 0 {
            return Err(VtdError::DmaDomainUnavailable);
        }

        for requester in rmrr_requesters.iter().take(requester_count) {
            let mut explicit_owner = None;
            let mut include_all_owner = None;
            for (unit_index, unit) in dmar
                .remapping_units
                .iter()
                .take(dmar.remapping_unit_count)
                .enumerate()
            {
                if unit.segment != requester.segment {
                    continue;
                }
                if unit.include_all {
                    if include_all_owner.replace(unit_index).is_some() {
                        return Err(VtdError::DmaDomainUnavailable);
                    }
                    continue;
                }
                for drhd_scope in dmar.device_scopes.iter().take(dmar.device_scope_count) {
                    if drhd_scope.rmrr_region_index.is_some()
                        || usize::from(drhd_scope.remapping_unit_index) != unit_index
                        || (drhd_scope.scope_type != 1 && drhd_scope.scope_type != 2)
                    {
                        continue;
                    }
                    let drhd_count = resolve_device_scope_requesters_with(
                        drhd_scope,
                        crate::pci::read_config,
                        &mut drhd_requesters,
                    )
                    .map_err(|_| VtdError::DmaDomainUnavailable)?;
                    if drhd_requesters
                        .iter()
                        .take(drhd_count)
                        .any(|entry| entry == requester)
                    {
                        if explicit_owner.replace(unit_index).is_some() {
                            return Err(VtdError::DmaDomainUnavailable);
                        }
                    }
                }
            }
            if explicit_owner.is_none() && include_all_owner.is_none() {
                return Err(VtdError::DmaDomainUnavailable);
            }
            resolved_count += 1;
        }
    }

    Ok(resolved_count)
}

fn registered_domain_owner(requester: PciRequesterId) -> Result<Option<(usize, u16)>, VtdError> {
    let key = requester_key(requester)?;
    let mut owner = None;
    // This lookup runs during boot-time preparation, before per-unit capacity
    // atomics are published. reserve_domain_slot already checked hardware limits.
    for unit_index in 0..crate::acpi::MAX_DMAR_UNITS {
        for domain_index in 0..MAX_DEVICE_DOMAINS {
            if VTD_DEVICE_DOMAINS[unit_index][domain_index].load(Ordering::Acquire) != key {
                continue;
            }
            let domain_id =
                u16::try_from(domain_index + 1).map_err(|_| VtdError::DomainRegistryFull)?;
            if owner.is_some() {
                return Err(VtdError::DmaDomainUnavailable);
            }
            owner = Some((unit_index, domain_id));
        }
    }
    Ok(owner)
}

fn prepare_requester_domain(
    summary: &mut VtdSummary,
    unit_index: usize,
    requester: PciRequesterId,
    host_address_width: u8,
) -> Result<u16, VtdError> {
    let unit = summary
        .units
        .get(unit_index)
        .copied()
        .filter(|_| unit_index < summary.unit_count)
        .ok_or(VtdError::DmaDomainUnavailable)?;
    if let Some((existing_unit, _)) = registered_domain_owner(requester)? {
        if existing_unit != unit_index {
            return Err(VtdError::DmaDomainUnavailable);
        }
    }
    let domain_id = reserve_domain_slot(
        &VTD_DEVICE_DOMAINS[unit_index],
        requester,
        unit.capabilities.domain_count,
    )?;
    prepare_second_level_root(
        unit_index,
        domain_id,
        unit.second_level_aw,
        host_address_width,
    )?;
    write_nonpresent_context_template(unit_index, requester, domain_id, unit.second_level_aw)?;
    Ok(domain_id)
}

/// Assigns uncovered segment-zero PCI requesters to one unique include-all DRHD.
/// Explicit DRHD scope assignments take precedence. No context is made present.
fn prepare_include_all_domains(
    dmar: &DmarSummary,
    summary: &mut VtdSummary,
) -> Result<(), VtdError> {
    let mut include_all_unit = None;
    for (unit_index, unit) in dmar
        .remapping_units
        .iter()
        .take(dmar.remapping_unit_count)
        .enumerate()
    {
        if !unit.include_all {
            continue;
        }
        if unit.segment != 0 || include_all_unit.replace(unit_index).is_some() {
            return Err(VtdError::DmaDomainUnavailable);
        }
    }
    let Some(include_all_unit) = include_all_unit else {
        return Ok(());
    };

    for bus in 0..=u8::MAX {
        for device in 0..32_u8 {
            let function_zero = crate::pci::PciAddress {
                bus,
                device,
                function: 0,
            };
            let identity_zero = match crate::pci::read_config(function_zero, 0) {
                Some(value) if value as u16 != u16::MAX && value as u16 != 0 => value,
                _ => continue,
            };
            let header = crate::pci::read_config(function_zero, 0x0c)
                .ok_or(VtdError::DmaDomainUnavailable)?;
            let function_limit = if ((header >> 16) as u8 & 0x80) != 0 {
                8_u8
            } else {
                1_u8
            };
            for function in 0..function_limit {
                let address = crate::pci::PciAddress {
                    bus,
                    device,
                    function,
                };
                let identity = if function == 0 {
                    Some(identity_zero)
                } else {
                    crate::pci::read_config(address, 0)
                };
                let Some(identity) = identity else {
                    continue;
                };
                if identity as u16 == u16::MAX || identity as u16 == 0 {
                    continue;
                }
                let requester = PciRequesterId {
                    segment: 0,
                    bus,
                    device,
                    function,
                };
                if registered_domain_owner(requester)?.is_some() {
                    continue;
                }
                prepare_requester_domain(
                    summary,
                    include_all_unit,
                    requester,
                    dmar.host_address_width,
                )?;
            }
        }
    }
    Ok(())
}

fn prepare_endpoint_domains(dmar: &DmarSummary, summary: &mut VtdSummary) -> Result<(), VtdError> {
    let rmrr_requester_count = validate_rmrr_requester_ownership(dmar)?;
    let _ = writeln!(
        crate::serial::EmergencyWriter,
        "[VT-d] resolved {} RMRR PCI requester scope(s); identity mappings staged behind non-present contexts",
        rmrr_requester_count
    );

    for scope in dmar.device_scopes.iter().take(dmar.device_scope_count) {
        if scope.rmrr_region_index.is_some() || (scope.scope_type != 1 && scope.scope_type != 2) {
            continue;
        }
        let unit_index = usize::from(scope.remapping_unit_index);
        if unit_index >= summary.unit_count {
            continue;
        }
        let mut requesters = [PciRequesterId {
            segment: 0,
            bus: 0,
            device: 0,
            function: 0,
        }; MAX_DEVICE_DOMAINS];
        match resolve_device_scope_requesters_with(scope, crate::pci::read_config, &mut requesters)
        {
            Ok(requester_count) if requester_count != 0 => {
                for requester in requesters.iter().take(requester_count) {
                    prepare_requester_domain(
                        summary,
                        unit_index,
                        *requester,
                        dmar.host_address_width,
                    )?;
                }
            }
            Ok(_) | Err(_) => {
                summary.units[unit_index].unresolved_endpoint_scope_count += 1;
            }
        }
    }

    prepare_include_all_domains(dmar, summary)?;
    let rmrr_mapped_scope_count = prepare_rmrr_identity_mappings(dmar, summary)?;
    let _ = writeln!(
        crate::serial::EmergencyWriter,
        "[VT-d] staged identity mappings for {} RMRR requester scope(s); contexts remain non-present",
        rmrr_mapped_scope_count
    );

    for (unit_index, unit) in summary
        .units
        .iter_mut()
        .take(summary.unit_count)
        .enumerate()
    {
        unit.endpoint_domain_count = VTD_DEVICE_DOMAINS[unit_index]
            .iter()
            .filter(|record| record.load(Ordering::Acquire) != 0)
            .count();
    }
    Ok(())
}

const QI_DESC_TYPE_CONTEXT: u64 = 0x1;
const QI_DESC_TYPE_IOTLB: u64 = 0x2;
const QI_DESC_TYPE_WAIT: u64 = 0x5;
const QI_GRANULARITY_GLOBAL: u64 = 0x1;
const QI_GRANULARITY_DOMAIN: u64 = 0x2;
const QI_CONTEXT_RESERVED_LOW: u64 = 0xfffc_0000_0000_f1c0;
const QI_IOTLB_RESERVED_LOW: u64 = 0xffff_ffff_0000_f100;
const QI_IOTLB_RESERVED_HIGH: u64 = 0x0000_0000_0000_0f80;
const QI_WAIT_RESERVED_LOW: u64 = 0x0000_0000_ffff_f100;
const QI_WAIT_RESERVED_HIGH: u64 = 0x3;
const QI_WAIT_STATUS_WRITE: u64 = 1 << 5;
const QI_WAIT_FENCE: u64 = 1 << 6;
const QI_IOTLB_DRAIN_READS: u64 = 1 << 7;
const QI_IOTLB_DRAIN_WRITES: u64 = 1 << 6;

/// One 128-bit legacy queued-invalidation descriptor.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct QiDescriptor {
    low: u64,
    high: u64,
}

impl QiDescriptor {
    const ZERO: Self = Self { low: 0, high: 0 };
}

/// Software-side cursors for a bounded legacy QI ring. Hardware head/tail/// registers remain untouched until descriptor memory and completion fencing/// have passed the later activation checks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct QiQueueCursor {
    head: usize,
    tail: usize,
}

impl QiQueueCursor {
    const EMPTY: Self = Self { head: 0, tail: 0 };

    fn reserve_slot(&mut self) -> Result<usize, VtdError> {
        let next = (self.tail + 1) % QI_QUEUE_ENTRIES;
        if next == self.head {
            return Err(VtdError::QiQueueFull);
        }
        let slot = self.tail;
        self.tail = next;
        Ok(slot)
    }

    fn complete_one(&mut self) -> Result<usize, VtdError> {
        if self.head == self.tail {
            return Err(VtdError::QiQueueEmpty);
        }
        let completed = self.head;
        self.head = (self.head + 1) % QI_QUEUE_ENTRIES;
        Ok(completed)
    }

    fn pending(&self) -> usize {
        (self.tail + QI_QUEUE_ENTRIES - self.head) % QI_QUEUE_ENTRIES
    }
}

fn encode_context_invalidation(
    domain_id: Option<u16>,
    domain_capacity: u32,
) -> Result<QiDescriptor, VtdError> {
    let granularity = match domain_id {
        None => QI_GRANULARITY_GLOBAL,
        Some(id) if id != 0 && u32::from(id) < domain_capacity => QI_GRANULARITY_DOMAIN,
        Some(_) => return Err(VtdError::InvalidQiDescriptor),
    };
    let did = u64::from(domain_id.unwrap_or(0));
    let descriptor = QiDescriptor {
        low: QI_DESC_TYPE_CONTEXT | (granularity << 4) | (did << 16),
        high: 0,
    };
    validate_context_invalidation(descriptor)?;
    Ok(descriptor)
}

fn validate_context_invalidation(descriptor: QiDescriptor) -> Result<(), VtdError> {
    if descriptor.high != 0
        || descriptor.low & QI_CONTEXT_RESERVED_LOW != 0
        || descriptor.low & (0x7 << 9) != 0
        || descriptor.low & 0xf != QI_DESC_TYPE_CONTEXT
        || descriptor.low & (3 << 4) == 0
        || descriptor.low & (3 << 4) == (3 << 4)
    {
        return Err(VtdError::InvalidQiDescriptor);
    }
    let granularity = (descriptor.low >> 4) & 3;
    let did = ((descriptor.low >> 16) & 0xffff) as u16;
    if (granularity == QI_GRANULARITY_GLOBAL && did != 0)
        || (granularity == QI_GRANULARITY_DOMAIN && did == 0)
    {
        return Err(VtdError::InvalidQiDescriptor);
    }
    Ok(())
}

fn encode_iotlb_invalidation(
    domain_id: Option<u16>,
    domain_capacity: u32,
) -> Result<QiDescriptor, VtdError> {
    let granularity = match domain_id {
        None => QI_GRANULARITY_GLOBAL,
        Some(id) if id != 0 && u32::from(id) < domain_capacity => QI_GRANULARITY_DOMAIN,
        Some(_) => return Err(VtdError::InvalidQiDescriptor),
    };
    let did = u64::from(domain_id.unwrap_or(0));
    let descriptor = QiDescriptor {
        low: QI_DESC_TYPE_IOTLB
            | (granularity << 4)
            | (did << 16)
            | QI_IOTLB_DRAIN_READS
            | QI_IOTLB_DRAIN_WRITES,
        high: 0,
    };
    validate_iotlb_invalidation(descriptor)?;
    Ok(descriptor)
}

fn validate_iotlb_invalidation(descriptor: QiDescriptor) -> Result<(), VtdError> {
    if descriptor.low & QI_IOTLB_RESERVED_LOW != 0
        || descriptor.high & QI_IOTLB_RESERVED_HIGH != 0
        || descriptor.low & (0x7 << 9) != 0
        || descriptor.low & 0xf != QI_DESC_TYPE_IOTLB
    {
        return Err(VtdError::InvalidQiDescriptor);
    }
    let granularity = (descriptor.low >> 4) & 3;
    let did = ((descriptor.low >> 16) & 0xffff) as u16;
    if granularity == 0
        || granularity == 3
        || (granularity == QI_GRANULARITY_GLOBAL && did != 0)
        || (granularity == QI_GRANULARITY_DOMAIN && did == 0)
        || descriptor.high != 0
    {
        return Err(VtdError::InvalidQiDescriptor);
    }
    Ok(())
}

fn encode_invalidation_wait(
    status_physical: u64,
    status_data: u32,
    address_width: u8,
) -> Result<QiDescriptor, VtdError> {
    if status_physical == 0 || status_physical & 3 != 0 || address_width == 0 || address_width > 52
    {
        return Err(VtdError::InvalidQiDescriptor);
    }
    let address_limit = 1_u64
        .checked_shl(u32::from(address_width))
        .ok_or(VtdError::InvalidQiDescriptor)?;
    if status_physical >= address_limit || status_physical & !0x000f_ffff_ffff_fffc != 0 {
        return Err(VtdError::InvalidQiDescriptor);
    }
    let descriptor = QiDescriptor {
        low: (u64::from(status_data) << 32)
            | QI_WAIT_STATUS_WRITE
            | QI_WAIT_FENCE
            | QI_DESC_TYPE_WAIT,
        high: status_physical,
    };
    validate_invalidation_wait(descriptor)?;
    Ok(descriptor)
}

/// Polls a software-provided completion value with a strict upper bound.
/// This helper is hardware-agnostic; callers must only use it after a future
/// QI submission path has safely published a completion-wait descriptor.
fn wait_for_qi_completion<F>(
    expected: u32,
    pending: u32,
    maximum_polls: usize,
    mut read_status: F,
) -> Result<(), VtdError>
where
    F: FnMut() -> u32,
{
    if expected == pending || maximum_polls == 0 {
        return Err(VtdError::QiCompletionTimeout);
    }
    for _ in 0..maximum_polls {
        let status = read_status();
        if status == expected {
            return Ok(());
        }
        if status != pending {
            return Err(VtdError::QiCompletionMismatch);
        }
        core::hint::spin_loop();
    }
    Err(VtdError::QiCompletionTimeout)
}

fn validate_invalidation_wait(descriptor: QiDescriptor) -> Result<(), VtdError> {
    if descriptor.low & QI_WAIT_RESERVED_LOW != 0
        || descriptor.high & QI_WAIT_RESERVED_HIGH != 0
        || descriptor.low & (0x7 << 9) != 0
        || descriptor.low & 0xf != QI_DESC_TYPE_WAIT
        || descriptor.low & QI_WAIT_STATUS_WRITE == 0
        || descriptor.low & QI_WAIT_FENCE == 0
        || descriptor.low & (1 << 4) != 0
        || descriptor.high == 0
    {
        return Err(VtdError::InvalidQiDescriptor);
    }
    Ok(())
}

/// Returns the byte offset of a 128-bit descriptor in the QI ring.
fn qi_descriptor_offset(slot: usize) -> Result<u64, VtdError> {
    if slot >= QI_QUEUE_ENTRIES {
        return Err(VtdError::InvalidQiDescriptor);
    }
    u64::try_from(slot)
        .ok()
        .and_then(|index| index.checked_mul(core::mem::size_of::<QiDescriptor>() as u64))
        .ok_or(VtdError::InvalidQiDescriptor)
}

/// Stages one descriptor in the software-owned queue without publishing IQT.
/// Hardware cannot consume this entry until a later, separate tail-register write.
/// Encodes the byte offset of the next QI descriptor for the IQT register.
fn encode_qi_tail(slot: usize) -> Result<u64, VtdError> {
    let offset = qi_descriptor_offset(slot)?;
    if offset & !QI_POINTER_MASK != 0 {
        return Err(VtdError::InvalidQiDescriptor);
    }
    Ok(offset)
}

/// Validates a one-entry IQT advance without touching VT-d MMIO registers.
fn validate_qi_tail_transition(
    hardware_head: u64,
    current_tail: u64,
    next_tail: u64,
) -> Result<(), VtdError> {
    let decode_slot = |offset: u64| -> Result<usize, VtdError> {
        if offset & 0xf != 0 || offset >= (QI_QUEUE_ENTRIES as u64 * 16) {
            return Err(VtdError::InvalidQiDescriptor);
        }
        usize::try_from(offset / 16).map_err(|_| VtdError::InvalidQiDescriptor)
    };
    let head = decode_slot(hardware_head)?;
    let tail = decode_slot(current_tail)?;
    let next = decode_slot(next_tail)?;
    if next != (tail + 1) % QI_QUEUE_ENTRIES || next == head {
        return Err(VtdError::InvalidQiDescriptor);
    }
    Ok(())
}

/// Validates a bounded multi-entry IQT advance as consecutive one-slot steps.
fn validate_qi_batch_tail_transition(
    hardware_head: u64,
    current_tail: u64,
    entry_count: usize,
) -> Result<u64, VtdError> {
    if entry_count == 0 || entry_count >= QI_QUEUE_ENTRIES {
        return Err(VtdError::InvalidQiDescriptor);
    }
    let mut tail = current_tail;
    for _ in 0..entry_count {
        let current_slot = usize::try_from(tail / 16).map_err(|_| VtdError::InvalidQiDescriptor)?;
        let next_tail = encode_qi_tail((current_slot + 1) % QI_QUEUE_ENTRIES)?;
        validate_qi_tail_transition(hardware_head, tail, next_tail)?;
        tail = next_tail;
    }
    Ok(tail)
}

/// Reserves a software ring slot, stages and verifies its descriptor, and
/// commits the cursor only after the memory operation succeeds.
fn enqueue_qi_descriptor<F>(
    cursor: &mut QiQueueCursor,
    descriptor: QiDescriptor,
    stage: F,
) -> Result<usize, VtdError>
where
    F: FnOnce(usize, QiDescriptor) -> Result<(), VtdError>,
{
    validate_context_or_iotlb_or_wait(descriptor)?;
    let previous_tail = cursor.tail;
    let slot = cursor.reserve_slot()?;
    if let Err(error) = stage(slot, descriptor) {
        cursor.tail = previous_tail;
        return Err(error);
    }
    Ok(slot)
}

/// Stages a complete descriptor batch as one software transaction. If any
/// descriptor fails validation or read-back, the cursor is restored so no
/// partial batch can later be published by its caller.
fn enqueue_qi_batch<F, C>(
    cursor: &mut QiQueueCursor,
    descriptors: &[QiDescriptor],
    mut stage: F,
    mut clear: C,
) -> Result<usize, VtdError>
where
    F: FnMut(usize, QiDescriptor) -> Result<(), VtdError>,
    C: FnMut(usize) -> Result<(), VtdError>,
{
    if descriptors.is_empty() {
        return Err(VtdError::QiQueueEmpty);
    }
    let original_tail = cursor.tail;
    let mut staged = 0;
    for descriptor in descriptors.iter().copied() {
        match enqueue_qi_descriptor(cursor, descriptor, |slot, value| stage(slot, value)) {
            Ok(_) => staged += 1,
            Err(error) => {
                for offset in 0..staged {
                    let slot = (original_tail + offset) % QI_QUEUE_ENTRIES;
                    if clear(slot).is_err() {
                        cursor.tail = original_tail;
                        return Err(VtdError::QiQueueRollback);
                    }
                }
                cursor.tail = original_tail;
                return Err(error);
            }
        }
    }
    Ok(staged)
}

fn clear_qi_descriptor(queue_physical: u64, slot: usize) -> Result<(), VtdError> {
    validate_qi_queue_address(queue_physical, 52)?;
    let offset = qi_descriptor_offset(slot)?;
    let virtual_address = crate::hhdm::physical_range_to_virtual(queue_physical, PAGE_SIZE)
        .map_err(VtdError::Hhdm)? as *mut u64;
    let low = virtual_address.wrapping_add((offset / 8) as usize);
    // SAFETY: The queue frame is exclusively owned by this VT-d unit and the
    // descriptor has not been published to hardware.
    unsafe {
        ptr::write_volatile(low, 0);
        ptr::write_volatile(low.add(1), 0);
        core::sync::atomic::fence(Ordering::Release);
    }
    // SAFETY: Read back the same exclusively owned slot after clearing it.
    let (actual_low, actual_high) =
        unsafe { (ptr::read_volatile(low), ptr::read_volatile(low.add(1))) };
    if actual_low != 0 || actual_high != 0 {
        return Err(VtdError::QiQueueRollback);
    }
    Ok(())
}

fn stage_qi_descriptor(
    queue_physical: u64,
    slot: usize,
    descriptor: QiDescriptor,
) -> Result<(), VtdError> {
    validate_qi_queue_address(queue_physical, 52)?;
    validate_context_or_iotlb_or_wait(descriptor)?;
    let offset = qi_descriptor_offset(slot)?;
    let virtual_address = crate::hhdm::physical_range_to_virtual(queue_physical, PAGE_SIZE)
        .map_err(VtdError::Hhdm)? as *mut u64;
    let low = virtual_address.wrapping_add((offset / 8) as usize);
    // SAFETY: The queue frame is exclusively owned by this VT-d unit. The slot
    // is bounded to the 256-entry, 4-KiB queue and is not published to hardware.
    unsafe {
        ptr::write_volatile(low, descriptor.low);
        ptr::write_volatile(low.add(1), descriptor.high);
        core::sync::atomic::fence(Ordering::Release);
    }
    // SAFETY: Read back the same exclusively owned slot after the release fence.
    let (actual_low, actual_high) =
        unsafe { (ptr::read_volatile(low), ptr::read_volatile(low.add(1))) };
    if actual_low != descriptor.low || actual_high != descriptor.high {
        return Err(VtdError::InvalidQiDescriptor);
    }
    Ok(())
}

fn validate_context_or_iotlb_or_wait(descriptor: QiDescriptor) -> Result<(), VtdError> {
    match descriptor.low & 0xf {
        QI_DESC_TYPE_CONTEXT => validate_context_invalidation(descriptor),
        QI_DESC_TYPE_IOTLB => validate_iotlb_invalidation(descriptor),
        QI_DESC_TYPE_WAIT => validate_invalidation_wait(descriptor),
        _ => Err(VtdError::InvalidQiDescriptor),
    }
}

/// Best-effort rollback of translation units already enabled by a partial
/// multi-unit activation. PCI bus mastering must remain disabled throughout.
/// A unit that does not acknowledge TES clear remains marked active and all
/// associated DMA/table frames must remain pinned.
fn wait_for_translation_disable(
    mut request_disable: impl FnMut(),
    mut read_status: impl FnMut() -> u32,
    timeout_iterations: usize,
) -> bool {
    const GSTS_TES: u32 = 1 << 31;
    request_disable();
    for _ in 0..timeout_iterations {
        if read_status() & GSTS_TES == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

/// Runs rollback for every present unit, even when an earlier unit is stuck.
/// Results are indexed by remapping-unit slot; absent slots remain None.
fn rollback_translation_units(
    unit_count: usize,
    mut unit_present: impl FnMut(usize) -> bool,
    mut request_disable: impl FnMut(usize),
    mut read_status: impl FnMut(usize) -> u32,
    timeout_iterations: usize,
) -> [Option<bool>; crate::acpi::MAX_DMAR_UNITS] {
    let mut results = [None; crate::acpi::MAX_DMAR_UNITS];
    for unit_index in 0..unit_count.min(crate::acpi::MAX_DMAR_UNITS) {
        if !unit_present(unit_index) {
            continue;
        }
        results[unit_index] = Some(wait_for_translation_disable(
            || request_disable(unit_index),
            || read_status(unit_index),
            timeout_iterations,
        ));
    }
    results
}

/// Exercises delayed acknowledgement, immediate acknowledgement, a stuck
/// unit, and partial multi-unit failure without stopping rollback of later units.
fn translation_rollback_self_check() -> bool {
    let mut reads = [0_usize; 3];
    let mut requests = [0_usize; 3];
    let results = rollback_translation_units(
        3,
        |_| true,
        |unit| requests[unit] += 1,
        |unit| {
            reads[unit] += 1;
            match unit {
                0 if reads[unit] < 3 => 1 << 31,
                2 => 1 << 31,
                _ => 0,
            }
        },
        4,
    );
    results[0] == Some(true)
        && results[1] == Some(true)
        && results[2] == Some(false)
        && requests == [1, 1, 1]
        && reads == [3, 1, 4]
}

fn rollback_translation_activation() {
    const GCMD_TE: u32 = 1 << 31;
    const ROLLBACK_TIMEOUT_ITERATIONS: usize = 1_000_000;

    let results = rollback_translation_units(
        crate::acpi::MAX_DMAR_UNITS,
        |unit_index| VTD_UNIT_VIRTUAL_BASES[unit_index].load(Ordering::Acquire) != 0,
        |unit_index| {
            let register_base = VTD_UNIT_VIRTUAL_BASES[unit_index].load(Ordering::Acquire);
            let command = read_u32(register_base + REGISTER_GLOBAL_COMMAND);
            write_u32(register_base + REGISTER_GLOBAL_COMMAND, command & !GCMD_TE);
        },
        |unit_index| {
            let register_base = VTD_UNIT_VIRTUAL_BASES[unit_index].load(Ordering::Acquire);
            read_u32(register_base + REGISTER_GLOBAL_STATUS)
        },
        ROLLBACK_TIMEOUT_ITERATIONS,
    );

    for (unit_index, result) in results.iter().enumerate() {
        let Some(disabled) = result else {
            continue;
        };
        if *disabled {
            VTD_TRANSLATION_ACTIVE[unit_index].store(false, Ordering::Release);
            let _ = writeln!(
                crate::serial::EmergencyWriter,
                "[OK] VT-d rollback: translation disabled on unit {}",
                unit_index
            );
        } else {
            // Preserve the active/unknown state. Callers must keep all DMA
            // and translation-table frames pinned and all PCI BME bits clear.
            VTD_TRANSLATION_ACTIVE[unit_index].store(true, Ordering::Release);
            let _ = writeln!(
                crate::serial::EmergencyWriter,
                "[ERROR] VT-d rollback: unit {} did not acknowledge TES clear; DMA memory remains pinned",
                unit_index
            );
        }
    }
}
/// Activates prepared VT-d requester domains only after
/// every PCI function has stopped bus mastering. On a partial multi-unit TE
/// failure, translation is rolled back best-effort and all DMA/table frames
/// remain pinned; callers must keep PCI bus mastering disabled.
pub fn activate_translation_after_global_quiescence() -> Result<bool, VtdError> {
    const GSTS_RTPS: u32 = 1 << 30;
    const GSTS_QIES: u32 = 1 << 26;
    const GSTS_TES: u32 = 1 << 31;
    const GCMD_TE: u32 = 1 << 31;
    const GCMD_QIE: u32 = 1 << 26;
    const ACTIVATION_TIMEOUT_ITERATIONS: usize = 1_000_000;

    if !VTD_INITIALIZED.load(Ordering::Acquire) {
        return Ok(false);
    }
    if !VTD_REQUESTER_INVENTORY_COMPLETE.load(Ordering::Acquire) {
        return Err(VtdError::DmaDomainUnavailable);
    }
    let verified_rmrr_pages = verify_rmrr_identity_bindings()?;
    let _ = writeln!(
        crate::serial::EmergencyWriter,
        "[OK] VT-d RMRR verification: {} reserved identity-mapped pages rechecked before context publication",
        verified_rmrr_pages
    );

    // A Present context with no mapping is intentionally restrictive. Do not
    // publish any context until every function is confirmed unable to DMA.
    let mut bus_mastering = 0_usize;
    crate::pci::scan(|device| {
        let is_pci_bridge = device.class_code == 0x06 && device.subclass == 0x04;
        if !is_pci_bridge && device.command & (1 << 2) != 0 {
            bus_mastering = bus_mastering.saturating_add(1);
        }
    });
    if bus_mastering != 0 {
        return Err(VtdError::DmaDomainUnavailable);
    }

    let mut unit_count = 0_usize;
    for unit_index in 0..crate::acpi::MAX_DMAR_UNITS {
        let register_base = VTD_UNIT_VIRTUAL_BASES[unit_index].load(Ordering::Acquire);
        let root = VTD_ROOT_TABLES[unit_index].load(Ordering::Acquire);
        let capacity = VTD_DOMAIN_CAPACITIES[unit_index].load(Ordering::Acquire);
        if register_base == 0 && root == 0 && capacity == 0 {
            continue;
        }
        if register_base == 0
            || root == 0
            || capacity < 2
            || !VTD_QI_ACTIVE[unit_index].load(Ordering::Acquire)
            || VTD_TRANSLATION_ACTIVE[unit_index].load(Ordering::Acquire)
        {
            return Err(VtdError::DmaDomainUnavailable);
        }
        let status = read_u32(register_base + REGISTER_GLOBAL_STATUS);
        let faults = read_u32(register_base + REGISTER_FAULT_STATUS);
        if status & (GSTS_RTPS | GSTS_QIES) != (GSTS_RTPS | GSTS_QIES)
            || status & GSTS_TES != 0
            || faults != 0
            || read_u64(register_base + REGISTER_ROOT_TABLE_ADDRESS) != root
            || !crate::pmm::is_frame_pinned(root).map_err(VtdError::Pmm)?
        {
            return Err(VtdError::QiHardwareBusy);
        }

        let host_width = u8::try_from(VTD_HOST_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire))
            .map_err(|_| VtdError::TableAddressWidth)?;
        let address_width =
            u8::try_from(VTD_SECOND_LEVEL_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire))
                .map_err(|_| VtdError::InvalidCapabilities)?;
        if !(39..=52).contains(&host_width) || !(1..=3).contains(&address_width) {
            return Err(VtdError::InvalidCapabilities);
        }

        // Verify every second-level tree before making any requester visible.
        for (domain_index, record) in VTD_DEVICE_DOMAINS[unit_index].iter().enumerate() {
            if record.load(Ordering::Acquire) == 0 {
                continue;
            }
            let domain_id =
                u16::try_from(domain_index + 1).map_err(|_| VtdError::DomainRegistryFull)?;
            if u64::from(domain_id) >= capacity {
                return Err(VtdError::DomainRegistryFull);
            }
            let second_level_root =
                VTD_SECOND_LEVEL_ROOTS[unit_index][domain_index].load(Ordering::Acquire);
            if second_level_root == 0
                || !crate::pmm::is_frame_pinned(second_level_root).map_err(VtdError::Pmm)?
            {
                return Err(VtdError::TableAllocation);
            }
            let mut visited = [0_u64; MAX_SECOND_LEVEL_TABLE_PAGES];
            let mut visited_count = 0_usize;
            verify_second_level_table_tree(
                unit_index,
                domain_index,
                second_level_root,
                second_level_page_walk_levels(address_width)?,
                host_width,
                &mut visited,
                &mut visited_count,
            )?;
            let registered = VTD_SECOND_LEVEL_TABLE_PAGES[unit_index][domain_index]
                .iter()
                .filter(|page| page.load(Ordering::Acquire) != 0)
                .count();
            if visited_count != registered {
                return Err(VtdError::TableAllocation);
            }
        }
        for bus in 0..256 {
            let context = VTD_CONTEXT_TABLES[unit_index][bus].load(Ordering::Acquire);
            if context == 0 || !crate::pmm::is_frame_pinned(context).map_err(VtdError::Pmm)? {
                return Err(VtdError::ContextTableMissing);
            }
        }
        unit_count += 1;
    }
    if unit_count == 0 {
        return Err(VtdError::InvalidCapabilities);
    }

    // Publish high words first and Present last. Any failure leaves bus
    // mastering disabled, so partially published contexts cannot service DMA.
    for unit_index in 0..crate::acpi::MAX_DMAR_UNITS {
        let register_base = VTD_UNIT_VIRTUAL_BASES[unit_index].load(Ordering::Acquire);
        if register_base == 0 {
            continue;
        }
        let host_width = VTD_HOST_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire) as u8;
        let address_width =
            VTD_SECOND_LEVEL_ADDRESS_WIDTHS[unit_index].load(Ordering::Acquire) as u8;
        for (domain_index, record) in VTD_DEVICE_DOMAINS[unit_index].iter().enumerate() {
            let stored = record.load(Ordering::Acquire);
            if stored == 0 {
                continue;
            }
            let encoded = stored - 1;
            let requester = PciRequesterId {
                segment: 0,
                bus: ((encoded >> 8) & 0xff) as u8,
                device: ((encoded >> 3) & 0x1f) as u8,
                function: (encoded & 0x7) as u8,
            };
            let domain_id =
                u16::try_from(domain_index + 1).map_err(|_| VtdError::DomainRegistryFull)?;
            let second_level_root =
                VTD_SECOND_LEVEL_ROOTS[unit_index][domain_index].load(Ordering::Acquire);
            let (low, high) =
                encode_present_context_entry(second_level_root, domain_id, address_width)?;
            let context_physical =
                VTD_CONTEXT_TABLES[unit_index][usize::from(requester.bus)].load(Ordering::Acquire);
            let context_virtual =
                crate::hhdm::physical_range_to_virtual(context_physical, PAGE_SIZE)
                    .map_err(VtdError::Hhdm)? as *mut u64;
            let entry_index = usize::from(requester.device) * 8 + usize::from(requester.function);
            let low_entry = unsafe { context_virtual.add(entry_index * 2) };
            let high_entry = unsafe { context_virtual.add(entry_index * 2 + 1) };
            // SAFETY: This context table is pinned and exclusively owned by this unit.
            unsafe {
                ptr::write_volatile(low_entry, 0);
                ptr::write_volatile(high_entry, high);
                core::sync::atomic::fence(Ordering::Release);
                ptr::write_volatile(low_entry, low);
            }
            // SAFETY: Read back the just-published context pair.
            if unsafe {
                ptr::read_volatile(low_entry) != low || ptr::read_volatile(high_entry) != high
            } {
                return Err(VtdError::ContextTableVerification);
            }
        }

        if !VTD_UNIT_COHERENT[unit_index].load(Ordering::Acquire) {
            for bus in 0..256 {
                let context = VTD_CONTEXT_TABLES[unit_index][bus].load(Ordering::Acquire);
                let virtual_address = crate::hhdm::physical_range_to_virtual(context, PAGE_SIZE)
                    .map_err(VtdError::Hhdm)?;
                flush_cache_range(virtual_address, PAGE_SIZE as usize)?;
            }
        }
    }

    // Invalidate context caches and IOTLBs for every domain before TE is set.
    for unit_index in 0..crate::acpi::MAX_DMAR_UNITS {
        if VTD_UNIT_VIRTUAL_BASES[unit_index].load(Ordering::Acquire) == 0 {
            continue;
        }
        for (domain_index, record) in VTD_DEVICE_DOMAINS[unit_index].iter().enumerate() {
            if record.load(Ordering::Acquire) == 0 {
                continue;
            }
            let domain_id =
                u16::try_from(domain_index + 1).map_err(|_| VtdError::DomainRegistryFull)?;
            submit_domain_iotlb_invalidation(unit_index, domain_id, true)?;
        }
    }

    // Recheck quiescence immediately before the irreversible multi-unit
    // transition. If a unit times out after another succeeds, all PCI BME
    // remains off and all DMA/table frames stay pinned (fail-closed).
    let mut final_bus_mastering = 0_usize;
    crate::pci::scan(|device| {
        if device.command & (1 << 2) != 0 {
            final_bus_mastering = final_bus_mastering.saturating_add(1);
        }
    });
    if final_bus_mastering != 0 {
        return Err(VtdError::DmaDomainUnavailable);
    }
    for unit_index in 0..crate::acpi::MAX_DMAR_UNITS {
        let register_base = VTD_UNIT_VIRTUAL_BASES[unit_index].load(Ordering::Acquire);
        if register_base == 0 {
            continue;
        }
        let status = read_u32(register_base + REGISTER_GLOBAL_STATUS);
        let faults = read_u32(register_base + REGISTER_FAULT_STATUS);
        if status & (GSTS_RTPS | GSTS_QIES) != (GSTS_RTPS | GSTS_QIES)
            || status & GSTS_TES != 0
            || faults != 0
            || !VTD_QI_ACTIVE[unit_index].load(Ordering::Acquire)
        {
            return Err(VtdError::QiHardwareBusy);
        }
    }

    for unit_index in 0..crate::acpi::MAX_DMAR_UNITS {
        let register_base = VTD_UNIT_VIRTUAL_BASES[unit_index].load(Ordering::Acquire);
        if register_base == 0 {
            continue;
        }
        core::sync::atomic::fence(Ordering::SeqCst);
        // Request QI and translation together so queued invalidation
        // remains enabled across the transition to translated DMA.
        write_u32(register_base + REGISTER_GLOBAL_COMMAND, GCMD_TE | GCMD_QIE);
        let mut enabled = false;
        for _ in 0..ACTIVATION_TIMEOUT_ITERATIONS {
            let status = read_u32(register_base + REGISTER_GLOBAL_STATUS);
            if status & (GSTS_TES | GSTS_QIES) == (GSTS_TES | GSTS_QIES) {
                enabled = true;
                break;
            }
            if read_u32(register_base + REGISTER_FAULT_STATUS) != 0 {
                break;
            }
            core::hint::spin_loop();
        }
        if !enabled {
            // A previous unit may already have acknowledged TE. Roll those
            // units back before returning; never release tables or DMA frames
            // here, and keep PCI bus mastering disabled.
            rollback_translation_activation();
            return Err(VtdError::QiCompletionTimeout);
        }
        VTD_TRANSLATION_ACTIVE[unit_index].store(true, Ordering::Release);
        let _ = writeln!(
            crate::serial::EmergencyWriter,
            "[OK] VT-d translation enabled on unit {}; all PCI bus mastering remains quiesced",
            unit_index
        );
    }

    Ok(true)
}

pub fn self_check() -> bool {
    if !translation_rollback_self_check() {
        return false;
    }
    if !dma_mapping_registry_self_check() {
        return false;
    }
    if validate_rmrr_scope_type(1).is_err()
        || validate_rmrr_scope_type(2).is_err()
        || validate_rmrr_scope_type(0).is_ok()
        || rmrr_identity_page_range(0x1000, 0x2fff, 48) != Ok((0x1000, 0x3000))
        || rmrr_identity_page_range(0x2000, 0x2fff, 48) != Ok((0x2000, 0x3000))
        || rmrr_identity_page_range(0x1003, 0x2fff, 48).is_ok()
        || rmrr_identity_page_range(0x1000, 0x2ffe, 48).is_ok()
        || rmrr_identity_page_range(0x3000, 0x2fff, 48).is_ok()
        || rmrr_identity_page_range(0x1000, 0x0fff, 48).is_ok()
        || rmrr_identity_page_range(0x1000, u64::MAX, 52).is_ok()
        || rmrr_identity_page_range(0x1000, 0x1fff, 38).is_ok()
        || rmrr_identity_page_range(0x1000, 0x1fff, 53).is_ok()
        || rmrr_identity_page_range(0, 0x0fff, 48).is_ok()
    {
        return false;
    }

    // Exercise a non-empty, three-page RMRR, overlapping idempotent staging,
    // conflicting firmware ranges, and an injected preflight failure. A failed
    // preflight must leave every page untouched.
    let mut rmrr_model = [0_u64; 4];
    if stage_rmrr_identity_model(&mut rmrr_model, 0x20_0000, 0x20_0000, 0x20_3000, None) != Ok(3)
        || rmrr_model[0] != (0x20_0000 | SECOND_LEVEL_READ | SECOND_LEVEL_WRITE)
        || rmrr_model[1] != (0x20_1000 | SECOND_LEVEL_READ | SECOND_LEVEL_WRITE)
        || rmrr_model[2] != (0x20_2000 | SECOND_LEVEL_READ | SECOND_LEVEL_WRITE)
        || stage_rmrr_identity_model(&mut rmrr_model, 0x20_0000, 0x20_1000, 0x20_4000, None)
            != Ok(1)
        || rmrr_model[3] != (0x20_3000 | SECOND_LEVEL_READ | SECOND_LEVEL_WRITE)
    {
        return false;
    }
    let preserved_rmrr_model = rmrr_model;
    if stage_rmrr_identity_model(&mut rmrr_model, 0x20_0000, 0x20_0000, 0x20_4000, Some(2)).is_ok()
        || rmrr_model != preserved_rmrr_model
    {
        return false;
    }
    rmrr_model[3] = 0xdead_0000 | SECOND_LEVEL_READ;
    let conflicting_rmrr_model = rmrr_model;
    if stage_rmrr_identity_model(&mut rmrr_model, 0x20_0000, 0x20_0000, 0x20_4000, None).is_ok()
        || rmrr_model != conflicting_rmrr_model
    {
        return false;
    }
    let version = 0x10;
    let capability = 3_u64 | (0b00101_u64 << 8) | (47_u64 << 16);
    let extended_capability = 1 | (1 << 1) | (1 << 3);

    let decoded = match decode_capabilities(version, capability, extended_capability, 48) {
        Ok(decoded) => decoded,
        Err(_) => return false,
    };

    if decoded.domain_count != 128
        || decoded.sagaw_mask != 0b00101
        || decoded.maximum_guest_address_width != 48
        || !decoded.coherent
        || !decoded.queued_invalidation
        || !decoded.interrupt_remapping
    {
        return false;
    }

    if decode_capabilities(0, capability, extended_capability, 48).is_ok() {
        return false;
    }
    if decode_capabilities(version, 3_u64 | (47_u64 << 16), extended_capability, 48).is_ok() {
        return false;
    }
    if !decode_capabilities(version, capability, extended_capability, 39).is_err() {
        return false;
    }
    if encode_root_entry(0x0012_3000) != Ok(0x0012_3001)
        || encode_root_entry(0).is_ok()
        || encode_root_entry(0x0012_3001).is_ok()
    {
        return false;
    }
    if encode_present_context_entry(0x0012_3000, 7, 2) != Ok((0x0012_3001, (7_u64 << 8) | 2))
        || encode_present_context_entry(0, 7, 2).is_ok()
        || encode_present_context_entry(0x0012_3001, 7, 2).is_ok()
        || encode_present_context_entry(0x0012_3000, 0, 2).is_ok()
        || encode_present_context_entry(0x0012_3000, 7, 0).is_ok()
        || encode_present_context_entry(0x0012_3000, 7, 4).is_ok()
    {
        return false;
    }

    let dma_test_page = 0x0020_0000;
    if encode_second_level_leaf(dma_test_page, 48, true, true)
        != Ok(dma_test_page | SECOND_LEVEL_READ | SECOND_LEVEL_WRITE)
        || encode_second_level_leaf(dma_test_page, 48, true, false)
            != Ok(dma_test_page | SECOND_LEVEL_READ)
        || encode_second_level_leaf(dma_test_page, 48, false, true)
            != Ok(dma_test_page | SECOND_LEVEL_WRITE)
        || encode_second_level_leaf(dma_test_page, 48, false, false).is_ok()
    {
        return false;
    }

    let mut scope = crate::acpi::DmarDeviceScope {
        scope_type: 1,
        enumeration_id: 0,
        start_bus: 0,
        segment: 0,
        remapping_unit_index: 0,
        rmrr_region_index: None,
        path: [crate::acpi::DmarPciPath {
            device: 0,
            function: 0,
        }; crate::acpi::MAX_DMAR_PCI_PATH],
        path_count: 2,
    };
    scope.path[0] = crate::acpi::DmarPciPath {
        device: 1,
        function: 0,
    };
    scope.path[1] = crate::acpi::DmarPciPath {
        device: 3,
        function: 0,
    };

    let resolved = resolve_device_scope_with(&scope, |address, offset| {
        match (address.bus, address.device, address.function, offset) {
            (0, 1, 0, 0) => Some(0x1234_5678),
            (0, 1, 0, 8) => Some(0x0604_0000),
            (0, 1, 0, 0x18) => Some(0x0002_0200),
            (2, 3, 0, 0) => Some(0x8086_1234),
            _ => None,
        }
    });
    if resolved
        != Ok(Some(PciRequesterId {
            segment: 0,
            bus: 2,
            device: 3,
            function: 0,
        }))
    {
        return false;
    }

    let mut sub_hierarchy_scope = scope;
    sub_hierarchy_scope.scope_type = 2;
    let sub_hierarchy_resolved =
        resolve_device_scope_with(&sub_hierarchy_scope, |address, offset| {
            match (address.bus, address.device, address.function, offset) {
                (0, 1, 0, 0) => Some(0x1234_5678),
                (0, 1, 0, 8) => Some(0x0604_0000),
                (0, 1, 0, 0x18) => Some(0x0002_0200),
                (2, 3, 0, 0) => Some(0x8086_1234),
                _ => None,
            }
        });
    if sub_hierarchy_resolved
        != Ok(Some(PciRequesterId {
            segment: 0,
            bus: 2,
            device: 3,
            function: 0,
        }))
    {
        return false;
    }

    let mut downstream_scope = sub_hierarchy_scope;
    downstream_scope.path_count = 1;
    let mut downstream_requesters = [PciRequesterId {
        segment: 0,
        bus: 0,
        device: 0,
        function: 0,
    }; MAX_DEVICE_DOMAINS];
    let downstream_count = resolve_device_scope_requesters_with(
        &downstream_scope,
        |address, offset| match (address.bus, address.device, address.function, offset) {
            (0, 1, 0, 0) => Some(0x1234_5678),
            (0, 1, 0, 8) => Some(0x0604_0000),
            (0, 1, 0, 0x18) => Some(0x0003_0200),
            (2, 3, 0, 0) => Some(0x8086_1234),
            (2, 3, 0, 0x0c) => Some(0),
            (3, 4, 0, 0) => Some(0x1234_8086),
            (3, 4, 0, 0x0c) => Some(0x0080_0000),
            (3, 4, 1, 0) => Some(0x5678_8086),
            _ => None,
        },
        &mut downstream_requesters,
    );
    if downstream_count != Ok(3)
        || downstream_requesters[0].bus != 2
        || downstream_requesters[0].device != 3
        || downstream_requesters[1].bus != 3
        || downstream_requesters[1].device != 4
        || downstream_requesters[1].function != 0
        || downstream_requesters[2].bus != 3
        || downstream_requesters[2].device != 4
        || downstream_requesters[2].function != 1
    {
        return false;
    }

    let invalid_sub_hierarchy = resolve_device_scope_requesters_with(
        &downstream_scope,
        |address, offset| match (address.bus, address.device, address.function, offset) {
            (0, 1, 0, 0) => Some(0x1234_5678),
            (0, 1, 0, 8) => Some(0x0604_0000),
            (0, 1, 0, 0x18) => Some(0x0001_0200),
            _ => None,
        },
        &mut downstream_requesters,
    );
    if invalid_sub_hierarchy != Err(DmarScopeResolveError::InvalidBusNumbers) {
        return false;
    }

    let mut nested_scope = downstream_scope;
    nested_scope.path_count = 2;
    nested_scope.path[1] = crate::acpi::DmarPciPath {
        device: 2,
        function: 0,
    };
    let nested_bridge_outside_parent = resolve_device_scope_requesters_with(
        &nested_scope,
        |address, offset| match (address.bus, address.device, address.function, offset) {
            (0, 1, 0, 0) => Some(0x1234_5678),
            (0, 1, 0, 8) => Some(0x0604_0000),
            (0, 1, 0, 0x18) => Some(0x0002_0200),
            (2, 2, 0, 0) => Some(0x1234_5678),
            (2, 2, 0, 8) => Some(0x0604_0000),
            (2, 2, 0, 0x18) => Some(0x0003_0302),
            _ => None,
        },
        &mut downstream_requesters,
    );
    if nested_bridge_outside_parent != Err(DmarScopeResolveError::InvalidBusNumbers) {
        return false;
    }

    let invalid_bridge = resolve_device_scope_with(&scope, |address, offset| {
        match (address.bus, address.device, address.function, offset) {
            (0, 1, 0, 0) => Some(0x1234_5678),
            (0, 1, 0, 8) => Some(0x0604_0000),
            (0, 1, 0, 0x18) => Some(0x0002_0201),
            _ => None,
        }
    });
    if invalid_bridge != Err(DmarScopeResolveError::InvalidBusNumbers) {
        return false;
    }

    let domain_records: [AtomicU64; MAX_DEVICE_DOMAINS] =
        [const { AtomicU64::new(0) }; MAX_DEVICE_DOMAINS];
    let requester = PciRequesterId {
        segment: 0,
        bus: 2,
        device: 3,
        function: 0,
    };
    let first = reserve_domain_slot(&domain_records, requester, 4);
    let duplicate = reserve_domain_slot(&domain_records, requester, 4);
    let second = reserve_domain_slot(
        &domain_records,
        PciRequesterId {
            segment: 0,
            bus: 2,
            device: 4,
            function: 0,
        },
        4,
    );
    let same_device_other_function = reserve_domain_slot(
        &domain_records,
        PciRequesterId {
            segment: 0,
            bus: 2,
            device: 3,
            function: 1,
        },
        4,
    );
    let exhausted = reserve_domain_slot(
        &domain_records,
        PciRequesterId {
            segment: 0,
            bus: 2,
            device: 5,
            function: 0,
        },
        3,
    );
    first == Ok(1)
        && duplicate == Ok(1)
        && second == Ok(2)
        && same_device_other_function == Ok(3)
        && exhausted == Err(VtdError::DomainRegistryFull)
        && encode_second_level_leaf(0x1000, 48, true, false) == Ok(0x1001)
        && encode_second_level_leaf(0x2000, 48, true, true) == Ok(0x2003)
        && encode_second_level_leaf(0x3000, 48, false, true) == Ok(0x3002)
        && encode_second_level_leaf(0, 48, true, true).is_err()
        && encode_second_level_leaf(0x1001, 48, true, true).is_err()
        && encode_second_level_leaf(0x1_0000_0000_0000, 48, true, true).is_err()
        && encode_second_level_leaf(0x1000, 48, false, false).is_err()
        && validate_second_level_leaf(0x1003, 48).is_ok()
        && validate_second_level_leaf(0x1007, 48).is_err()
        && encode_second_level_table_pointer(0x4000, 48) == Ok(0x4003)
        && encode_second_level_table_pointer(0, 48).is_err()
        && encode_second_level_table_pointer(0x4001, 48).is_err()
        && encode_second_level_table_pointer(0x1_0000_0000_0000, 48).is_err()
        && validate_second_level_table_pointer(0x4003, 48).is_ok()
        && validate_second_level_table_pointer(0x4001, 48).is_err()
        && validate_second_level_table_pointer(0x4007, 48).is_err()
        && validate_second_level_leaf(0x1000, 48).is_err()
        && validate_second_level_leaf(0x1_0000_0000_1001, 48).is_err()
        && second_level_page_walk_levels(0).is_err()
        && second_level_page_walk_levels(1) == Ok(3)
        && second_level_page_walk_levels(2) == Ok(4)
        && second_level_page_walk_levels(3) == Ok(5)
        && second_level_page_walk_levels(4).is_err()
        && second_level_table_index(0x0000_1234_5678_9000, 2, 1) == Ok(393)
        && second_level_table_index(0x0000_1234_5678_9000, 2, 2) == Ok(179)
        && second_level_table_index(0x0000_1234_5678_9000, 2, 3) == Ok(209)
        && second_level_table_index(0x0000_1234_5678_9000, 2, 4) == Ok(36)
        && second_level_table_index(0x0000_1234_5678_9000, 2, 5).is_err()
        && second_level_table_index(0x0000_1234_5678_9000, 3, 5) == Ok(0)
        && second_level_table_index(0x0200_0000_0000_0000, 3, 1).is_err()
        && second_level_table_path(0x0000_1234_5678_9000, 2) == Ok(([36, 209, 179, 393, 0], 4))
        && second_level_table_path(0x0000_1234_5678_9000, 3) == Ok(([0, 36, 209, 179, 393], 5))
        && second_level_table_path(0x0200_0000_0000_0000, 3).is_err()
        && second_level_table_path(0, 0).is_err()
        && second_level_table_index(0, 1, 0).is_err()
        && second_level_table_index(0, 1, 4).is_err()
        && select_second_level_aw(&decoded, 39).is_err()
        && select_second_level_aw(&decoded, 48) == Ok(2)
        && encode_nonpresent_context_high(7, 1) == Ok(0x701)
        && encode_nonpresent_context_high(7, 2) == Ok(0x702)
        && encode_nonpresent_context_high(0, 2).is_err()
        && encode_nonpresent_context_high(7, 0).is_err()
        && encode_nonpresent_context_high(7, 4).is_err()
        && validate_qi_queue_address(0x1000, 39) == Ok(0x1000)
        && validate_qi_queue_address(0, 39).is_err()
        && validate_qi_queue_address(0x1001, 39).is_err()
        && validate_qi_queue_address(0x8000_0000_0000, 39).is_err()
        && encode_qi_address(0x1000, 48) == Ok(0x1000)
        && encode_qi_address(0, 48).is_err()
        && encode_qi_address(0x1001, 48).is_err()
        && encode_qi_address(0x0001_0000_0000_1000, 52) == Ok(0x0001_0000_0000_1000)
        && validate_qi_batch_tail_transition(0, 0, 3) == Ok(48)
        && validate_qi_batch_tail_transition(0, 0, 0).is_err()
        && validate_qi_batch_tail_transition(0, 0, QI_QUEUE_ENTRIES).is_err()
        && validate_qi_batch_tail_transition(32, 0, 2).is_err()
        && encode_qi_address(0x10_0000_0000_0000, 52).is_err()
        && validate_qi_address(0x1000, 48) == Ok(0x1000)
        && validate_qi_address(0x1800, 48).is_err()
        && validate_qi_address(0x1008, 48).is_err()
        && validate_qi_address(0x1000 | (1 << 11), 48).is_err()
        && validate_qi_address(0x0001_0000_0000_1000, 52) == Ok(0x0001_0000_0000_1000)
        && validate_qi_address(0x10_0000_0000_1000, 52).is_err()
        && {
            let coherent_qi = VtdCapabilities {
                domain_count: 128,
                sagaw_mask: 0b1110,
                maximum_guest_address_width: 48,
                queued_invalidation: true,
                interrupt_remapping: false,
                coherent: true,
            };
            validate_qi_submission_preconditions(
                &coherent_qi,
                0,
                0,
                0,
                0,
                0,
                0x1000,
                0x2000,
                true,
                48,
            )
            .is_ok()
                && validate_qi_submission_preconditions(
                    &coherent_qi,
                    1 << 26,
                    0,
                    0,
                    0,
                    0,
                    0x1000,
                    0x2000,
                    true,
                    48,
                )
                .is_err()
                && validate_qi_submission_preconditions(
                    &coherent_qi,
                    0,
                    1 << 4,
                    0,
                    0,
                    0,
                    0x1000,
                    0x2000,
                    true,
                    48,
                )
                .is_err()
                && validate_qi_submission_preconditions(
                    &coherent_qi,
                    0,
                    0,
                    16,
                    0,
                    0,
                    0x1000,
                    0x2000,
                    true,
                    48,
                )
                .is_err()
                && validate_qi_submission_preconditions(
                    &coherent_qi,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0x1000,
                    0x2000,
                    false,
                    48,
                )
                .is_err()
                && (validate_qi_submission_preconditions(
                    &VtdCapabilities {
                        coherent: false,
                        ..coherent_qi
                    },
                    0,
                    0,
                    0,
                    0,
                    0,
                    0x1000,
                    0x2000,
                    true,
                    48,
                )
                .is_ok()
                    == (CPU_CACHE_LINE_SIZE.load(Ordering::Acquire) != 0))
        }
        && encode_qi_enable_command(0, 0) == Ok(1 << 26)
        && encode_qi_enable_command(1 << 31, 0).is_err()
        && encode_qi_enable_command(1 << 25, 0).is_err()
        && encode_qi_enable_command(1 << 26, 0).is_err()
        && encode_qi_enable_command(0, 1 << 4).is_err()
        && encode_qi_enable_command(0, 1 << 6).is_err()
        && validate_qi_enable_result(0, 1 << 26, 0).is_ok()
        && validate_qi_enable_result(0, (1 << 26) | (1 << 31), 0).is_err()
        && validate_qi_enable_result(0, (1 << 26) | (1 << 25), 0).is_err()
        && validate_qi_enable_result(0, 0, 0).is_err()
        && validate_qi_enable_result(1 << 26, 1 << 26, 0).is_err()
        && validate_qi_enable_result(0, 1 << 26, 1 << 4).is_err()
        && qi_descriptor_offset(0) == Ok(0)
        && qi_descriptor_offset(1) == Ok(16)
        && qi_descriptor_offset(255) == Ok(4080)
        && qi_descriptor_offset(256).is_err()
        && encode_qi_tail(0) == Ok(0)
        && encode_qi_tail(255) == Ok(4080)
        && encode_qi_tail(256).is_err()
        && validate_qi_tail_transition(0, 0, 16).is_ok()
        && validate_qi_tail_transition(32, 0, 16).is_ok()
        && validate_qi_tail_transition(16, 0, 16).is_err()
        && validate_qi_tail_transition(0, 4080, 0).is_err()
        && validate_qi_tail_transition(16, 4080, 0).is_ok()
        && validate_qi_tail_transition(0, 0, 32).is_err()
        && validate_qi_tail_transition(1, 0, 16).is_err()
        && core::mem::size_of::<QiDescriptor>() == 16
        && core::mem::align_of::<QiDescriptor>() == 16
        && QiDescriptor::ZERO.low == 0
        && QiDescriptor::ZERO.high == 0
        && encode_context_invalidation(None, 128) == Ok(QiDescriptor { low: 0x11, high: 0 })
        && encode_context_invalidation(Some(7), 128)
            == Ok(QiDescriptor {
                low: 0x0007_0021,
                high: 0,
            })
        && encode_context_invalidation(Some(0), 128).is_err()
        && encode_context_invalidation(Some(128), 128).is_err()
        && validate_context_invalidation(QiDescriptor {
            low: 0x0007_0021 | (1 << 8),
            high: 0,
        })
        .is_err()
        && encode_iotlb_invalidation(None, 128) == Ok(QiDescriptor { low: 0xd2, high: 0 })
        && encode_iotlb_invalidation(Some(7), 128)
            == Ok(QiDescriptor {
                low: 0x0007_00e2,
                high: 0,
            })
        && encode_iotlb_invalidation(Some(128), 128).is_err()
        && validate_iotlb_invalidation(QiDescriptor {
            low: 0xd2,
            high: 1 << 11,
        })
        .is_err()
        && encode_invalidation_wait(0x4000, 0x1234_5678, 39)
            == Ok(QiDescriptor {
                low: 0x1234_5678_0000_0065,
                high: 0x4000,
            })
        && encode_invalidation_wait(0x4001, 1, 39).is_err()
        && encode_invalidation_wait(0x8000_0000_0000, 1, 39).is_err()
        && encode_invalidation_wait(0x8000_0000_0000, 1, 48).is_ok()
        && wait_for_qi_completion(0x1234, 0xffff, 1, || 0x1234).is_ok()
        && {
            let mut reads = 0;
            wait_for_qi_completion(0x1234, 0xffff, 3, || {
                reads += 1;
                if reads < 3 { 0xffff } else { 0x1234 }
            }) == Ok(())
                && reads == 3
        }
        && wait_for_qi_completion(0x1234, 0xffff, 2, || 0xffff)
            == Err(VtdError::QiCompletionTimeout)
        && wait_for_qi_completion(0x1234, 0xffff, 2, || 0x5678)
            == Err(VtdError::QiCompletionMismatch)
        && wait_for_qi_completion(0x1234, 0xffff, 0, || 0x1234)
            == Err(VtdError::QiCompletionTimeout)
        && validate_invalidation_wait(QiDescriptor {
            low: 0x65 | (1 << 12),
            high: 0x4000,
        })
        .is_err()
        && {
            let mut cursor = QiQueueCursor::EMPTY;
            let descriptor = encode_context_invalidation(None, 128).unwrap_or(QiDescriptor::ZERO);
            let failed_stage =
                enqueue_qi_descriptor(&mut cursor, descriptor, |_slot, _descriptor| {
                    Err(VtdError::InvalidQiDescriptor)
                });
            failed_stage == Err(VtdError::InvalidQiDescriptor)
                && cursor.tail == 0
                && cursor.pending() == 0
        }
        && {
            let context = encode_context_invalidation(None, 128).unwrap_or(QiDescriptor::ZERO);
            let iotlb = encode_iotlb_invalidation(None, 128).unwrap_or(QiDescriptor::ZERO);
            let mut cursor = QiQueueCursor::EMPTY;
            let mut stage_count = 0;
            let successful = enqueue_qi_batch(
                &mut cursor,
                &[context, iotlb],
                |_slot, _value| {
                    stage_count += 1;
                    Ok(())
                },
                |_slot| Ok(()),
            );
            let success_verified = successful == Ok(2)
                && stage_count == 2
                && cursor.pending() == 2
                && cursor.tail == 2;
            let mut rollback_cursor = QiQueueCursor::EMPTY;
            let mut attempts = 0;
            let mut cleared_slots = 0;
            let failed = enqueue_qi_batch(
                &mut rollback_cursor,
                &[context, iotlb],
                |_slot, _value| {
                    attempts += 1;
                    if attempts == 2 {
                        Err(VtdError::InvalidQiDescriptor)
                    } else {
                        Ok(())
                    }
                },
                |slot| {
                    if slot != 0 {
                        return Err(VtdError::QiQueueRollback);
                    }
                    cleared_slots += 1;
                    Ok(())
                },
            );
            let rollback_verified = failed == Err(VtdError::InvalidQiDescriptor)
                && attempts == 2
                && cleared_slots == 1
                && rollback_cursor.head == 0
                && rollback_cursor.tail == 0
                && rollback_cursor.pending() == 0;
            let empty_batch_rejected =
                enqueue_qi_batch(&mut cursor, &[], |_slot, _value| Ok(()), |_slot| Ok(())).is_err();
            success_verified && rollback_verified && empty_batch_rejected
        }
        && {
            let mut queue = QiQueueCursor::EMPTY;
            let first = queue.reserve_slot() == Ok(0);
            let second = queue.reserve_slot() == Ok(1);
            let pending_before = queue.pending() == 2;
            let complete_first = queue.complete_one() == Ok(0);
            let complete_second = queue.complete_one() == Ok(1);
            let empty_rejected = queue.complete_one() == Err(VtdError::QiQueueEmpty);
            let mut full_queue = QiQueueCursor::EMPTY;
            let mut all_slots_reserved = true;
            for expected in 0..(QI_QUEUE_ENTRIES - 1) {
                if full_queue.reserve_slot() != Ok(expected) {
                    all_slots_reserved = false;
                    break;
                }
            }
            let full_rejected = full_queue.reserve_slot() == Err(VtdError::QiQueueFull);
            let wrapped_slot = {
                let mut wrapped = QiQueueCursor {
                    head: 255,
                    tail: 255,
                };
                let reserved = wrapped.reserve_slot();
                let completed = wrapped.complete_one();
                reserved == Ok(255) && completed == Ok(255) && wrapped.pending() == 0
            };
            first
                && second
                && pending_before
                && complete_first
                && complete_second
                && empty_rejected
                && all_slots_reserved
                && full_rejected
                && wrapped_slot
        }
}

/// Builds inert VT-d root/context tables. Every bus receives a context table,
/// while every device context remains non-present so no DMA can be translated.
/// Hardware registers are deliberately not programmed in this stage.
fn prepare_translation_tables(
    summary: &mut VtdSummary,
    host_address_width: u8,
) -> Result<(), VtdError> {
    let address_width = host_address_width.min(52);
    let address_limit = 1_u64
        .checked_shl(u32::from(address_width))
        .ok_or(VtdError::TableAddressWidth)?;

    for unit_index in 0..summary.unit_count {
        let root = crate::pmm::allocate_zeroed_frame_below(address_limit)
            .map_err(VtdError::Pmm)?
            .ok_or(VtdError::TableAllocation)?;
        if let Err(error) = crate::pmm::pin_frame(root) {
            let _ = release_vtd_frame(root);
            return Err(VtdError::Pmm(error));
        }
        summary.units[unit_index].root_table_physical = root;

        let root_virtual =
            crate::hhdm::physical_range_to_virtual(root, PAGE_SIZE).map_err(VtdError::Hhdm)?;
        let root_entries = root_virtual as *mut u64;

        for bus in 0..256_usize {
            let context = crate::pmm::allocate_zeroed_frame_below(address_limit)
                .map_err(VtdError::Pmm)?
                .ok_or(VtdError::TableAllocation)?;
            if let Err(error) = crate::pmm::pin_frame(context) {
                let _ = release_vtd_frame(context);
                return Err(VtdError::Pmm(error));
            }
            VTD_CONTEXT_TABLES[unit_index][bus].store(context, Ordering::Relaxed);
            summary.units[unit_index].context_table_count += 1;

            let root_entry = encode_root_entry(context)?;
            // SAFETY: PMM returned a zeroed root-table page exclusively owned by this
            // remapping unit. The root table has 256 16-byte entries.
            unsafe {
                ptr::write_volatile(root_entries.add(bus * 2), root_entry);
                ptr::write_volatile(root_entries.add(bus * 2 + 1), 0);
            }
        }
    }

    Ok(())
}

/// Encodes a present root entry pointing at a page-aligned context table.
fn encode_root_entry(context_table_physical: u64) -> Result<u64, VtdError> {
    if context_table_physical == 0
        || context_table_physical & PAGE_MASK != 0
        || context_table_physical & !0x000f_ffff_ffff_f000 != 0
    {
        return Err(VtdError::TableAddressWidth);
    }
    Ok(context_table_physical | 1)
}

/// Encodes a VT-d second-level context entry without publishing it to hardware.
/// The caller must keep Present clear until every requester mapping is preflighted
/// and the global translation activation sequence is ready.
fn encode_present_context_entry(
    second_level_root: u64,
    domain_id: u16,
    address_width: u8,
) -> Result<(u64, u64), VtdError> {
    if second_level_root == 0
        || second_level_root & PAGE_MASK != 0
        || second_level_root & !0x000f_ffff_ffff_f000 != 0
        || domain_id == 0
        || !(1..=3).contains(&address_width)
    {
        return Err(VtdError::InvalidSecondLevelEntry);
    }

    let low = second_level_root | 1;
    let high = encode_nonpresent_context_high(domain_id, address_width)?;
    Ok((low, high))
}

/// Recursively validates a prepared second-level hierarchy. Every child table
/// must be pinned and owned by this domain; every leaf must contain only legal
/// address and permission bits. Aliased or cyclic table links are rejected.
fn verify_second_level_table_tree(
    unit_index: usize,
    domain_index: usize,
    table_physical: u64,
    level: u8,
    host_address_width: u8,
    visited: &mut [u64; MAX_SECOND_LEVEL_TABLE_PAGES],
    visited_count: &mut usize,
) -> Result<(), VtdError> {
    if table_physical == 0
        || table_physical & PAGE_MASK != 0
        || !crate::pmm::is_frame_pinned(table_physical).map_err(VtdError::Pmm)?
        || *visited_count >= visited.len()
        || visited[..*visited_count].contains(&table_physical)
    {
        return Err(VtdError::TableAllocation);
    }
    let owned = VTD_SECOND_LEVEL_TABLE_PAGES
        .get(unit_index)
        .and_then(|domains| domains.get(domain_index))
        .is_some_and(|pages| {
            pages
                .iter()
                .any(|page| page.load(Ordering::Acquire) == table_physical)
        });
    if !owned {
        return Err(VtdError::TableAllocation);
    }
    visited[*visited_count] = table_physical;
    *visited_count += 1;

    let table_virtual = crate::hhdm::physical_range_to_virtual(table_physical, PAGE_SIZE)
        .map_err(VtdError::Hhdm)? as *const u64;
    for index in 0..(PAGE_SIZE as usize / core::mem::size_of::<u64>()) {
        // SAFETY: The table is a pinned page registered to this inactive domain.
        let entry = unsafe { ptr::read_volatile(table_virtual.add(index)) };
        if entry == 0 {
            continue;
        }
        if level == 1 {
            validate_second_level_leaf(entry, host_address_width)?;
            continue;
        }
        validate_second_level_table_pointer(entry, host_address_width)?;
        let child = entry & !PAGE_MASK;
        verify_second_level_table_tree(
            unit_index,
            domain_index,
            child,
            level - 1,
            host_address_width,
            visited,
            visited_count,
        )?;
    }
    Ok(())
}

/// Verifies all 256 root pointers and confirms every device context is absent.
fn verify_translation_tables(summary: &VtdSummary, host_address_width: u8) -> Result<(), VtdError> {
    for (unit_index, unit) in summary.units.iter().take(summary.unit_count).enumerate() {
        if unit.root_table_physical == 0
            || unit.context_table_count != 256
            || !crate::pmm::is_frame_pinned(unit.root_table_physical).map_err(VtdError::Pmm)?
        {
            return Err(VtdError::TableAllocation);
        }
        for (domain_index, record) in VTD_DEVICE_DOMAINS[unit_index].iter().enumerate() {
            if record.load(Ordering::Acquire) == 0 {
                if VTD_SECOND_LEVEL_ROOTS[unit_index][domain_index].load(Ordering::Acquire) != 0
                    || VTD_SECOND_LEVEL_TABLE_PAGES[unit_index][domain_index]
                        .iter()
                        .any(|page| page.load(Ordering::Acquire) != 0)
                {
                    return Err(VtdError::TableAllocation);
                }
                continue;
            }
            let root = VTD_SECOND_LEVEL_ROOTS[unit_index][domain_index].load(Ordering::Acquire);
            if root == 0 || root & PAGE_MASK != 0 {
                return Err(VtdError::TableAllocation);
            }
            let owned_pages = &VTD_SECOND_LEVEL_TABLE_PAGES[unit_index][domain_index];
            if !owned_pages
                .iter()
                .any(|page| page.load(Ordering::Acquire) == root)
            {
                return Err(VtdError::TableAllocation);
            }
            for page in owned_pages {
                let physical = page.load(Ordering::Acquire);
                if physical != 0
                    && (physical & PAGE_MASK != 0
                        || !crate::pmm::is_frame_pinned(physical).map_err(VtdError::Pmm)?)
                {
                    return Err(VtdError::TableAllocation);
                }
            }
            let mut visited = [0_u64; MAX_SECOND_LEVEL_TABLE_PAGES];
            let mut visited_count = 0_usize;
            verify_second_level_table_tree(
                unit_index,
                domain_index,
                root,
                second_level_page_walk_levels(unit.second_level_aw)?,
                host_address_width,
                &mut visited,
                &mut visited_count,
            )?;
            let registered_page_count = owned_pages
                .iter()
                .filter(|page| page.load(Ordering::Acquire) != 0)
                .count();
            if visited_count != registered_page_count {
                return Err(VtdError::TableAllocation);
            }
        }
        let root_virtual =
            crate::hhdm::physical_range_to_virtual(unit.root_table_physical, PAGE_SIZE)
                .map_err(VtdError::Hhdm)? as *const u64;

        for bus in 0..256_usize {
            let context_physical = VTD_CONTEXT_TABLES[unit_index][bus].load(Ordering::Acquire);
            if !crate::pmm::is_frame_pinned(context_physical).map_err(VtdError::Pmm)? {
                return Err(VtdError::TableAllocation);
            }
            let expected = encode_root_entry(context_physical)?;
            // SAFETY: Root and context pages are exclusively owned by this VT-d unit.
            let (root_entry, root_high) = unsafe {
                (
                    ptr::read_volatile(root_virtual.add(bus * 2)),
                    ptr::read_volatile(root_virtual.add(bus * 2 + 1)),
                )
            };
            if root_entry != expected || root_high != 0 {
                return Err(VtdError::TableAllocation);
            }

            let context_virtual =
                crate::hhdm::physical_range_to_virtual(context_physical, PAGE_SIZE)
                    .map_err(VtdError::Hhdm)? as *const u64;
            for entry in 0..256_usize {
                let device = entry / 8;
                let function = entry % 8;
                let expected_high = expected_context_high(
                    unit_index,
                    bus as u8,
                    device as u8,
                    function as u8,
                    unit.second_level_aw,
                )?;
                // SAFETY: Each context table is exclusively owned by this VT-d unit.
                let (context_low, context_high) = unsafe {
                    (
                        ptr::read_volatile(context_virtual.add(entry * 2)),
                        ptr::read_volatile(context_virtual.add(entry * 2 + 1)),
                    )
                };
                if context_low != 0 || context_high != expected_high {
                    return Err(VtdError::ContextTableVerification);
                }
            }
        }
        if unit.capabilities.queued_invalidation {
            let queue = VTD_QI_QUEUES[unit_index].load(Ordering::Acquire);
            if queue == 0
                || queue != unit.qi_queue_physical
                || unit.qi_queue_entries != QI_QUEUE_ENTRIES
                || validate_qi_queue_address(queue, 52).is_err()
                || unit.qi_completion_physical == 0
                || validate_qi_queue_address(unit.qi_completion_physical, 52).is_err()
                || !crate::pmm::is_frame_pinned(queue).map_err(VtdError::Pmm)?
                || !crate::pmm::is_frame_pinned(unit.qi_completion_physical)
                    .map_err(VtdError::Pmm)?
            {
                return Err(VtdError::TableAllocation);
            }
            let completion_virtual =
                crate::hhdm::physical_range_to_virtual(unit.qi_completion_physical, PAGE_SIZE)
                    .map_err(VtdError::Hhdm)? as *const u32;
            // SAFETY: The completion page is software-owned and QI is disabled.
            if unsafe { ptr::read_volatile(completion_virtual) } != QI_COMPLETION_STATUS_PENDING {
                return Err(VtdError::TableAllocation);
            }
            let queue_virtual = crate::hhdm::physical_range_to_virtual(queue, PAGE_SIZE)
                .map_err(VtdError::Hhdm)? as *const u64;
            for word in 0..(PAGE_SIZE as usize / core::mem::size_of::<u64>()) {
                // SAFETY: The queue page is exclusively owned and remains unprogrammed.
                if unsafe { ptr::read_volatile(queue_virtual.add(word)) } != 0 {
                    return Err(VtdError::TableAllocation);
                }
            }
        } else if unit.qi_queue_physical != 0
            || unit.qi_queue_entries != 0
            || unit.qi_completion_physical != 0
        {
            return Err(VtdError::TableAllocation);
        }
    }
    Ok(())
}

/// Releases all table pages if construction fails before the tables are published.
fn rollback_translation_tables(summary: &VtdSummary) {
    for (unit_index, unit) in summary.units.iter().take(summary.unit_count).enumerate() {
        for (domain_index, record) in VTD_DEVICE_DOMAINS[unit_index].iter().enumerate() {
            record.store(0, Ordering::Release);
            let _ = VTD_SECOND_LEVEL_ROOTS[unit_index][domain_index].swap(0, Ordering::AcqRel);
            for page in &VTD_SECOND_LEVEL_TABLE_PAGES[unit_index][domain_index] {
                let physical = page.swap(0, Ordering::AcqRel);
                if physical != 0 {
                    let _ = release_vtd_frame(physical);
                }
            }
        }
        let qi_queue = VTD_QI_QUEUES[unit_index].swap(0, Ordering::AcqRel);
        if qi_queue != 0 {
            let _ = release_vtd_frame(qi_queue);
        }
        if unit.qi_completion_physical != 0 {
            let _ = release_vtd_frame(unit.qi_completion_physical);
        }
        for bus in 0..unit.context_table_count.min(256) {
            let context = VTD_CONTEXT_TABLES[unit_index][bus].swap(0, Ordering::AcqRel);
            if context != 0 {
                let _ = release_vtd_frame(context);
            }
        }
        if unit.root_table_physical != 0 {
            let _ = release_vtd_frame(unit.root_table_physical);
        }
    }
}

fn rollback_mappings(summary: &VtdSummary) -> Result<(), VtdError> {
    for unit in summary.units.iter().take(summary.unit_count) {
        vmm::unmap_page(unit.virtual_base).map_err(VtdError::Vmm)?;
    }
    Ok(())
}

fn detect_cpu_cache_line_size() -> Option<usize> {
    // SAFETY: CPUID leaf 1 is available on x86-64 and has no memory side effects.
    let features = unsafe { core::arch::x86_64::__cpuid(1) };
    if features.edx & (1 << 19) == 0 {
        return None;
    }
    let bytes = ((features.ebx >> 8) & 0xff) as usize * 8;
    if bytes == 0 || !bytes.is_power_of_two() {
        return None;
    }
    Some(bytes)
}

/// Writes dirty CPU cache lines back and invalidates them for a non-coherent VT-d unit.
fn flush_cache_range(address: u64, length: usize) -> Result<(), VtdError> {
    if length == 0 {
        return Ok(());
    }
    let line_size = CPU_CACHE_LINE_SIZE.load(Ordering::Acquire) as usize;
    if line_size == 0 || !line_size.is_power_of_two() {
        return Err(VtdError::QiHardwareBusy);
    }
    let end = address
        .checked_add(length as u64)
        .ok_or(VtdError::TableAddressWidth)?;
    let mut line = address & !((line_size as u64) - 1);
    while line < end {
        // SAFETY: The caller supplies a valid HHDM mapping for the DMA-visible
        // range; CLFLUSH operates on the cache line containing this address.
        unsafe {
            core::arch::asm!(
                "clflush [{address}]",
                address = in(reg) line as usize,
                options(nostack, preserves_flags)
            );
        }
        line = line
            .checked_add(line_size as u64)
            .ok_or(VtdError::TableAddressWidth)?;
    }
    // SAFETY: MFENCE orders cache writebacks before publishing the QI tail.
    unsafe {
        core::arch::asm!("mfence", options(nostack, preserves_flags));
    }
    Ok(())
}

/// Releases a VT-d-owned frame, dropping its PMM pin first when present.
fn release_vtd_frame(physical_address: u64) -> Result<(), crate::pmm::PmmError> {
    if crate::pmm::is_frame_pinned(physical_address)? {
        crate::pmm::unpin_frame(physical_address)?;
    }
    crate::pmm::free_frame(physical_address)
}

#[inline]
fn read_u32(address: u64) -> u32 {
    // SAFETY: The caller mapped the VT-d register page as uncached device MMIO.
    unsafe { ptr::read_volatile(address as *const u32) }
}

#[inline]
fn write_u32(address: u64, value: u32) {
    // SAFETY: The caller mapped the VT-d register page as uncached device MMIO.
    unsafe { ptr::write_volatile(address as *mut u32, value) }
}

#[inline]
fn read_u64(address: u64) -> u64 {
    // SAFETY: The caller mapped the VT-d register page as uncached device MMIO.
    unsafe { ptr::read_volatile(address as *const u64) }
}

#[inline]
fn write_u64(address: u64, value: u64) {
    // SAFETY: The caller mapped the VT-d register page as uncached device MMIO.
    unsafe { ptr::write_volatile(address as *mut u64, value) }
}
