use core::arch::asm;
use core::arch::x86_64::__cpuid;
use core::hint::spin_loop;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::acpi::AcpiSummary;
use crate::hhdm;
use crate::memory::{self, MemoryMapError};
use crate::pat::PatInfo;
use crate::vmm::{self, PageFlags, VmmError};

const IA32_APIC_BASE_MSR: u32 = 0x1b;
const APIC_BASE_ADDRESS_MASK: u64 = 0x0000_000f_ffff_f000;
const APIC_BASE_BSP: u64 = 1 << 8;
const APIC_BASE_X2APIC_ENABLE: u64 = 1 << 10;
const APIC_BASE_GLOBAL_ENABLE: u64 = 1 << 11;
const APIC_MMIO_VIRTUAL_BASE: u64 = 0xffff_fe00_0000_0000;
const APIC_SPURIOUS_VECTOR: u32 = 0xff;
const APIC_REGISTER_TPR: u64 = 0x80;
const APIC_REGISTER_ID: u64 = 0x20;
const APIC_REGISTER_SVR: u64 = 0xf0;
const APIC_REGISTER_EOI: u64 = 0xb0;
const APIC_REGISTER_ICR_LOW: u64 = 0x300;
const APIC_REGISTER_ICR_HIGH: u64 = 0x310;
const APIC_ICR_DELIVERY_PENDING: u32 = 1 << 12;
const MAX_IPI_POLL_ITERATIONS: usize = 1_000_000;

static IPI_LOCK: AtomicBool = AtomicBool::new(false);
static APIC_PHYSICAL_BASE: AtomicU64 = AtomicU64::new(0);
const APIC_REGISTER_LVT_TIMER: u64 = 0x320;
const APIC_REGISTER_TIMER_INITIAL_COUNT: u64 = 0x380;
const APIC_REGISTER_TIMER_DIVIDE: u64 = 0x3e0;
const APIC_REGISTER_TIMER_CURRENT_COUNT: u64 = 0x390;
const APIC_TIMER_MASKED: u32 = 1 << 16;
const APIC_LVT_MASKED: u32 = 1 << 16;
const APIC_TPR_BLOCK_ALL: u32 = 0xf0;
const PAGE_SIZE: u64 = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalApicInfo {
    pub physical_base: u64,
    pub global_enabled: bool,
    pub x2apic_enabled: bool,
    pub x2apic_supported: bool,
    pub is_bsp: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalApicRegisters {
    pub apic_id: u8,
    pub version: u8,
    pub max_lvt_entry: u8,
    pub eoi_broadcast_suppression: bool,
}

/// Architectural divide encodings for the Local APIC timer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum TimerDivider {
    By2 = 0b0000,
    By4 = 0b0001,
    By8 = 0b0010,
    By16 = 0b0011,
    By32 = 0b1000,
    By64 = 0b1001,
    By128 = 0b1010,
    By1 = 0b1011,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApicError {
    CpuApicUnsupported,
    CpuMsrUnsupported,
    InvalidMadtAddress,
    InvalidApicBase,
    FirmwareAddressMismatch,
    ApicDisabled,
    X2ApicMode,
    InvalidRegisterValue,
    UnsupportedLvtCount,
    RegisterWriteFailed,
    CpuInterruptsEnabled,
    InvalidTimerVector,
    InvalidTimerDivider,
    InvalidTimerCount,
    InvalidIpiDestination,
    InvalidIpiVector,
    CpuInterruptsEnabledForIpi,
    IpiDeliveryTimeout,
    NoUncachedPatEntry,
    InvalidPatMemoryType,
    CacheAliasConflict,
    MemoryMap(MemoryMapError),
    Hhdm,
    Vmm(VmmError),
}

/// Detects local APIC support and reads its architectural base register.
///
/// This probe does not write an MSR, map MMIO, change APIC mode, or enable
/// interrupts. Hardware programming is deferred until MMIO cache attributes
/// and interrupt-vector handlers are ready.
pub fn probe(acpi: &AcpiSummary) -> Result<LocalApicInfo, ApicError> {
    if acpi.local_apic_address == 0 || acpi.local_apic_address & 0xfff != 0 {
        return Err(ApicError::InvalidMadtAddress);
    }

    let features = __cpuid(1);
    if features.edx & (1 << 9) == 0 {
        return Err(ApicError::CpuApicUnsupported);
    }
    if features.edx & (1 << 5) == 0 {
        return Err(ApicError::CpuMsrUnsupported);
    }

    // SAFETY: IA32_APIC_BASE is an architectural MSR; CPUID confirmed MSR support.
    let apic_base_msr = unsafe { read_msr(IA32_APIC_BASE_MSR) };
    let physical_base = apic_base_msr & APIC_BASE_ADDRESS_MASK;

    if physical_base == 0 || physical_base & 0xfff != 0 {
        return Err(ApicError::InvalidApicBase);
    }
    if physical_base != acpi.local_apic_address {
        return Err(ApicError::FirmwareAddressMismatch);
    }

    Ok(LocalApicInfo {
        physical_base,
        global_enabled: apic_base_msr & APIC_BASE_GLOBAL_ENABLE != 0,
        x2apic_enabled: apic_base_msr & APIC_BASE_X2APIC_ENABLE != 0,
        x2apic_supported: features.ecx & (1 << 21) != 0,
        is_bsp: apic_base_msr & APIC_BASE_BSP != 0,
    })
}

unsafe fn read_msr(msr: u32) -> u64 {
    let low: u32;
    let high: u32;

    // SAFETY: The caller verifies MSR support and supplies the IA32_APIC_BASE index.
    unsafe {
        asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags)
        );
    }

    (u64::from(high) << 32) | u64::from(low)
}

