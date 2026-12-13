use core::arch::asm;
use core::arch::x86_64::__cpuid;
use core::fmt::Write;
use core::hint::spin_loop;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

const MAX_TLB_SHOOTDOWN_CPUS: usize = 256;
pub const TLB_SHOOTDOWN_VECTOR: u8 = 0x41;
const TLB_SHOOTDOWN_SPIN_LIMIT: usize = 10_000_000;

static TLB_SHOOTDOWN_GENERATION: AtomicU64 = AtomicU64::new(0);
static TLB_SHOOTDOWN_ROOT: AtomicU64 = AtomicU64::new(0);
static TLB_SHOOTDOWN_ADDRESS: AtomicU64 = AtomicU64::new(0);
static TLB_SHOOTDOWN_ACKS: [AtomicU64; MAX_TLB_SHOOTDOWN_CPUS] =
    [const { AtomicU64::new(0) }; MAX_TLB_SHOOTDOWN_CPUS];
static TLB_SHOOTDOWN_RECEIVED: [AtomicU64; MAX_TLB_SHOOTDOWN_CPUS] =
    [const { AtomicU64::new(0) }; MAX_TLB_SHOOTDOWN_CPUS];
static ACTIVE_ADDRESS_SPACE_ROOTS: [AtomicU64; MAX_TLB_SHOOTDOWN_CPUS] =
    [const { AtomicU64::new(0) }; MAX_TLB_SHOOTDOWN_CPUS];

use crate::hhdm;
use crate::pmm;

const PAGE_SIZE: u64 = 4096;
const PAGE_MASK: u64 = PAGE_SIZE - 1;
const ENTRY_COUNT: usize = 512;
const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const WRITE_THROUGH: u64 = 1 << 3;
const CACHE_DISABLE: u64 = 1 << 4;
const HUGE_PAGE: u64 = 1 << 7;
const GLOBAL: u64 = 1 << 8;
const NO_EXECUTE: u64 = 1 << 63;
const ADDRESS_MASK: u64 = 0x000f_ffff_ffff_f000;
const CR4_LA57: u64 = 1 << 12;
const EFER_MSR: u32 = 0xc000_0080;
const EFER_NXE: u64 = 1 << 11;

static VMM_LOCK: AtomicBool = AtomicBool::new(false);
static ROOT_LEVELS: AtomicU8 = AtomicU8::new(0);
static KERNEL_ROOT: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
/// Owns a page-table root with private lower-half mappings and shared kernel mappings.
pub struct AddressSpace {
    root_physical: u64,
}

impl AddressSpace {
    /// Creates a non-owning handle for a scheduler-owned address-space root.
    /// The caller must ensure the root remains alive while the handle is used.
    pub(crate) fn from_root(root_physical: u64) -> Option<Self> {
        if root_physical == 0
            || root_physical & PAGE_MASK != 0
            || root_physical & !ADDRESS_MASK != 0
        {
            None
        } else {
            Some(Self { root_physical })
        }
    }
}

impl AddressSpace {
    /// Returns the physical address loaded into CR3 for this address space.
    pub const fn root_physical(&self) -> u64 {
        self.root_physical
    }

    /// Maps one user page into this address space without switching CR3.
    ///
    /// The physical frame remains owned by the caller. Only lower-half user
    /// addresses are accepted; kernel mappings remain shared and immutable.
    ///
    /// # Safety
    /// The caller must ensure this address space is not active on another CPU,
    /// or perform a complete TLB shootdown before allowing those CPUs to resume.
    /// The mapped physical frame must remain allocated for the mapping lifetime.
    pub unsafe fn map_page(
        &self,
        virtual_address: u64,
        physical_address: u64,
        flags: PageFlags,
    ) -> Result<(), VmmError> {
        if self.root_physical == 0 {
            return Err(VmmError::AddressSpaceDestroyed);
        }
        if !flags.user_accessible {
            return Err(VmmError::NotUserAccessible);
        }
        validate_page_addresses(virtual_address, physical_address)?;
        let _guard = acquire_lock();
        let levels = initialized_levels()?;
        validate_canonical(virtual_address, levels)?;
        if virtual_address >= user_address_limit()? {
            return Err(VmmError::NonUserAddress);
        }
        map_page_in_root(
            self.root_physical,
            virtual_address,
            physical_address,
            flags,
            levels,
        )
    }

    /// Removes one user mapping from this address space without freeing its frame.
    /// Returns the physical frame so the caller can manage its lifetime.
    ///
    /// # Safety
    /// The caller must ensure this address space is not active on another CPU,
    /// or perform a complete TLB shootdown before allowing those CPUs to resume.
    /// The returned frame must not be freed while any CPU can still access it.
    pub unsafe fn unmap_page(&self, virtual_address: u64) -> Result<u64, VmmError> {
        if self.root_physical == 0 {
            return Err(VmmError::AddressSpaceDestroyed);
        }
        if virtual_address & PAGE_MASK != 0 {
            return Err(VmmError::InvalidVirtualAlignment);
        }
        let _guard = acquire_lock();
        let levels = initialized_levels()?;
        validate_canonical(virtual_address, levels)?;
        if virtual_address >= user_address_limit()? {
            return Err(VmmError::NonUserAddress);
        }

        let mut table_physical = self.root_physical;
        for level in (2..=levels).rev() {
            let index = page_table_index(virtual_address, level);
            let table = table_pointer(table_physical)?;
            // SAFETY: The pointer addresses a page table reached from this address-space root.
            let entry = unsafe { ptr::read_volatile(table.add(index)) };
            if entry & PRESENT == 0 {
                return Err(VmmError::NotMapped);
            }
            if entry & HUGE_PAGE != 0 {
                return Err(VmmError::HugePageConflict);
            }
            table_physical = entry & ADDRESS_MASK;
        }

        let leaf_index = page_table_index(virtual_address, 1);
        let leaf_table = table_pointer(table_physical)?;
        // SAFETY: The leaf table was reached through validated present entries.
        let entry = unsafe { ptr::read_volatile(leaf_table.add(leaf_index)) };
        if entry & PRESENT == 0 {
            return Err(VmmError::NotMapped);
        }
        if entry & USER == 0 {
            return Err(VmmError::NotUserAccessible);
        }
        // SAFETY: The VMM lock serializes this leaf-entry update.
        unsafe { ptr::write_volatile(leaf_table.add(leaf_index), 0) };

        // The PTE is cleared before remote invalidation. If any online CPU
        // cannot acknowledge, keep the frame allocated by returning an error.
        shootdown_address_space(self.root_physical, virtual_address)?;
        Ok(entry & ADDRESS_MASK)
    }

