use core::arch::asm;
use core::hint::spin_loop;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};

use crate::hhdm::{self, HhdmError};
use crate::memory::{self, MemoryMapError};

const PAGE_SIZE: u64 = 4096;
const MEMORY_MAP_USABLE: u64 = 0;
const FRAME_STATE_FREE: u64 = 0b00;
const FRAME_STATE_ALLOCATED: u64 = 0b01;
const FRAME_STATE_RESERVED: u64 = 0b10;
const FRAME_STATE_PINNED: u64 = 0b11;
const FRAMES_PER_WORD: u64 = 32;
const FRAME_STATE_MASK: u64 = 0b11;

static PMM_LOCK: AtomicBool = AtomicBool::new(false);
static FRAME_STATES: AtomicPtr<u64> = AtomicPtr::new(ptr::null_mut());
static FRAME_COUNT: AtomicU64 = AtomicU64::new(0);
static FREE_FRAME_COUNT: AtomicU64 = AtomicU64::new(0);
static BITMAP_PHYSICAL_BASE: AtomicU64 = AtomicU64::new(0);
static BITMAP_PAGE_COUNT: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PmmStats {
    pub tracked_frames: u64,
    pub free_frames: u64,
    pub bitmap_physical_base: u64,
    pub bitmap_pages: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PmmError {
    NotInitialized,
    AlreadyInitialized,
    NoUsableMemory,
    NoBitmapRegion,
    AddressOverflow,
    BitmapTooLarge,
    InvalidPhysicalAlignment,
    PhysicalAddressOutOfRange,
    FrameNotAllocated,
    FrameAlreadyPinned,
    FrameNotPinned,
    FrameRangeInUse,
    MemoryMap(MemoryMapError),
    Hhdm(HhdmError),
}

impl From<MemoryMapError> for PmmError {
    fn from(error: MemoryMapError) -> Self {
        Self::MemoryMap(error)
    }
}

impl From<HhdmError> for PmmError {
    fn from(error: HhdmError) -> Self {
        Self::Hhdm(error)
    }
}

struct LockGuard<'a> {
    lock: &'a AtomicBool,
    restore_interrupts: bool,
}

impl Drop for LockGuard<'_> {
    fn drop(&mut self) {
        self.lock.store(false, Ordering::Release);

        if self.restore_interrupts {
            // SAFETY: Interrupts were enabled before this guard disabled them.
            unsafe {
                asm!("sti", options(nomem, nostack));
            }
        }
    }
}

fn acquire_lock() -> LockGuard<'static> {
    // SAFETY: The kernel runs at ring 0; save the current IF flag and disable local interrupts.
    let flags = unsafe {
        let value: u64;
        asm!(
            "pushfq",
            "pop {}",
            "cli",
            out(reg) value,
        );
        value
    };

    while PMM_LOCK
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        spin_loop();
    }

    LockGuard {
        lock: &PMM_LOCK,
        restore_interrupts: flags & (1 << 9) != 0,
    }
}

