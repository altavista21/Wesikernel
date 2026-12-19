//! PCI AHCI controller matching and safe BAR discovery.
//!
//! MMIO mapping uses a dedicated uncached virtual window. AHCI remains a
//! trusted Ring 0 driver. When VT-d is active, pinned command/FIS/table/data
//! pages are mapped into its requester domain before PCI bus mastering; if
//! isolation cannot be established, controller bus mastering stays disabled.

use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering, fence};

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
static AHCI_CONTROLLER_BDF: AtomicU64 = AtomicU64::new(0);
static AHCI_QEMU_TEST_CONTROLLER_BDF: AtomicU64 = AtomicU64::new(0);
static AHCI_QEMU_TEST_QUIESCE_PENDING: AtomicBool = AtomicBool::new(false);
static AHCI_QEMU_TIMEOUT_TEST_PORT: AtomicU8 = AtomicU8::new(u8::MAX);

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
    Vtd(crate::vtd::VtdError),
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
    DmaQuarantined,
    DmaAllocationFailed,
    DmaAddressWidth,
    DmaAlignment,
    DmaPmm(crate::pmm::PmmError),
    DmaHhdm(crate::hhdm::HhdmError),
    PortBusy,
    Timeout,
    StopCommandEngineTimeout,
    StopFisReceiveTimeout,
    ComresetPulseTimeout,
    LinkDetectionTimeout,
    LinkActiveTimeout,
    TaskFileReadyTimeout(u32),
    StartFisReceiveTimeout,
    StartCommandEngineTimeout,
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

/// Proof that one AHCI requester was stopped and bus mastering was read back
/// disabled. Revalidated against hardware before privileged DMA teardown.
#[must_use]
pub struct AhciQuiesceToken {
    requester: crate::pci::PciAddress,
    window: AhciRegisterWindow,
    port_count: u8,
    implemented_ports: u32,
}

/// Validates the hardware-visible conditions required before DMA teardown.
fn quiescence_registers_are_idle(
    pci_command: u16,
    command_issue: u32,
    sata_active: u32,
    port_command: u32,
) -> bool {
    pci_command & (1 << 2) == 0
        && command_issue == 0
        && sata_active == 0
        && port_command & ((1 << 15) | (1 << 14)) == 0
}

/// Exercises quiescence proof validation against stale and active-device states.
pub fn quiescence_validation_self_check() -> bool {
    let idle = quiescence_registers_are_idle(0x0002, 0, 0, 0x0000_0001);
    let bus_master_enabled = quiescence_registers_are_idle(0x0006, 0, 0, 0);
    let command_in_flight = quiescence_registers_are_idle(0x0002, 1, 0, 0);
    let sata_active = quiescence_registers_are_idle(0x0002, 0, 1, 0);
    let command_engine_running = quiescence_registers_are_idle(0x0002, 0, 0, 1 << 15);
    let fis_engine_running = quiescence_registers_are_idle(0x0002, 0, 0, 1 << 14);
    idle && !bus_master_enabled
        && !command_in_flight
        && !sata_active
        && !command_engine_running
        && !fis_engine_running
}

impl AhciQuiesceToken {
    pub(crate) const fn requester(&self) -> crate::pci::PciAddress {
        self.requester
    }

    /// A stale proof cannot authorize teardown after BME or an AHCI engine restarts.
    pub(crate) fn is_still_quiesced(&self) -> bool {
        if AHCI_MMIO_PHYSICAL_BASE.load(Ordering::Acquire) != self.window.physical_base {
            return false;
        }
        let pci_command = match pci::read_config(self.requester, 0x04) {
            Some(value) => value as u16,
            None => return false,
        };
        for port in 0..self.port_count {
            if self.implemented_ports & (1_u32 << port) == 0 {
                continue;
            }
            let base = match port_register_base(port) {
                Ok(value) => value,
                Err(_) => return false,
            };
            let command_issue = match read_mmio_register(&self.window, base + 0x38) {
                Ok(value) => value,
                Err(_) => return false,
            };
            let sata_active = match read_mmio_register(&self.window, base + 0x34) {
                Ok(value) => value,
                Err(_) => return false,
            };
            let port_command = match read_mmio_register(&self.window, base + 0x18) {
                Ok(value) => value,
                Err(_) => return false,
            };
            if !quiescence_registers_are_idle(pci_command, command_issue, sata_active, port_command)
            {
                return false;
            }
        }
        true
    }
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
static AHCI_LAST_TIMEOUT_COMMAND_ISSUE: [AtomicU32; MAX_AHCI_PORTS] =
    [const { AtomicU32::new(0) }; MAX_AHCI_PORTS];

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

const AHCI_DMA_STATE_EMPTY: u8 = 0;
const AHCI_DMA_STATE_PREPARING: u8 = 1;
const AHCI_DMA_STATE_READY: u8 = 2;
const AHCI_DMA_STATE_QUARANTINED: u8 = 3;
static AHCI_DMA_STATE: [AtomicU8; MAX_AHCI_PORTS] =
    [const { AtomicU8::new(AHCI_DMA_STATE_EMPTY) }; MAX_AHCI_PORTS];
static AHCI_DMA_COMMAND_LIST: [AtomicU64; MAX_AHCI_PORTS] =
    [const { AtomicU64::new(0) }; MAX_AHCI_PORTS];
static AHCI_DMA_RECEIVED_FIS: [AtomicU64; MAX_AHCI_PORTS] =
    [const { AtomicU64::new(0) }; MAX_AHCI_PORTS];
static AHCI_DMA_COMMAND_TABLE: [AtomicU64; MAX_AHCI_PORTS] =
    [const { AtomicU64::new(0) }; MAX_AHCI_PORTS];
static AHCI_DMA_DATA_BUFFER: [AtomicU64; MAX_AHCI_PORTS] =
    [const { AtomicU64::new(0) }; MAX_AHCI_PORTS];
static AHCI_DMA_DATA_BUFFER_VIRTUAL: [AtomicU64; MAX_AHCI_PORTS] =
    [const { AtomicU64::new(0) }; MAX_AHCI_PORTS];
static AHCI_SECTOR_SIZE: [AtomicU64; MAX_AHCI_PORTS] =
    [const { AtomicU64::new(512) }; MAX_AHCI_PORTS];
static AHCI_IO_READY: [AtomicBool; MAX_AHCI_PORTS] =
    [const { AtomicBool::new(false) }; MAX_AHCI_PORTS];
static AHCI_IO_LOCK: [AtomicBool; MAX_AHCI_PORTS] =
    [const { AtomicBool::new(false) }; MAX_AHCI_PORTS];
static AHCI_BLOCK_DEVICE_REGISTERED: [AtomicBool; MAX_AHCI_PORTS] =
    [const { AtomicBool::new(false) }; MAX_AHCI_PORTS];
const AHCI_COMMAND_TIMEOUT: usize = 10_000_000;
const AHCI_QEMU_TIMEOUT_TEST_ITERATIONS: usize = 1;

fn quarantine_dma_slot(state: &AtomicU8, io_ready: &AtomicBool) {
    io_ready.store(false, Ordering::Release);
    if state.load(Ordering::Acquire) != AHCI_DMA_STATE_EMPTY {
        state.store(AHCI_DMA_STATE_QUARANTINED, Ordering::Release);
    }
}

/// Fail closed for every port on the single currently mapped AHCI controller.
/// DMA frames are deliberately retained; disabling BME is best-effort and
/// never treated as proof that outstanding transactions have drained.
fn quarantine_controller_dma_after_recovery_failure() {
    for index in 0..MAX_AHCI_PORTS {
        quarantine_dma_slot(&AHCI_DMA_STATE[index], &AHCI_IO_READY[index]);
    }

    let packed = AHCI_CONTROLLER_BDF.load(Ordering::Acquire);
    if packed == 0 {
        return;
    }
    let requester = pci::PciAddress {
        bus: (packed >> 16) as u8,
        device: (packed >> 8) as u8,
        function: packed as u8,
    };
    let _ = pci::disable_bus_mastering(requester);
}

/// Exercises the failure-state transition without touching live controller
/// state. A quarantined or preparing slot must never become reusable.
pub fn dma_recovery_quarantine_self_check() -> bool {
    let ready_state = AtomicU8::new(AHCI_DMA_STATE_READY);
    let ready_flag = AtomicBool::new(true);
    quarantine_dma_slot(&ready_state, &ready_flag);
    let ready_quarantined = ready_state.load(Ordering::Acquire) == AHCI_DMA_STATE_QUARANTINED
        && !ready_flag.load(Ordering::Acquire);

    let preparing_state = AtomicU8::new(AHCI_DMA_STATE_PREPARING);
    let preparing_flag = AtomicBool::new(true);
    quarantine_dma_slot(&preparing_state, &preparing_flag);
    let preparing_quarantined = preparing_state.load(Ordering::Acquire)
        == AHCI_DMA_STATE_QUARANTINED
        && !preparing_flag.load(Ordering::Acquire);

    let empty_state = AtomicU8::new(AHCI_DMA_STATE_EMPTY);
    let empty_flag = AtomicBool::new(false);
    quarantine_dma_slot(&empty_state, &empty_flag);
    let empty_unchanged = empty_state.load(Ordering::Acquire) == AHCI_DMA_STATE_EMPTY
        && !empty_flag.load(Ordering::Acquire);

    ready_quarantined && preparing_quarantined && empty_unchanged
}
/// A DMA frame may be returned to PMM only after every revocation fence succeeds.
/// A successful VT-d teardown call means requester context revocation, leaf removal,
/// and the required IOTLB invalidation completed. Teardown fails closed when VT-d
/// is unavailable; callers must retain the DMA frames in quarantine.
fn dma_retirement_release_authorized(
    hardware_quiesced: bool,
    requester_revoked: bool,
    mappings_removed: bool,
    invalidation_complete: bool,
) -> bool {
    hardware_quiesced && requester_revoked && mappings_removed && invalidation_complete
}

/// Exhaustively checks that every missing retirement fence denies frame release.
pub fn dma_retirement_gate_self_check() -> bool {
    for failed_fences in 0_u8..16 {
        let hardware_quiesced = failed_fences & 1 != 0;
        let requester_revoked = failed_fences & 2 != 0;
        let mappings_removed = failed_fences & 4 != 0;
        let invalidation_complete = failed_fences & 8 != 0;
        let authorized = dma_retirement_release_authorized(
            hardware_quiesced,
            requester_revoked,
            mappings_removed,
            invalidation_complete,
        );
        if authorized != (failed_fences == 15) {
            return false;
        }
    }
    true
}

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

/// Physical addresses of PMM-pinned, zeroed AHCI DMA structures.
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