    /// Validates effective user permissions in this address space.
    pub fn validate_user_page(
        &self,
        virtual_address: u64,
        writable: bool,
        executable: bool,
    ) -> Result<(), VmmError> {
        if self.root_physical == 0 {
            return Err(VmmError::AddressSpaceDestroyed);
        }
        let _guard = acquire_lock();
        let levels = initialized_levels()?;
        validate_canonical(virtual_address, levels)?;
        if virtual_address >= user_address_limit()? {
            return Err(VmmError::NonUserAddress);
        }

        let mut table_physical = self.root_physical;
        let mut effective_user = true;
        let mut effective_writable = true;
        let mut effective_executable = true;
        for level in (1..=levels).rev() {
            let index = page_table_index(virtual_address, level);
            let table = table_pointer(table_physical)?;
            // SAFETY: The table is reached through this address space's page-table root.
            let entry = unsafe { ptr::read_volatile(table.add(index)) };
            if entry & PRESENT == 0 {
                return Err(VmmError::NotMapped);
            }
            effective_user &= entry & USER != 0;
            effective_writable &= entry & WRITABLE != 0;
            effective_executable &= entry & NO_EXECUTE == 0;
            if level > 1 && entry & HUGE_PAGE != 0 {
                break;
            }
            if level == 1 {
                break;
            }
            table_physical = entry & ADDRESS_MASK;
        }

        if !effective_user {
            return Err(VmmError::NotUserAccessible);
        }
        if writable && !effective_writable {
            return Err(VmmError::PermissionDenied);
        }
        if executable && !effective_executable {
            return Err(VmmError::PermissionDenied);
        }
        Ok(())
    }

    /// Validates every page touched by a non-empty user range in this address space.
    pub fn validate_user_range(
        &self,
        start: u64,
        length: u64,
        writable: bool,
        executable: bool,
    ) -> Result<(), VmmError> {
        if length == 0 {
            return Err(VmmError::AddressOverflow);
        }
        let limit = user_address_limit()?;
        let end = start.checked_add(length).ok_or(VmmError::AddressOverflow)?;
        if start >= limit || end > limit {
            return Err(VmmError::NonUserAddress);
        }

        let last_page = (end - 1) & !PAGE_MASK;
        let mut page = start & !PAGE_MASK;
        loop {
            self.validate_user_page(page, writable, executable)?;
            if page == last_page {
                break;
            }
            page = page
                .checked_add(PAGE_SIZE)
                .ok_or(VmmError::AddressOverflow)?;
        }
        Ok(())
    }

    /// Translates a virtual address using this address space, whether active or not.
    pub fn translate(&self, virtual_address: u64) -> Result<Option<u64>, VmmError> {
        if self.root_physical == 0 {
            return Err(VmmError::AddressSpaceDestroyed);
        }
        let _guard = acquire_lock();
        let levels = initialized_levels()?;
        validate_canonical(virtual_address, levels)?;
        translate_from_root(self.root_physical, virtual_address, levels)
    }

    /// Activates this address space on the current CPU.
    /// The caller must keep its instruction, stack, IDT, TSS, and kernel data mapped.
    pub fn activate(&self) -> Result<(), VmmError> {
        if self.root_physical == 0 {
            return Err(VmmError::AddressSpaceDestroyed);
        }
        let _guard = acquire_lock();
        initialized_levels()?;
        // SAFETY: The root was allocated and populated by create_address_space.
        unsafe {
            asm!("mov cr3, {}", in(reg) self.root_physical, options(nostack, preserves_flags));
        }
        let cpu_id = current_cpu_slot()?;
        ACTIVE_ADDRESS_SPACE_ROOTS[cpu_id].store(self.root_physical, Ordering::Release);
        Ok(())
    }