/// Initializes a 4 KiB physical-frame allocator from Limine's usable memory map.
///
/// All non-usable memory starts reserved. Bootloader-reclaimable memory is
/// intentionally kept reserved until the kernel explicitly supports reclaiming it.
pub fn initialize() -> Result<PmmStats, PmmError> {
    let _guard = acquire_lock();

    if !FRAME_STATES.load(Ordering::Acquire).is_null() {
        return Err(PmmError::AlreadyInitialized);
    }

    let entry_count = memory::entry_count()?;
    let mut highest_physical_address = 0_u64;
    let mut usable_region_count = 0_u64;

    for index in 0..entry_count {
        let region = memory::entry(index)?;
        let region_end = region
            .base
            .checked_add(region.length)
            .ok_or(PmmError::AddressOverflow)?;

        if region.length == 0 {
            return Err(PmmError::NoUsableMemory);
        }

        highest_physical_address = highest_physical_address.max(region_end);

        if region.entry_type == MEMORY_MAP_USABLE {
            usable_region_count += 1;
        }
    }

    if usable_region_count == 0 || highest_physical_address == 0 {
        return Err(PmmError::NoUsableMemory);
    }

    let frame_count = highest_physical_address / PAGE_SIZE
        + if highest_physical_address % PAGE_SIZE != 0 {
            1
        } else {
            0
        };

    let bitmap_bytes = frame_count.checked_add(3).ok_or(PmmError::BitmapTooLarge)? / 4;
    let bitmap_words = bitmap_bytes
        .checked_add(7)
        .ok_or(PmmError::BitmapTooLarge)?
        / 8;
    let bitmap_storage_bytes = bitmap_words
        .checked_mul(8)
        .ok_or(PmmError::BitmapTooLarge)?;
    let bitmap_pages = bitmap_storage_bytes
        .checked_add(PAGE_SIZE - 1)
        .ok_or(PmmError::BitmapTooLarge)?
        / PAGE_SIZE;
    let bitmap_allocation_bytes = bitmap_pages
        .checked_mul(PAGE_SIZE)
        .ok_or(PmmError::BitmapTooLarge)?;
    let bitmap_word_count =
        usize::try_from(bitmap_allocation_bytes / 8).map_err(|_| PmmError::BitmapTooLarge)?;

    let (bitmap_physical_base, bitmap_virtual_base) =
        find_bitmap_region(entry_count, bitmap_allocation_bytes)?;

    if bitmap_virtual_base % core::mem::align_of::<u64>() as u64 != 0 {
        return Err(PmmError::AddressOverflow);
    }

    let bitmap_ptr = bitmap_virtual_base as *mut u64;

    for word_index in 0..bitmap_word_count {
        // SAFETY: The selected bitmap region is usable RAM mapped by the validated HHDM range.
        unsafe {
            ptr::write(bitmap_ptr.add(word_index), 0xAAAA_AAAA_AAAA_AAAA);
        }
    }

    let mut free_frames = 0_u64;

    for index in 0..entry_count {
        let region = memory::entry(index)?;

        if region.entry_type != MEMORY_MAP_USABLE {
            continue;
        }

        let region_end = region
            .base
            .checked_add(region.length)
            .ok_or(PmmError::AddressOverflow)?;
        let first_frame = region
            .base
            .checked_add(PAGE_SIZE - 1)
            .ok_or(PmmError::AddressOverflow)?
            / PAGE_SIZE;
        let end_frame = region_end / PAGE_SIZE;

        for frame in first_frame.max(1)..end_frame {
            // SAFETY: The bitmap covers every frame below frame_count.
            unsafe {
                set_frame_state(bitmap_ptr, frame, FRAME_STATE_FREE);
            }
            free_frames = free_frames
                .checked_add(1)
                .ok_or(PmmError::AddressOverflow)?;
        }
    }

    let bitmap_first_frame = bitmap_physical_base / PAGE_SIZE;
    let bitmap_end_frame = bitmap_first_frame
        .checked_add(bitmap_pages)
        .ok_or(PmmError::AddressOverflow)?;

    for frame in bitmap_first_frame..bitmap_end_frame {
        // SAFETY: The bitmap storage is inside a usable region and within frame_count.
        unsafe {
            set_frame_state(bitmap_ptr, frame, FRAME_STATE_RESERVED);
        }
        free_frames = free_frames
            .checked_sub(1)
            .ok_or(PmmError::AddressOverflow)?;
    }

    FRAME_COUNT.store(frame_count, Ordering::Relaxed);
    FREE_FRAME_COUNT.store(free_frames, Ordering::Relaxed);
    BITMAP_PHYSICAL_BASE.store(bitmap_physical_base, Ordering::Relaxed);
    BITMAP_PAGE_COUNT.store(bitmap_pages, Ordering::Relaxed);
    FRAME_STATES.store(bitmap_ptr, Ordering::Release);

    Ok(PmmStats {
        tracked_frames: frame_count,
        free_frames,
        bitmap_physical_base,
        bitmap_pages,
    })
}

/// Allocates one 4 KiB physical frame using first-fit selection.
pub fn allocate_frame() -> Result<Option<u64>, PmmError> {
    allocate_frame_below(u64::MAX)
}

/// Allocates and clears one 4 KiB frame below an exclusive physical limit.
///
/// The returned frame is zeroed through the validated HHDM mapping. If the
/// frame cannot be accessed through HHDM, it is returned to the allocator.
pub fn allocate_zeroed_frame_below(
    max_physical_address_exclusive: u64,
) -> Result<Option<u64>, PmmError> {
    let Some(physical_address) = allocate_frame_below(max_physical_address_exclusive)? else {
        return Ok(None);
    };

    let virtual_address = match hhdm::physical_range_to_virtual(physical_address, PAGE_SIZE) {
        Ok(address) => address,
        Err(error) => {
            free_frame(physical_address)?;
            return Err(PmmError::Hhdm(error));
        }
    };

    // SAFETY: PMM exclusively owns this usable frame and HHDM validated the
    // complete page range before it is cleared.
    unsafe {
        ptr::write_bytes(virtual_address as *mut u8, 0, PAGE_SIZE as usize);
    }

    Ok(Some(physical_address))
}