/// Maps the local APIC register page with a PAT-selected uncached memory type.
///
/// The routine rejects a conflicting HHDM alias and does not access APIC registers.
pub fn map_mmio(info: &LocalApicInfo, pat: &PatInfo) -> Result<u64, ApicError> {
    if !info.global_enabled {
        return Err(ApicError::ApicDisabled);
    }
    if info.x2apic_enabled {
        return Err(ApicError::X2ApicMode);
    }

    let pat_index = pat.uncached_index.ok_or(ApicError::NoUncachedPatEntry)?;
    let memory_type = *pat
        .entries
        .get(pat_index as usize)
        .ok_or(ApicError::InvalidPatMemoryType)?;

    if memory_type != 0 && memory_type != 7 {
        return Err(ApicError::InvalidPatMemoryType);
    }

    match memory::validate_hhdm_range(info.physical_base, PAGE_SIZE) {
        Ok(()) => {
            let alias =
                hhdm::physical_to_virtual(info.physical_base).map_err(|_| ApicError::Hhdm)?;
            if let Some(alias_index) = vmm::cache_index(alias).map_err(ApicError::Vmm)? {
                let alias_type = *pat
                    .entries
                    .get(alias_index as usize)
                    .ok_or(ApicError::InvalidPatMemoryType)?;
                if alias_type != memory_type {
                    return Err(ApicError::CacheAliasConflict);
                }
            }
        }
        // A firmware MMIO aperture may be intentionally absent from the
        // Limine memory map. In that case Limine did not provide an HHDM
        // alias for this page, so there is no cache alias to compare.
        Err(MemoryMapError::RangeNotMapped | MemoryMapError::RangeNotDescribed) => {}
        Err(error) => return Err(ApicError::MemoryMap(error)),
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

    vmm::map_page(APIC_MMIO_VIRTUAL_BASE, info.physical_base, flags).map_err(ApicError::Vmm)?;
    APIC_PHYSICAL_BASE.store(info.physical_base, Ordering::Release);

    Ok(APIC_MMIO_VIRTUAL_BASE)
}

/// Initializes the xAPIC while keeping all local interrupt sources masked.
///
/// The APIC MMIO page must have been mapped by map_mmio(), and the register
/// information must come from read_registers(). CPU interrupts must remain
/// disabled. The task-priority threshold is set to the highest class before
/// the software-enable bit is set in SVR.
pub fn initialize(info: &LocalApicInfo, registers: &LocalApicRegisters) -> Result<(), ApicError> {
    if !info.global_enabled {
        return Err(ApicError::ApicDisabled);
    }
    if info.x2apic_enabled {
        return Err(ApicError::X2ApicMode);
    }
    if registers.max_lvt_entry > 6 {
        return Err(ApicError::UnsupportedLvtCount);
    }

    // Refuse controller programming if the CPU can accept maskable interrupts.
    let rflags: u64;
    // SAFETY: PUSHFQ reads the current RFLAGS without changing interrupt state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    if rflags & (1 << 9) != 0 {
        return Err(ApicError::CpuInterruptsEnabled);
    }

    // Block maskable APIC delivery while controller state is being configured.
    write_register(APIC_REGISTER_TPR, APIC_TPR_BLOCK_ALL);
    if read_register(APIC_REGISTER_TPR) & 0xff != APIC_TPR_BLOCK_ALL {
        return Err(ApicError::RegisterWriteFailed);
    }

    // LVT index order is architectural, not the order of MMIO register offsets.
    const LVT_REGISTERS: [(u8, u64, bool); 7] = [
        (0, 0x320, false), // Timer
        (1, 0x330, false), // Thermal
        (2, 0x340, false), // Performance monitoring
        (3, 0x350, true),  // LINT0
        (4, 0x360, true),  // LINT1
        (5, 0x370, false), // Error
        (6, 0x2f0, false), // CMCI
    ];

    for (index, offset, lint) in LVT_REGISTERS {
        if index > registers.max_lvt_entry {
            continue;
        }

        let mut value = read_register(offset);
        if lint {
            // Force fixed delivery mode before masking so NMI/SMI/ExtINT
            // delivery modes cannot remain configured on the LINT pins.
            value &= !(0b111 << 8);
        }
        write_register(offset, value | APIC_LVT_MASKED);

        if read_register(offset) & APIC_LVT_MASKED == 0 {
            return Err(ApicError::RegisterWriteFailed);
        }
    }

    // Publish a valid spurious vector and enable the APIC only after LVT masking.
    let svr = read_register(APIC_REGISTER_SVR);
    let configured_svr = (svr & !0xff) | APIC_SPURIOUS_VECTOR | (1 << 8);
    write_register(APIC_REGISTER_SVR, configured_svr);

    let verified_svr = read_register(APIC_REGISTER_SVR);
    if verified_svr & 0x1ff != (1 << 8) | APIC_SPURIOUS_VECTOR {
        return Err(ApicError::RegisterWriteFailed);
    }

    Ok(())
}