    /// Releases this root. It must not be active on any CPU.
    /// Shared kernel page-table branches are deliberately not freed.
    ///
    /// # Safety
    /// The caller must ensure this root is inactive on every CPU.
    pub unsafe fn destroy(&mut self) -> Result<(), VmmError> {
        if self.root_physical == 0 {
            return Err(VmmError::AddressSpaceDestroyed);
        }
        let _guard = acquire_lock();
        if current_root_physical()? == self.root_physical {
            return Err(VmmError::AddressSpaceActive);
        }
        let levels = initialized_levels()?;
        validate_user_table_tree(self.root_physical, levels, true)?;
        free_user_table_tree(self.root_physical, levels, true)?;
        pmm::free_frame(self.root_physical).map_err(|_| VmmError::Pmm)?;
        self.root_physical = 0;
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub struct PageFlags {
    pub writable: bool,
    pub user_accessible: bool,
    pub write_through: bool,
    pub cache_disable: bool,
    pub pat: bool,
    pub global: bool,
    pub no_execute: bool,
}

impl PageFlags {
    pub const KERNEL_DATA: Self = Self {
        writable: true,
        user_accessible: false,
        write_through: false,
        cache_disable: false,
        pat: false,
        global: false,
        no_execute: true,
    };

    pub const KERNEL_CODE: Self = Self {
        writable: false,
        user_accessible: false,
        write_through: false,
        cache_disable: false,
        pat: false,
        global: false,
        no_execute: false,
    };

    pub const USER_DATA: Self = Self {
        writable: true,
        user_accessible: true,
        write_through: false,
        cache_disable: false,
        pat: false,
        global: false,
        no_execute: true,
    };

    pub const USER_CODE: Self = Self {
        writable: false,
        user_accessible: true,
        write_through: false,
        cache_disable: false,
        pat: false,
        global: false,
        no_execute: false,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VmmError {
    NotInitialized,
    AlreadyInitialized,
    InvalidVirtualAlignment,
    InvalidPhysicalAlignment,
    NonCanonicalAddress,
    NonUserAddress,
    NotUserAccessible,
    PermissionDenied,
    PhysicalAddressOutOfRange,
    NxUnsupported,
    MissingPageTable,
    AlreadyMapped,
    IdentityMappingConflict,
    NotMapped,
    HugePageConflict,
    OutOfMemory,
    AddressOverflow,
    Hhdm,
    Pmm,
    KernelRootUnavailable,
    AddressSpaceActive,
    AddressSpaceDestroyed,
    TlbShootdownFailed,
}

struct LockGuard {
    restore_interrupts: bool,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        VMM_LOCK.store(false, Ordering::Release);

        if self.restore_interrupts {
            // SAFETY: Interrupts were enabled before this guard disabled them.
            unsafe {
                asm!("sti", options(nomem, nostack));
            }
        }
    }
}

fn acquire_lock() -> LockGuard {
    // SAFETY: Save IF and disable local interrupts before entering the page-table lock.
    let flags = unsafe {
        let value: u64;
        asm!("pushfq", "pop {}", "cli", out(reg) value);
        value
    };

    while VMM_LOCK
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        spin_loop();
    }

    LockGuard {
        restore_interrupts: flags & (1 << 9) != 0,
    }
}

/// Validates paging capabilities and records the active page-table depth.
pub fn initialize() -> Result<u8, VmmError> {
    let _guard = acquire_lock();

    if ROOT_LEVELS.load(Ordering::Acquire) != 0 {
        return Err(VmmError::AlreadyInitialized);
    }

    // SAFETY: CPUID is available in long mode and this leaf reports extended features.
    let features = __cpuid(0x8000_0001);
    if features.edx & (1 << 20) == 0 {
        return Err(VmmError::NxUnsupported);
    }

    // SAFETY: EFER is an architectural MSR available in x86-64 long mode.
    unsafe {
        let low: u32;
        let high: u32;
        asm!(
            "rdmsr",
            in("ecx") EFER_MSR,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack),
        );
        let efer = (u64::from(high) << 32) | u64::from(low);
        let updated = efer | EFER_NXE;
        asm!(
            "wrmsr",
            in("ecx") EFER_MSR,
            in("eax") updated as u32,
            in("edx") (updated >> 32) as u32,
            options(nomem, nostack),
        );
    }

    // SAFETY: Reading CR4 is permitted while executing the kernel at ring 0.
    let cr4 = unsafe {
        let value: u64;
        asm!("mov {}, cr4", out(reg) value, options(nomem, nostack, preserves_flags));
        value
    };

    let levels = if cr4 & CR4_LA57 != 0 { 5 } else { 4 };
    let root = current_root_physical()?;

    if root == 0 || root & PAGE_MASK != 0 || root & !ADDRESS_MASK != 0 {
        return Err(VmmError::PhysicalAddressOutOfRange);
    }

    table_pointer(root)?;
    KERNEL_ROOT.store(root, Ordering::Release);
    ACTIVE_ADDRESS_SPACE_ROOTS[0].store(root, Ordering::Release);
    ROOT_LEVELS.store(levels, Ordering::Release);
    Ok(levels)
}

/// Maps one 4 KiB physical page into the currently active address space.
///
/// Intermediate page tables are allocated from the PMM and zeroed before use.
/// The mapped physical frame remains owned by the caller.
pub fn map_page(
    virtual_address: u64,
    physical_address: u64,
    flags: PageFlags,
) -> Result<(), VmmError> {
    validate_page_addresses(virtual_address, physical_address)?;
    let _guard = acquire_lock();
    let levels = initialized_levels()?;
    validate_canonical(virtual_address, levels)?;
    if flags.user_accessible && virtual_address >= user_address_limit()? {
        return Err(VmmError::NonUserAddress);
    }

    let root = current_root_physical()?;
    let mut table_physical = root;
    let mut created: [(u64, usize, u64); 4] = [(0, 0, 0); 4];
    let mut created_count = 0usize;

    for level in (2..=levels).rev() {
        let index = page_table_index(virtual_address, level);
        let table = match table_pointer(table_physical) {
            Ok(pointer) => pointer,
            Err(error) => {
                rollback_created(&created, created_count);
                return Err(error);
            }
        };
        // SAFETY: The table pointer refers to a mapped, page-aligned 4 KiB page table.
        let entry = unsafe { ptr::read_volatile(table.add(index)) };

        if entry & PRESENT != 0 {
            if entry & HUGE_PAGE != 0 {
                rollback_created(&created, created_count);
                return Err(VmmError::HugePageConflict);
            }

            let mut updated = entry;
            if flags.writable {
                updated |= WRITABLE;
            }
            if flags.user_accessible {
                updated |= USER;
            }
            // SAFETY: The VMM lock serializes page-table updates on this CPU.
            unsafe {
                ptr::write_volatile(table.add(index), updated);
            }
            table_physical = entry & ADDRESS_MASK;
        } else {
            let frame = match pmm::allocate_frame() {
                Ok(Some(frame)) => frame,
                Ok(None) | Err(_) => {
                    rollback_created(&created, created_count);
                    return Err(VmmError::OutOfMemory);
                }
            };

            let child = match table_pointer(frame) {
                Ok(pointer) => pointer,
                Err(_) => {
                    let _ = pmm::free_frame(frame);
                    rollback_created(&created, created_count);
                    return Err(VmmError::Hhdm);
                }
            };

            // SAFETY: The PMM returned an exclusively allocated frame for this new table.
            unsafe {
                for slot in 0..ENTRY_COUNT {
                    ptr::write_volatile(child.add(slot), 0);
                }
            }

            let mut parent_flags = PRESENT;
            if flags.writable {
                parent_flags |= WRITABLE;
            }
            if flags.user_accessible {
                parent_flags |= USER;
            }

            // SAFETY: The VMM lock serializes updates to this parent entry.
            unsafe {
                ptr::write_volatile(table.add(index), frame | parent_flags);
            }

            created[created_count] = (table_physical, index, frame);
            created_count += 1;
            table_physical = frame;
        }
    }

    let leaf_index = page_table_index(virtual_address, 1);
    let leaf_table = match table_pointer(table_physical) {
        Ok(pointer) => pointer,
        Err(error) => {
            rollback_created(&created, created_count);
            return Err(error);
        }
    };
    // SAFETY: The leaf table is a valid page-table page reached through present entries.
    let existing = unsafe { ptr::read_volatile(leaf_table.add(leaf_index)) };

    if existing & PRESENT != 0 {
        rollback_created(&created, created_count);
        return Err(VmmError::AlreadyMapped);
    }

    let mut entry = physical_address | PRESENT;
    if flags.writable {
        entry |= WRITABLE;
    }
    if flags.user_accessible {
        entry |= USER;
    }
    if flags.write_through {
        entry |= WRITE_THROUGH;
    }
    if flags.cache_disable {
        entry |= CACHE_DISABLE;
    }
    if flags.pat {
        entry |= HUGE_PAGE;
    }
    if flags.global {
        entry |= GLOBAL;
    }
    if flags.no_execute {
        entry |= NO_EXECUTE;
    }

    // SAFETY: The VMM lock serializes updates to this leaf entry.
    unsafe {
        ptr::write_volatile(leaf_table.add(leaf_index), entry);
    }
    invalidate_page(virtual_address);
    Ok(())
}

fn translate_from_root(
    root_physical: u64,
    virtual_address: u64,
    levels: u8,
) -> Result<Option<u64>, VmmError> {
    let mut table_physical = root_physical;
    for level in (1..=levels).rev() {
        let index = page_table_index(virtual_address, level);
        let table = table_pointer(table_physical)?;
        // SAFETY: The table pointer refers to a page-table page reached from the supplied root.
        let entry = unsafe { ptr::read_volatile(table.add(index)) };
        if entry & PRESENT == 0 {
            return Ok(None);
        }
        if level > 1 && entry & HUGE_PAGE != 0 {
            let page_shift = 12 + 9 * (u32::from(level) - 1);
            let offset_mask = (1_u64 << page_shift) - 1;
            let base_mask = ADDRESS_MASK & !offset_mask;
            return Ok(Some((entry & base_mask) | (virtual_address & offset_mask)));
        }
        if level == 1 {
            return Ok(Some((entry & ADDRESS_MASK) | (virtual_address & PAGE_MASK)));
        }
        table_physical = entry & ADDRESS_MASK;
    }
    Ok(None)
}

fn validate_user_table_tree(table_physical: u64, level: u8, is_root: bool) -> Result<(), VmmError> {
    if level <= 1 {
        return Ok(());
    }
    let table = table_pointer(table_physical)?;
    let entry_count = if is_root {
        ENTRY_COUNT / 2
    } else {
        ENTRY_COUNT
    };
    // SAFETY: The table is a page-table frame owned by this inactive address space.
    for index in 0..entry_count {
        let entry = unsafe { ptr::read_volatile(table.add(index)) };
        if entry & PRESENT == 0 {
            continue;
        }
        if entry & HUGE_PAGE != 0 {
            return Err(VmmError::HugePageConflict);
        }
        validate_user_table_tree(entry & ADDRESS_MASK, level - 1, false)?;
    }
    Ok(())
}

fn free_user_table_tree(table_physical: u64, level: u8, is_root: bool) -> Result<(), VmmError> {
    if level <= 1 {
        return Ok(());
    }
    let table = table_pointer(table_physical)?;
    let entry_count = if is_root {
        ENTRY_COUNT / 2
    } else {
        ENTRY_COUNT
    };
    for index in 0..entry_count {
        // SAFETY: The table is part of the private lower-half hierarchy.
        let entry = unsafe { ptr::read_volatile(table.add(index)) };
        if entry & PRESENT == 0 {
            continue;
        }
        let child_physical = entry & ADDRESS_MASK;
        free_user_table_tree(child_physical, level - 1, false)?;
        pmm::free_frame(child_physical).map_err(|_| VmmError::Pmm)?;
        // SAFETY: The address space is inactive on every CPU, so its tables are not in use.
        unsafe { ptr::write_volatile(table.add(index), 0) };
    }
    Ok(())
}

fn map_page_in_root(
    root_physical: u64,
    virtual_address: u64,
    physical_address: u64,
    flags: PageFlags,
    levels: u8,
) -> Result<(), VmmError> {
    let mut table_physical = root_physical;
    let mut created: [(u64, usize, u64); 4] = [(0, 0, 0); 4];
    let mut created_count = 0usize;

    for level in (2..=levels).rev() {
        let index = page_table_index(virtual_address, level);
        let table = match table_pointer(table_physical) {
            Ok(pointer) => pointer,
            Err(error) => {
                rollback_created(&created, created_count);
                return Err(error);
            }
        };
        // SAFETY: The pointer addresses a page table reached from the supplied root.
        let entry = unsafe { ptr::read_volatile(table.add(index)) };

        if entry & PRESENT != 0 {
            if entry & HUGE_PAGE != 0 {
                rollback_created(&created, created_count);
                return Err(VmmError::HugePageConflict);
            }
            let mut updated = entry | USER;
            if flags.writable {
                updated |= WRITABLE;
            }
            // SAFETY: The VMM lock serializes page-table mutations.
            unsafe { ptr::write_volatile(table.add(index), updated) };
            table_physical = entry & ADDRESS_MASK;
        } else {
            let frame = match pmm::allocate_frame() {
                Ok(Some(frame)) => frame,
                Ok(None) | Err(_) => {
                    rollback_created(&created, created_count);
                    return Err(VmmError::OutOfMemory);
                }
            };
            let child = match table_pointer(frame) {
                Ok(pointer) => pointer,
                Err(_) => {
                    let _ = pmm::free_frame(frame);
                    rollback_created(&created, created_count);
                    return Err(VmmError::Hhdm);
                }
            };
            // SAFETY: The PMM frame is exclusively owned by this new page table.
            unsafe {
                for slot in 0..ENTRY_COUNT {
                    ptr::write_volatile(child.add(slot), 0);
                }
            }
            let mut parent_flags = PRESENT | USER;
            if flags.writable {
                parent_flags |= WRITABLE;
            }
            // SAFETY: The VMM lock serializes this parent-entry update.
            unsafe { ptr::write_volatile(table.add(index), frame | parent_flags) };
            created[created_count] = (table_physical, index, frame);
            created_count += 1;
            table_physical = frame;
        }
    }

    let leaf_index = page_table_index(virtual_address, 1);
    let leaf_table = match table_pointer(table_physical) {
        Ok(pointer) => pointer,
        Err(error) => {
            rollback_created(&created, created_count);
            return Err(error);
        }
    };
    // SAFETY: The leaf table is reachable through present parent entries.
    let existing = unsafe { ptr::read_volatile(leaf_table.add(leaf_index)) };
    if existing & PRESENT != 0 {
        rollback_created(&created, created_count);
        return Err(VmmError::AlreadyMapped);
    }

    let mut entry = physical_address | PRESENT | USER;
    if flags.writable {
        entry |= WRITABLE;
    }
    if flags.write_through {
        entry |= WRITE_THROUGH;
    }
    if flags.cache_disable {
        entry |= CACHE_DISABLE;
    }
    if flags.pat {
        entry |= HUGE_PAGE;
    }
    if flags.global {
        entry |= GLOBAL;
    }
    if flags.no_execute {
        entry |= NO_EXECUTE;
    }
    // SAFETY: The VMM lock serializes the leaf-entry update.
    unsafe { ptr::write_volatile(leaf_table.add(leaf_index), entry) };

    if current_root_physical()? == root_physical {
        invalidate_page(virtual_address);
    }
    Ok(())
}

/// Removes one 4 KiB mapping without freeing the mapped physical frame or page tables.
pub fn unmap_page(virtual_address: u64) -> Result<u64, VmmError> {
    if virtual_address & PAGE_MASK != 0 {
        return Err(VmmError::InvalidVirtualAlignment);
    }

    let _guard = acquire_lock();
    let levels = initialized_levels()?;
    validate_canonical(virtual_address, levels)?;

    let mut table_physical = current_root_physical()?;

    for level in (2..=levels).rev() {
        let index = page_table_index(virtual_address, level);
        let table = table_pointer(table_physical)?;
        // SAFETY: The table pointer refers to a mapped page-table page.
        let entry = unsafe { ptr::read_volatile(table.add(index)) };

        if entry & PRESENT == 0 {
            return Err(VmmError::NotMapped);
        }
        if entry & HUGE_PAGE != 0 {
            return Err(VmmError::HugePageConflict);
        }

        table_physical = entry & ADDRESS_MASK;
    }

    let leaf_index = page_table_index(virtual_address, 1);
    let leaf_table = table_pointer(table_physical)?;
    // SAFETY: The leaf table was reached through validated present entries.
    let entry = unsafe { ptr::read_volatile(leaf_table.add(leaf_index)) };

    if entry & PRESENT == 0 {
        return Err(VmmError::NotMapped);
    }

    // SAFETY: The VMM lock serializes updates to this leaf entry.
    unsafe {
        ptr::write_volatile(leaf_table.add(leaf_index), 0);
    }
    invalidate_page(virtual_address);
    Ok(entry & ADDRESS_MASK)
}

/// Returns the PAT index selected by the leaf mapping, if the address is mapped.
pub fn cache_index(virtual_address: u64) -> Result<Option<u8>, VmmError> {
    let _guard = acquire_lock();
    let levels = initialized_levels()?;
    validate_canonical(virtual_address, levels)?;

    let mut table_physical = current_root_physical()?;

    for level in (1..=levels).rev() {
        let index = page_table_index(virtual_address, level);
        let table = table_pointer(table_physical)?;
        // SAFETY: The table pointer refers to a mapped page-table page.
        let entry = unsafe { ptr::read_volatile(table.add(index)) };

        if entry & PRESENT == 0 {
            return Ok(None);
        }

        if level > 1 && entry & HUGE_PAGE != 0 {
            let pat = (entry >> 12) & 1;
            let pcd = (entry >> 4) & 1;
            let pwt = (entry >> 3) & 1;
            return Ok(Some(((pat << 2) | (pcd << 1) | pwt) as u8));
        }

        if level == 1 {
            let pat = (entry >> 7) & 1;
            let pcd = (entry >> 4) & 1;
            let pwt = (entry >> 3) & 1;
            return Ok(Some(((pat << 2) | (pcd << 1) | pwt) as u8));
        }

        table_physical = entry & ADDRESS_MASK;
    }

    Ok(None)
}

/// Verifies that a mapped page is accessible from ring 3 with the requested access.
///
/// Effective permissions are the intersection of the USER and WRITABLE bits
/// across every paging level. NX at any level prevents instruction fetches.
pub fn validate_user_page(
    virtual_address: u64,
    writable: bool,
    executable: bool,
) -> Result<(), VmmError> {
    let _guard = acquire_lock();
    let levels = initialized_levels()?;
    validate_canonical(virtual_address, levels)?;

    if virtual_address >= user_address_limit()? {
        return Err(VmmError::NonUserAddress);
    }

    let mut table_physical = current_root_physical()?;
    let mut effective_user = true;
    let mut effective_writable = true;
    let mut effective_executable = true;

    for level in (1..=levels).rev() {
        let index = page_table_index(virtual_address, level);
        let table = table_pointer(table_physical)?;
        // SAFETY: The table pointer refers to a mapped page-table page.
        let entry = unsafe { ptr::read_volatile(table.add(index)) };

        if entry & PRESENT == 0 {
            return Err(VmmError::NotMapped);
        }

        effective_user &= entry & USER != 0;
        effective_writable &= entry & WRITABLE != 0;
        effective_executable &= entry & NO_EXECUTE == 0;

        if level > 1 && entry & HUGE_PAGE != 0 {
            break;
        }

        if level == 1 {
            break;
        }

        table_physical = entry & ADDRESS_MASK;
    }

    if !effective_user {
        return Err(VmmError::NotUserAccessible);
    }
    if writable && !effective_writable {
        return Err(VmmError::PermissionDenied);
    }
    if executable && !effective_executable {
        return Err(VmmError::PermissionDenied);
    }

    Ok(())
}

/// Verifies every page touched by a non-empty user virtual-memory range.
pub fn validate_user_range(
    start: u64,
    length: u64,
    writable: bool,
    executable: bool,
) -> Result<(), VmmError> {
    if length == 0 {
        return Err(VmmError::AddressOverflow);
    }

    let end = start.checked_add(length).ok_or(VmmError::AddressOverflow)?;
    if start >= user_address_limit()? || end > user_address_limit()? {
        return Err(VmmError::NonUserAddress);
    }

    let first_page = start & !PAGE_MASK;
    let last_page = (end - 1) & !PAGE_MASK;
    let mut page = first_page;

    loop {
        validate_user_page(page, writable, executable)?;
        if page == last_page {
            break;
        }
        page = page
            .checked_add(PAGE_SIZE)
            .ok_or(VmmError::AddressOverflow)?;
    }

    Ok(())
}

/// Translates a virtual address using the active page tables.
pub fn translate(virtual_address: u64) -> Result<Option<u64>, VmmError> {
    let _guard = acquire_lock();
    let levels = initialized_levels()?;
    validate_canonical(virtual_address, levels)?;

    let root = current_root_physical()?;
    translate_from_root(root, virtual_address, levels)
}

/// Ensures a physical page is identity-mapped and executable in the active root.
///
/// This is intended for the low-memory AP trampoline. Existing mappings are
/// accepted only when they resolve to the same physical address. Huge-page
/// mappings are rejected rather than changing permissions for a larger range.
pub fn ensure_identity_executable_page(physical_address: u64) -> Result<(), VmmError> {
    if physical_address & PAGE_MASK != 0 {
        return Err(VmmError::InvalidPhysicalAlignment);
    }

    match translate(physical_address)? {
        Some(mapped) if mapped == physical_address => set_page_executable(physical_address),
        Some(_) => Err(VmmError::IdentityMappingConflict),
        None => map_page(physical_address, physical_address, PageFlags::KERNEL_CODE),
    }
}

fn set_page_executable(virtual_address: u64) -> Result<(), VmmError> {
    let _guard = acquire_lock();
    let levels = initialized_levels()?;
    validate_canonical(virtual_address, levels)?;

    let mut table_physical = current_root_physical()?;
    for level in (2..=levels).rev() {
        let index = page_table_index(virtual_address, level);
        let table = table_pointer(table_physical)?;
        // SAFETY: The table pointer refers to a mapped, page-aligned page table.
        let entry = unsafe { ptr::read_volatile(table.add(index)) };

        if entry & PRESENT == 0 {
            return Err(VmmError::NotMapped);
        }
        if entry & HUGE_PAGE != 0 {
            return Err(VmmError::HugePageConflict);
        }

        table_physical = entry & ADDRESS_MASK;
    }

    let leaf_index = page_table_index(virtual_address, 1);
    let leaf_table = table_pointer(table_physical)?;
    // SAFETY: The leaf table was reached through validated present entries.
    let entry = unsafe { ptr::read_volatile(leaf_table.add(leaf_index)) };

    if entry & PRESENT == 0 {
        return Err(VmmError::NotMapped);
    }

    // SAFETY: The VMM lock serializes the leaf permission update.
    unsafe {
        ptr::write_volatile(leaf_table.add(leaf_index), entry & !NO_EXECUTE);
    }
    invalidate_page(virtual_address);
    Ok(())
}

fn validate_page_addresses(virtual_address: u64, physical_address: u64) -> Result<(), VmmError> {
    if virtual_address & PAGE_MASK != 0 {
        return Err(VmmError::InvalidVirtualAlignment);
    }
    if physical_address & PAGE_MASK != 0 {
        return Err(VmmError::InvalidPhysicalAlignment);
    }
    if physical_address & !ADDRESS_MASK != 0 {
        return Err(VmmError::PhysicalAddressOutOfRange);
    }
    Ok(())
}

fn initialized_levels() -> Result<u8, VmmError> {
    let levels = ROOT_LEVELS.load(Ordering::Acquire);
    if levels == 0 {
        Err(VmmError::NotInitialized)
    } else {
        Ok(levels)
    }
}

/// Returns the first address outside the user-accessible canonical half.
pub fn user_address_limit() -> Result<u64, VmmError> {
    let levels = initialized_levels()?;
    let virtual_address_width = if levels == 5 { 57 } else { 48 };
    Ok(1_u64 << (virtual_address_width - 1))
}

/// Returns the paging depth active on the bootstrap processor.
pub fn active_paging_levels() -> Result<u8, VmmError> {
    initialized_levels()
}

/// Creates an address space with private lower-half page tables and shared upper-half kernel mappings.
/// The new lower half starts empty and cannot mutate the boot address space.
pub fn create_address_space() -> Result<AddressSpace, VmmError> {
    let _guard = acquire_lock();
    initialized_levels()?;
    let kernel_root = KERNEL_ROOT.load(Ordering::Acquire);
    if kernel_root == 0 {
        return Err(VmmError::KernelRootUnavailable);
    }

    let root = match pmm::allocate_frame() {
        Ok(Some(frame)) => frame,
        Ok(None) | Err(_) => return Err(VmmError::OutOfMemory),
    };
    let new_table = match table_pointer(root) {
        Ok(pointer) => pointer,
        Err(error) => {
            let _ = pmm::free_frame(root);
            return Err(error);
        }
    };
    let kernel_table = match table_pointer(kernel_root) {
        Ok(pointer) => pointer,
        Err(error) => {
            let _ = pmm::free_frame(root);
            return Err(error);
        }
    };

    // SAFETY: The new frame is exclusively owned and initialized before activation.
    unsafe {
        for index in 0..ENTRY_COUNT {
            ptr::write_volatile(new_table.add(index), 0);
        }
        for index in (ENTRY_COUNT / 2)..ENTRY_COUNT {
            let entry = ptr::read_volatile(kernel_table.add(index));
            ptr::write_volatile(new_table.add(index), entry);
        }
    }

    Ok(AddressSpace {
        root_physical: root,
    })
}

/// Restores the boot kernel page-table root on the current CPU.
/// Activates a previously created address-space root on the current CPU.
///
/// # Safety
/// The root must remain allocated and its shared kernel mappings must remain valid.
pub unsafe fn activate_address_space_root(root_physical: u64) -> Result<(), VmmError> {
    if root_physical == 0 || root_physical & PAGE_MASK != 0 || root_physical & !ADDRESS_MASK != 0 {
        return Err(VmmError::PhysicalAddressOutOfRange);
    }
    let _guard = acquire_lock();
    initialized_levels()?;
    table_pointer(root_physical)?;
    // SAFETY: The caller guarantees the root lifetime and kernel mappings.
    unsafe {
        asm!("mov cr3, {}", in(reg) root_physical, options(nostack, preserves_flags));
    }
    let cpu_id = current_cpu_slot()?;
    ACTIVE_ADDRESS_SPACE_ROOTS[cpu_id].store(root_physical, Ordering::Release);
    Ok(())
}

pub fn activate_kernel_address_space() -> Result<(), VmmError> {
    let _guard = acquire_lock();
    initialized_levels()?;
    let root = KERNEL_ROOT.load(Ordering::Acquire);
    if root == 0 {
        return Err(VmmError::KernelRootUnavailable);
    }
    // SAFETY: The kernel root was validated and captured during VMM initialization.
    unsafe {
        asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags));
    }
    let cpu_id = current_cpu_slot()?;
    ACTIVE_ADDRESS_SPACE_ROOTS[cpu_id].store(root, Ordering::Release);
    Ok(())
}