/// Allocates one 4 KiB physical frame whose end is below the exclusive limit.
///
/// This is intended for hardware structures with physical-address constraints,
/// such as a future AP startup trampoline. Only frames already marked free by
/// the memory-map-backed allocator can be returned. The limit is rounded down
/// to a whole-frame boundary; reserved legacy memory is never claimed.
pub fn allocate_frame_below(max_physical_address_exclusive: u64) -> Result<Option<u64>, PmmError> {
    let _guard = acquire_lock();
    let bitmap = FRAME_STATES.load(Ordering::Acquire);

    if bitmap.is_null() {
        return Err(PmmError::NotInitialized);
    }

    let frame_count = FRAME_COUNT.load(Ordering::Relaxed);
    let frame_limit = (max_physical_address_exclusive / PAGE_SIZE).min(frame_count);
    if frame_limit <= 1 {
        return Ok(None);
    }

    let word_count = frame_limit
        .checked_add(FRAMES_PER_WORD - 1)
        .ok_or(PmmError::AddressOverflow)?
        / FRAMES_PER_WORD;
    let word_count = usize::try_from(word_count).map_err(|_| PmmError::BitmapTooLarge)?;

    for word_index in 0..word_count {
        // SAFETY: Every bitmap word is inside the allocated bitmap storage.
        let word = unsafe { ptr::read(bitmap.add(word_index)) };
        let free_slots = !(word | (word >> 1)) & 0x5555_5555_5555_5555;

        if free_slots == 0 {
            continue;
        }

        let slot = u64::from(free_slots.trailing_zeros() / 2);
        let frame = (word_index as u64)
            .checked_mul(FRAMES_PER_WORD)
            .and_then(|base| base.checked_add(slot))
            .ok_or(PmmError::AddressOverflow)?;

        if frame >= frame_limit {
            break;
        }

        // SAFETY: The PMM lock serializes all bitmap mutations.
        unsafe {
            set_frame_state(bitmap, frame, FRAME_STATE_ALLOCATED);
        }
        FREE_FRAME_COUNT.fetch_sub(1, Ordering::Relaxed);

        return frame
            .checked_mul(PAGE_SIZE)
            .map(Some)
            .ok_or(PmmError::AddressOverflow);
    }

    Ok(None)
}

/// Releases a frame previously returned by allocate_frame.
pub fn free_frame(physical_address: u64) -> Result<(), PmmError> {
    if physical_address % PAGE_SIZE != 0 {
        return Err(PmmError::InvalidPhysicalAlignment);
    }

    let _guard = acquire_lock();
    let bitmap = FRAME_STATES.load(Ordering::Acquire);

    if bitmap.is_null() {
        return Err(PmmError::NotInitialized);
    }

    let frame = physical_address / PAGE_SIZE;
    let frame_count = FRAME_COUNT.load(Ordering::Relaxed);

    if frame >= frame_count {
        return Err(PmmError::PhysicalAddressOutOfRange);
    }

    // SAFETY: The frame index is within the initialized bitmap bounds.
    let state = unsafe { get_frame_state(bitmap, frame) };

    if state != FRAME_STATE_ALLOCATED {
        return Err(PmmError::FrameNotAllocated);
    }

    // SAFETY: The PMM lock serializes all bitmap mutations.
    unsafe {
        set_frame_state(bitmap, frame, FRAME_STATE_FREE);
    }
    FREE_FRAME_COUNT.fetch_add(1, Ordering::Relaxed);

    Ok(())
}

/// Pins an allocated frame so it cannot be returned to the allocator while a
/// device mapping may reference it. Pinning does not itself enable DMA.
pub fn pin_frame(physical_address: u64) -> Result<(), PmmError> {
    if physical_address % PAGE_SIZE != 0 {
        return Err(PmmError::InvalidPhysicalAlignment);
    }

    let _guard = acquire_lock();
    let bitmap = FRAME_STATES.load(Ordering::Acquire);
    if bitmap.is_null() {
        return Err(PmmError::NotInitialized);
    }

    let frame = physical_address / PAGE_SIZE;
    if frame >= FRAME_COUNT.load(Ordering::Relaxed) {
        return Err(PmmError::PhysicalAddressOutOfRange);
    }

    // SAFETY: The frame index is within the initialized bitmap bounds.
    let state = unsafe { get_frame_state(bitmap, frame) };
    let next = pin_frame_state(state)?;
    // SAFETY: The PMM lock serializes bitmap mutations.
    unsafe { set_frame_state(bitmap, frame, next) };
    Ok(())
}

