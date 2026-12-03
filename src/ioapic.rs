use core::arch::asm;
use core::ptr;
use core::sync::atomic::{Ordering, compiler_fence};

use crate::acpi::{
    AcpiSummary, InterruptPolarity, InterruptSignal, InterruptTrigger, IoApicInfo, MAX_IO_APICS,
};
use crate::hhdm;
use crate::memory::{self, MemoryMapError};
use crate::pat::PatInfo;
use crate::vmm::{self, PageFlags, VmmError};

const PAGE_SIZE: u64 = 4096;
const IOAPIC_VIRTUAL_BASE: u64 = 0xffff_fe00_0001_0000;
const IOREGSEL_OFFSET: u64 = 0x00;
const IOWIN_OFFSET: u64 = 0x10;
const IOAPIC_REG_ID: u8 = 0x00;
const IOAPIC_REG_VERSION: u8 = 0x01;
const IOAPIC_REG_REDIR_BASE: u8 = 0x10;
const IOAPIC_REDIR_MASKED: u32 = 1 << 16;
const MAX_REDIRECTION_ENTRIES: u32 = 120;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IoApicController {
    pub id: u8,
    pub version: u8,
    pub global_system_interrupt_base: u32,
    pub redirection_entry_count: u8,
    pub virtual_base: u64,
}