/// Validates a user page against the page-table root currently loaded in CR3.
///
/// This is intended for privilege-boundary checks such as syscall entry. It
/// checks effective USER, WRITABLE, and NX permissions across the page walk.
pub fn validate_active_user_page(
    virtual_address: u64,
    writable: bool,
    executable: bool,
) -> Result<(), VmmError> {
    let root_physical = current_root_physical()?;
    if root_physical == 0 {
        return Err(VmmError::PhysicalAddressOutOfRange);
    }
    AddressSpace { root_physical }.validate_user_page(virtual_address, writable, executable)
}

/// Returns the active kernel page-table root as a validated physical address.
///
/// The value is suitable for loading into CR3 on an AP only after the
/// trampoline has established the required CPU paging mode and controls.
pub fn active_root_physical() -> Result<u64, VmmError> {
    initialized_levels()?;
    let root = current_root_physical()?;
    if root == 0 || root & PAGE_MASK != 0 || root & !ADDRESS_MASK != 0 {
        return Err(VmmError::PhysicalAddressOutOfRange);
    }
    Ok(root)
}

/// Exercises the cross-CPU IPI and acknowledgement path against the active kernel root.
/// Target CPUs must have interrupts enabled while idle and acknowledge only after
/// checking their loaded CR3 and invalidating the requested virtual address.
pub fn tlb_shootdown_self_check() -> Result<usize, VmmError> {
    let _guard = acquire_lock();
    let root = current_root_physical()?;
    let cpu_count = crate::smp::cpu_count().map_err(|_| VmmError::TlbShootdownFailed)?;
    if cpu_count <= 1 {
        return Ok(0);
    }
    let address = (tlb_shootdown_self_check as *const () as u64) & !PAGE_MASK;
    let acknowledged = shootdown_address_space(root, address)?;
    if acknowledged == 0 {
        return Err(VmmError::TlbShootdownFailed);
    }
    Ok(acknowledged)
}

