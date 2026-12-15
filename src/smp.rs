core::arch::global_asm!(include_str!("ap_trampoline.S"));

use core::fmt::Write;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

use crate::acpi::{AcpiSummary, LocalApicCpuInfo, MAX_LOCAL_APIC_CPUS};
use crate::gdt::{self, GdtError};

const INVALID_APIC_ID: u32 = u32::MAX;
const MAX_XAPIC_DESTINATION_ID: u32 = 0xfe;
const TRAMPOLINE_PARAMETERS_OFFSET: u64 = 0x0f00;
const TRAMPOLINE_PARAMETERS_MAGIC: u64 = 0x5745_5349_4150_3031;
const TRAMPOLINE_PARAMETERS_VERSION: u32 = 1;

unsafe extern "C" {
    static ap_trampoline_start: u8;
    static ap_trampoline_end: u8;
}

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static CPU_COUNT: AtomicU32 = AtomicU32::new(0);
static TRAMPOLINE_PAGE: AtomicU64 = AtomicU64::new(0);
static TRAMPOLINE_INSTALLED: AtomicBool = AtomicBool::new(false);
static STARTUP_LOCK: AtomicBool = AtomicBool::new(false);
static CPUS: [CpuSlot; MAX_LOCAL_APIC_CPUS] = [const { CpuSlot::new() }; MAX_LOCAL_APIC_CPUS];

// Limine starts and parks secondary CPUs before transferring control to the BSP.
// The kernel releases each AP by atomically publishing its 64-bit entry point.
#[repr(C)]
struct LimineSmpInfo {
    processor_id: u32,
    lapic_id: u32,
    reserved: u64,
    goto_address: usize,
    extra_argument: u64,
}

#[repr(C)]
struct LimineSmpResponse {
    revision: u64,
    flags: u32,
    bsp_lapic_id: u32,
    cpu_count: u64,
    cpus: *mut *mut LimineSmpInfo,
}

#[repr(C)]
struct LimineSmpRequest {
    id: [u64; 4],
    revision: u64,
    response: *mut LimineSmpResponse,
    flags: u64,
}

#[used]
#[unsafe(link_section = ".limine_requests")]
static mut LIMINE_SMP_REQUEST: LimineSmpRequest = LimineSmpRequest {
    id: [
        0xc7b1_dd30_df4c_8b88,
        0x0a82_e883_a194_f07b,
        0x95a6_7b81_9a1b_857e,
        0xa0b6_1b72_3b6a_73e0,
    ],
    revision: 0,
    response: core::ptr::null_mut(),
    flags: 0,
};

fn limine_smp_response() -> Option<*mut LimineSmpResponse> {
    // SAFETY: Limine populates this request response before entering the BSP.
    let response = unsafe { core::ptr::addr_of!(LIMINE_SMP_REQUEST.response).read_volatile() };
    if response.is_null() {
        None
    } else {
        Some(response)
    }
}

/// Confirms that Limine supplied a valid parked-CPU set matching ACPI topology.
pub fn limine_bootstrap_available(expected_cpus: usize, bsp_apic_id: u32) -> bool {
    let Some(response) = limine_smp_response() else {
        return false;
    };
    // SAFETY: The response and CPU pointer array are owned by Limine and remain
    // valid for the lifetime of the kernel.
    let response = unsafe { &*response };
    response.cpu_count >= expected_cpus as u64
        && response.cpu_count <= MAX_LOCAL_APIC_CPUS as u64
        && response.bsp_lapic_id == bsp_apic_id
        && !response.cpus.is_null()
        && response.cpu_count > 0
        && response.cpu_count <= MAX_LOCAL_APIC_CPUS as u64
}