#[inline]
fn read_register(offset: u64) -> u32 {
    let address = (APIC_MMIO_VIRTUAL_BASE + offset) as *const u32;

    // SAFETY: The caller ensures the APIC page was mapped as uncached MMIO.
    unsafe { ptr::read_volatile(address) }
}

#[inline]
fn write_register(offset: u64, value: u32) {
    let address = (APIC_MMIO_VIRTUAL_BASE + offset) as *mut u32;

    // SAFETY: The caller ensures the APIC page was mapped as uncached MMIO.
    unsafe {
        ptr::write_volatile(address, value);
    }
}

/// Returns the current xAPIC ID for the executing CPU.
pub fn current_apic_id() -> Result<u32, ApicError> {
    if APIC_PHYSICAL_BASE.load(Ordering::Acquire) == 0 {
        return Err(ApicError::InvalidApicBase);
    }

    Ok(read_register(APIC_REGISTER_ID) >> 24)
}

/// Sets the Local APIC task-priority threshold while CPU interrupts are disabled.
pub fn set_task_priority(priority: u8) -> Result<(), ApicError> {
    let rflags: u64;
    // SAFETY: PUSHFQ reads the current RFLAGS without changing interrupt state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    if rflags & (1 << 9) != 0 {
        return Err(ApicError::CpuInterruptsEnabled);
    }

    write_register(APIC_REGISTER_TPR, u32::from(priority));
    if read_register(APIC_REGISTER_TPR) & 0xff != u32::from(priority) {
        return Err(ApicError::RegisterWriteFailed);
    }
    Ok(())
}