/// Removes a DMA pin after the caller has proved that no device can access the frame.
/// This function does not perform IOMMU invalidation or device quiescence.
pub fn unpin_frame(physical_address: u64) -> Result<(), PmmError> {
    if physical_address % PAGE_SIZE != 0 {
        return Err(PmmError::InvalidPhysicalAlignment);
    }

    let _guard = acquire_lock();
    let bitmap = FRAME_STATES.load(Ordering::Acquire);
    if bitmap.is_null() {
        return Err(PmmError::NotInitialized);
    }

    let frame = physical_address / PAGE_SIZE;
    if frame >= FRAME_COUNT.load(Ordering::Relaxed) {
        return Err(PmmError::PhysicalAddressOutOfRange);
    }

    // SAFETY: The frame index is within the initialized bitmap bounds.
    let state = unsafe { get_frame_state(bitmap, frame) };
    let next = unpin_frame_state(state)?;
    // SAFETY: The PMM lock serializes bitmap mutations.
    unsafe { set_frame_state(bitmap, frame, next) };
    Ok(())
}

/// Reports whether a physical frame is currently pinned.
pub fn is_frame_pinned(physical_address: u64) -> Result<bool, PmmError> {
    if physical_address % PAGE_SIZE != 0 {
        return Err(PmmError::InvalidPhysicalAlignment);
    }

    let _guard = acquire_lock();
    let bitmap = FRAME_STATES.load(Ordering::Acquire);
    if bitmap.is_null() {
        return Err(PmmError::NotInitialized);
    }

    let frame = physical_address / PAGE_SIZE;
    if frame >= FRAME_COUNT.load(Ordering::Relaxed) {
        return Err(PmmError::PhysicalAddressOutOfRange);
    }

    // SAFETY: The frame index is within the initialized bitmap bounds.
    Ok(unsafe { get_frame_state(bitmap, frame) } == FRAME_STATE_PINNED)
}

fn pin_frame_state(state: u64) -> Result<u64, PmmError> {
    match state {
        FRAME_STATE_ALLOCATED => Ok(FRAME_STATE_PINNED),
        FRAME_STATE_PINNED => Err(PmmError::FrameAlreadyPinned),
        _ => Err(PmmError::FrameNotAllocated),
    }
}

fn unpin_frame_state(state: u64) -> Result<u64, PmmError> {
    match state {
        FRAME_STATE_PINNED => Ok(FRAME_STATE_ALLOCATED),
        _ => Err(PmmError::FrameNotPinned),
    }
}

/// Exercises the allocator's pin-state transitions without touching live frames.
pub fn pin_state_self_check() -> bool {
    pin_frame_state(FRAME_STATE_ALLOCATED) == Ok(FRAME_STATE_PINNED)
        && pin_frame_state(FRAME_STATE_PINNED) == Err(PmmError::FrameAlreadyPinned)
        && pin_frame_state(FRAME_STATE_FREE) == Err(PmmError::FrameNotAllocated)
        && pin_frame_state(FRAME_STATE_RESERVED) == Err(PmmError::FrameNotAllocated)
        && unpin_frame_state(FRAME_STATE_PINNED) == Ok(FRAME_STATE_ALLOCATED)
        && unpin_frame_state(FRAME_STATE_ALLOCATED) == Err(PmmError::FrameNotPinned)
        && unpin_frame_state(FRAME_STATE_FREE) == Err(PmmError::FrameNotPinned)
        && unpin_frame_state(FRAME_STATE_RESERVED) == Err(PmmError::FrameNotPinned)
}

