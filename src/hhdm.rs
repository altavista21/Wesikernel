use core::ptr::addr_of;
use core::sync::atomic::{AtomicU64, Ordering};

const LIMINE_HHDM_REQUEST_ID: [u64; 4] = [
    0xc7b1_dd30_df4c_8b88,
    0x0a82_e883_a194_f07b,
    0x48dc_f1cb_8ad2_b852,
    0x6398_4e95_9a98_244b,
];

const PAGE_SIZE: u64 = 4096;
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

/// Converts a physical address to its HHDM virtual address.
///
/// This checks arithmetic and x86-64 canonicality only. The caller must also
/// ensure that the physical address belongs to a memory region mapped by Limine.
pub fn physical_to_virtual(physical_address: u64) -> Result<u64, HhdmError> {
    let base = offset().ok_or(HhdmError::MissingResponse)?;
    let virtual_address = base
        .checked_add(physical_address)
        .ok_or(HhdmError::AddressOverflow)?;

    if !is_canonical_x86_64(virtual_address) {
        return Err(HhdmError::NonCanonicalAddress);
    }

    Ok(virtual_address)
}

fn is_canonical_x86_64(address: u64) -> bool {
    is_canonical_with_width(address, 48) || is_canonical_with_width(address, 57)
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