/// Programs the timer divider and initial count without enabling delivery.
/// The vector must already have a valid IDT gate and handler before the caller
/// later unmasks the timer. This routine never enables CPU interrupts.
pub fn prepare_timer_masked(
    vector: u8,
    divider: TimerDivider,
    initial_count: u32,
) -> Result<(), ApicError> {
    if !(0x20..=0xfe).contains(&vector) {
        return Err(ApicError::InvalidTimerVector);
    }
    if initial_count == 0 {
        return Err(ApicError::InvalidTimerCount);
    }

    let rflags: u64;
    // SAFETY: PUSHFQ reads RFLAGS without changing the current interrupt state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    if rflags & (1 << 9) != 0 {
        return Err(ApicError::CpuInterruptsEnabled);
    }

    // Keep the timer masked and in one-shot mode while programming its source.
    write_register(
        APIC_REGISTER_LVT_TIMER,
        u32::from(vector) | APIC_TIMER_MASKED,
    );
    let lvt = read_register(APIC_REGISTER_LVT_TIMER);
    if lvt & 0xff != u32::from(vector)
        || lvt & APIC_TIMER_MASKED == 0
        || lvt & ((1 << 17) | (1 << 18)) != 0
    {
        return Err(ApicError::RegisterWriteFailed);
    }

    write_register(APIC_REGISTER_TIMER_DIVIDE, divider as u32);
    if read_register(APIC_REGISTER_TIMER_DIVIDE) & 0b1011 != divider as u32 {
        return Err(ApicError::InvalidTimerDivider);
    }

    write_register(APIC_REGISTER_TIMER_INITIAL_COUNT, initial_count);
    if read_register(APIC_REGISTER_TIMER_INITIAL_COUNT) != initial_count {
        return Err(ApicError::InvalidTimerCount);
    }

    Ok(())
}

/// Programs and unmasks the local APIC timer in periodic mode.
///
/// The caller must keep CPU maskable interrupts disabled. The LVT is first
/// masked, then divider and initial count are programmed and verified. The
/// final LVT write is the only operation that unmasks timer delivery.
pub fn start_periodic_timer(
    vector: u8,
    divider: TimerDivider,
    initial_count: u32,
) -> Result<(), ApicError> {
    if !(0x20..=0xfe).contains(&vector) {
        return Err(ApicError::InvalidTimerVector);
    }
    if initial_count == 0 {
        return Err(ApicError::InvalidTimerCount);
    }

    let rflags: u64;
    // SAFETY: PUSHFQ reads RFLAGS without changing interrupt state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    if rflags & (1 << 9) != 0 {
        return Err(ApicError::CpuInterruptsEnabled);
    }

    const PERIODIC_MODE: u32 = 1 << 17;
    write_register(
        APIC_REGISTER_LVT_TIMER,
        u32::from(vector) | APIC_TIMER_MASKED | PERIODIC_MODE,
    );
    write_register(APIC_REGISTER_TIMER_DIVIDE, divider as u32);
    if read_register(APIC_REGISTER_TIMER_DIVIDE) & 0b1011 != divider as u32 {
        return Err(ApicError::InvalidTimerDivider);
    }

    write_register(APIC_REGISTER_TIMER_INITIAL_COUNT, initial_count);
    if read_register(APIC_REGISTER_TIMER_INITIAL_COUNT) != initial_count {
        return Err(ApicError::InvalidTimerCount);
    }

    // Unmask only after all timer registers have been programmed successfully.
    write_register(APIC_REGISTER_LVT_TIMER, u32::from(vector) | PERIODIC_MODE);
    let lvt = read_register(APIC_REGISTER_LVT_TIMER);
    if lvt & 0xff != u32::from(vector)
        || lvt & APIC_TIMER_MASKED != 0
        || lvt & PERIODIC_MODE == 0
        || lvt & (1 << 18) != 0
    {
        write_register(
            APIC_REGISTER_LVT_TIMER,
            u32::from(vector) | APIC_TIMER_MASKED,
        );
        write_register(APIC_REGISTER_TIMER_INITIAL_COUNT, 0);
        return Err(ApicError::RegisterWriteFailed);
    }

    Ok(())
}

