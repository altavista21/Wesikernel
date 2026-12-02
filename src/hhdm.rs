use core::arch::asm;
use core::ptr::addr_of;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::memory::{self, MemoryMapError};

const LIMINE_HHDM_REQUEST_ID: [u64; 4] = [
    0xc7b1_dd30_df4c_8b88,
    0x0a82_e883_a194_f07b,
    0x48dc_f1cb_8ad2_b852,
    0x6398_4e95_9a98_244b,
];

const PAGE_SIZE: u64 = 4096;
const CR4_LA57: u64 = 1 << 12;
static HHDM_OFFSET: AtomicU64 = AtomicU64::new(0);

#[repr(C)]
struct HhdmRequest {
    id: [u64; 4],
    revision: u64,
    response: *mut HhdmResponse,
}

#[repr(C)]
struct HhdmResponse {
    revision: u64,
    offset: u64,
}

#[used]
#[unsafe(link_section = ".limine_requests")]
static mut HHDM_REQUEST: HhdmRequest = HhdmRequest {
    id: LIMINE_HHDM_REQUEST_ID,
    revision: 0,
    response: core::ptr::null_mut(),
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HhdmError {
    MissingResponse,
    InvalidOffsetAlignment,
    InvalidOffset,
    AddressOverflow,
    NonCanonicalAddress,
    AlreadyInitialized,
    MemoryMap(MemoryMapError),
}

impl From<MemoryMapError> for HhdmError {
    fn from(error: MemoryMapError) -> Self {
        Self::MemoryMap(error)
    }
}

/// Reads and validates the HHDM offset returned by Limine.
pub fn initialize() -> Result<(), HhdmError> {
    // SAFETY: Limine writes the request response pointer before transferring control.
    let response_ptr = unsafe { addr_of!(HHDM_REQUEST.response).read_volatile() };

    if response_ptr.is_null() {
        return Err(HhdmError::MissingResponse);
    }

    // SAFETY: A non-null response pointer is supplied by the Limine HHDM protocol.
    let _response_revision = unsafe { addr_of!((*response_ptr).revision).read_volatile() };
    // SAFETY: The response pointer references the protocol-defined HHDM response.
    let offset = unsafe { addr_of!((*response_ptr).offset).read_volatile() };

    if offset & (PAGE_SIZE - 1) != 0 {
        return Err(HhdmError::InvalidOffsetAlignment);
    }

    if !is_canonical_x86_64(offset) || offset & (1 << 63) == 0 {
        return Err(HhdmError::InvalidOffset);
    }

    HHDM_OFFSET
        .compare_exchange(0, offset, Ordering::Release, Ordering::Relaxed)
        .map(|_| ())
        .map_err(|_| HhdmError::AlreadyInitialized)
}

/// Returns the validated HHDM offset, if initialization has completed.
pub fn offset() -> Option<u64> {
    let value = HHDM_OFFSET.load(Ordering::Acquire);
    (value != 0).then_some(value)
}

/// Converts one byte in a Limine-mapped physical region to its HHDM virtual address.
pub fn physical_to_virtual(physical_address: u64) -> Result<u64, HhdmError> {
    physical_range_to_virtual(physical_address, 1)
}

/// Converts a physical range fully contained in one HHDM-mapped memory-map entry.
///
/// This verifies mapping eligibility, arithmetic overflow, and canonicality.
/// It does not prove that the region is safe to allocate from or modify.
pub fn physical_range_to_virtual(
    physical_base: u64,
    length: u64,
) -> Result<u64, HhdmError> {
    memory::validate_hhdm_range(physical_base, length)?;

    let last_offset = length.checked_sub(1).ok_or(MemoryMapError::EmptyRange)?;
    let last_physical = physical_base
        .checked_add(last_offset)
        .ok_or(HhdmError::AddressOverflow)?;

    let base = offset().ok_or(HhdmError::MissingResponse)?;
    let virtual_base = base
        .checked_add(physical_base)
        .ok_or(HhdmError::AddressOverflow)?;
    let virtual_last = base
        .checked_add(last_physical)
        .ok_or(HhdmError::AddressOverflow)?;

    if !is_canonical_x86_64(virtual_base) || !is_canonical_x86_64(virtual_last) {
        return Err(HhdmError::NonCanonicalAddress);
    }

    Ok(virtual_base)
}

fn is_canonical_x86_64(address: u64) -> bool {
    // SAFETY: Reading CR4 is permitted while executing the kernel at ring 0.
    let cr4 = unsafe {
        let value: u64;
        asm!(
            "mov {}, cr4",
            out(reg) value,
            options(nomem, nostack, preserves_flags)
        );
        value
    };

    let width = if cr4 & CR4_LA57 != 0 { 57 } else { 48 };
    is_canonical_with_width(address, width)
}

fn is_canonical_with_width(address: u64, width: u32) -> bool {
    let sign_bit = 1_u64 << (width - 1);
    let upper_mask = !((1_u64 << width) - 1);

    if address & sign_bit == 0 {
        address & upper_mask == 0
    } else {
        address & upper_mask == upper_mask
    }
}