/// Limine's AP callback receives the stable per-CPU descriptor in RDI.
extern "C" fn limine_application_processor_entry(info: *mut LimineSmpInfo) -> ! {
    // SAFETY: Limine passes a valid descriptor pointer as specified by its SMP ABI.
    let Some(info) = (unsafe { info.as_ref() }) else {
        halt_application_processor();
    };
    let count = CPU_COUNT.load(Ordering::Acquire) as usize;
    let mut logical_id = None;
    for index in 1..count {
        let slot = &CPUS[index];
        if slot.apic_id.load(Ordering::Acquire) == info.lapic_id
            && slot.processor_uid.load(Ordering::Acquire) == info.processor_id
        {
            logical_id = Some(index);
            break;
        }
    }
    match logical_id {
        Some(index) => ap_kernel_entry(index as u64),
        None => halt_application_processor(),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum CpuState {
    Discovered = 0,
    Starting = 1,
    Online = 2,
    Failed = 3,
}

impl CpuState {
    fn from_raw(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Discovered),
            1 => Some(Self::Starting),
            2 => Some(Self::Online),
            3 => Some(Self::Failed),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CpuDescriptor {
    pub logical_id: u32,
    pub apic_id: u32,
    pub processor_uid: u32,
    pub is_bsp: bool,
    pub state: CpuState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SmpSummary {
    pub discovered_cpus: usize,
    pub eligible_cpus: usize,
    pub application_processors: usize,
    pub skipped_unaddressable_cpus: usize,
    pub bsp_logical_id: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SmpError {
    AlreadyInitialized,
    InvalidTopology,
    BootstrapProcessorMissing,
    BootstrapProcessorDisabled,
    BootstrapProcessorUnaddressable,
    TooManyCpus,
    NotInitialized,
    InvalidLogicalId,
    InvalidStateTransition,
    Gdt(GdtError),
    Pmm(crate::pmm::PmmError),
    Vmm(crate::vmm::VmmError),
    TrampolineAddressInvalid,
    TrampolineParametersInvalid,
    TrampolineAddressSpaceInvalid,
    TrampolineTemplateInvalid,
    TrampolineCopyFailed,
    Hhdm(crate::hhdm::HhdmError),
    Apic(crate::apic::ApicError),
    Pit(crate::pit::PitError),
    TrampolineNotInstalled,
    StartupBusy,
    StartupTimeout,
    StartupFailed,
    CpuInterruptsEnabled,
}

impl From<crate::apic::ApicError> for SmpError {
    fn from(error: crate::apic::ApicError) -> Self {
        Self::Apic(error)
    }
}

impl From<crate::pit::PitError> for SmpError {
    fn from(error: crate::pit::PitError) -> Self {
        Self::Pit(error)
    }
}

impl From<crate::pmm::PmmError> for SmpError {
    fn from(error: crate::pmm::PmmError) -> Self {
        Self::Pmm(error)
    }
}

impl From<crate::vmm::VmmError> for SmpError {
    fn from(error: crate::vmm::VmmError) -> Self {
        Self::Vmm(error)
    }
}

struct CpuSlot {
    apic_id: AtomicU32,
    processor_uid: AtomicU32,
    state: AtomicU8,
    is_bsp: AtomicBool,
}

impl CpuSlot {
    const fn new() -> Self {
        Self {
            apic_id: AtomicU32::new(INVALID_APIC_ID),
            processor_uid: AtomicU32::new(0),
            state: AtomicU8::new(CpuState::Failed as u8),
            is_bsp: AtomicBool::new(false),
        }
    }
}

/// Builds the logical CPU table from validated MADT records.
///
/// The bootstrap processor is always logical CPU 0. Only CPUs addressable by
/// the current xAPIC mode are admitted. This prepares metadata only: it does
/// not allocate stacks, send INIT/SIPI, or start application processors.
pub fn initialize(topology: &AcpiSummary, bsp_apic_id: u32) -> Result<SmpSummary, SmpError> {
    if INITIALIZED.load(Ordering::Acquire) {
        return Err(SmpError::AlreadyInitialized);
    }
    if topology.local_apic_cpu_count == 0 || topology.local_apic_cpu_count > MAX_LOCAL_APIC_CPUS {
        return Err(SmpError::InvalidTopology);
    }

    let bsp = topology
        .cpu_by_apic_id(bsp_apic_id)
        .ok_or(SmpError::BootstrapProcessorMissing)?;
    if !bsp.is_enabled() {
        return Err(SmpError::BootstrapProcessorDisabled);
    }
    if bsp.apic_id > MAX_XAPIC_DESTINATION_ID {
        return Err(SmpError::BootstrapProcessorUnaddressable);
    }

    let mut ordered = [LocalApicCpuInfo {
        apic_id: INVALID_APIC_ID,
        processor_uid: 0,
        flags: 0,
        kind: crate::acpi::LocalApicCpuKind::XApic,
    }; MAX_LOCAL_APIC_CPUS];
    let mut count = 0usize;
    let mut skipped_unaddressable = 0usize;

    ordered[count] = *bsp;
    count += 1;

    for cpu in topology.local_apic_cpus[..topology.local_apic_cpu_count].iter() {
        if cpu.apic_id == bsp_apic_id || !(cpu.is_enabled() || cpu.is_online_capable()) {
            continue;
        }
        if cpu.apic_id > MAX_XAPIC_DESTINATION_ID {
            skipped_unaddressable += 1;
            continue;
        }
        if count == MAX_LOCAL_APIC_CPUS {
            return Err(SmpError::TooManyCpus);
        }
        ordered[count] = *cpu;
        count += 1;
    }

    for (logical_id, cpu) in ordered[..count].iter().enumerate() {
        let slot = &CPUS[logical_id];
        slot.apic_id.store(cpu.apic_id, Ordering::Relaxed);
        slot.processor_uid
            .store(cpu.processor_uid, Ordering::Relaxed);
        slot.is_bsp.store(logical_id == 0, Ordering::Relaxed);
        slot.state.store(
            if logical_id == 0 {
                CpuState::Online as u8
            } else {
                CpuState::Discovered as u8
            },
            Ordering::Relaxed,
        );
    }

    CPU_COUNT.store(count as u32, Ordering::Relaxed);
    INITIALIZED.store(true, Ordering::Release);

    Ok(SmpSummary {
        discovered_cpus: topology.local_apic_cpu_count,
        eligible_cpus: count,
        application_processors: count.saturating_sub(1),
        skipped_unaddressable_cpus: skipped_unaddressable,
        bsp_logical_id: 0,
    })
}

/// Returns the number of logical CPUs admitted by SMP initialization.
pub fn cpu_count() -> Result<usize, SmpError> {
    if !INITIALIZED.load(Ordering::Acquire) {
        return Err(SmpError::NotInitialized);
    }
    Ok(CPU_COUNT.load(Ordering::Relaxed) as usize)
}

/// Resolves the executing CPU's logical ID from its local APIC ID register.
pub fn current_logical_id() -> Result<usize, SmpError> {
    let apic_id = crate::apic::current_apic_id()?;
    let count = cpu_count()?;

    for logical_id in 0..count {
        if CPUS[logical_id].apic_id.load(Ordering::Acquire) == apic_id {
            return Ok(logical_id);
        }
    }

    Err(SmpError::InvalidLogicalId)
}

/// Returns a stable snapshot of one logical CPU slot.
pub fn cpu_info(logical_id: usize) -> Result<CpuDescriptor, SmpError> {
    let count = cpu_count()?;
    if logical_id >= count {
        return Err(SmpError::InvalidLogicalId);
    }

    let slot = &CPUS[logical_id];
    let state = CpuState::from_raw(slot.state.load(Ordering::Acquire))
        .ok_or(SmpError::InvalidStateTransition)?;

    Ok(CpuDescriptor {
        logical_id: logical_id as u32,
        apic_id: slot.apic_id.load(Ordering::Relaxed),
        processor_uid: slot.processor_uid.load(Ordering::Relaxed),
        is_bsp: slot.is_bsp.load(Ordering::Relaxed),
        state,
    })
}

/// Validates that the linked AP transition template fits before the handoff record.
///
/// The template contains the real-mode, protected-mode, and long-mode startup
/// path. Its size must leave the parameter block at the fixed low-page offset.
fn validate_trampoline_template_bounds() -> Result<usize, SmpError> {
    // These symbols delimit a linker-retained assembly object.
    let (start, end) = (
        core::ptr::addr_of!(ap_trampoline_start) as usize,
        core::ptr::addr_of!(ap_trampoline_end) as usize,
    );
    let size = end
        .checked_sub(start)
        .ok_or(SmpError::TrampolineTemplateInvalid)?;
    if size == 0 || size as u64 > TRAMPOLINE_PARAMETERS_OFFSET {
        return Err(SmpError::TrampolineTemplateInvalid);
    }
    Ok(size)
}

/// Copies and verifies the linked AP transition template in its reserved SIPI page.
///
/// This routine installs the template but does not itself send INIT/SIPI. Call
/// it from the bootstrap processor after reserving the low-memory page.
pub fn install_trampoline_template(page: ApTrampolinePage) -> Result<usize, SmpError> {
    let reserved = TRAMPOLINE_PAGE.load(Ordering::Acquire);
    if reserved == 0 || reserved != page.physical_address {
        return Err(SmpError::TrampolineAddressInvalid);
    }
    if trampoline_page_info(reserved)? != page {
        return Err(SmpError::TrampolineAddressInvalid);
    }
    if TRAMPOLINE_INSTALLED.load(Ordering::Acquire) {
        return validate_trampoline_template_bounds();
    }

    let size = validate_trampoline_template_bounds()?;
    let destination =
        crate::hhdm::physical_range_to_virtual(reserved, 4096).map_err(SmpError::Hhdm)? as *mut u8;
    let source = core::ptr::addr_of!(ap_trampoline_start);

    // SAFETY: The source symbols delimit the retained template. The destination
    // is one exclusively reserved, page-aligned PMM frame mapped through HHDM.
    unsafe {
        ptr::copy_nonoverlapping(source, destination, size);
    }

    for offset in 0..size {
        // SAFETY: Both addresses are within the validated source and destination ranges.
        let expected = unsafe { ptr::read(source.add(offset)) };
        let actual = unsafe { ptr::read_volatile(destination.add(offset)) };
        if actual != expected {
            return Err(SmpError::TrampolineCopyFailed);
        }
    }

    TRAMPOLINE_INSTALLED.store(true, Ordering::Release);
    Ok(size)
}

/// Physical page reserved for the real-mode AP startup trampoline.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ApTrampolinePage {
    pub physical_address: u64,
    pub sipi_vector: u8,
}

/// Allocates one zeroed, SIPI-addressable page for a future AP trampoline.
///
/// The allocator only returns usable memory below 1 MiB. No INIT or SIPI is
/// sent here; the page remains reserved for the later trampoline installation.
pub fn prepare_trampoline_page() -> Result<Option<ApTrampolinePage>, SmpError> {
    if cpu_count()? <= 1 {
        return Ok(None);
    }
    validate_trampoline_template_bounds()?;

    let existing = TRAMPOLINE_PAGE.load(Ordering::Acquire);
    if existing != 0 {
        return Ok(Some(trampoline_page_info(existing)?));
    }

    let physical_address = crate::pmm::allocate_zeroed_frame_below(0x10_0000)?
        .ok_or(SmpError::TrampolineAddressInvalid)?;

    if physical_address < 0x1000 || physical_address >= 0x10_0000 || physical_address % 4096 != 0 {
        crate::pmm::free_frame(physical_address).map_err(SmpError::Pmm)?;
        return Err(SmpError::TrampolineAddressInvalid);
    }

    if let Err(error) = crate::vmm::ensure_identity_executable_page(physical_address) {
        crate::pmm::free_frame(physical_address).map_err(SmpError::Pmm)?;
        return Err(SmpError::Vmm(error));
    }

    match TRAMPOLINE_PAGE.compare_exchange(0, physical_address, Ordering::AcqRel, Ordering::Acquire)
    {
        Ok(_) => Ok(Some(trampoline_page_info(physical_address)?)),
        Err(existing) => {
            crate::pmm::free_frame(physical_address).map_err(SmpError::Pmm)?;
            Ok(Some(trampoline_page_info(existing)?))
        }
    }
}

fn trampoline_page_info(physical_address: u64) -> Result<ApTrampolinePage, SmpError> {
    if !(0x1000..0x10_0000).contains(&physical_address) || physical_address % 4096 != 0 {
        return Err(SmpError::TrampolineAddressInvalid);
    }

    let vector =
        u8::try_from(physical_address / 4096).map_err(|_| SmpError::TrampolineAddressInvalid)?;

    Ok(ApTrampolinePage {
        physical_address,
        sipi_vector: vector,
    })
}

/// Describes the resources an AP needs before entering the kernel Rust code.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ApStartupInfo {
    pub logical_id: u32,
    pub apic_id: u32,
    pub processor_uid: u32,
    pub stack_top: u64,
    pub kernel_cr3: u64,
}

/// Versioned handoff data consumed by the future real-mode AP trampoline.
///
/// The structure is placed at a fixed offset in the reserved low-memory page.
/// Its layout is part of the trampoline ABI and must remain stable across
/// changes to the assembly entry sequence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C, align(8))]
pub struct ApTrampolineParameters {
    pub magic: u64,
    pub version: u32,
    pub size: u32,
    pub logical_id: u32,
    pub apic_id: u32,
    pub processor_uid: u32,
    pub paging_levels: u32,
    pub kernel_cr3: u64,
    pub stack_top: u64,
    pub kernel_entry: u64,
}

/// Byte offsets consumed by the position-independent AP trampoline.
pub mod trampoline_abi {
    use super::ApTrampolineParameters;

    pub const MAGIC: usize = core::mem::offset_of!(ApTrampolineParameters, magic);
    pub const VERSION: usize = core::mem::offset_of!(ApTrampolineParameters, version);
    pub const SIZE: usize = core::mem::offset_of!(ApTrampolineParameters, size);
    pub const LOGICAL_ID: usize = core::mem::offset_of!(ApTrampolineParameters, logical_id);
    pub const APIC_ID: usize = core::mem::offset_of!(ApTrampolineParameters, apic_id);
    pub const PROCESSOR_UID: usize = core::mem::offset_of!(ApTrampolineParameters, processor_uid);
    pub const PAGING_LEVELS: usize = core::mem::offset_of!(ApTrampolineParameters, paging_levels);
    pub const KERNEL_CR3: usize = core::mem::offset_of!(ApTrampolineParameters, kernel_cr3);
    pub const STACK_TOP: usize = core::mem::offset_of!(ApTrampolineParameters, stack_top);
    pub const KERNEL_ENTRY: usize = core::mem::offset_of!(ApTrampolineParameters, kernel_entry);
    pub const STRUCT_SIZE: usize = core::mem::size_of::<ApTrampolineParameters>();
}

// Keep the Rust structure and the future assembly ABI in lockstep at compile time.
const _: () = {
    assert!(trampoline_abi::MAGIC == 0);
    assert!(trampoline_abi::VERSION == 8);
    assert!(trampoline_abi::SIZE == 12);
    assert!(trampoline_abi::LOGICAL_ID == 16);
    assert!(trampoline_abi::APIC_ID == 20);
    assert!(trampoline_abi::PROCESSOR_UID == 24);
    assert!(trampoline_abi::PAGING_LEVELS == 28);
    assert!(trampoline_abi::KERNEL_CR3 == 32);
    assert!(trampoline_abi::STACK_TOP == 40);
    assert!(trampoline_abi::KERNEL_ENTRY == 48);
    assert!(trampoline_abi::STRUCT_SIZE == 56);
};

/// Checks the address-space assumptions required by the 32-bit AP transition.
///
/// The protected-mode trampoline loads CR3 through a 32-bit general-purpose
/// register, so roots above 4 GiB are rejected rather than truncated. The AP
/// must also inherit mappings for its kernel stack and Rust entry point.
fn validate_trampoline_address_space(
    logical_id: usize,
    stack_top: u64,
    kernel_cr3: u64,
) -> Result<u8, SmpError> {
    if stack_top == 0 || kernel_cr3 == 0 || kernel_cr3 > u64::from(u32::MAX) {
        return Err(SmpError::TrampolineAddressSpaceInvalid);
    }

    let levels =
        crate::vmm::active_paging_levels().map_err(|_| SmpError::TrampolineAddressSpaceInvalid)?;
    if levels != 4 && levels != 5 {
        return Err(SmpError::TrampolineAddressSpaceInvalid);
    }

    let (stack_base, expected_stack_top) =
        gdt::startup_stack_bounds(logical_id).map_err(SmpError::Gdt)?;
    if stack_top != expected_stack_top || stack_base >= stack_top {
        return Err(SmpError::TrampolineAddressSpaceInvalid);
    }

    // Verify every page touched by the complete downward-growing stack, not
    // merely its final byte. A gap would otherwise cause a fault after SIPI.
    let mut probe = stack_base;
    loop {
        if crate::vmm::translate(probe)
            .map_err(|_| SmpError::TrampolineAddressSpaceInvalid)?
            .is_none()
        {
            return Err(SmpError::TrampolineAddressSpaceInvalid);
        }

        let next_page = (probe & !0x0fff)
            .checked_add(0x1000)
            .ok_or(SmpError::TrampolineAddressSpaceInvalid)?;
        if next_page >= stack_top {
            break;
        }
        probe = next_page;
    }

    let stack_last_byte = stack_top - 1;
    let entry = ap_kernel_entry as *const () as u64;
    if crate::vmm::translate(stack_last_byte)
        .map_err(|_| SmpError::TrampolineAddressSpaceInvalid)?
        .is_none()
        || crate::vmm::translate(entry)
            .map_err(|_| SmpError::TrampolineAddressSpaceInvalid)?
            .is_none()
    {
        return Err(SmpError::TrampolineAddressSpaceInvalid);
    }

    Ok(levels)
}

/// Writes a validated AP handoff record into the reserved trampoline page.
///
/// This prepares metadata only. It does not execute the trampoline or send
/// INIT/SIPI to the target processor.
pub fn write_trampoline_parameters(info: &ApStartupInfo) -> Result<(), SmpError> {
    if info.logical_id == 0
        || info.apic_id > MAX_XAPIC_DESTINATION_ID
        || info.stack_top == 0
        || info.stack_top % 16 != 0
        || info.kernel_cr3 == 0
        || info.kernel_cr3 % 4096 != 0
    {
        return Err(SmpError::TrampolineParametersInvalid);
    }

    let cpu = cpu_info(info.logical_id as usize)?;
    if cpu.is_bsp
        || cpu.state != CpuState::Starting
        || cpu.apic_id != info.apic_id
        || cpu.processor_uid != info.processor_uid
    {
        return Err(SmpError::TrampolineParametersInvalid);
    }

    let active_cr3 =
        crate::vmm::active_root_physical().map_err(|_| SmpError::TrampolineParametersInvalid)?;
    if active_cr3 != info.kernel_cr3 {
        return Err(SmpError::TrampolineParametersInvalid);
    }
    let paging_levels = validate_trampoline_address_space(
        info.logical_id as usize,
        info.stack_top,
        info.kernel_cr3,
    )?;

    let page_address = TRAMPOLINE_PAGE.load(Ordering::Acquire);
    if page_address == 0 {
        return Err(SmpError::TrampolineAddressInvalid);
    }
    trampoline_page_info(page_address)?;

    let parameters = ApTrampolineParameters {
        magic: TRAMPOLINE_PARAMETERS_MAGIC,
        version: TRAMPOLINE_PARAMETERS_VERSION,
        size: core::mem::size_of::<ApTrampolineParameters>() as u32,
        logical_id: info.logical_id,
        apic_id: info.apic_id,
        processor_uid: info.processor_uid,
        paging_levels: u32::from(paging_levels),
        kernel_cr3: info.kernel_cr3,
        stack_top: info.stack_top,
        kernel_entry: ap_kernel_entry as *const () as u64,
    };

    let physical_address = page_address
        .checked_add(TRAMPOLINE_PARAMETERS_OFFSET)
        .ok_or(SmpError::TrampolineParametersInvalid)?;
    let virtual_address = crate::hhdm::physical_range_to_virtual(
        physical_address,
        core::mem::size_of::<ApTrampolineParameters>() as u64,
    )
    .map_err(SmpError::Hhdm)?;

    // SAFETY: The low-memory frame is exclusively reserved by SMP, and the
    // HHDM range was validated for the complete, aligned parameter structure.
    unsafe {
        ptr::write_volatile(virtual_address as *mut ApTrampolineParameters, parameters);
    }

    Ok(())
}

/// Claims a discovered AP and returns its reserved startup stack and identity.
///
/// The returned stack is kernel virtual memory. A future trampoline must load
/// the kernel CR3 before using it. This function does not send INIT/SIPI.
pub fn prepare_startup(logical_id: usize) -> Result<ApStartupInfo, SmpError> {
    let count = cpu_count()?;
    if logical_id == 0 || logical_id >= count {
        return Err(SmpError::InvalidLogicalId);
    }

    let slot = &CPUS[logical_id];
    let stack_top = gdt::startup_stack_top(logical_id).map_err(SmpError::Gdt)?;
    let kernel_cr3 =
        crate::vmm::active_root_physical().map_err(|_| SmpError::InvalidStateTransition)?;
    if stack_top % 16 != 0 || kernel_cr3 % 4096 != 0 {
        return Err(SmpError::InvalidStateTransition);
    }
    validate_trampoline_address_space(logical_id, stack_top, kernel_cr3)?;

    slot.state
        .compare_exchange(
            CpuState::Discovered as u8,
            CpuState::Starting as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .map_err(|_| SmpError::InvalidStateTransition)?;

    Ok(ApStartupInfo {
        logical_id: logical_id as u32,
        apic_id: slot.apic_id.load(Ordering::Relaxed),
        processor_uid: slot.processor_uid.load(Ordering::Relaxed),
        stack_top,
        kernel_cr3,
    })
}

/// Starts one application processor using the serialized xAPIC INIT/SIPI sequence.
///
/// The trampoline page must already be installed and the BSP must have
/// initialized the local APIC and PIT. This routine waits for the AP's
/// per-CPU descriptor and Local APIC initialization before returning.
/// Only one AP may be started at a time because the handoff record is shared.
/// Releases one Limine-parked application processor into the kernel.
///
/// Limine has already brought the AP into the BSP's 64-bit execution state and
/// supplied a private startup stack. The atomic goto_address publication is
/// the protocol-defined release mechanism; no low-memory SIPI trampoline is used.
pub fn start_application_processor(logical_id: usize) -> Result<(), SmpError> {
    const ONLINE_TIMEOUT_INTERVALS: usize = 100;
    const ONLINE_POLL_INTERVAL_US: u32 = 10_000;

    let rflags: u64;
    // SAFETY: PUSHFQ reads the current interrupt state without modifying it.
    unsafe {
        core::arch::asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    if rflags & (1 << 9) != 0 {
        return Err(SmpError::CpuInterruptsEnabled);
    }

    let _guard = StartupLockGuard::acquire()?;
    let count = cpu_count()?;
    if logical_id == 0 || logical_id >= count {
        return Err(SmpError::InvalidLogicalId);
    }

    let Some(response) = limine_smp_response() else {
        return Err(SmpError::TrampolineNotInstalled);
    };
    // SAFETY: The Limine response remains valid after boot.
    let response_ref = unsafe { &*response };
    if response_ref.cpus.is_null()
        || response_ref.cpu_count < count as u64
        || response_ref.cpu_count > MAX_LOCAL_APIC_CPUS as u64
    {
        return Err(SmpError::InvalidTopology);
    }

    let slot = &CPUS[logical_id];
    let apic_id = slot.apic_id.load(Ordering::Acquire);
    let processor_uid = slot.processor_uid.load(Ordering::Acquire);
    let mut target = core::ptr::null_mut();
    for index in 0..response_ref.cpu_count as usize {
        // SAFETY: Limine supplies an array with cpu_count valid descriptor pointers.
        let candidate = unsafe { response_ref.cpus.add(index).read_volatile() };
        if candidate.is_null() {
            return Err(SmpError::InvalidTopology);
        }
        // SAFETY: Each candidate points to a Limine-owned CPU descriptor.
        let descriptor = unsafe { &*candidate };
        if descriptor.lapic_id == apic_id && descriptor.processor_id == processor_uid {
            target = candidate;
            break;
        }
    }
    if target.is_null() {
        return Err(SmpError::InvalidTopology);
    }

    // SAFETY: goto_address is naturally aligned in the Limine descriptor.
    // Limine guarantees it is NULL until the BSP releases the parked AP.
    let goto_address = unsafe {
        let field = core::ptr::addr_of_mut!((*target).goto_address);
        core::sync::atomic::AtomicUsize::from_ptr(field)
    };
    if goto_address.load(Ordering::Acquire) != 0 {
        return Err(SmpError::InvalidStateTransition);
    }

    slot.state
        .compare_exchange(
            CpuState::Discovered as u8,
            CpuState::Starting as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .map_err(|_| SmpError::InvalidStateTransition)?;

    // SAFETY: Limine specifies a release atomic store as the AP release operation.
    goto_address.store(
        limine_application_processor_entry as *const () as usize,
        Ordering::Release,
    );

    let result = (|| {
        for _ in 0..ONLINE_TIMEOUT_INTERVALS {
            match cpu_info(logical_id)?.state {
                CpuState::Online => return Ok(()),
                CpuState::Failed => return Err(SmpError::StartupFailed),
                CpuState::Discovered => return Err(SmpError::InvalidStateTransition),
                CpuState::Starting => {}
            }
            crate::pit::delay_microseconds(ONLINE_POLL_INTERVAL_US)?;
        }
        Err(SmpError::StartupTimeout)
    })();

    if result.is_err() {
        let _ = mark_failed(logical_id);
    }
    result
}

struct StartupLockGuard;

impl StartupLockGuard {
    fn acquire() -> Result<Self, SmpError> {
        const MAX_LOCK_SPINS: usize = 1_000_000;
        for _ in 0..MAX_LOCK_SPINS {
            if STARTUP_LOCK
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return Ok(Self);
            }
            core::hint::spin_loop();
        }
        Err(SmpError::StartupBusy)
    }
}

impl Drop for StartupLockGuard {
    fn drop(&mut self) {
        STARTUP_LOCK.store(false, Ordering::Release);
    }
}

/// Atomically claims a discovered AP slot for the future startup sequence.
pub fn mark_starting(logical_id: usize) -> Result<(), SmpError> {
    transition_ap(logical_id, CpuState::Discovered, CpuState::Starting)
}

/// Marks an AP online after its startup trampoline and per-CPU setup complete.
pub fn mark_online(logical_id: usize) -> Result<(), SmpError> {
    transition_ap(logical_id, CpuState::Starting, CpuState::Online)
}

/// Marks an AP startup attempt as failed without changing other CPU slots.
pub fn mark_failed(logical_id: usize) -> Result<(), SmpError> {
    transition_ap(logical_id, CpuState::Starting, CpuState::Failed)
}

fn transition_ap(logical_id: usize, expected: CpuState, next: CpuState) -> Result<(), SmpError> {
    let count = cpu_count()?;
    if logical_id == 0 || logical_id >= count {
        return Err(SmpError::InvalidLogicalId);
    }

    CPUS[logical_id]
        .state
        .compare_exchange(
            expected as u8,
            next as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .map(|_| ())
        .map_err(|_| SmpError::InvalidStateTransition)
}

/// Kernel-mode entry point selected by the AP trampoline after paging is active.
///
/// The trampoline passes the logical CPU ID in RDI and must already have loaded
/// the kernel CR3, this CPU's startup stack, and the shared kernel code mapping.
/// Interrupts remain disabled until a later scheduler stage explicitly enables
/// them. This entry point performs only per-CPU descriptor setup and registration.
pub extern "C" fn ap_kernel_entry(logical_id: u64) -> ! {
    // SAFETY: The AP enters at CPL0 with the kernel page tables active.
    unsafe {
        core::arch::asm!("cli", options(nomem, nostack));
    }

    let logical_id = match usize::try_from(logical_id) {
        Ok(value) if value != 0 && value < cpu_count().unwrap_or(0) => value,
        _ => halt_application_processor(),
    };

    let _ = writeln!(
        crate::serial::SerialWriter,
        "[AP] logical CPU {} entered kernel",
        logical_id
    );

    if gdt::initialize_cpu(logical_id).is_err() {
        let _ = mark_failed(logical_id);
        halt_application_processor();
    }
    let _ = writeln!(
        crate::serial::SerialWriter,
        "[AP] logical CPU {} GDT/TSS ready",
        logical_id
    );

    crate::idt::load_current();
    let _ = writeln!(
        crate::serial::SerialWriter,
        "[AP] logical CPU {} IDT loaded",
        logical_id
    );

    if crate::apic::initialize_current_cpu().is_err() {
        let _ = mark_failed(logical_id);
        halt_application_processor();
    }

    if crate::security::initialize().is_err() {
        let _ = mark_failed(logical_id);
        halt_application_processor();
    }
    let _ = writeln!(
        crate::serial::SerialWriter,
        "[AP] logical CPU {} Local APIC ready",
        logical_id
    );

    match current_logical_id() {
        Ok(current_id) if current_id == logical_id => {
            let _ = writeln!(
                crate::serial::SerialWriter,
                "[AP] logical CPU {} identity verified",
                current_id
            );
        }
        _ => {
            let _ = mark_failed(logical_id);
            halt_application_processor();
        }
    }

    if crate::vmm::register_current_cpu_address_space().is_err() {
        let _ = mark_failed(logical_id);
        halt_application_processor();
    }

    if mark_online(logical_id).is_err() {
        let _ = mark_failed(logical_id);
        halt_application_processor();
    }

    if crate::scheduler::run_application_processor().is_err() {
        let _ = writeln!(
            crate::serial::SerialWriter,
            "[AP] logical CPU {} scheduler failed",
            logical_id
        );
        halt_application_processor();
    }

    let _ = writeln!(
        crate::serial::SerialWriter,
        "[AP] logical CPU {} scheduler stopped",
        logical_id
    );
    halt_application_processor()
}

fn halt_application_processor() -> ! {
    loop {
        // SAFETY: This AP has interrupts disabled and must not execute further work yet.
        unsafe {
            core::arch::asm!("hlt", options(nomem, nostack));
        }
    }
}