/// Invalidates one user translation on every online CPU that may still have
/// this address space loaded. The caller holds VMM_LOCK, preventing concurrent
/// CR3 switches until every target acknowledges or the operation fails closed.
fn shootdown_address_space(root_physical: u64, virtual_address: u64) -> Result<usize, VmmError> {
    let current_root = current_root_physical()?;
    let cpu_count = match crate::smp::cpu_count() {
        Ok(value) => value,
        Err(_) => {
            if current_root == root_physical {
                invalidate_page(virtual_address);
            }
            return Ok(0);
        }
    };
    if current_root == root_physical {
        invalidate_page(virtual_address);
    }
    let current_cpu = crate::smp::current_logical_id().map_err(|_| VmmError::TlbShootdownFailed)?;

    let generation = TLB_SHOOTDOWN_GENERATION
        .load(Ordering::Relaxed)
        .checked_add(1)
        .filter(|value| *value != 0)
        .ok_or(VmmError::TlbShootdownFailed)?;
    TLB_SHOOTDOWN_ROOT.store(root_physical, Ordering::Relaxed);
    TLB_SHOOTDOWN_ADDRESS.store(virtual_address, Ordering::Relaxed);
    TLB_SHOOTDOWN_GENERATION.store(generation, Ordering::Release);

    if cpu_count > MAX_TLB_SHOOTDOWN_CPUS {
        return Err(VmmError::TlbShootdownFailed);
    }

    let mut acknowledged_count = 0usize;
    for logical_id in 0..cpu_count {
        if logical_id == current_cpu {
            continue;
        }
        let cpu = crate::smp::cpu_info(logical_id).map_err(|_| VmmError::TlbShootdownFailed)?;
        if cpu.state != crate::smp::CpuState::Online
            || ACTIVE_ADDRESS_SPACE_ROOTS[logical_id].load(Ordering::Acquire) != root_physical
        {
            continue;
        }
        let apic_id = u8::try_from(cpu.apic_id).map_err(|_| VmmError::TlbShootdownFailed)?;
        if let Err(error) = crate::apic::send_fixed_ipi(apic_id, TLB_SHOOTDOWN_VECTOR) {
            let _ = writeln!(
                crate::serial::SerialWriter,
                "[TLB SHOOTDOWN] send failed: cpu={} apic_id={} error={:?}",
                logical_id,
                apic_id,
                error
            );
            return Err(VmmError::TlbShootdownFailed);
        }

        let mut acknowledged = false;
        for _ in 0..TLB_SHOOTDOWN_SPIN_LIMIT {
            if TLB_SHOOTDOWN_ACKS[logical_id].load(Ordering::Acquire) == generation {
                acknowledged = true;
                break;
            }
            spin_loop();
        }
        if !acknowledged {
            let received = TLB_SHOOTDOWN_RECEIVED[logical_id].load(Ordering::Acquire);
            let acknowledged_generation =
                TLB_SHOOTDOWN_ACKS[logical_id].load(Ordering::Acquire);
            let _ = writeln!(
                crate::serial::SerialWriter,
                "[TLB SHOOTDOWN] acknowledgement timeout: cpu={} apic_id={} generation={} received={} ack_generation={}",
                logical_id,
                apic_id,
                generation,
                received,
                acknowledged_generation
            );
            return Err(VmmError::TlbShootdownFailed);
        }
        acknowledged_count += 1;
    }

    Ok(acknowledged_count)
}