/// Masks and stops the local APIC timer while CPU maskable interrupts are disabled.
pub fn stop_timer() -> Result<(), ApicError> {
    let rflags: u64;
    // SAFETY: PUSHFQ reads RFLAGS without changing interrupt state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    if rflags & (1 << 9) != 0 {
        return Err(ApicError::CpuInterruptsEnabled);
    }

    let lvt = read_register(APIC_REGISTER_LVT_TIMER);
    write_register(APIC_REGISTER_LVT_TIMER, lvt | APIC_TIMER_MASKED);
    if read_register(APIC_REGISTER_LVT_TIMER) & APIC_TIMER_MASKED == 0 {
        return Err(ApicError::RegisterWriteFailed);
    }
    write_register(APIC_REGISTER_TIMER_INITIAL_COUNT, 0);
    Ok(())
}

/// Reads the down-counter while the local APIC timer is masked and CPU IRQs are disabled.
pub fn timer_current_count_masked() -> Result<u32, ApicError> {
    let rflags: u64;
    // SAFETY: PUSHFQ reads RFLAGS without changing interrupt state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    if rflags & (1 << 9) != 0 {
        return Err(ApicError::CpuInterruptsEnabled);
    }
    if read_register(APIC_REGISTER_LVT_TIMER) & APIC_TIMER_MASKED == 0 {
        return Err(ApicError::RegisterWriteFailed);
    }
    Ok(read_register(APIC_REGISTER_TIMER_CURRENT_COUNT))
}

/// Stops the masked local APIC timer by writing a zero initial count.
pub fn stop_timer_masked() -> Result<(), ApicError> {
    let rflags: u64;
    // SAFETY: PUSHFQ reads RFLAGS without changing interrupt state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    if rflags & (1 << 9) != 0 {
        return Err(ApicError::CpuInterruptsEnabled);
    }
    if read_register(APIC_REGISTER_LVT_TIMER) & APIC_TIMER_MASKED == 0 {
        return Err(ApicError::RegisterWriteFailed);
    }
    write_register(APIC_REGISTER_TIMER_INITIAL_COUNT, 0);
    Ok(())
}

/// Sends a fixed, physical-destination IPI through the local xAPIC.
///
/// The target CPU must already have a valid IDT gate and registered handler
/// for the vector. This routine only confirms that the local APIC accepted
/// the command; it does not wait for target-side execution or acknowledgement.
/// CPU maskable interrupts must be disabled and x2APIC mode must be off.
pub fn send_fixed_ipi(destination_apic_id: u8, vector: u8) -> Result<(), ApicError> {
    if destination_apic_id == u8::MAX {
        return Err(ApicError::InvalidIpiDestination);
    }
    if !(0x41..=0xfe).contains(&vector) {
        return Err(ApicError::InvalidIpiVector);
    }

    let rflags: u64;
    // SAFETY: PUSHFQ reads RFLAGS without changing the current interrupt state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    if rflags & (1 << 9) != 0 {
        return Err(ApicError::CpuInterruptsEnabledForIpi);
    }

    let _guard = IpiLockGuard::acquire()?;

    if !wait_for_ipi_idle() {
        return Err(ApicError::IpiDeliveryTimeout);
    }

    write_register(APIC_REGISTER_ICR_HIGH, u32::from(destination_apic_id) << 24);
    // Delivery mode 000 is fixed; destination mode 0 is physical.
    write_register(APIC_REGISTER_ICR_LOW, u32::from(vector));

    if !wait_for_ipi_idle() {
        return Err(ApicError::IpiDeliveryTimeout);
    }

    Ok(())
}

