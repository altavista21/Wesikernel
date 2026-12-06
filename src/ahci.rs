//! PCI AHCI controller matching and safe BAR discovery.
//!
//! MMIO mapping uses a dedicated uncached virtual window. Bus mastering and
//! controller DMA remain disabled until DMA-safe structures are implemented.

use core::arch::asm;
use core::ptr;
use core::sync::atomic::{fence, AtomicBool, AtomicU64, Ordering};

use crate::driver::{self, DriverDescriptor, DriverError, ProbeResult};
use crate::memory::{self, MemoryMapError};
use crate::pat::PatInfo;
use crate::pci::{self, BarKind, PciConfigError, PciDevice};
use crate::vmm::{self, PageFlags, VmmError};

pub const AHCI_CLASS: u8 = 0x01;
pub const AHCI_SUBCLASS: u8 = 0x06;
pub const AHCI_PROGRAMMING_INTERFACE: u8 = 0x01;
const AHCI_REGISTER_BAR: u8 = 5;
const AHCI_REGISTER_WINDOW_SIZE: u64 = 0x1100;
const PAGE_SIZE: u64 = 4096;
const PAGE_MASK: u64 = PAGE_SIZE - 1;
const AHCI_MMIO_VIRTUAL_BASE: u64 = 0xffff_fe00_0002_0000;

static AHCI_MMIO_PHYSICAL_BASE: AtomicU64 = AtomicU64::new(0);