fn current_cpu_slot() -> Result<usize, VmmError> {
    match crate::smp::cpu_count() {
        Ok(count) if count <= MAX_TLB_SHOOTDOWN_CPUS => {
            crate::smp::current_logical_id().map_err(|_| VmmError::TlbShootdownFailed)
        }
        Ok(_) => Err(VmmError::TlbShootdownFailed),
        Err(_) => Ok(0),
    }
}

/// Registers the current CPU's already-loaded CR3 before it becomes SMP-online.
pub fn register_current_cpu_address_space() -> Result<(), VmmError> {
    let root = current_root_physical()?;
    let cpu_id = current_cpu_slot()?;
    ACTIVE_ADDRESS_SPACE_ROOTS[cpu_id].store(root, Ordering::Release);
    Ok(())
}

/// Handles the dedicated TLB-shootdown IPI without taking VMM_LOCK.
pub fn handle_tlb_shootdown_interrupt() -> bool {
    let logical_id = match crate::smp::current_logical_id() {
        Ok(value) if value < MAX_TLB_SHOOTDOWN_CPUS => value,
        _ => return false,
    };
    TLB_SHOOTDOWN_RECEIVED[logical_id].fetch_add(1, Ordering::AcqRel);

    let generation = TLB_SHOOTDOWN_GENERATION.load(Ordering::Acquire);
    let root = TLB_SHOOTDOWN_ROOT.load(Ordering::Relaxed);
    let address = TLB_SHOOTDOWN_ADDRESS.load(Ordering::Relaxed);
    if generation == 0 || root == 0 || address & PAGE_MASK != 0 {
        return false;
    }
    let current_root = match current_root_physical() {
        Ok(value) => value,
        Err(_) => return false,
    };
    if current_root == root {
        invalidate_page(address);
    }
    TLB_SHOOTDOWN_ACKS[logical_id].store(generation, Ordering::Release);
    true
}