/// Sends an INIT IPI to one physical xAPIC destination.
///
/// The caller controls the architectural INIT assert/deassert phase and must
/// provide the required delay between phases. This function only submits the
/// command and waits until the local APIC reports the ICR idle.
pub fn send_init_ipi(destination_apic_id: u8, assert_level: bool) -> Result<(), ApicError> {
    if destination_apic_id == u8::MAX {
        return Err(ApicError::InvalidIpiDestination);
    }
    ensure_ipi_interrupts_disabled()?;

    // Delivery mode 101 = INIT, level-triggered. Bit 14 selects assert/deassert.
    let level = if assert_level { 1 << 14 } else { 0 };
    send_ipi_command(destination_apic_id, (0b101 << 8) | (1 << 15) | level)
}

/// Sends a Startup IPI (SIPI) with the supplied 4-KiB page vector.
///
/// The vector must identify the installed low-memory trampoline page. This
/// routine does not add the architectural delay after INIT or between SIPIs.
pub fn send_startup_ipi(destination_apic_id: u8, sipi_vector: u8) -> Result<(), ApicError> {
    if destination_apic_id == u8::MAX {
        return Err(ApicError::InvalidIpiDestination);
    }
    if sipi_vector == 0 {
        return Err(ApicError::InvalidIpiVector);
    }
    ensure_ipi_interrupts_disabled()?;

    // Delivery mode 110 = Startup IPI; the low byte is the SIPI page vector.
    send_ipi_command(destination_apic_id, (0b110 << 8) | u32::from(sipi_vector))
}

fn ensure_ipi_interrupts_disabled() -> Result<(), ApicError> {
    let rflags: u64;
    // SAFETY: PUSHFQ reads RFLAGS without changing the current interrupt state.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
    }
    if rflags & (1 << 9) != 0 {
        return Err(ApicError::CpuInterruptsEnabledForIpi);
    }
    Ok(())
}

fn send_ipi_command(destination_apic_id: u8, command: u32) -> Result<(), ApicError> {
    let _guard = IpiLockGuard::acquire()?;
    if !wait_for_ipi_idle() {
        return Err(ApicError::IpiDeliveryTimeout);
    }

    write_register(APIC_REGISTER_ICR_HIGH, u32::from(destination_apic_id) << 24);
    write_register(APIC_REGISTER_ICR_LOW, command);

    if !wait_for_ipi_idle() {
        return Err(ApicError::IpiDeliveryTimeout);
    }
    Ok(())
}

struct IpiLockGuard;

impl IpiLockGuard {
    fn acquire() -> Result<Self, ApicError> {
        for _ in 0..MAX_IPI_POLL_ITERATIONS {
            if IPI_LOCK
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return Ok(Self);
            }
            spin_loop();
        }
        Err(ApicError::IpiDeliveryTimeout)
    }
}

impl Drop for IpiLockGuard {
    fn drop(&mut self) {
        IPI_LOCK.store(false, Ordering::Release);
    }
}

fn wait_for_ipi_idle() -> bool {
    for _ in 0..MAX_IPI_POLL_ITERATIONS {
        if read_register(APIC_REGISTER_ICR_LOW) & APIC_ICR_DELIVERY_PENDING == 0 {
            return true;
        }
        spin_loop();
    }
    false
}