/// Permanently reserves every frame touched by a physical byte range.
///
/// The range is rounded outward to 4 KiB frame boundaries. Allocated frames
/// cannot be reserved until their current owner releases them.
pub fn reserve_range(physical_base: u64, length: u64) -> Result<(), PmmError> {
    if length == 0 {
        return Err(PmmError::AddressOverflow);
    }

    let range_end = physical_base
        .checked_add(length)
        .ok_or(PmmError::AddressOverflow)?;
    let first_frame = physical_base / PAGE_SIZE;
    let end_frame = range_end
        .checked_add(PAGE_SIZE - 1)
        .ok_or(PmmError::AddressOverflow)?
        / PAGE_SIZE;

    let _guard = acquire_lock();
    let bitmap = FRAME_STATES.load(Ordering::Acquire);

    if bitmap.is_null() {
        return Err(PmmError::NotInitialized);
    }

    let frame_count = FRAME_COUNT.load(Ordering::Relaxed);

    if end_frame > frame_count {
        return Err(PmmError::PhysicalAddressOutOfRange);
    }

    for frame in first_frame..end_frame {
        // SAFETY: The range was checked against the initialized bitmap bounds.
        let state = unsafe { get_frame_state(bitmap, frame) };

        if state == FRAME_STATE_ALLOCATED || state == FRAME_STATE_PINNED {
            return Err(PmmError::FrameRangeInUse);
        }
    }

    for frame in first_frame..end_frame {
        // SAFETY: The PMM lock serializes all bitmap mutations.
        let previous_state = unsafe { get_frame_state(bitmap, frame) };

        if previous_state == FRAME_STATE_FREE {
            FREE_FRAME_COUNT.fetch_sub(1, Ordering::Relaxed);
        }

        // SAFETY: The frame index is within the initialized bitmap bounds.
        unsafe {
            set_frame_state(bitmap, frame, FRAME_STATE_RESERVED);
        }
    }

    Ok(())
}

/// Returns a snapshot of the allocator's current counters and bitmap placement.
pub fn stats() -> Result<PmmStats, PmmError> {
    let _guard = acquire_lock();

    if FRAME_STATES.load(Ordering::Acquire).is_null() {
        return Err(PmmError::NotInitialized);
    }

    Ok(PmmStats {
        tracked_frames: FRAME_COUNT.load(Ordering::Relaxed),
        free_frames: FREE_FRAME_COUNT.load(Ordering::Relaxed),
        bitmap_physical_base: BITMAP_PHYSICAL_BASE.load(Ordering::Relaxed),
        bitmap_pages: BITMAP_PAGE_COUNT.load(Ordering::Relaxed),
    })
}

fn find_bitmap_region(entry_count: u64, allocation_bytes: u64) -> Result<(u64, u64), PmmError> {
    for index in 0..entry_count {
        let region = memory::entry(index)?;

        if region.entry_type != MEMORY_MAP_USABLE {
            continue;
        }

        let region_end = region
            .base
            .checked_add(region.length)
            .ok_or(PmmError::AddressOverflow)?;
        let candidate_base = region
            .base
            .max(PAGE_SIZE)
            .checked_add(PAGE_SIZE - 1)
            .ok_or(PmmError::AddressOverflow)?
            / PAGE_SIZE
            * PAGE_SIZE;
        let candidate_end = candidate_base
            .checked_add(allocation_bytes)
            .ok_or(PmmError::AddressOverflow)?;

        if candidate_end <= region_end {
            let virtual_base = hhdm::physical_range_to_virtual(candidate_base, allocation_bytes)?;
            return Ok((candidate_base, virtual_base));
        }
    }

    Err(PmmError::NoBitmapRegion)
}

unsafe fn get_frame_state(bitmap: *mut u64, frame: u64) -> u64 {
    let word_index = (frame / FRAMES_PER_WORD) as usize;
    let shift = ((frame % FRAMES_PER_WORD) * 2) as u32;

    // SAFETY: The caller guarantees the frame index is within the bitmap allocation.
    let word = unsafe { ptr::read(bitmap.add(word_index)) };
    (word >> shift) & FRAME_STATE_MASK
}

unsafe fn set_frame_state(bitmap: *mut u64, frame: u64, state: u64) {
    let word_index = (frame / FRAMES_PER_WORD) as usize;
    let shift = ((frame % FRAMES_PER_WORD) * 2) as u32;
    let mask = FRAME_STATE_MASK << shift;

    // SAFETY: The caller guarantees the frame index is within the bitmap allocation.
    let word_ptr = unsafe { bitmap.add(word_index) };
    // SAFETY: The PMM lock or single-threaded initialization prevents concurrent bitmap access.
    let word = unsafe { ptr::read(word_ptr) };
    // SAFETY: The PMM lock or single-threaded initialization prevents concurrent bitmap access.
    unsafe {
        ptr::write(
            word_ptr,
            (word & !mask) | ((state & FRAME_STATE_MASK) << shift),
        );
    }
}