impl IoApicController {
    const EMPTY: Self = Self {
        id: 0,
        version: 0,
        global_system_interrupt_base: 0,
        redirection_entry_count: 0,
        virtual_base: 0,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IoApicSummary {
    pub controller_count: usize,
    pub total_redirection_entries: u32,
    pub masked_redirection_entries: u32,
    pub controllers: [IoApicController; MAX_IO_APICS],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IoApicRoute {
    pub irq: u8,
    pub global_system_interrupt: u32,
    pub controller_id: u8,
    pub controller_index: usize,
    pub redirection_index: u8,
    pub signal: InterruptSignal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IoApicError {
    MissingController,
    TooManyControllers,
    InvalidPhysicalAddress,
    InvalidPatIndex,
    InvalidPatMemoryType,
    CacheAliasConflict,
    MappingFailed(VmmError),
    MemoryMap(MemoryMapError),
    Hhdm,
    CpuInterruptsEnabled,
    InvalidControllerId,
    InvalidVersion,
    InvalidRedirectionCount,
    GsiRangeOverflow,
    OverlappingGsiRanges,
    RegisterReadbackFailed,
    InvalidLegacyIrq,
    InvalidSummary,
    RouteResolutionMismatch,
    ControllerMetadataMismatch,
    RouteNotMasked,
    RouteVectorMismatch,
    RouteDestinationMismatch,
    RouteSignalMismatch,
    GsiNotCovered,
}

#[derive(Clone, Copy)]
struct MappedController {
    info: IoApicInfo,
    virtual_base: u64,
    redirection_count: u8,
}

/// Maps, validates, and masks every IOAPIC described by the ACPI MADT.
///
/// This routine never unmasks an entry, configures a destination, sends an EOI,
/// or enables CPU interrupts. All controller metadata and GSI ranges are checked
/// before any redirection entry is modified.
pub fn initialize(acpi: &AcpiSummary, pat: &PatInfo) -> Result<IoApicSummary, IoApicError> {
    ensure_interrupts_disabled()?;

    if acpi.io_apic_count == 0 {
        return Err(IoApicError::MissingController);
    }
    if acpi.io_apic_count > MAX_IO_APICS {
        return Err(IoApicError::TooManyControllers);
    }

    let pat_index = pat.uncached_index.ok_or(IoApicError::InvalidPatIndex)?;
    let memory_type = *pat
        .entries
        .get(pat_index as usize)
        .ok_or(IoApicError::InvalidPatIndex)?;
    if memory_type != 0 && memory_type != 7 {
        return Err(IoApicError::InvalidPatMemoryType);
    }

    let mut mapped = [MappedController {
        info: IoApicInfo {
            id: 0,
            physical_address: 0,
            global_system_interrupt_base: 0,
        },
        virtual_base: 0,
        redirection_count: 0,
    }; MAX_IO_APICS];

    // Phase 1: map and validate every controller without changing its routing.
    for index in 0..acpi.io_apic_count {
        let info = acpi.io_apics[index];
        if info.physical_address == 0
            || info.physical_address & (PAGE_SIZE - 1) != 0
            || info.physical_address == acpi.local_apic_address
        {
            return Err(IoApicError::InvalidPhysicalAddress);
        }

        let virtual_base = IOAPIC_VIRTUAL_BASE
            .checked_add(
                (index as u64)
                    .checked_mul(PAGE_SIZE)
                    .ok_or(IoApicError::InvalidPhysicalAddress)?,
            )
            .ok_or(IoApicError::InvalidPhysicalAddress)?;

        match memory::validate_hhdm_range(info.physical_address, PAGE_SIZE) {
            Ok(()) => {
                let alias = hhdm::physical_to_virtual(info.physical_address)
                    .map_err(|_| IoApicError::Hhdm)?;
                if let Some(alias_index) =
                    vmm::cache_index(alias).map_err(IoApicError::MappingFailed)?
                {
                    let alias_type = *pat
                        .entries
                        .get(alias_index as usize)
                        .ok_or(IoApicError::InvalidPatIndex)?;
                    if alias_type != memory_type {
                        return Err(IoApicError::CacheAliasConflict);
                    }
                }
            }
            // Firmware MMIO apertures may be omitted from the RAM memory map.
            // If absent, Limine has not supplied an HHDM alias to compare.
            Err(MemoryMapError::RangeNotMapped | MemoryMapError::RangeNotDescribed) => {}
            Err(error) => return Err(IoApicError::MemoryMap(error)),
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
        vmm::map_page(virtual_base, info.physical_address, flags)
            .map_err(IoApicError::MappingFailed)?;

        let id_value = read_register(virtual_base, IOAPIC_REG_ID);
        let version_value = read_register(virtual_base, IOAPIC_REG_VERSION);

        if id_value & 0xf0ff_ffff != 0 {
            return Err(IoApicError::InvalidControllerId);
        }
        let controller_id = ((id_value >> 24) & 0x0f) as u8;
        if controller_id != (info.id & 0x0f) {
            return Err(IoApicError::InvalidControllerId);
        }
        if version_value & 0xff00_ff00 != 0 || version_value & 0xff == 0 {
            return Err(IoApicError::InvalidVersion);
        }

        let maximum_redirection_index = (version_value >> 16) & 0xff;
        if maximum_redirection_index >= MAX_REDIRECTION_ENTRIES {
            return Err(IoApicError::InvalidRedirectionCount);
        }
        let redirection_count = (maximum_redirection_index + 1) as u8;
        let gsi_end = info
            .global_system_interrupt_base
            .checked_add(u32::from(redirection_count) - 1)
            .ok_or(IoApicError::GsiRangeOverflow)?;

        for previous in mapped.iter().take(index) {
            let previous_end = previous
                .info
                .global_system_interrupt_base
                .checked_add(u32::from(previous.redirection_count) - 1)
                .ok_or(IoApicError::GsiRangeOverflow)?;
            if info.global_system_interrupt_base <= previous_end
                && previous.info.global_system_interrupt_base <= gsi_end
            {
                return Err(IoApicError::OverlappingGsiRanges);
            }
            if info.physical_address == previous.info.physical_address {
                return Err(IoApicError::InvalidPhysicalAddress);
            }
        }

        mapped[index] = MappedController {
            info,
            virtual_base,
            redirection_count,
        };
    }

    let mut controllers = [IoApicController::EMPTY; MAX_IO_APICS];
    for (index, controller) in mapped.iter().take(acpi.io_apic_count).enumerate() {
        let id_value = read_register(controller.virtual_base, IOAPIC_REG_ID);
        let version_value = read_register(controller.virtual_base, IOAPIC_REG_VERSION);
        controllers[index] = IoApicController {
            id: ((id_value >> 24) & 0x0f) as u8,
            version: (version_value & 0xff) as u8,
            global_system_interrupt_base: controller.info.global_system_interrupt_base,
            redirection_entry_count: controller.redirection_count,
            virtual_base: controller.virtual_base,
        };
    }

    // Phase 2: mask every redirection entry only after all controllers validate.
    let mut total_entries = 0_u32;
    for controller in mapped.iter().take(acpi.io_apic_count) {
        for entry_index in 0..controller.redirection_count {
            let low_register = IOAPIC_REG_REDIR_BASE + entry_index * 2;
            let low = read_register(controller.virtual_base, low_register);
            write_register(
                controller.virtual_base,
                low_register,
                low | IOAPIC_REDIR_MASKED,
            );
            if read_register(controller.virtual_base, low_register) & IOAPIC_REDIR_MASKED == 0 {
                return Err(IoApicError::RegisterReadbackFailed);
            }
            total_entries += 1;
        }
    }

    Ok(IoApicSummary {
        controller_count: acpi.io_apic_count,
        total_redirection_entries: total_entries,
        masked_redirection_entries: total_entries,
        controllers,
    })
}

/// Resolves an ISA IRQ through MADT overrides and the validated IOAPIC GSI ranges.
/// This computes routing metadata only; it does not program or unmask hardware.
pub fn resolve_isa_irq(
    acpi: &AcpiSummary,
    ioapic: &IoApicSummary,
    irq: u8,
) -> Result<IoApicRoute, IoApicError> {
    if irq >= 16 {
        return Err(IoApicError::InvalidLegacyIrq);
    }
    if ioapic.controller_count == 0 || ioapic.controller_count > MAX_IO_APICS {
        return Err(IoApicError::InvalidSummary);
    }
    if acpi.interrupt_override_count > acpi.interrupt_overrides.len() {
        return Err(IoApicError::InvalidSummary);
    }

    let override_entry = acpi.interrupt_overrides[..acpi.interrupt_override_count]
        .iter()
        .find(|entry| entry.bus == 0 && entry.source_irq == irq);
    let (gsi, signal) = match override_entry {
        Some(entry) => (
            entry.global_system_interrupt,
            entry.signal().map_err(|_| IoApicError::InvalidSummary)?,
        ),
        None => (
            u32::from(irq),
            InterruptSignal {
                polarity: InterruptPolarity::ActiveHigh,
                trigger: InterruptTrigger::Edge,
            },
        ),
    };

    for (controller_index, controller) in ioapic
        .controllers
        .iter()
        .take(ioapic.controller_count)
        .enumerate()
    {
        if controller.redirection_entry_count == 0 {
            return Err(IoApicError::InvalidSummary);
        }
        let end = controller
            .global_system_interrupt_base
            .checked_add(u32::from(controller.redirection_entry_count) - 1)
            .ok_or(IoApicError::GsiRangeOverflow)?;
        if (controller.global_system_interrupt_base..=end).contains(&gsi) {
            return Ok(IoApicRoute {
                irq,
                global_system_interrupt: gsi,
                controller_id: controller.id,
                controller_index,
                redirection_index: (gsi - controller.global_system_interrupt_base) as u8,
                signal,
            });
        }
    }

    Err(IoApicError::GsiNotCovered)
}

/// Programs an ISA route but deliberately leaves its IOAPIC entry masked.
pub fn configure_route_masked(
    ioapic: &IoApicSummary,
    route: &IoApicRoute,
    destination_apic_id: u8,
) -> Result<(), IoApicError> {
    ensure_interrupts_disabled()?;

    if ioapic.controller_count == 0 || ioapic.controller_count > MAX_IO_APICS {
        return Err(IoApicError::InvalidSummary);
    }
    let controller = ioapic
        .controllers
        .get(route.controller_index)
        .filter(|controller| {
            route.controller_index < ioapic.controller_count
                && controller.id == route.controller_id
                && controller.redirection_entry_count > route.redirection_index
                && controller
                    .global_system_interrupt_base
                    .checked_add(u32::from(route.redirection_index))
                    == Some(route.global_system_interrupt)
                && controller.virtual_base != 0
        })
        .ok_or(IoApicError::InvalidSummary)?;

    // The existing IDT/dispatcher supports only legacy vectors 0x20..0x2f.
    let vector = 32_u8
        .checked_add(route.irq)
        .filter(|vector| *vector < 48)
        .ok_or(IoApicError::InvalidLegacyIrq)?;

    let low_register = IOAPIC_REG_REDIR_BASE + route.redirection_index * 2;
    let high_register = low_register + 1;
    let current_low = read_register(controller.virtual_base, low_register);
    let current_high = read_register(controller.virtual_base, high_register);

    let mut low = current_low
        & !((0xff) | (0b111 << 8) | (1 << 11) | (1 << 13) | (1 << 15) | IOAPIC_REDIR_MASKED);
    low |= u32::from(vector) | IOAPIC_REDIR_MASKED;
    if route.signal.polarity == InterruptPolarity::ActiveLow {
        low |= 1 << 13;
    }
    if route.signal.trigger == InterruptTrigger::Level {
        low |= 1 << 15;
    }
    let high = (current_high & 0x00ff_ffff) | (u32::from(destination_apic_id) << 24);

    // Keep the entry masked throughout programming. Write destination first,
    // then publish the vector and signal mode, and verify both registers.
    write_register(controller.virtual_base, high_register, high);
    write_register(controller.virtual_base, low_register, low);

    let verified_low = read_register(controller.virtual_base, low_register);
    let verified_high = read_register(controller.virtual_base, high_register);
    if verified_low & IOAPIC_REDIR_MASKED == 0
        || verified_low & 0xff != u32::from(vector)
        || verified_high >> 24 != u32::from(destination_apic_id)
        || verified_low & (1 << 13) != low & (1 << 13)
        || verified_low & (1 << 15) != low & (1 << 15)
    {
        return Err(IoApicError::RegisterReadbackFailed);
    }

    Ok(())
}

/// Unmasks only the validated ISA IRQ0 route after its handler and device are ready.
pub fn unmask_irq0(
    acpi: &AcpiSummary,
    ioapic: &IoApicSummary,
    route: &IoApicRoute,
    destination_apic_id: u8,
) -> Result<(), IoApicError> {
    ensure_interrupts_disabled()?;

    if route.irq != 0 {
        return Err(IoApicError::InvalidLegacyIrq);
    }
    let resolved = resolve_isa_irq(acpi, ioapic, 0)?;
    if ioapic.controller_count == 0 || ioapic.controller_count > MAX_IO_APICS {
        return Err(IoApicError::InvalidSummary);
    }
    if *route != resolved {
        return Err(IoApicError::RouteResolutionMismatch);
    }

    let controller = ioapic
        .controllers
        .get(route.controller_index)
        .filter(|controller| {
            route.controller_index < ioapic.controller_count
                && controller.id == route.controller_id
                && controller.redirection_entry_count > route.redirection_index
                && controller
                    .global_system_interrupt_base
                    .checked_add(u32::from(route.redirection_index))
                    == Some(route.global_system_interrupt)
                && controller.virtual_base != 0
        })
        .ok_or(IoApicError::ControllerMetadataMismatch)?;

    let low_register = IOAPIC_REG_REDIR_BASE + route.redirection_index * 2;
    let high_register = low_register + 1;
    let low = read_register(controller.virtual_base, low_register);
    let high = read_register(controller.virtual_base, high_register);
    let expected_vector = 32_u32;
    let expected_polarity = if route.signal.polarity == InterruptPolarity::ActiveLow {
        1 << 13
    } else {
        0
    };
    let expected_trigger = if route.signal.trigger == InterruptTrigger::Level {
        1 << 15
    } else {
        0
    };

    if low & IOAPIC_REDIR_MASKED == 0 {
        return Err(IoApicError::RouteNotMasked);
    }
    if low & 0xff != expected_vector {
        return Err(IoApicError::RouteVectorMismatch);
    }
    if high >> 24 != u32::from(destination_apic_id) {
        return Err(IoApicError::RouteDestinationMismatch);
    }
    if low & (1 << 13) != expected_polarity || low & (1 << 15) != expected_trigger {
        return Err(IoApicError::RouteSignalMismatch);
    }

    write_register(
        controller.virtual_base,
        low_register,
        low & !IOAPIC_REDIR_MASKED,
    );
    let verified = read_register(controller.virtual_base, low_register);
    if verified & IOAPIC_REDIR_MASKED != 0
        || verified & 0xff != expected_vector
        || verified & (1 << 13) != expected_polarity
        || verified & (1 << 15) != expected_trigger
    {
        return Err(IoApicError::RegisterReadbackFailed);
    }

    Ok(())
}

fn ensure_interrupts_disabled() -> Result<(), IoApicError> {
    let rflags: u64;
    // SAFETY: PUSHFQ reads RFLAGS without changing the current interrupt state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    if rflags & (1 << 9) != 0 {
        return Err(IoApicError::CpuInterruptsEnabled);
    }
    Ok(())
}

#[inline]
fn read_register(base: u64, register: u8) -> u32 {
    // SAFETY: The caller mapped the IOAPIC page as uncached MMIO.
    unsafe {
        ptr::write_volatile((base + IOREGSEL_OFFSET) as *mut u32, u32::from(register));
        compiler_fence(Ordering::SeqCst);
        let value = ptr::read_volatile((base + IOWIN_OFFSET) as *const u32);
        compiler_fence(Ordering::SeqCst);
        value
    }
}

#[inline]
fn write_register(base: u64, register: u8, value: u32) {
    // SAFETY: The caller mapped the IOAPIC page as uncached MMIO.
    unsafe {
        ptr::write_volatile((base + IOREGSEL_OFFSET) as *mut u32, u32::from(register));
        compiler_fence(Ordering::SeqCst);
        ptr::write_volatile((base + IOWIN_OFFSET) as *mut u32, value);
        compiler_fence(Ordering::SeqCst);
    }
}