/// Sends an End-Of-Interrupt command to the local xAPIC.
///
/// The caller must run after map_mmio() and only for a vector that was
/// delivered through the local APIC. The spurious vector (0xFF) must not
/// call this function.
#[inline]
pub fn end_of_interrupt() {
    // SAFETY: The Local APIC MMIO page is mapped uncached before IRQ dispatch
    // can be entered. EOI is a write-only register and architecturally takes zero.
    write_register(APIC_REGISTER_EOI, 0);
}

/// Initializes the local APIC belonging to the CPU currently executing.
///
/// The MMIO mapping must have been installed by the bootstrap processor.
/// Each CPU has its own APIC register bank even though the physical MMIO
/// address and virtual mapping are shared across the system.
pub fn initialize_current_cpu() -> Result<(), ApicError> {
    let features = __cpuid(1);
    if features.edx & (1 << 9) == 0 {
        return Err(ApicError::CpuApicUnsupported);
    }
    if features.edx & (1 << 5) == 0 {
        return Err(ApicError::CpuMsrUnsupported);
    }

    // SAFETY: CPUID confirmed MSR support and IA32_APIC_BASE is architectural.
    let apic_base_msr = unsafe { read_msr(IA32_APIC_BASE_MSR) };
    if apic_base_msr & APIC_BASE_GLOBAL_ENABLE == 0 {
        return Err(ApicError::ApicDisabled);
    }
    if apic_base_msr & APIC_BASE_X2APIC_ENABLE != 0 {
        return Err(ApicError::X2ApicMode);
    }

    let physical_base = apic_base_msr & APIC_BASE_ADDRESS_MASK;
    if physical_base == 0 || physical_base != APIC_PHYSICAL_BASE.load(Ordering::Acquire) {
        return Err(ApicError::InvalidApicBase);
    }

    let info = LocalApicInfo {
        physical_base,
        global_enabled: true,
        x2apic_enabled: false,
        x2apic_supported: features.ecx & (1 << 21) != 0,
        is_bsp: apic_base_msr & APIC_BASE_BSP != 0,
    };
    let registers = read_registers(&info)?;
    initialize(&info, &registers)?;

    // AP initialization starts with TPR=0xF0 to block all maskable APIC
    // delivery while LVT state is configured. Lower it before the AP is
    // marked online so fixed IPIs (including TLB shootdown vector 0x41)
    // are eligible for delivery once the scheduler enables interrupts.
    set_task_priority(0)
}

/// Reads the Local APIC ID and Version registers without modifying controller state.
///
/// The caller must have successfully mapped the APIC page with map_mmio().
pub fn read_registers(info: &LocalApicInfo) -> Result<LocalApicRegisters, ApicError> {
    if !info.global_enabled {
        return Err(ApicError::ApicDisabled);
    }
    if info.x2apic_enabled {
        return Err(ApicError::X2ApicMode);
    }

    let id_address = (APIC_MMIO_VIRTUAL_BASE + 0x20) as *const u32;
    let version_address = (APIC_MMIO_VIRTUAL_BASE + 0x30) as *const u32;

    // SAFETY: map_mmio() installed this page as uncached device memory before access.
    let id_value = unsafe { ptr::read_volatile(id_address) };
    // SAFETY: The APIC version register is within the mapped 4 KiB MMIO page.
    let version_value = unsafe { ptr::read_volatile(version_address) };

    if id_value & 0x00ff_ffff != 0 || version_value & 0xfe00_ff00 != 0 {
        return Err(ApicError::InvalidRegisterValue);
    }

    let version = (version_value & 0xff) as u8;
    if version == 0 {
        return Err(ApicError::InvalidRegisterValue);
    }

    Ok(LocalApicRegisters {
        apic_id: (id_value >> 24) as u8,
        version,
        max_lvt_entry: (version_value >> 16) as u8,
        eoi_broadcast_suppression: version_value & (1 << 24) != 0,
    })
}