    let port_index = port.port as usize;
    let state = AHCI_DMA_STATE
        .get(port_index)
        .ok_or(AhciError::UnsupportedDmaDevice)?;
    let current_state = state.load(Ordering::Acquire);
    if current_state == AHCI_DMA_STATE_QUARANTINED {
        return Err(AhciError::DmaQuarantined);
    }
    if current_state == AHCI_DMA_STATE_READY {
        return Ok(AhciDmaResources {
            port: port.port,
            command_list_physical: AHCI_DMA_COMMAND_LIST[port_index].load(Ordering::Relaxed),
            received_fis_physical: AHCI_DMA_RECEIVED_FIS[port_index].load(Ordering::Relaxed),
            command_table_physical: AHCI_DMA_COMMAND_TABLE[port_index].load(Ordering::Relaxed),
            data_buffer_physical: AHCI_DMA_DATA_BUFFER[port_index].load(Ordering::Relaxed),
        });
    }

    state
        .compare_exchange(
            AHCI_DMA_STATE_EMPTY,
            AHCI_DMA_STATE_PREPARING,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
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
                    state.store(AHCI_DMA_STATE_EMPTY, Ordering::Release);
                    return Err(AhciError::DmaAlignment);
                }
                frames[allocated] = physical;
                allocated += 1;
            }
            Ok(None) => {
                release_dma_frames(&frames, allocated);
                state.store(AHCI_DMA_STATE_EMPTY, Ordering::Release);
                return Err(AhciError::DmaAllocationFailed);
            }
            Err(error) => {
                release_dma_frames(&frames, allocated);
                state.store(AHCI_DMA_STATE_EMPTY, Ordering::Release);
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
        state.store(AHCI_DMA_STATE_EMPTY, Ordering::Release);
        return Err(AhciError::DmaAddressWidth);
    }

    for physical in frames.iter().take(allocated) {
        if let Err(error) = crate::pmm::pin_frame(*physical) {
            release_dma_frames(&frames, allocated);
            state.store(AHCI_DMA_STATE_EMPTY, Ordering::Release);
            return Err(AhciError::DmaPmm(error));
        }
    }

    let mut virtual_frames = [0_u64; AHCI_DMA_FRAME_COUNT];
    for index in 0..AHCI_DMA_FRAME_COUNT {
        match crate::hhdm::physical_range_to_virtual(frames[index], AHCI_DMA_PAGE_SIZE) {
            Ok(virtual_address) => virtual_frames[index] = virtual_address,
            Err(error) => {
                release_dma_frames(&frames, allocated);
                state.store(AHCI_DMA_STATE_EMPTY, Ordering::Release);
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

    AHCI_DMA_COMMAND_LIST[port_index].store(frames[0], Ordering::Relaxed);
    AHCI_DMA_RECEIVED_FIS[port_index].store(frames[1], Ordering::Relaxed);
    AHCI_DMA_COMMAND_TABLE[port_index].store(frames[2], Ordering::Relaxed);
    AHCI_DMA_DATA_BUFFER[port_index].store(frames[3], Ordering::Relaxed);
    AHCI_DMA_DATA_BUFFER_VIRTUAL[port_index].store(virtual_frames[3], Ordering::Relaxed);
    state.store(AHCI_DMA_STATE_READY, Ordering::Release);

    Ok(AhciDmaResources {
        port: port.port,
        command_list_physical: frames[0],
        received_fis_physical: frames[1],
        command_table_physical: frames[2],
        data_buffer_physical: frames[3],
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AhciSataDeviceInfo {
    pub port: u8,
    pub sector_count: u64,
    pub sector_size: u32,
    pub serial: [u8; 20],
    pub block_device_id: usize,
    pub dma: AhciDmaResources,
    pub is_qemu_test_disk: bool,
}

static mut AHCI_BLOCK_DEVICES: [crate::block::BlockDeviceDescriptor; MAX_AHCI_PORTS] = [const {
    crate::block::BlockDeviceDescriptor {
        name: "ahci-sata",
        sector_count: 0,
        sector_size: 512,
        read_only: false,
        read: ahci_block_read,
        write: ahci_block_write,
        context: 0,
        read_with_context: Some(ahci_block_read_with_context),
        write_with_context: Some(ahci_block_write_with_context),
    }
};
    MAX_AHCI_PORTS];

struct AhciIoGuard {
    port_index: usize,
}

/// Serializes the shared command slot and DMA bounce buffer.
///
/// This lock deliberately leaves interrupts enabled while the HBA is polled.
/// AHCI block operations are process/boot-context operations and must not be
/// called from interrupt handlers.
fn acquire_io_lock(port_index: usize) -> AhciIoGuard {
    let lock = &AHCI_IO_LOCK[port_index];
    while lock
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    AhciIoGuard { port_index }
}

impl Drop for AhciIoGuard {
    fn drop(&mut self) {
        AHCI_IO_LOCK[self.port_index].store(false, Ordering::Release);
    }
}

fn port_register_base(port: u8) -> Result<u64, AhciError> {
    if usize::from(port) >= MAX_AHCI_PORTS {
        return Err(AhciError::UnsupportedDmaDevice);
    }
    0x100_u64
        .checked_add(u64::from(port) * 0x80)
        .ok_or(AhciError::AddressOverflow)
}

fn write_mmio_register(
    window: &AhciRegisterWindow,
    offset: u64,
    value: u32,
) -> Result<(), AhciError> {
    let address = window.register_address(offset)? as *mut u32;
    // SAFETY: The register window was mapped uncached and register_address
    // checked alignment and the complete 32-bit access range.
    unsafe {
        ptr::write_volatile(address, value);
    }
    Ok(())
}

fn wait_register(
    window: &AhciRegisterWindow,
    offset: u64,
    mask: u32,
    expected: u32,
) -> Result<(), AhciError> {
    for _ in 0..AHCI_COMMAND_TIMEOUT {
        if read_mmio_register(window, offset)? & mask == expected {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err(AhciError::Timeout)
}

/// Gives an AHCI command engine up to the specification's 500 ms stop window.
/// A still-running engine is treated as hung so recovery can proceed to COMRESET.
fn wait_register_for_recovery_stop(
    window: &AhciRegisterWindow,
    offset: u64,
    mask: u32,
    expected: u32,
    timeout_error: AhciError,
    qemu_timeout_test: bool,
) -> Result<bool, AhciError> {
    let poll_budget = if qemu_timeout_test { 1 } else { 500 };
    for _ in 0..poll_budget {
        if read_mmio_register(window, offset).map_err(|_| timeout_error)? & mask == expected {
            return Ok(true);
        }
        if qemu_timeout_test || crate::pit::delay_microseconds(1000).is_err() {
            return Ok(false);
        }
    }
    Ok(read_mmio_register(window, offset).map_err(|_| timeout_error)? & mask == expected)
}

/// Waits for ATA BSY and DRQ to clear, retaining the final status on timeout.
fn wait_task_file_ready(window: &AhciRegisterWindow, offset: u64) -> Result<u32, AhciError> {
    const BUSY_AND_DRQ: u32 = (1 << 7) | (1 << 3);

    for _ in 0..AHCI_COMMAND_TIMEOUT {
        let task_file = read_mmio_register(window, offset)?;
        if task_file & BUSY_AND_DRQ == 0 {
            return Ok(task_file);
        }
        core::hint::spin_loop();
    }

    Err(AhciError::TaskFileReadyTimeout(read_mmio_register(
        window, offset,
    )?))
}

/// Records the QEMU-only test controller for a final quiesce after
/// scheduler and device-broker tests have finished using the test disks.
pub fn register_qemu_test_controller_for_late_quiesce(controller: AhciController) {
    let address = controller.pci_address;
    let packed = (u64::from(address.bus) << 16)
        | (u64::from(address.device) << 8)
        | u64::from(address.function);
    AHCI_QEMU_TEST_CONTROLLER_BDF.store(packed, Ordering::Release);
    AHCI_QEMU_TEST_QUIESCE_PENDING.store(true, Ordering::Release);
}

/// Quiesces the registered QEMU test controller after all disk I/O tests.
/// Returns false when no QEMU test controller was registered.
pub fn quiesce_registered_qemu_test_controller() -> Result<Option<AhciQuiesceToken>, AhciError> {
    if !AHCI_QEMU_TEST_QUIESCE_PENDING.swap(false, Ordering::AcqRel) {
        return Ok(None);
    }

    let packed = AHCI_QEMU_TEST_CONTROLLER_BDF.load(Ordering::Acquire);
    let address = crate::pci::PciAddress {
        bus: (packed >> 16) as u8,
        device: (packed >> 8) as u8,
        function: packed as u8,
    };
    let physical_base = AHCI_MMIO_PHYSICAL_BASE.load(Ordering::Acquire);
    if physical_base == 0 {
        return Err(AhciError::NotMapped);
    }

    let controller = AhciController {
        pci_address: address,
        register_base: physical_base,
        register_bar: AHCI_REGISTER_BAR,
    };
    let window = AhciRegisterWindow {
        physical_base,
        virtual_base: AHCI_MMIO_VIRTUAL_BASE,
        length: AHCI_REGISTER_WINDOW_SIZE,
    };
    let registers = read_registers(&window)?;
    let proof = quiesce_controller_dma(&controller, &registers, &window)?;
    Ok(Some(proof))
}

/// Stops every implemented AHCI port and disables PCI bus mastering.
/// The caller must keep all DMA frames pinned until this function succeeds.
/// It does not free DMA memory or re-enable the controller.
pub fn quiesce_controller_dma(
    controller: &AhciController,
    registers: &AhciRegisters,
    window: &AhciRegisterWindow,
) -> Result<AhciQuiesceToken, AhciError> {
    if controller.register_base != window.physical_base
        || AHCI_MMIO_PHYSICAL_BASE.load(Ordering::Acquire) != window.physical_base
        || !registers.ahci_enabled
        || registers.port_count as usize > MAX_AHCI_PORTS
    {
        return Err(AhciError::NotMapped);
    }

    for port in 0..registers.port_count {
        if registers.implemented_ports & (1_u32 << port) == 0 {
            continue;
        }
        let port_base = port_register_base(port)?;
        if read_mmio_register(window, port_base + 0x38)? != 0
            || read_mmio_register(window, port_base + 0x34)? != 0
        {
            return Err(AhciError::PortBusy);
        }
    }

    for port in 0..registers.port_count {
        if registers.implemented_ports & (1_u32 << port) == 0 {
            continue;
        }
        stop_port_engine(window, port_register_base(port)?)?;
    }

    pci::disable_bus_mastering(controller.pci_address).map_err(AhciError::Pci)?;

    for port in 0..registers.port_count {
        if registers.implemented_ports & (1_u32 << port) == 0 {
            continue;
        }
        let port_base = port_register_base(port)?;
        if read_mmio_register(window, port_base + 0x38)? != 0
            || read_mmio_register(window, port_base + 0x34)? != 0
            || read_mmio_register(window, port_base + 0x18)? & ((1 << 15) | (1 << 14)) != 0
        {
            return Err(AhciError::PortBusy);
        }
    }

    Ok(AhciQuiesceToken {
        requester: controller.pci_address,
        window: *window,
        port_count: registers.port_count,
        implemented_ports: registers.implemented_ports,
    })
}

/// Tears down initialized AHCI DMA pages only after the controller token is
/// revalidated and VT-d has removed every corresponding requester mapping.
/// A failed unmap or PMM release leaves the affected port quarantined.
pub fn retire_quiesced_dma_resources(token: &AhciQuiesceToken) -> Result<usize, AhciError> {
    if !token.is_still_quiesced() {
        return Err(AhciError::DmaQuarantined);
    }

    let mut retired_pages = 0_usize;
    for port in 0..token.port_count {
        if token.implemented_ports & (1_u32 << port) == 0 {
            continue;
        }
        let index = usize::from(port);
        if AHCI_DMA_STATE[index].load(Ordering::Acquire) != AHCI_DMA_STATE_READY {
            continue;
        }

        AHCI_IO_READY[index].store(false, Ordering::Release);
        AHCI_DMA_STATE[index].store(AHCI_DMA_STATE_QUARANTINED, Ordering::Release);
        let pages = [
            AHCI_DMA_COMMAND_LIST[index].load(Ordering::Acquire),
            AHCI_DMA_RECEIVED_FIS[index].load(Ordering::Acquire),
            AHCI_DMA_COMMAND_TABLE[index].load(Ordering::Acquire),
            AHCI_DMA_DATA_BUFFER[index].load(Ordering::Acquire),
        ];
        if pages.iter().any(|physical| *physical == 0) {
            return Err(AhciError::ControllerNotReady);
        }

        // Success from VT-d teardown includes requester-context revocation,
        // leaf removal, and completion of the corresponding IOTLB invalidation.
        let removed_mappings =
            crate::vtd::teardown_requester_dma_mappings_after_quiesce(token, &pages)
                .map_err(AhciError::Vtd)?;
        if !dma_retirement_release_authorized(
            token.is_still_quiesced(),
            true,
            removed_mappings == pages.len(),
            true,
        ) {
            return Err(AhciError::DmaQuarantined);
        }

        for (slot, physical) in [
            &AHCI_DMA_COMMAND_LIST[index],
            &AHCI_DMA_RECEIVED_FIS[index],
            &AHCI_DMA_COMMAND_TABLE[index],
            &AHCI_DMA_DATA_BUFFER[index],
        ]
        .into_iter()
        .zip(pages)
        {
            // Recheck the hardware proof immediately before each individual
            // PMM release. The requester context and DMA leaves are already revoked.
            if !dma_retirement_release_authorized(token.is_still_quiesced(), true, true, true) {
                return Err(AhciError::DmaQuarantined);
            }
            if crate::pmm::is_frame_pinned(physical).map_err(AhciError::DmaPmm)? {
                crate::pmm::unpin_frame(physical).map_err(AhciError::DmaPmm)?;
            }
            crate::pmm::free_frame(physical).map_err(AhciError::DmaPmm)?;
            slot.store(0, Ordering::Release);
            retired_pages += 1;
        }
        AHCI_DMA_DATA_BUFFER_VIRTUAL[index].store(0, Ordering::Release);
        AHCI_DMA_STATE[index].store(AHCI_DMA_STATE_EMPTY, Ordering::Release);
    }

    if !token.is_still_quiesced() {
        return Err(AhciError::DmaQuarantined);
    }
    Ok(retired_pages)
}

fn stop_port_engine(window: &AhciRegisterWindow, port_base: u64) -> Result<(), AhciError> {
    let command_issue = read_mmio_register(window, port_base + 0x38)?;
    let sata_active = read_mmio_register(window, port_base + 0x34)?;
    if command_issue != 0 || sata_active != 0 {
        return Err(AhciError::PortBusy);
    }

    let command = read_mmio_register(window, port_base + 0x18)?;
    write_mmio_register(window, port_base + 0x18, command & !1)?;
    wait_register(window, port_base + 0x18, 1 << 15, 0)
        .map_err(|_| AhciError::StopCommandEngineTimeout)?;

    let command = read_mmio_register(window, port_base + 0x18)?;
    write_mmio_register(window, port_base + 0x18, command & !(1 << 4))?;
    wait_register(window, port_base + 0x18, 1 << 14, 0)
        .map_err(|_| AhciError::StopFisReceiveTimeout)?;
    Ok(())
}

/// Restarts a quiescent AHCI port after an ATA command error.
///
/// DMA memory is not reused unless the command and active masks are clear,
/// and both command-engine running bits have been observed clear.
/// Restarts an idle command engine without resetting the SATA device link.
/// DMA memory is reused only after CI/SACT are empty and CR/FR are clear.
fn restart_idle_port_engine(window: &AhciRegisterWindow, port: u8) -> Result<(), AhciError> {
    let port_base = port_register_base(port)?;
    stop_port_engine(window, port_base)?;

    if read_mmio_register(window, port_base + 0x38)? != 0
        || read_mmio_register(window, port_base + 0x34)? != 0
    {
        return Err(AhciError::PortBusy);
    }

    let sata_status = read_mmio_register(window, port_base + 0x28)?;
    if sata_status & 0x0f != 3 || (sata_status >> 8) & 0x0f != 1 {
        return Err(AhciError::UnsupportedDmaDevice);
    }

    write_mmio_register(window, port_base + 0x10, u32::MAX)?;
    write_mmio_register(window, port_base + 0x30, u32::MAX)?;

    let command = read_mmio_register(window, port_base + 0x18)?;
    write_mmio_register(window, port_base + 0x18, command | (1 << 4))?;
    wait_register(window, port_base + 0x18, 1 << 14, 1 << 14)
        .map_err(|_| AhciError::StartFisReceiveTimeout)?;

    let command = read_mmio_register(window, port_base + 0x18)?;
    write_mmio_register(window, port_base + 0x18, command | 1)?;
    wait_register(window, port_base + 0x18, 1 << 15, 1 << 15)
        .map_err(|_| AhciError::StartCommandEngineTimeout)?;
    Ok(())
}

fn stop_port_engine_for_recovery(
    window: &AhciRegisterWindow,
    port: u8,
    port_base: u64,
) -> Result<(), AhciError> {
    // AHCI permits COMRESET when CR remains set after the 500 ms stop window.
    // The QEMU timeout test shortens only this pre-COMRESET poll to one read.
    // DMA remains quarantined until the post-COMRESET drain proves quiescence.
    let qemu_timeout_test = AHCI_QEMU_TIMEOUT_TEST_PORT.load(Ordering::Acquire) == port;
    if qemu_timeout_test {
        let _ = crate::serial::write_line("[TEST] AHCI timeout recovery entered engine stop");
    }
    let command = read_mmio_register(window, port_base + 0x18)?;
    write_mmio_register(window, port_base + 0x18, command & !1)?;
    if qemu_timeout_test {
        let _ = crate::serial::write_line("[TEST] AHCI timeout ST cleared");
    }
    let _command_engine_stopped = wait_register_for_recovery_stop(
        window,
        port_base + 0x18,
        1 << 15,
        0,
        AhciError::StopCommandEngineTimeout,
        qemu_timeout_test,
    )?;
    if qemu_timeout_test {
        let _ = crate::serial::write_line("[TEST] AHCI timeout CR stop poll completed");
    }

    let command = read_mmio_register(window, port_base + 0x18)?;
    write_mmio_register(window, port_base + 0x18, command & !(1 << 4))?;
    let _fis_receive_stopped = wait_register_for_recovery_stop(
        window,
        port_base + 0x18,
        1 << 14,
        0,
        AhciError::StopFisReceiveTimeout,
        qemu_timeout_test,
    )?;
    if qemu_timeout_test {
        let _ = crate::serial::write_line("[TEST] AHCI timeout FR stop poll completed");
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AhciRecoveryStep {
    StopEngines,
    AssertComreset,
    ReleaseComreset,
    WaitLinkDetect,
    WaitLinkActive,
    DrainCommandIssue,
    DrainSataActive,
    ClearStatus,
    StartFisReceive,
    WaitFisReceive,
    CheckTaskFileBeforeCommand,
    StartCommandEngine,
    WaitCommandEngine,
    CheckTaskFileAfterCommand,
}

const AHCI_RECOVERY_STEPS: [AhciRecoveryStep; 14] = [
    AhciRecoveryStep::StopEngines,
    AhciRecoveryStep::AssertComreset,
    AhciRecoveryStep::ReleaseComreset,
    AhciRecoveryStep::WaitLinkDetect,
    AhciRecoveryStep::WaitLinkActive,
    AhciRecoveryStep::DrainCommandIssue,
    AhciRecoveryStep::DrainSataActive,
    AhciRecoveryStep::ClearStatus,
    AhciRecoveryStep::StartFisReceive,
    AhciRecoveryStep::WaitFisReceive,
    AhciRecoveryStep::CheckTaskFileBeforeCommand,
    AhciRecoveryStep::StartCommandEngine,
    AhciRecoveryStep::WaitCommandEngine,
    AhciRecoveryStep::CheckTaskFileAfterCommand,
];

fn execute_recovery_sequence(
    mut execute_step: impl FnMut(AhciRecoveryStep) -> Result<(), AhciError>,
) -> Result<(), AhciError> {
    for step in AHCI_RECOVERY_STEPS {
        execute_step(step)?;
    }
    Ok(())
}

/// Injects a failure at every recovery boundary and verifies fail-fast ordering.
/// This validates the recovery coordinator, not physical COMRESET behavior.
pub fn recovery_fault_injection_self_check() -> bool {
    for failed_step in 0..AHCI_RECOVERY_STEPS.len() {
        let mut calls = 0_usize;
        let result = execute_recovery_sequence(|_| {
            let current = calls;
            calls += 1;
            if current == failed_step {
                Err(AhciError::Timeout)
            } else {
                Ok(())
            }
        });
        if result != Err(AhciError::Timeout) || calls != failed_step + 1 {
            return false;
        }
    }

    let mut completed = 0_usize;
    execute_recovery_sequence(|_| {
        completed += 1;
        Ok(())
    })
    .is_ok()
        && completed == AHCI_RECOVERY_STEPS.len()
}

fn recover_port_engine(window: &AhciRegisterWindow, port: u8) -> Result<(), AhciError> {
    let port_base = port_register_base(port)?;
    let mut sata_control = 0_u32;

    execute_recovery_sequence(|step| match step {
        AhciRecoveryStep::StopEngines => stop_port_engine_for_recovery(window, port, port_base),
        AhciRecoveryStep::AssertComreset => {
            sata_control = read_mmio_register(window, port_base + 0x2c)?;
            write_mmio_register(window, port_base + 0x2c, (sata_control & !0x0f) | 1)?;
            if AHCI_QEMU_TIMEOUT_TEST_PORT.load(Ordering::Acquire) == port {
                let _ = crate::serial::write_line("[TEST] AHCI timeout COMRESET asserted");
            }
            Ok(())
        }
        AhciRecoveryStep::ReleaseComreset => {
            let delay = crate::pit::delay_microseconds(1000);
            write_mmio_register(window, port_base + 0x2c, sata_control & !0x0f)?;
            delay.map_err(|_| AhciError::ComresetPulseTimeout)?;
            if AHCI_QEMU_TIMEOUT_TEST_PORT.load(Ordering::Acquire) == port {
                let _ = crate::serial::write_line(
                    "[TEST] AHCI timeout COMRESET released; QEMU may resume the held backend request",
                );
            }
            Ok(())
        }
        AhciRecoveryStep::WaitLinkDetect => wait_register(window, port_base + 0x28, 0x0f, 3)
            .map_err(|_| AhciError::LinkDetectionTimeout),
        AhciRecoveryStep::WaitLinkActive => wait_register(window, port_base + 0x28, 0x0f00, 0x0100)
            .map_err(|_| AhciError::LinkActiveTimeout),
        AhciRecoveryStep::DrainCommandIssue => {
            let timeout_test = AHCI_QEMU_TIMEOUT_TEST_PORT.load(Ordering::Acquire) == port;
            if timeout_test {
                let command = read_mmio_register(window, port_base + 0x18)?;
                let marker = if command & (1 << 15) != 0 {
                    "[TEST] AHCI timeout PxCMD.CR still set after COMRESET; waiting for backend retirement"
                } else {
                    "[TEST] AHCI timeout PxCMD.CR clear after COMRESET; checking backend cancellation"
                };
                let _ = crate::serial::write_line(marker);
            }
            wait_register(window, port_base + 0x18, 1 << 15, 0).map_err(|_| AhciError::PortBusy)?;
            wait_register(window, port_base + 0x18, 1 << 14, 0).map_err(|_| AhciError::PortBusy)?;
            wait_register(window, port_base + 0x38, u32::MAX, 0)
                .map_err(|_| AhciError::PortBusy)?;
            if timeout_test {
                let _ = crate::serial::write_line(
                    "[TEST] AHCI timeout command engine and PxCI drain completed",
                );
            }
            Ok(())
        }
        AhciRecoveryStep::DrainSataActive => {
            wait_register(window, port_base + 0x34, u32::MAX, 0).map_err(|_| AhciError::PortBusy)
        }
        AhciRecoveryStep::ClearStatus => {
            write_mmio_register(window, port_base + 0x10, u32::MAX)?;
            write_mmio_register(window, port_base + 0x30, u32::MAX)
        }
        AhciRecoveryStep::StartFisReceive => {
            let command = read_mmio_register(window, port_base + 0x18)?;
            write_mmio_register(window, port_base + 0x18, command | (1 << 4))
        }
        AhciRecoveryStep::WaitFisReceive => {
            wait_register(window, port_base + 0x18, 1 << 14, 1 << 14)
                .map_err(|_| AhciError::StartFisReceiveTimeout)
        }
        AhciRecoveryStep::CheckTaskFileBeforeCommand => {
            let task_file = wait_task_file_ready(window, port_base + 0x20)?;
            if task_file & 1 != 0 {
                Err(AhciError::DeviceError)
            } else {
                Ok(())
            }
        }
        AhciRecoveryStep::StartCommandEngine => {
            let command = read_mmio_register(window, port_base + 0x18)?;
            write_mmio_register(window, port_base + 0x18, command | 1)
        }
        AhciRecoveryStep::WaitCommandEngine => {
            wait_register(window, port_base + 0x18, 1 << 15, 1 << 15)
                .map_err(|_| AhciError::StartCommandEngineTimeout)
        }
        AhciRecoveryStep::CheckTaskFileAfterCommand => {
            let task_file = wait_task_file_ready(window, port_base + 0x20)?;
            if task_file & 1 != 0 {
                Err(AhciError::DeviceError)
            } else {
                Ok(())
            }
        }
    })
}

fn execute_ata_command(
    window: &AhciRegisterWindow,
    port: u8,
    command: u8,
    lba: u64,
    sectors: u16,
    write: bool,
    byte_count: usize,
) -> Result<(), AhciError> {
    if byte_count == 0 || byte_count > AHCI_MAX_TRANSFER_BYTES {
        return Err(AhciError::TransferTooLarge);
    }
    if command != 0xec {
        let last_lba = lba
            .checked_add(u64::from(sectors).saturating_sub(1))
            .ok_or(AhciError::AddressOverflow)?;
        if sectors == 0 || last_lba >= (1_u64 << 48) {
            return Err(AhciError::AddressOverflow);
        }
    }

    let port_base = port_register_base(port)?;
    let port_index = port as usize;
    let command_list_physical = AHCI_DMA_COMMAND_LIST[port_index].load(Ordering::Acquire);
    let command_table_physical = AHCI_DMA_COMMAND_TABLE[port_index].load(Ordering::Acquire);
    let data_buffer_physical = AHCI_DMA_DATA_BUFFER[port_index].load(Ordering::Acquire);
    let command_list_virtual =
        crate::hhdm::physical_range_to_virtual(command_list_physical, AHCI_DMA_PAGE_SIZE)
            .map_err(AhciError::DmaHhdm)?;
    let command_table_virtual =
        crate::hhdm::physical_range_to_virtual(command_table_physical, AHCI_DMA_PAGE_SIZE)
            .map_err(AhciError::DmaHhdm)?;
    let data_buffer_virtual = AHCI_DMA_DATA_BUFFER_VIRTUAL[port_index].load(Ordering::Acquire);

    if command_list_physical == 0
        || command_table_physical == 0
        || data_buffer_physical == 0
        || data_buffer_virtual == 0
    {
        return Err(AhciError::ControllerNotReady);
    }

    wait_register(window, port_base + 0x20, (1 << 7) | (1 << 3), 0)?;
    let task_file = read_mmio_register(window, port_base + 0x20)?;
    if task_file & 1 != 0 {
        return Err(AhciError::DeviceError);
    }

    write_mmio_register(window, port_base + 0x10, u32::MAX)?;
    write_mmio_register(window, port_base + 0x30, u32::MAX)?;

    let mut fis = [0_u8; 64];
    fis[0] = 0x27;
    fis[1] = 1 << 7;
    fis[2] = command;
    if command != 0xec {
        fis[4] = lba as u8;
        fis[5] = (lba >> 8) as u8;
        fis[6] = (lba >> 16) as u8;
        fis[7] = (1 << 6) | ((lba >> 24) as u8 & 0x0f);
        fis[8] = (lba >> 32) as u8;
        fis[9] = (lba >> 40) as u8;
        fis[12] = sectors as u8;
        fis[13] = (sectors >> 8) as u8;
    }

    let table = AhciCommandTable {
        command_fis: fis,
        atapi_command: [0; 16],
        reserved: [0; 48],
        prdt: [AhciPrdtEntry {
            data_base: data_buffer_physical as u32,
            data_base_upper: (data_buffer_physical >> 32) as u32,
            reserved: 0,
            byte_count_and_interrupt: ((byte_count as u32 - 1) & 0x003f_ffff) | (1 << 31),
        }],
    };
    let command_header = AhciCommandHeader {
        flags: 5 | if write { 1 << 6 } else { 0 },
        prdt_length: 1,
        transferred_bytes: 0,
        command_table_base: command_table_physical as u32,
        command_table_base_upper: (command_table_physical >> 32) as u32,
        reserved: [0; 4],
    };

    // SAFETY: These are page-aligned HHDM aliases of four distinct, pinned
    // PMM frames. The command table and command list meet AHCI alignment rules.
    unsafe {
        ptr::write(command_table_virtual as *mut AhciCommandTable, table);
        let command_list = command_list_virtual as *mut AhciCommandList;
        ptr::write_volatile(&mut (*command_list).headers[0], command_header);
    }
    fence(Ordering::SeqCst);

    AHCI_LAST_TIMEOUT_COMMAND_ISSUE[port_index].store(0, Ordering::Release);
    write_mmio_register(window, port_base + 0x38, 1)?;
    if AHCI_QEMU_TIMEOUT_TEST_PORT.load(Ordering::Acquire) == port {
        let _ = crate::serial::write_line(
            "[TEST] AHCI timeout request issued; awaiting QEMU blkdebug suspension",
        );
    }
    let mut completed = false;
    let mut last_command_issue = 0_u32;
    let timeout_iterations = if AHCI_QEMU_TIMEOUT_TEST_PORT.load(Ordering::Acquire) == port {
        AHCI_QEMU_TIMEOUT_TEST_ITERATIONS
    } else {
        AHCI_COMMAND_TIMEOUT
    };
    for _ in 0..timeout_iterations {
        let interrupt_status = read_mmio_register(window, port_base + 0x10)?;
        let task_file = read_mmio_register(window, port_base + 0x20)?;
        let command_issue = read_mmio_register(window, port_base + 0x38)?;
        last_command_issue = command_issue;
        let timeout_test = AHCI_QEMU_TIMEOUT_TEST_PORT.load(Ordering::Acquire) == port;
        if timeout_test {
            let _ = crate::serial::write_line("[TEST] AHCI timeout poll register reads completed");
        }

        if interrupt_status & (1 << 30) != 0 || task_file & 1 != 0 {
            if timeout_test {
                let _ = crate::serial::write_line(
                    "[TEST] AHCI timeout poll entered device-error drain",
                );
            }
            // PxTFD can report ERR before the HBA clears PxCI. Do not stop
            // the command engine or reuse DMA memory until both activity
            // masks prove that the failed command has fully retired.
            wait_register(window, port_base + 0x38, 1, 0)?;
            wait_register(window, port_base + 0x34, 1, 0)?;
            write_mmio_register(window, port_base + 0x10, u32::MAX)?;
            return Err(AhciError::DeviceError);
        }
        if command_issue & 1 == 0 {
            completed = true;
            break;
        }
        core::hint::spin_loop();
    }

    if !completed {
        AHCI_LAST_TIMEOUT_COMMAND_ISSUE[port_index].store(last_command_issue, Ordering::Release);
        if AHCI_QEMU_TIMEOUT_TEST_PORT.load(Ordering::Acquire) == port {
            let _ = crate::serial::write_line("[TEST] AHCI timeout polling budget exhausted");
        }
        return Err(AhciError::Timeout);
    }
    fence(Ordering::SeqCst);

    let transferred = unsafe {
        let command_list = command_list_virtual as *const AhciCommandList;
        ptr::read_volatile(&(*command_list).headers[0].transferred_bytes)
    };
    write_mmio_register(window, port_base + 0x10, u32::MAX)?;
    if transferred < byte_count as u32 {
        return Err(AhciError::DeviceError);
    }
    Ok(())
}

fn identify_device(
    window: &AhciRegisterWindow,
    port: u8,
) -> Result<(u64, u32, [u8; 20]), AhciError> {
    let data_buffer = AHCI_DMA_DATA_BUFFER_VIRTUAL[port as usize].load(Ordering::Acquire);
    if data_buffer == 0 {
        return Err(AhciError::ControllerNotReady);
    }
    // SAFETY: The buffer is a dedicated zeroed DMA page owned by the AHCI driver.
    unsafe {
        ptr::write_bytes(data_buffer as *mut u8, 0, AHCI_DMA_PAGE_SIZE as usize);
    }
    execute_ata_command(window, port, 0xec, 0, 1, false, 512)?;

    let mut words = [0_u16; 256];
    for (index, word) in words.iter_mut().enumerate() {
        // SAFETY: IDENTIFY DEVICE filled the first 512 bytes of the DMA page.
        *word = unsafe { ptr::read_volatile((data_buffer as *const u16).add(index)) };
    }

    let sector_count = if words[83] & (1 << 10) != 0 {
        u64::from(words[100])
            | (u64::from(words[101]) << 16)
            | (u64::from(words[102]) << 32)
            | (u64::from(words[103]) << 48)
    } else {
        u64::from(words[60]) | (u64::from(words[61]) << 16)
    };
    if sector_count == 0 {
        return Err(AhciError::InvalidIdentifyData);
    }

    let mut sector_size = 512_u32;
    let logical_sector_info = words[106];
    if logical_sector_info & 0xc000 == 0x4000 && logical_sector_info & (1 << 12) != 0 {
        let logical_words = u32::from(words[117]) | (u32::from(words[118]) << 16);
        sector_size = logical_words
            .checked_mul(2)
            .ok_or(AhciError::InvalidIdentifyData)?;
    }
    if !(512..=4096).contains(&sector_size) || !sector_size.is_power_of_two() {
        return Err(AhciError::UnsupportedSectorSize);
    }

    let mut serial = [b' '; 20];
    for index in 0..10 {
        let word = words[10 + index].to_be_bytes();
        serial[index * 2] = word[0];
        serial[index * 2 + 1] = word[1];
    }

    Ok((sector_count, sector_size, serial))
}

/// Stops a port, installs DMA structures, starts its command engine, identifies
/// the attached SATA disk, and publishes it through the block-device registry.
pub fn initialize_sata_device(
    controller: &AhciController,
    window: &AhciRegisterWindow,
    registers: &AhciRegisters,
    port: &AhciPortInfo,
) -> Result<AhciSataDeviceInfo, AhciError> {
    if !registers.ahci_enabled
        || registers.bios_owned
        || port.device_type != AhciDeviceType::Sata
        || controller.register_bar != AHCI_REGISTER_BAR
        || window.physical_base != controller.register_base
    {
        return Err(AhciError::UnsupportedDmaDevice);
    }
    let port_index = usize::from(port.port);
    if port_index >= MAX_AHCI_PORTS {
        return Err(AhciError::UnsupportedDmaDevice);
    }
    if AHCI_BLOCK_DEVICE_REGISTERED[port_index].load(Ordering::Acquire) {
        return Err(AhciError::DmaAlreadyPrepared);
    }

    let _guard = acquire_io_lock(port_index);
    let packed_controller = (u64::from(controller.pci_address.bus) << 16)
        | (u64::from(controller.pci_address.device) << 8)
        | u64::from(controller.pci_address.function);
    AHCI_CONTROLLER_BDF.store(packed_controller, Ordering::Release);
    let port_base = port_register_base(port.port)?;
    let sata_status = read_mmio_register(window, port_base + 0x28)?;
    if sata_status & 0x0f != 3 || (sata_status >> 8) & 0x0f != 1 {
        return Err(AhciError::UnsupportedDmaDevice);
    }

    // Prove the port is idle before allocating or staging any DMA-visible
    // memory. A busy port must not inherit a newly prepared descriptor set.
    stop_port_engine(window, port_base)?;

    let initialization = (|| {
        let dma = prepare_dma_resources(registers, port)?;
        for (physical, readable, writable) in [
            (dma.command_list_physical, true, true),
            (dma.received_fis_physical, false, true),
            (dma.command_table_physical, true, false),
            (dma.data_buffer_physical, true, true),
        ] {
            crate::vtd::map_dma_page_for_requester(
                controller.pci_address,
                physical,
                physical,
                readable,
                writable,
            )
            .map_err(AhciError::Vtd)?;
        }
        let _ = crate::serial::write_line(
            "[OK] AHCI DMA isolation: four pinned pages mapped into active VT-d domain before BME",
        );
        write_mmio_register(window, port_base, dma.command_list_physical as u32)?;
        write_mmio_register(
            window,
            port_base + 0x04,
            (dma.command_list_physical >> 32) as u32,
        )?;
        write_mmio_register(window, port_base + 0x08, dma.received_fis_physical as u32)?;
        write_mmio_register(
            window,
            port_base + 0x0c,
            (dma.received_fis_physical >> 32) as u32,
        )?;
        write_mmio_register(window, port_base + 0x10, u32::MAX)?;
        write_mmio_register(window, port_base + 0x30, u32::MAX)?;

        pci::enable_bus_mastering(controller.pci_address).map_err(AhciError::Pci)?;

        let command = read_mmio_register(window, port_base + 0x18)?;
        write_mmio_register(window, port_base + 0x18, command | (1 << 4))?;
        wait_register(window, port_base + 0x18, 1 << 14, 1 << 14)?;
        let command = read_mmio_register(window, port_base + 0x18)?;
        write_mmio_register(window, port_base + 0x18, command | 1)?;
        wait_register(window, port_base + 0x18, 1 << 15, 1 << 15)?;

        let (sector_count, sector_size, serial) = identify_device(window, port.port)?;
        AHCI_SECTOR_SIZE[port_index].store(u64::from(sector_size), Ordering::Release);

        // SAFETY: This port owns a distinct descriptor slot, initialized under its
        // lock before its immutable pointer is published in the block registry.
        let descriptor = unsafe {
            let descriptor = ptr::addr_of_mut!(AHCI_BLOCK_DEVICES[port_index]);
            (*descriptor).sector_count = sector_count;
            (*descriptor).sector_size = sector_size;
            (*descriptor).read_only = false;
            (*descriptor).context = port_index;
            &*descriptor
        };
        let block_device_id = crate::block::register(descriptor).map_err(AhciError::Block)?;
        AHCI_IO_READY[port_index].store(true, Ordering::Release);
        AHCI_BLOCK_DEVICE_REGISTERED[port_index].store(true, Ordering::Release);

        let is_qemu_test_disk =
            serial == *b"WESIKERNEL-TEST-DISK" || serial == *b"WESIKERNEL-TEST-DK02";
        Ok(AhciSataDeviceInfo {
            port: port.port,
            sector_count,
            sector_size,
            serial,
            block_device_id,
            dma,
            is_qemu_test_disk,
        })
    })();

    if initialization.is_err()
        && AHCI_DMA_STATE[port_index].load(Ordering::Acquire) != AHCI_DMA_STATE_EMPTY
    {
        quarantine_failed_initialization(window, controller.pci_address, port_base, port_index);
    }
    initialization
}

/// Keeps DMA frames pinned and prevents retries after a partially failed
/// initialization. Bus mastering is disabled only after the port engines
/// stop and both outstanding-command masks are observed clear.
fn quarantine_failed_initialization(
    window: &AhciRegisterWindow,
    requester: pci::PciAddress,
    port_base: u64,
    port_index: usize,
) {
    AHCI_IO_READY[port_index].store(false, Ordering::Release);
    AHCI_DMA_STATE[port_index].store(AHCI_DMA_STATE_QUARANTINED, Ordering::Release);

    if stop_port_engine_for_recovery(window, port_index as u8, port_base).is_err() {
        return;
    }
    let command = match read_mmio_register(window, port_base + 0x18) {
        Ok(value) => value,
        Err(_) => return,
    };
    if command & ((1 << 15) | (1 << 14)) != 0 {
        return;
    }
    let command_issue = match read_mmio_register(window, port_base + 0x38) {
        Ok(value) => value,
        Err(_) => return,
    };
    let sata_active = match read_mmio_register(window, port_base + 0x34) {
        Ok(value) => value,
        Err(_) => return,
    };
    if command_issue != 0 || sata_active != 0 {
        return;
    }

    // On any uncertainty, retain pinned DMA pages and leave bus mastering alone.
    // A successful verified disable makes the failed port inert for this boot.
    let _ = pci::disable_bus_mastering(requester);
}

/// Exercises a real SATA COMRESET and link recovery on the isolated QEMU test disk.
///
/// This validates the HBA register sequence and post-reset I/O, but does not
/// simulate an in-flight ATA command timeout.
pub fn run_qemu_comreset_self_test(device: &AhciSataDeviceInfo) -> Result<(), AhciError> {
    if !device.is_qemu_test_disk || device.serial != *b"WESIKERNEL-TEST-DISK" {
        return Err(AhciError::UnsupportedDmaDevice);
    }

    let port_index = usize::from(device.port);
    if port_index >= MAX_AHCI_PORTS {
        return Err(AhciError::UnsupportedDmaDevice);
    }
    let _guard = acquire_io_lock(port_index);
    if !AHCI_IO_READY[port_index].load(Ordering::Acquire) {
        return Err(AhciError::ControllerNotReady);
    }

    let physical_base = AHCI_MMIO_PHYSICAL_BASE.load(Ordering::Acquire);
    if physical_base == 0 {
        return Err(AhciError::NotMapped);
    }
    let window = AhciRegisterWindow {
        physical_base,
        virtual_base: AHCI_MMIO_VIRTUAL_BASE + (physical_base & PAGE_MASK),
        length: AHCI_REGISTER_WINDOW_SIZE,
    };

    AHCI_IO_READY[port_index].store(false, Ordering::Release);
    match recover_port_engine(&window, device.port) {
        Ok(()) => {
            AHCI_IO_READY[port_index].store(true, Ordering::Release);
            Ok(())
        }
        Err(error) => {
            quarantine_controller_dma_after_recovery_failure();
            Err(error)
        }
    }
}

/// Holds a real QEMU AHCI backend read in blkdebug until the command times out.
///
/// The second QEMU test disk is read and formatted normally first. The kernel
/// then pauses at a marker so the host can install a blkdebug read_aio
/// breakpoint. PxCI must remain set at timeout. After COMRESET, the host
/// resumes the suspended backend request if QEMU has not already cancelled it;
/// recovery must drain it before DMA is made reusable.
pub fn run_qemu_timeout_self_test(device: &AhciSataDeviceInfo) -> Result<(), AhciError> {
    if !device.is_qemu_test_disk
        || device.serial != *b"WESIKERNEL-TEST-DK02"
        || device.sector_count == 0
    {
        return Err(AhciError::UnsupportedDmaDevice);
    }

    let port_index = usize::from(device.port);
    if port_index >= MAX_AHCI_PORTS {
        return Err(AhciError::UnsupportedDmaDevice);
    }
    if !AHCI_IO_READY[port_index].load(Ordering::Acquire)
        || AHCI_DMA_STATE[port_index].load(Ordering::Acquire) != AHCI_DMA_STATE_READY
    {
        return Err(AhciError::ControllerNotReady);
    }

    let _ =
        crate::serial::write_line("[TEST] AHCI timeout breakpoint ready; waiting for QEMU monitor");
    for _ in 0..20 {
        crate::pit::delay_microseconds(50_000).map_err(|_| AhciError::Timeout)?;
    }

    AHCI_LAST_TIMEOUT_COMMAND_ISSUE[port_index].store(0, Ordering::Release);
    AHCI_QEMU_TIMEOUT_TEST_PORT.store(device.port, Ordering::Release);
    let mut untouched = [0xa5_u8; 4096];
    let failed_read = crate::block::read(
        device.block_device_id,
        0,
        1,
        &mut untouched[..device.sector_size as usize],
    );
    AHCI_QEMU_TIMEOUT_TEST_PORT.store(u8::MAX, Ordering::Release);

    if failed_read.is_ok()
        || AHCI_LAST_TIMEOUT_COMMAND_ISSUE[port_index].load(Ordering::Acquire) & 1 == 0
        || AHCI_DMA_STATE[port_index].load(Ordering::Acquire) != AHCI_DMA_STATE_READY
        || !AHCI_IO_READY[port_index].load(Ordering::Acquire)
        || untouched[..device.sector_size as usize]
            .iter()
            .any(|byte| *byte != 0xa5)
    {
        return Err(AhciError::Timeout);
    }

    let dma_frames = [
        AHCI_DMA_COMMAND_LIST[port_index].load(Ordering::Acquire),
        AHCI_DMA_RECEIVED_FIS[port_index].load(Ordering::Acquire),
        AHCI_DMA_COMMAND_TABLE[port_index].load(Ordering::Acquire),
        AHCI_DMA_DATA_BUFFER[port_index].load(Ordering::Acquire),
    ];
    for frame in dma_frames {
        if frame == 0 || crate::pmm::is_frame_pinned(frame) != Ok(true) {
            return Err(AhciError::DmaQuarantined);
        }
    }

    let _ = crate::serial::write_line(
        "[TEST] AHCI timeout recovery reached; QEMU may remove the blkdebug breakpoint",
    );
    for _ in 0..20 {
        crate::pit::delay_microseconds(50_000).map_err(|_| AhciError::Timeout)?;
    }

    let mut recovered = [0_u8; 4096];
    crate::block::read(
        device.block_device_id,
        0,
        1,
        &mut recovered[..device.sector_size as usize],
    )
    .map_err(AhciError::Block)?;

    let _ = crate::serial::write_line(
        "[OK] AHCI timeout recovery: blkdebug held backend read, PxCI stayed set through timeout, COMRESET was issued, the request was drained before DMA reuse, DMA remained pinned, and post-reset read succeeded",
    );
    Ok(())
}

fn transfer_block(
    port_index: usize,
    lba: u64,
    sectors: u32,
    buffer: *mut u8,
    write: bool,
) -> Result<(), crate::block::BlockError> {
    if port_index >= MAX_AHCI_PORTS {
        return Err(crate::block::BlockError::InvalidDevice);
    }
    let _guard = acquire_io_lock(port_index);
    if !AHCI_IO_READY[port_index].load(Ordering::Acquire) {
        return Err(crate::block::BlockError::IoFailure);
    }
    let sector_size = AHCI_SECTOR_SIZE[port_index].load(Ordering::Acquire) as usize;
    let port = port_index as u64;
    let data_buffer =
        AHCI_DMA_DATA_BUFFER_VIRTUAL[port as usize].load(Ordering::Acquire) as *mut u8;
    if data_buffer.is_null() {
        return Err(crate::block::BlockError::IoFailure);
    }
    let sectors_per_command = (AHCI_MAX_TRANSFER_BYTES / sector_size).max(1);
    let mut completed_sectors = 0_u32;

    while completed_sectors < sectors {
        let remaining = sectors - completed_sectors;
        let chunk = remaining.min(sectors_per_command as u32);
        let byte_count = chunk as usize * sector_size;
        let buffer_offset = completed_sectors as usize * sector_size;
        let current_lba = lba
            .checked_add(u64::from(completed_sectors))
            .ok_or(crate::block::BlockError::OutOfRange)?;

        // SAFETY: The block layer validated the exact buffer length. The DMA
        // bounce buffer is a separate pinned 4 KiB page and each chunk fits it.
        unsafe {
            if write {
                ptr::copy_nonoverlapping(buffer.add(buffer_offset), data_buffer, byte_count);
            } else {
                ptr::write_bytes(data_buffer, 0, byte_count);
            }
        }

        let window = AhciRegisterWindow {
            physical_base: AHCI_MMIO_PHYSICAL_BASE.load(Ordering::Acquire),
            virtual_base: AHCI_MMIO_VIRTUAL_BASE
                + (AHCI_MMIO_PHYSICAL_BASE.load(Ordering::Relaxed) & PAGE_MASK),
            length: AHCI_REGISTER_WINDOW_SIZE,
        };
        if window.physical_base == 0 {
            return Err(crate::block::BlockError::IoFailure);
        }

        if execute_ata_command(
            &window,
            port as u8,
            if write { 0x35 } else { 0x25 },
            current_lba,
            chunk as u16,
            write,
            byte_count,
        )
        .is_err()
        {
            if AHCI_QEMU_TIMEOUT_TEST_PORT.load(Ordering::Acquire) == port as u8 {
                let _ = crate::serial::write_line(
                    "[TEST] AHCI timeout observed; entering port recovery",
                );
            }
            // Block new I/O while recovery proves that DMA has stopped.
            quarantine_dma_slot(&AHCI_DMA_STATE[port_index], &AHCI_IO_READY[port_index]);
            if recover_port_engine(&window, port as u8).is_err() {
                // A failed reset quarantines every port and keeps every DMA
                // frame pinned. BME disable is best-effort, never a free fence.
                quarantine_controller_dma_after_recovery_failure();
                return Err(crate::block::BlockError::IoFailure);
            }
            AHCI_DMA_STATE[port_index].store(AHCI_DMA_STATE_READY, Ordering::Release);
            AHCI_IO_READY[port_index].store(true, Ordering::Release);
            return Err(crate::block::BlockError::IoFailure);
        }

        if !write {
            // SAFETY: The HBA completed the command and PRDBC covers this chunk.
            unsafe {
                ptr::copy_nonoverlapping(data_buffer, buffer.add(buffer_offset), byte_count);
            }
        }
        completed_sectors += chunk;
    }
    Ok(())
}

fn ahci_block_read(
    lba: u64,
    sectors: u32,
    buffer: &mut [u8],
) -> Result<(), crate::block::BlockError> {
    transfer_block(0, lba, sectors, buffer.as_mut_ptr(), false)
}

fn ahci_block_write(lba: u64, sectors: u32, buffer: &[u8]) -> Result<(), crate::block::BlockError> {
    transfer_block(0, lba, sectors, buffer.as_ptr() as *mut u8, true)
}

fn ahci_block_read_with_context(
    context: usize,
    lba: u64,
    sectors: u32,
    buffer: &mut [u8],
) -> Result<(), crate::block::BlockError> {
    transfer_block(context, lba, sectors, buffer.as_mut_ptr(), false)
}

fn ahci_block_write_with_context(
    context: usize,
    lba: u64,
    sectors: u32,
    buffer: &[u8],
) -> Result<(), crate::block::BlockError> {
    transfer_block(context, lba, sectors, buffer.as_ptr() as *mut u8, true)
}

fn release_dma_frames(frames: &[u64; AHCI_DMA_FRAME_COUNT], count: usize) {
    for physical in frames.iter().take(count).rev() {
        if crate::pmm::is_frame_pinned(*physical) == Ok(true) {
            let _ = crate::pmm::unpin_frame(*physical);
        }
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
