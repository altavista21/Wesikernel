use core::arch::asm;
use core::sync::atomic::{AtomicBool, Ordering};

const CONFIG_ADDRESS: u16 = 0x0cf8;
const CONFIG_DATA: u16 = 0x0cfc;
const MAX_BUS: u16 = 256;
const MAX_DEVICE: u8 = 32;
const MAX_FUNCTION: u8 = 8;

static CONFIG_LOCK: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PciAddress {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PciDevice {
    pub address: PciAddress,
    pub vendor_id: u16,
    pub device_id: u16,
    pub command: u16,
    pub status: u16,
    pub revision: u8,
    pub programming_interface: u8,
    pub subclass: u8,
    pub class_code: u8,
    pub header_type: u8,
    pub interrupt_line: u8,
    pub interrupt_pin: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BarKind {
    Io,
    Memory32 { prefetchable: bool },
    Memory64 { prefetchable: bool },
    Reserved,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Bar {
    pub index: u8,
    pub base: u64,
    pub kind: BarKind,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PciSummary {
    pub devices: usize,
    pub storage_controllers: usize,
    pub network_controllers: usize,
    pub display_controllers: usize,
    pub bridges: usize,
    pub drivers_bound: usize,
}

struct ConfigGuard {
    restore_interrupts: bool,
}

impl ConfigGuard {
    fn acquire() -> Self {
        let flags: u64;
        // SAFETY: Preserve IF and prevent a same-CPU interrupt from re-entering
        // PCI configuration access while CF8/CFC are being used.
        unsafe {
            asm!("pushfq", "pop {}", "cli", out(reg) flags);
        }
        while CONFIG_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self {
            restore_interrupts: flags & (1 << 9) != 0,
        }
    }
}

impl Drop for ConfigGuard {
    fn drop(&mut self) {
        CONFIG_LOCK.store(false, Ordering::Release);
        if self.restore_interrupts {
            // SAFETY: Release the shared lock before restoring the prior IF state.
            unsafe {
                asm!("sti", options(nomem, nostack));
            }
        }
    }
}

fn config_address(address: PciAddress, offset: u8) -> u32 {
    0x8000_0000
        | (u32::from(address.bus) << 16)
        | (u32::from(address.device) << 11)
        | (u32::from(address.function) << 8)
        | u32::from(offset & 0xfc)
}

/// Reads one aligned 32-bit PCI configuration-space register using mechanism #1.
pub fn read_config(address: PciAddress, offset: u8) -> Option<u32> {
    if address.device >= MAX_DEVICE || address.function >= MAX_FUNCTION || offset & 3 != 0 {
        return None;
    }

    let _guard = ConfigGuard::acquire();
    let config = config_address(address, offset);
    // SAFETY: PCI configuration mechanism #1 uses ports CF8/CFC in x86 ring 0.
    unsafe {
        asm!(
            "out dx, eax",
            in("dx") CONFIG_ADDRESS,
            in("eax") config,
            options(nomem, nostack, preserves_flags)
        );
    }
    let value: u32;
    // SAFETY: The address port was programmed while holding the global config lock.
    unsafe {
        asm!(
            "in eax, dx",
            in("dx") CONFIG_DATA,
            out("eax") value,
            options(nomem, nostack, preserves_flags)
        );
    }
    Some(value)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PciConfigError {
    InvalidAddress,
    ReadFailed,
    WriteFailed,
}

/// Writes only the 16-bit PCI command register, avoiding writes to the adjacent
/// write-one-to-clear status register.
fn write_command(address: PciAddress, command: u16) -> Result<(), PciConfigError> {
    if address.device >= MAX_DEVICE || address.function >= MAX_FUNCTION {
        return Err(PciConfigError::InvalidAddress);
    }

    let _guard = ConfigGuard::acquire();
    let config = config_address(address, 0x04);
    // SAFETY: Mechanism #1 is serialized by CONFIG_LOCK. A 16-bit write to
    // CFC updates only the command register and cannot clear status bits.
    unsafe {
        asm!(
            "out dx, eax",
            in("dx") CONFIG_ADDRESS,
            in("eax") config,
            options(nomem, nostack, preserves_flags)
        );
        asm!(
            "out dx, ax",
            in("dx") CONFIG_DATA,
            in("ax") command,
            options(nomem, nostack, preserves_flags)
        );
    }
    Ok(())
}

/// Enables the requested I/O-space and memory-space decoders and verifies
/// that the device accepted the command-register update.
pub fn enable_decoding(
    address: PciAddress,
    io_space: bool,
    memory_space: bool,
) -> Result<u16, PciConfigError> {
    let current = read_config(address, 0x04).ok_or(PciConfigError::ReadFailed)? as u16;
    let mut requested = current;
    if io_space {
        requested |= 1;
    }
    if memory_space {
        requested |= 1 << 1;
    }

    if requested != current {
        write_command(address, requested)?;
    }

    let verified = read_config(address, 0x04).ok_or(PciConfigError::ReadFailed)? as u16;
    if verified & (requested ^ current) != requested & (requested ^ current) {
        return Err(PciConfigError::WriteFailed);
    }
    Ok(verified)
}

/// Enables PCI bus mastering only after the caller has prepared safe DMA
/// buffers, address constraints, and device-specific DMA descriptors.
pub fn enable_bus_mastering(address: PciAddress) -> Result<u16, PciConfigError> {
    let current = read_config(address, 0x04).ok_or(PciConfigError::ReadFailed)? as u16;
    let requested = current | (1 << 2);
    if requested != current {
        write_command(address, requested)?;
    }

    let verified = read_config(address, 0x04).ok_or(PciConfigError::ReadFailed)? as u16;
    if verified & (1 << 2) == 0 {
        return Err(PciConfigError::WriteFailed);
    }
    Ok(verified)
}

/// Disables PCI bus mastering and verifies that the device can no longer
/// initiate memory transactions. Call only after the device-specific engine
/// has been quiesced and all in-flight requests have retired.
pub fn disable_bus_mastering(address: PciAddress) -> Result<u16, PciConfigError> {
    let current = read_config(address, 0x04).ok_or(PciConfigError::ReadFailed)? as u16;
    let requested = current & !(1 << 2);
    if requested != current {
        write_command(address, requested)?;
    }

    let verified = read_config(address, 0x04).ok_or(PciConfigError::ReadFailed)? as u16;
    if verified & (1 << 2) != 0 {
        return Err(PciConfigError::WriteFailed);
    }
    Ok(verified)
}

/// Clears and verifies Bus Master Enable on every discovered PCI function.
///
/// This boot-handoff operation is called before any kernel device driver starts.
/// It must not be used after drivers have begun issuing device I/O.
pub fn disable_all_bus_mastering_before_drivers() -> Result<usize, PciConfigError> {
    let mut disabled = 0_usize;

    for bus in 0..MAX_BUS {
        for device in 0..MAX_DEVICE {
            let address = PciAddress {
                bus: bus as u8,
                device,
                function: 0,
            };
            let identity = match read_config(address, 0) {
                Some(value) if value as u16 != u16::MAX => value,
                _ => continue,
            };
            let header = read_config(address, 0x0c).ok_or(PciConfigError::ReadFailed)?;
            let function_count = if (header >> 16) as u8 & 0x80 != 0 {
                MAX_FUNCTION
            } else {
                1
            };

            for function in 0..function_count {
                let function_address = PciAddress {
                    function,
                    ..address
                };
                if function != 0 {
                    match read_config(function_address, 0) {
                        Some(value) if value as u16 != u16::MAX => {}
                        _ => continue,
                    }
                } else if identity as u16 == u16::MAX {
                    continue;
                }

                let class = read_config(function_address, 0x08)
                    .ok_or(PciConfigError::ReadFailed)?;
                let is_pci_bridge = (class >> 24) as u8 == 0x06 && (class >> 16) as u8 == 0x04;
                if is_pci_bridge {
                    continue;
                }
                let command =
                    read_config(function_address, 0x04).ok_or(PciConfigError::ReadFailed)? as u16;
                if command & (1 << 2) != 0 {
                    disable_bus_mastering(function_address)?;
                    disabled = disabled.saturating_add(1);
                }
            }
        }
    }

    // Re-scan the command bits. A single unverified requester blocks VT-d activation.
    for bus in 0..MAX_BUS {
        for device in 0..MAX_DEVICE {
            let address = PciAddress {
                bus: bus as u8,
                device,
                function: 0,
            };
            if !matches!(read_config(address, 0), Some(value) if value as u16 != u16::MAX) {
                continue;
            }
            let header = read_config(address, 0x0c).ok_or(PciConfigError::ReadFailed)?;
            let function_count = if (header >> 16) as u8 & 0x80 != 0 {
                MAX_FUNCTION
            } else {
                1
            };
            for function in 0..function_count {
                let function_address = PciAddress {
                    function,
                    ..address
                };
                if !matches!(
                    read_config(function_address, 0),
                    Some(value) if value as u16 != u16::MAX
                ) {
                    continue;
                }
                let class = read_config(function_address, 0x08)
                    .ok_or(PciConfigError::ReadFailed)?;
                let is_pci_bridge = (class >> 24) as u8 == 0x06 && (class >> 16) as u8 == 0x04;
                if is_pci_bridge {
                    continue;
                }
                let command =
                    read_config(function_address, 0x04).ok_or(PciConfigError::ReadFailed)? as u16;
                if command & (1 << 2) != 0 {
                    return Err(PciConfigError::WriteFailed);
                }
            }
        }
    }

    Ok(disabled)
}

/// Enumerates all functions on buses 0 through 255 and reports each present device.
pub fn scan(mut visit: impl FnMut(PciDevice)) -> PciSummary {
    let mut summary = PciSummary::default();

    for bus in 0..MAX_BUS {
        for device in 0..MAX_DEVICE {
            let address = PciAddress {
                bus: bus as u8,
                device,
                function: 0,
            };
            let identity = match read_config(address, 0) {
                Some(value) if value as u16 != u16::MAX => value,
                _ => continue,
            };
            let header = read_config(address, 0x0c).unwrap_or(0);
            let function_count = if (header >> 16) as u8 & 0x80 != 0 {
                MAX_FUNCTION
            } else {
                1
            };

            for function in 0..function_count {
                let function_address = PciAddress {
                    function,
                    ..address
                };
                let identity = if function == 0 {
                    identity
                } else {
                    match read_config(function_address, 0) {
                        Some(value) if value as u16 != u16::MAX => value,
                        _ => continue,
                    }
                };
                let class = read_config(function_address, 0x08).unwrap_or(0);
                let command_status = read_config(function_address, 0x04).unwrap_or(0);
                let header_type = read_config(function_address, 0x0c).unwrap_or(0);
                let interrupt = read_config(function_address, 0x3c).unwrap_or(0);
                let pci_device = PciDevice {
                    address: function_address,
                    vendor_id: identity as u16,
                    device_id: (identity >> 16) as u16,
                    command: command_status as u16,
                    status: (command_status >> 16) as u16,
                    revision: class as u8,
                    programming_interface: (class >> 8) as u8,
                    subclass: (class >> 16) as u8,
                    class_code: (class >> 24) as u8,
                    header_type: (header_type >> 16) as u8 & 0x7f,
                    interrupt_line: interrupt as u8,
                    interrupt_pin: (interrupt >> 8) as u8,
                };

                summary.devices += 1;
                let _ = crate::device_broker::register_pci_device(&pci_device);
                match pci_device.class_code {
                    0x01 => summary.storage_controllers += 1,
                    0x02 => summary.network_controllers += 1,
                    0x03 => summary.display_controllers += 1,
                    0x06 if pci_device.subclass == 0x04 => summary.bridges += 1,
                    _ => {}
                }
                if crate::driver::probe_device(&pci_device) == crate::driver::ProbeResult::Bound {
                    summary.drivers_bound += 1;
                }
                visit(pci_device);
            }
        }
    }

    summary
}

/// Decodes a standard Type 0/Type 1 BAR without changing hardware configuration.
pub fn read_bar(device: &PciDevice, index: u8) -> Option<Bar> {
    let bar_count = match device.header_type {
        0 => 6,
        1 => 2,
        _ => return None,
    };
    if index >= bar_count {
        return None;
    }
    let offset = 0x10_u8.checked_add(index.checked_mul(4)?)?;
    let raw = read_config(device.address, offset)?;
    if raw & 1 != 0 {
        return Some(Bar {
            index,
            base: u64::from(raw & !0x3),
            kind: BarKind::Io,
        });
    }

    let memory_type = (raw >> 1) & 0x3;
    let prefetchable = raw & (1 << 3) != 0;
    match memory_type {
        0 => Some(Bar {
            index,
            base: u64::from(raw & !0xf),
            kind: BarKind::Memory32 { prefetchable },
        }),
        2 if index + 1 < bar_count => {
            let high = read_config(device.address, offset + 4)?;
            Some(Bar {
                index,
                base: (u64::from(high) << 32) | u64::from(raw & !0xf),
                kind: BarKind::Memory64 { prefetchable },
            })
        }
        1 | 3 => Some(Bar {
            index,
            base: 0,
            kind: BarKind::Reserved,
        }),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PciCapability {
    pub id: u8,
    pub offset: u8,
    pub next: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PciCapabilityError {
    UnsupportedHeader,
    MalformedList,
    Cycle,
    TooManyEntries,
}

/// Walks a conventional PCI capability list without modifying device state.
///
/// The callback receives each capability in linked-list order. Traversal is
/// bounded to the 48 possible aligned capability slots in standard config
/// space, and malformed pointers or cycles are rejected.
pub fn visit_capabilities(
    device: &PciDevice,
    mut visit: impl FnMut(PciCapability),
) -> Result<usize, PciCapabilityError> {
    if device.header_type != 0 && device.header_type != 1 {
        return Err(PciCapabilityError::UnsupportedHeader);
    }
    if device.status & (1 << 4) == 0 {
        return Ok(0);
    }

    let pointer_register =
        read_config(device.address, 0x34).ok_or(PciCapabilityError::MalformedList)?;
    let mut offset = pointer_register as u8;
    let mut visited = [false; 64];
    let mut count = 0_usize;

    while offset != 0 {
        if !(0x40..=0xfc).contains(&offset) || offset & 0x03 != 0 {
            return Err(PciCapabilityError::MalformedList);
        }

        let slot = usize::from(offset / 4);
        if visited[slot] {
            return Err(PciCapabilityError::Cycle);
        }
        visited[slot] = true;

        if count >= 48 {
            return Err(PciCapabilityError::TooManyEntries);
        }

        let raw = read_config(device.address, offset).ok_or(PciCapabilityError::MalformedList)?;
        let capability = PciCapability {
            id: raw as u8,
            offset,
            next: (raw >> 8) as u8,
        };
        visit(capability);
        count += 1;
        offset = capability.next;
    }

    Ok(count)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PciMsiCapability {
    pub offset: u8,
    pub enabled: bool,
    pub multiple_message_capable: u8,
    pub multiple_message_enable: u8,
    pub address: u64,
    pub data: u16,
    pub is_64_bit: bool,
    pub per_vector_masking: bool,
    pub mask_bits: Option<u32>,
    pub pending_bits: Option<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PciMsiError {
    NotMsiCapability,
    InvalidOffset,
    MalformedCapability,
    ReadFailed,
}

/// Decodes a conventional MSI capability without changing device configuration.
///
/// The capability must come from `visit_capabilities`. This routine validates
/// the capability header and bounds-checks every register before reading it.
/// Enabling MSI and programming message addresses are deliberately separate
/// operations and are not performed here.
pub fn read_msi_capability(
    device: &PciDevice,
    capability: PciCapability,
) -> Result<PciMsiCapability, PciMsiError> {
    if capability.id != 0x05 {
        return Err(PciMsiError::NotMsiCapability);
    }
    if (device.header_type != 0 && device.header_type != 1)
        || !(0x40..=0xfc).contains(&capability.offset)
        || capability.offset & 0x03 != 0
    {
        return Err(PciMsiError::InvalidOffset);
    }

    let header = read_config(device.address, capability.offset).ok_or(PciMsiError::ReadFailed)?;
    if header as u8 != 0x05 || (header >> 8) as u8 != capability.next {
        return Err(PciMsiError::MalformedCapability);
    }

    let control = (header >> 16) as u16;
    let is_64_bit = control & (1 << 7) != 0;
    let per_vector_masking = control & (1 << 8) != 0;
    let address_low_offset = capability
        .offset
        .checked_add(4)
        .ok_or(PciMsiError::MalformedCapability)?;
    let address_low =
        read_config(device.address, address_low_offset).ok_or(PciMsiError::ReadFailed)?;
    let address = if is_64_bit {
        let high_offset = capability
            .offset
            .checked_add(8)
            .ok_or(PciMsiError::MalformedCapability)?;
        let high = read_config(device.address, high_offset).ok_or(PciMsiError::ReadFailed)?;
        (u64::from(high) << 32) | u64::from(address_low)
    } else {
        u64::from(address_low)
    };

    let data_offset = capability
        .offset
        .checked_add(if is_64_bit { 12 } else { 8 })
        .ok_or(PciMsiError::MalformedCapability)?;
    let data_register = read_config(device.address, data_offset).ok_or(PciMsiError::ReadFailed)?;
    let mask_bits = if per_vector_masking {
        let mask_offset = data_offset
            .checked_add(4)
            .ok_or(PciMsiError::MalformedCapability)?;
        Some(read_config(device.address, mask_offset).ok_or(PciMsiError::ReadFailed)?)
    } else {
        None
    };
    let pending_bits = if per_vector_masking {
        let pending_offset = data_offset
            .checked_add(8)
            .ok_or(PciMsiError::MalformedCapability)?;
        Some(read_config(device.address, pending_offset).ok_or(PciMsiError::ReadFailed)?)
    } else {
        None
    };

    Ok(PciMsiCapability {
        offset: capability.offset,
        enabled: control & 1 != 0,
        multiple_message_capable: ((control >> 1) & 0x07) as u8,
        multiple_message_enable: ((control >> 4) & 0x07) as u8,
        address,
        data: data_register as u16,
        is_64_bit,
        per_vector_masking,
        mask_bits,
        pending_bits,
    })
}