static AHCI_DRIVER: DriverDescriptor = DriverDescriptor {
    name: "ahci",
    class_code: Some(AHCI_CLASS),
    subclass: Some(AHCI_SUBCLASS),
    probe,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AhciError {
    NotAhciController,
    MissingRegisterBar,
    InvalidRegisterBar,
    Driver(DriverError),
    Pci(PciConfigError),
    MemoryMap(MemoryMapError),
    Hhdm,
    Vmm(VmmError),
    NoUncachedPatEntry,
    InvalidPatMemoryType,
    CacheAliasConflict,
    VirtualAddressConflict,
    AddressOverflow,
    AlreadyMappedToDifferentController,
    MappingRollbackFailed,
    NotMapped,
    HbaResetInProgress,
    InvalidVersion,
    InvalidPortMask,
    UnsupportedDmaDevice,
    DmaAlreadyPrepared,
    DmaAllocationFailed,
    DmaAddressWidth,
    DmaAlignment,
    DmaPmm(crate::pmm::PmmError),
    DmaHhdm(crate::hhdm::HhdmError),
    PortBusy,
    Timeout,
    DeviceError,
    InvalidIdentifyData,
    UnsupportedSectorSize,
    TransferTooLarge,
    ControllerNotReady,
    Block(crate::block::BlockError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AhciController {
    pub pci_address: crate::pci::PciAddress,
    pub register_base: u64,
    pub register_bar: u8,
}

/// Describes the mapped AHCI register aperture. No register is accessed by mapping it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AhciRegisterWindow {
    pub physical_base: u64,
    pub virtual_base: u64,
    pub length: u64,
}

impl AhciRegisterWindow {
    /// Returns the virtual address of one 32-bit register within the mapped aperture.
    pub fn register_address(&self, offset: u64) -> Result<u64, AhciError> {
        if offset & 3 != 0 || offset.checked_add(4).ok_or(AhciError::AddressOverflow)? > self.length
        {
            return Err(AhciError::AddressOverflow);
        }
        self.virtual_base
            .checked_add(offset)
            .ok_or(AhciError::AddressOverflow)
    }
}

pub const MAX_AHCI_PORTS: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AhciDeviceType {
    None,
    Sata,
    Satapi,
    EnclosureManagement,
    PortMultiplier,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AhciPortInfo {
    pub port: u8,
    pub sata_status: u32,
    pub signature: u32,
    pub command: u32,
    pub task_file_data: u32,
    pub interrupt_status: u32,
    pub sata_error: u32,
    pub sata_active: u32,
    pub command_issue: u32,
    pub device_type: AhciDeviceType,
}

impl AhciPortInfo {
    const EMPTY: Self = Self {
        port: 0,
        sata_status: 0,
        signature: 0,
        command: 0,
        task_file_data: 0,
        interrupt_status: 0,
        sata_error: 0,
        sata_active: 0,
        command_issue: 0,
        device_type: AhciDeviceType::None,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AhciRegisters {
    pub capability: u32,
    pub global_control: u32,
    pub interrupt_status: u32,
    pub implemented_ports: u32,
    pub version_major: u16,
    pub version_minor: u16,
    pub capability2: u32,
    pub bios_handoff: Option<u32>,
    pub port_count: u8,
    pub command_slots: u8,
    pub supports_64bit_dma: bool,
    pub ahci_enabled: bool,
    pub bios_owned: bool,
    pub implemented_port_count: u8,
    pub connected_port_count: u8,
    pub ports: [AhciPortInfo; MAX_AHCI_PORTS],
}

/// Reads HBA capabilities and implemented-port link state without writing registers.
///
/// Port registers are read only when GHC.AE is already set. This routine never
/// requests a controller reset, performs BIOS handoff, enables interrupts, or
/// enables DMA.
pub fn read_registers(window: &AhciRegisterWindow) -> Result<AhciRegisters, AhciError> {
    if AHCI_MMIO_PHYSICAL_BASE.load(Ordering::Acquire) != window.physical_base {
        return Err(AhciError::NotMapped);
    }

    let capability = read_mmio_register(window, 0x00)?;
    let global_control = read_mmio_register(window, 0x04)?;
    let interrupt_status = read_mmio_register(window, 0x08)?;
    let implemented_ports = read_mmio_register(window, 0x0c)?;
    let version = read_mmio_register(window, 0x10)?;
    let capability2 = read_mmio_register(window, 0x24)?;
    let bios_handoff = if capability2 & 1 != 0 {
        Some(read_mmio_register(window, 0x28)?)
    } else {
        None
    };

    if global_control & 1 != 0 {
        return Err(AhciError::HbaResetInProgress);
    }

    let version_major = (version >> 16) as u16;
    let version_minor = version as u16;
    if version_major == 0 {
        return Err(AhciError::InvalidVersion);
    }

    let port_count = ((capability & 0x1f) + 1) as u8;
    let command_slots = (((capability >> 8) & 0x1f) + 1) as u8;
    let valid_port_mask = if port_count as usize == MAX_AHCI_PORTS {
        u32::MAX
    } else {
        (1_u32 << port_count) - 1
    };
    if implemented_ports & !valid_port_mask != 0 {
        return Err(AhciError::InvalidPortMask);
    }

    let mut ports = [AhciPortInfo::EMPTY; MAX_AHCI_PORTS];
    let mut implemented_port_count = 0_u8;
    let mut connected_port_count = 0_u8;
    let ahci_enabled = global_control & (1 << 31) != 0;
    let bios_owned = bios_handoff.is_some_and(|value| value & 1 != 0);

    if ahci_enabled && !bios_owned {
        for port_index in 0..port_count {
            let port_bit = 1_u32 << port_index;
            if implemented_ports & port_bit == 0 {
                continue;
            }

            let port_base = 0x100_u64
                .checked_add(u64::from(port_index) * 0x80)
                .ok_or(AhciError::AddressOverflow)?;
            let command = read_mmio_register(window, port_base + 0x18)?;
            let task_file_data = read_mmio_register(window, port_base + 0x20)?;
            let signature = read_mmio_register(window, port_base + 0x24)?;
            let sata_status = read_mmio_register(window, port_base + 0x28)?;
            let interrupt_status = read_mmio_register(window, port_base + 0x10)?;
            let sata_error = read_mmio_register(window, port_base + 0x30)?;
            let sata_active = read_mmio_register(window, port_base + 0x34)?;
            let command_issue = read_mmio_register(window, port_base + 0x38)?;
            let device_type = classify_device(signature, sata_status);

            if sata_status & 0x0f == 3 {
                connected_port_count += 1;
            }
            ports[port_index as usize] = AhciPortInfo {
                port: port_index,
                sata_status,
                signature,
                command,
                task_file_data,
                interrupt_status,
                sata_error,
                sata_active,
                command_issue,
                device_type,
            };
            implemented_port_count += 1;
        }
    }

    Ok(AhciRegisters {
        capability,
        global_control,
        interrupt_status,
        implemented_ports,
        version_major,
        version_minor,
        capability2,
        bios_handoff,
        port_count,
        command_slots,
        supports_64bit_dma: capability & (1 << 31) != 0,
        ahci_enabled,
        bios_owned,
        implemented_port_count,
        connected_port_count,
        ports,
    })
}

const AHCI_DMA_PAGE_SIZE: u64 = 4096;
const AHCI_DMA_FRAME_COUNT: usize = 4;
const AHCI_DMA_ADDRESS_LIMIT_32: u64 = 0x1_0000_0000;

static AHCI_DMA_PREPARED: AtomicBool = AtomicBool::new(false);
static AHCI_DMA_PORT: AtomicU64 = AtomicU64::new(u64::MAX);
static AHCI_DMA_COMMAND_LIST: AtomicU64 = AtomicU64::new(0);
static AHCI_DMA_RECEIVED_FIS: AtomicU64 = AtomicU64::new(0);
static AHCI_DMA_COMMAND_TABLE: AtomicU64 = AtomicU64::new(0);
static AHCI_DMA_DATA_BUFFER: AtomicU64 = AtomicU64::new(0);
static AHCI_DMA_DATA_BUFFER_VIRTUAL: AtomicU64 = AtomicU64::new(0);
static AHCI_PORT_INDEX: AtomicU64 = AtomicU64::new(u64::MAX);
static AHCI_PCI_ADDRESS: AtomicU64 = AtomicU64::new(0);
static AHCI_SECTOR_SIZE: AtomicU64 = AtomicU64::new(512);
static AHCI_IO_READY: AtomicBool = AtomicBool::new(false);
static AHCI_IO_LOCK: AtomicBool = AtomicBool::new(false);
static AHCI_BLOCK_DEVICE_REGISTERED: AtomicBool = AtomicBool::new(false);
const AHCI_COMMAND_TIMEOUT: usize = 10_000_000;
const AHCI_MAX_TRANSFER_BYTES: usize = AHCI_DMA_PAGE_SIZE as usize;

#[repr(C)]
#[derive(Clone, Copy)]
struct AhciCommandHeader {
    flags: u16,
    prdt_length: u16,
    transferred_bytes: u32,
    command_table_base: u32,
    command_table_base_upper: u32,
    reserved: [u32; 4],
}

impl AhciCommandHeader {
    const EMPTY: Self = Self {
        flags: 0,
        prdt_length: 0,
        transferred_bytes: 0,
        command_table_base: 0,
        command_table_base_upper: 0,
        reserved: [0; 4],
    };
}

#[repr(C, align(1024))]
struct AhciCommandList {
    headers: [AhciCommandHeader; 32],
}

#[repr(C, align(256))]
struct AhciReceivedFis {
    bytes: [u8; 256],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AhciPrdtEntry {
    data_base: u32,
    data_base_upper: u32,
    reserved: u32,
    byte_count_and_interrupt: u32,
}

#[repr(C, align(128))]
struct AhciCommandTable {
    command_fis: [u8; 64],
    atapi_command: [u8; 16],
    reserved: [u8; 48],
    prdt: [AhciPrdtEntry; 1],
}

/// Physical addresses of pinned, zeroed AHCI DMA structures.
/// These pages remain allocated for the controller lifetime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AhciDmaResources {
    pub port: u8,
    pub command_list_physical: u64,
    pub received_fis_physical: u64,
    pub command_table_physical: u64,
    pub data_buffer_physical: u64,
}

/// Allocates and lays out DMA structures without programming the HBA.
/// Bus mastering, port engines, and command issue remain untouched.
pub fn prepare_dma_resources(
    registers: &AhciRegisters,
    port: &AhciPortInfo,
) -> Result<AhciDmaResources, AhciError> {
    if !registers.ahci_enabled
        || registers.bios_owned
        || port.device_type != AhciDeviceType::Sata
        || port.port >= registers.port_count
        || registers.implemented_ports & (1_u32 << port.port) == 0
    {
        return Err(AhciError::UnsupportedDmaDevice);
    }

    if AHCI_DMA_PREPARED.load(Ordering::Acquire) {
        if AHCI_DMA_PORT.load(Ordering::Relaxed) == u64::from(port.port) {
            return Ok(AhciDmaResources {
                port: port.port,
                command_list_physical: AHCI_DMA_COMMAND_LIST.load(Ordering::Relaxed),
                received_fis_physical: AHCI_DMA_RECEIVED_FIS.load(Ordering::Relaxed),
                command_table_physical: AHCI_DMA_COMMAND_TABLE.load(Ordering::Relaxed),
                data_buffer_physical: AHCI_DMA_DATA_BUFFER.load(Ordering::Relaxed),
            });
        }
        return Err(AhciError::DmaAlreadyPrepared);
    }

    AHCI_DMA_PREPARED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .map_err(|_| AhciError::DmaAlreadyPrepared)?;

    let address_limit = if registers.supports_64bit_dma {
        u64::MAX
    } else {
        AHCI_DMA_ADDRESS_LIMIT_32
    };
    let mut frames = [0_u64; AHCI_DMA_FRAME_COUNT];
    let mut allocated = 0_usize;

    while allocated < AHCI_DMA_FRAME_COUNT {
        match crate::pmm::allocate_zeroed_frame_below(address_limit) {
            Ok(Some(physical)) => {
                if physical & (AHCI_DMA_PAGE_SIZE - 1) != 0 {
                    let _ = crate::pmm::free_frame(physical);
                    release_dma_frames(&frames, allocated);
                    AHCI_DMA_PREPARED.store(false, Ordering::Release);
                    return Err(AhciError::DmaAlignment);
                }
                frames[allocated] = physical;
                allocated += 1;
            }
            Ok(None) => {
                release_dma_frames(&frames, allocated);
                AHCI_DMA_PREPARED.store(false, Ordering::Release);
                return Err(AhciError::DmaAllocationFailed);
            }
            Err(error) => {
                release_dma_frames(&frames, allocated);
                AHCI_DMA_PREPARED.store(false, Ordering::Release);
                return Err(AhciError::DmaPmm(error));
            }
        }
    }

    if !registers.supports_64bit_dma
        && frames.iter().any(|physical| {
            *physical >= AHCI_DMA_ADDRESS_LIMIT_32
                || physical
                    .checked_add(AHCI_DMA_PAGE_SIZE)
                    .is_none_or(|end| end > AHCI_DMA_ADDRESS_LIMIT_32)
        })
    {
        release_dma_frames(&frames, allocated);
        AHCI_DMA_PREPARED.store(false, Ordering::Release);
        return Err(AhciError::DmaAddressWidth);
    }

    let mut virtual_frames = [0_u64; AHCI_DMA_FRAME_COUNT];
    for index in 0..AHCI_DMA_FRAME_COUNT {
        match crate::hhdm::physical_range_to_virtual(frames[index], AHCI_DMA_PAGE_SIZE) {
            Ok(virtual_address) => virtual_frames[index] = virtual_address,
            Err(error) => {
                release_dma_frames(&frames, allocated);
                AHCI_DMA_PREPARED.store(false, Ordering::Release);
                return Err(AhciError::DmaHhdm(error));
            }
        }
    }

    let mut command_list = AhciCommandList {
        headers: [AhciCommandHeader::EMPTY; 32],
    };
    command_list.headers[0].command_table_base = frames[2] as u32;
    command_list.headers[0].command_table_base_upper = (frames[2] >> 32) as u32;

    // SAFETY: Each virtual address is a validated HHDM mapping of a distinct,
    // PMM-owned, zeroed 4 KiB frame. The structure alignments are satisfied by
    // the page-aligned physical and virtual frame addresses.
    unsafe {
        ptr::write(virtual_frames[0] as *mut AhciCommandList, command_list);
        ptr::write(
            virtual_frames[1] as *mut AhciReceivedFis,
            AhciReceivedFis { bytes: [0; 256] },
        );
        ptr::write(
            virtual_frames[2] as *mut AhciCommandTable,
            AhciCommandTable {
                command_fis: [0; 64],
                atapi_command: [0; 16],
                reserved: [0; 48],
                prdt: [AhciPrdtEntry {
                    data_base: 0,
                    data_base_upper: 0,
                    reserved: 0,
                    byte_count_and_interrupt: 0,
                }; 1],
            },
        );
    }

    AHCI_DMA_COMMAND_LIST.store(frames[0], Ordering::Relaxed);
    AHCI_DMA_RECEIVED_FIS.store(frames[1], Ordering::Relaxed);
    AHCI_DMA_COMMAND_TABLE.store(frames[2], Ordering::Relaxed);
    AHCI_DMA_DATA_BUFFER.store(frames[3], Ordering::Relaxed);
    AHCI_DMA_DATA_BUFFER_VIRTUAL.store(virtual_frames[3], Ordering::Relaxed);
    AHCI_DMA_PORT.store(u64::from(port.port), Ordering::Relaxed);
    AHCI_DMA_PREPARED.store(true, Ordering::Release);

    Ok(AhciDmaResources {
        port: port.port,
        command_list_physical: frames[0],
        received_fis_physical: frames[1],
        command_table_physical: frames[2],
        data_buffer_physical: frames[3],
    })
}

fn release_dma_frames(frames: &[u64; AHCI_DMA_FRAME_COUNT], count: usize) {
    for physical in frames.iter().take(count).rev() {
        let _ = crate::pmm::free_frame(*physical);
    }
}

/// Classifies a port using its signature and current SATA link state.
fn classify_device(signature: u32, sata_status: u32) -> AhciDeviceType {
    if sata_status & 0x0f != 3 {
        return AhciDeviceType::None;
    }

    match signature {
        0x0000_0101 => AhciDeviceType::Sata,
        0xeb14_0101 => AhciDeviceType::Satapi,
        0xc33c_0101 => AhciDeviceType::EnclosureManagement,
        0x9669_0101 => AhciDeviceType::PortMultiplier,
        _ => AhciDeviceType::Unknown,
    }
}

fn read_mmio_register(window: &AhciRegisterWindow, offset: u64) -> Result<u32, AhciError> {
    let address = window.register_address(offset)? as *const u32;

    // SAFETY: The caller verified the AHCI mapping is active, the address is
    // aligned and within the validated HBA aperture, and the mapping is uncached.
    Ok(unsafe { ptr::read_volatile(address) })
}

/// Registers the AHCI matcher. It does not initialize the controller.
pub fn register_driver() -> Result<(), DriverError> {
    driver::register(&AHCI_DRIVER)
}

/// Returns true for a standard AHCI PCI programming interface.
pub fn is_ahci_device(device: &PciDevice) -> bool {
    device.class_code == AHCI_CLASS
        && device.subclass == AHCI_SUBCLASS
        && device.programming_interface == AHCI_PROGRAMMING_INTERFACE
}

/// Reads and validates the AHCI ABAR without mapping or dereferencing it.
pub fn discover(device: &PciDevice) -> Result<AhciController, AhciError> {
    if !is_ahci_device(device) {
        return Err(AhciError::NotAhciController);
    }

    let bar = pci::read_bar(device, AHCI_REGISTER_BAR).ok_or(AhciError::MissingRegisterBar)?;
    let valid_memory_bar = matches!(
        bar.kind,
        BarKind::Memory32 { .. } | BarKind::Memory64 { .. }
    );
    if !valid_memory_bar || bar.base == 0 || bar.base & 0x3ff != 0 {
        return Err(AhciError::InvalidRegisterBar);
    }

    Ok(AhciController {
        pci_address: device.address,
        register_base: bar.base,
        register_bar: AHCI_REGISTER_BAR,
    })
}

/// Maps the HBA register aperture with the PAT-selected uncached memory type.
///
/// This validates the complete physical aperture, rejects RAM overlaps and
/// cache-type aliases, enables PCI memory decoding only, and never enables
/// bus mastering or accesses an AHCI register.
pub fn map_registers(
    controller: &AhciController,
    pat: &PatInfo,
) -> Result<AhciRegisterWindow, AhciError> {
    let existing = AHCI_MMIO_PHYSICAL_BASE.load(Ordering::Acquire);
    if existing != 0 {
        if existing != controller.register_base {
            return Err(AhciError::AlreadyMappedToDifferentController);
        }
        let page_offset = controller.register_base & PAGE_MASK;
        return Ok(AhciRegisterWindow {
            physical_base: controller.register_base,
            virtual_base: AHCI_MMIO_VIRTUAL_BASE + page_offset,
            length: AHCI_REGISTER_WINDOW_SIZE,
        });
    }

    let pat_index = pat.uncached_index.ok_or(AhciError::NoUncachedPatEntry)?;
    let memory_type = *pat
        .entries
        .get(pat_index as usize)
        .ok_or(AhciError::InvalidPatMemoryType)?;
    if memory_type != 0 && memory_type != 7 {
        return Err(AhciError::InvalidPatMemoryType);
    }

    let page_base = controller.register_base & !PAGE_MASK;
    let page_offset = controller.register_base & PAGE_MASK;
    let covered_length = page_offset
        .checked_add(AHCI_REGISTER_WINDOW_SIZE)
        .ok_or(AhciError::AddressOverflow)?;
    let mapped_length = covered_length
        .checked_add(PAGE_MASK)
        .ok_or(AhciError::AddressOverflow)?
        & !PAGE_MASK;
    let page_count = mapped_length / PAGE_SIZE;

    if page_count == 0 || page_count > 2 {
        return Err(AhciError::AddressOverflow);
    }

    pci::enable_decoding(controller.pci_address, false, true).map_err(AhciError::Pci)?;

    for page_index in 0..page_count {
        let physical_page = page_base
            .checked_add(page_index * PAGE_SIZE)
            .ok_or(AhciError::AddressOverflow)?;
        memory::validate_mmio_range(physical_page, PAGE_SIZE).map_err(AhciError::MemoryMap)?;

        match memory::validate_hhdm_range(physical_page, PAGE_SIZE) {
            Ok(()) => {
                let alias =
                    crate::hhdm::physical_to_virtual(physical_page).map_err(|_| AhciError::Hhdm)?;
                if let Some(alias_index) = vmm::cache_index(alias).map_err(AhciError::Vmm)? {
                    let alias_type = *pat
                        .entries
                        .get(alias_index as usize)
                        .ok_or(AhciError::InvalidPatMemoryType)?;
                    if alias_type != memory_type {
                        return Err(AhciError::CacheAliasConflict);
                    }
                }
            }
            Err(MemoryMapError::RangeNotMapped | MemoryMapError::RangeNotDescribed) => {}
            Err(error) => return Err(AhciError::MemoryMap(error)),
        }

        let virtual_page = AHCI_MMIO_VIRTUAL_BASE
            .checked_add(page_index * PAGE_SIZE)
            .ok_or(AhciError::AddressOverflow)?;
        if vmm::translate(virtual_page)
            .map_err(AhciError::Vmm)?
            .is_some()
        {
            return Err(AhciError::VirtualAddressConflict);
        }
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

    let mut mapped_pages = 0_u64;
    for page_index in 0..page_count {
        let physical_page = page_base + page_index * PAGE_SIZE;
        let virtual_page = AHCI_MMIO_VIRTUAL_BASE + page_index * PAGE_SIZE;
        if let Err(error) = vmm::map_page(virtual_page, physical_page, flags) {
            for rollback_index in (0..mapped_pages).rev() {
                let rollback_address = AHCI_MMIO_VIRTUAL_BASE + rollback_index * PAGE_SIZE;
                match vmm::unmap_page(rollback_address) {
                    Ok(_) => {}
                    Err(_) => return Err(AhciError::MappingRollbackFailed),
                }
            }
            return Err(AhciError::Vmm(error));
        }
        mapped_pages += 1;
    }

    AHCI_MMIO_PHYSICAL_BASE.store(controller.register_base, Ordering::Release);
    Ok(AhciRegisterWindow {
        physical_base: controller.register_base,
        virtual_base: AHCI_MMIO_VIRTUAL_BASE + page_offset,
        length: AHCI_REGISTER_WINDOW_SIZE,
    })
}

fn probe(device: &PciDevice) -> ProbeResult {
    if !is_ahci_device(device) {
        return ProbeResult::Unsupported;
    }

    match discover(device) {
        Ok(_) => ProbeResult::Bound,
        Err(_) => ProbeResult::Failed,
    }
}