fn current_root_physical() -> Result<u64, VmmError> {
    // SAFETY: Reading CR3 is permitted while executing the kernel at ring 0.
    let cr3 = unsafe {
        let value: u64;
        asm!("mov {}, cr3", out(reg) value, options(nomem, nostack, preserves_flags));
        value
    };
    Ok(cr3 & ADDRESS_MASK)
}

fn table_pointer(physical_address: u64) -> Result<*mut u64, VmmError> {
    let virtual_address =
        hhdm::physical_to_virtual(physical_address).map_err(|_| VmmError::Hhdm)?;
    if virtual_address & (core::mem::align_of::<u64>() as u64 - 1) != 0 {
        return Err(VmmError::Hhdm);
    }
    Ok(virtual_address as *mut u64)
}

fn page_table_index(virtual_address: u64, level: u8) -> usize {
    let shift = 12 + 9 * (u32::from(level) - 1);
    ((virtual_address >> shift) & 0x1ff) as usize
}

fn validate_canonical(address: u64, levels: u8) -> Result<(), VmmError> {
    let width = if levels == 5 { 57 } else { 48 };
    let sign_bit = 1_u64 << (width - 1);
    let upper_mask = !((1_u64 << width) - 1);
    let canonical = if address & sign_bit == 0 {
        address & upper_mask == 0
    } else {
        address & upper_mask == upper_mask
    };

    if canonical {
        Ok(())
    } else {
        Err(VmmError::NonCanonicalAddress)
    }
}

fn rollback_created(created: &[(u64, usize, u64); 4], count: usize) {
    for index in (0..count).rev() {
        let (parent_physical, entry_index, child_physical) = created[index];
        if let Ok(parent) = table_pointer(parent_physical) {
            // SAFETY: This entry was created by the current mapping operation under the VMM lock.
            unsafe {
                ptr::write_volatile(parent.add(entry_index), 0);
            }
        }
        let _ = pmm::free_frame(child_physical);
    }
}

fn invalidate_page(virtual_address: u64) {
    // SAFETY: INVLPG invalidates one translation in the current address space.
    unsafe {
        asm!("invlpg [{}]", in(reg) virtual_address, options(nostack, preserves_flags));
    }
}
