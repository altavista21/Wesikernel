use core::arch::asm;
use core::mem::size_of;
use core::ptr::{addr_of, addr_of_mut};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::acpi::MAX_LOCAL_APIC_CPUS;

const KERNEL_CODE_SELECTOR: u16 = 0x08;
const KERNEL_DATA_SELECTOR: u16 = 0x10;
const TSS_SELECTOR: u16 = 0x18;
pub const USER_DATA_SELECTOR: u16 = 0x2b;
pub const USER_CODE_SELECTOR: u16 = 0x33;
const KERNEL_STACK_SIZE: usize = 16 * 1024;

#[repr(C, packed)]
struct TaskStateSegment {
    reserved0: u32,
    rsp: [u64; 3],
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iomap_base: u16,
}

impl TaskStateSegment {
    const fn new() -> Self {
        Self {
            reserved0: 0,
            rsp: [0; 3],
            reserved1: 0,
            ist: [0; 7],
            reserved2: 0,
            reserved3: 0,
            iomap_base: size_of::<Self>() as u16,
        }
    }
}

#[repr(C, packed)]
struct DescriptorTablePointer {
    limit: u16,
    base: u64,
}

#[repr(align(16))]
struct KernelStack {
    _storage: [u8; KERNEL_STACK_SIZE],
}

struct CpuDescriptorTables {
    gdt: [u64; 7],
    tss: TaskStateSegment,
    stack: KernelStack,
}

impl CpuDescriptorTables {
    const fn new() -> Self {
        Self {
            gdt: [
                0,
                0x00af_9a00_0000_ffff,
                0x00cf_9200_0000_ffff,
                0,
                0,
                0x00cf_f200_0000_ffff,
                0x00af_fa00_0000_ffff,
            ],
            tss: TaskStateSegment::new(),
            stack: KernelStack {
                _storage: [0; KERNEL_STACK_SIZE],
            },
        }
    }
}

static mut CPU_TABLES: [CpuDescriptorTables; MAX_LOCAL_APIC_CPUS] =
    [const { CpuDescriptorTables::new() }; MAX_LOCAL_APIC_CPUS];
static CPU_INITIALIZED: [AtomicBool; MAX_LOCAL_APIC_CPUS] =
    [const { AtomicBool::new(false) }; MAX_LOCAL_APIC_CPUS];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GdtError {
    InvalidLogicalCpu,
    AlreadyInitialized,
    NotInitialized,
}

/// Installs the bootstrap processor's GDT and TSS.
pub fn initialize() -> Result<(), GdtError> {
    // Logical CPU 0 is reserved for the bootstrap processor.
    initialize_cpu(0)
}

/// Installs a private GDT, TSS, and kernel stack for one logical CPU.
///
/// Each CPU must call this on itself with interrupts disabled. The IDT can be
/// shared, but the TSS descriptor and RSP0 stack must be CPU-local.
pub fn initialize_cpu(logical_id: usize) -> Result<(), GdtError> {
    if logical_id >= MAX_LOCAL_APIC_CPUS {
        return Err(GdtError::InvalidLogicalCpu);
    }

    CPU_INITIALIZED[logical_id]
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .map_err(|_| GdtError::AlreadyInitialized)?;

    // SAFETY: Each logical CPU owns exactly one descriptor-table slot. The
    // atomic initialization flag prevents a second initializer for that slot.
    let tables_ptr = unsafe {
        addr_of_mut!(CPU_TABLES)
            .cast::<CpuDescriptorTables>()
            .add(logical_id)
    };
    let tss_ptr = unsafe { addr_of_mut!((*tables_ptr).tss) };
    let stack_ptr = unsafe { addr_of_mut!((*tables_ptr).stack).cast::<u8>() };

    // SAFETY: The selected CPU slot contains a dedicated, statically allocated stack.
    let stack_top = unsafe { stack_ptr.add(KERNEL_STACK_SIZE) as u64 };

    // SAFETY: TSS is private to this CPU and its packed RSP0 field is written unaligned.
    unsafe {
        addr_of_mut!((*tss_ptr).rsp)
            .cast::<u8>()
            .cast::<u64>()
            .write_unaligned(stack_top);
    }

    let tss_base = tss_ptr as u64;
    let tss_limit = (size_of::<TaskStateSegment>() - 1) as u64;
    let tss_low = (tss_limit & 0xffff)
        | ((tss_base & 0x00ff_ffff) << 16)
        | (0x89 << 40)
        | (((tss_limit >> 16) & 0x0f) << 48)
        | (((tss_base >> 24) & 0xff) << 56);
    let tss_high = tss_base >> 32;

    // SAFETY: The selected GDT is private to this CPU; entries 3 and 4 form
    // the 16-byte available 64-bit TSS descriptor.
    unsafe {
        let gdt_ptr = addr_of_mut!((*tables_ptr).gdt).cast::<u64>();
        gdt_ptr.add(3).write(tss_low);
        gdt_ptr.add(4).write(tss_high);
    }

    let gdtr = DescriptorTablePointer {
        limit: (size_of::<[u64; 7]>() - 1) as u16,
        // SAFETY: The GDT resides in the selected static CPU descriptor slot.
        base: unsafe { addr_of!((*tables_ptr).gdt) as u64 },
    };

    // SAFETY: GDTR points to this CPU's initialized GDT; selectors match its layout.
    unsafe {
        asm!(
            "lgdt [{gdtr}]",
            "push {code_selector}",
            "lea rax, [rip + 2f]",
            "push rax",
            "retfq",
            "2:",
            "mov ax, {data_selector:x}",
            "mov ds, ax",
            "mov es, ax",
            "mov ss, ax",
            "mov ax, {tss_selector:x}",
            "ltr ax",
            gdtr = in(reg) &gdtr,
            code_selector = const KERNEL_CODE_SELECTOR,
            data_selector = in(reg) KERNEL_DATA_SELECTOR,
            tss_selector = in(reg) TSS_SELECTOR,
            out("rax") _,
        );
    }

    Ok(())
}

/// Updates the current CPU's privilege-transition stack (TSS.RSP0).
///
/// The supplied stack must be mapped in every address space that can run on
/// this CPU and must remain allocated while user mode can execute.
pub fn set_kernel_stack_top(logical_id: usize, stack_top: u64) -> Result<(), GdtError> {
    if logical_id >= MAX_LOCAL_APIC_CPUS || stack_top == 0 || stack_top % 16 != 0 {
        return Err(GdtError::InvalidLogicalCpu);
    }
    if crate::smp::current_logical_id().ok() != Some(logical_id) {
        return Err(GdtError::InvalidLogicalCpu);
    }
    if !CPU_INITIALIZED[logical_id].load(Ordering::Acquire) {
        return Err(GdtError::NotInitialized);
    }
    // SAFETY: Only the owning CPU updates its private TSS. The packed RSP field
    // is accessed with an unaligned write as required by its layout.
    unsafe {
        let tables = addr_of_mut!(CPU_TABLES)
            .cast::<CpuDescriptorTables>()
            .add(logical_id);
        addr_of_mut!((*tables).tss.rsp)
            .cast::<u8>()
            .cast::<u64>()
            .write_unaligned(stack_top);
    }
    Ok(())
}

/// Returns the bounds of a CPU's dedicated startup stack before its GDT is loaded.
///
/// Both addresses are valid kernel virtual memory and can be used only after
/// the AP has switched to the kernel page-table root. The stack is reserved in
/// static storage and is unique to each logical CPU.
pub fn startup_stack_bounds(logical_id: usize) -> Result<(u64, u64), GdtError> {
    if logical_id >= MAX_LOCAL_APIC_CPUS {
        return Err(GdtError::InvalidLogicalCpu);
    }

    // SAFETY: The selected CPU descriptor slot has static storage for its stack.
    let tables_ptr = unsafe {
        addr_of!(CPU_TABLES)
            .cast::<CpuDescriptorTables>()
            .add(logical_id)
    };
    // SAFETY: The selected stack is a statically allocated, 16-byte-aligned object.
    let stack_ptr = unsafe { addr_of!((*tables_ptr).stack) as *const KernelStack as *const u8 };
    let stack_base = stack_ptr as u64;
    // SAFETY: The stack pointer refers to a static object with KERNEL_STACK_SIZE bytes.
    let stack_top = unsafe { stack_ptr.add(KERNEL_STACK_SIZE) as u64 };

    if stack_base % 16 != 0 || stack_top % 16 != 0 {
        return Err(GdtError::InvalidLogicalCpu);
    }

    Ok((stack_base, stack_top))
}

/// Returns the top of a CPU's dedicated startup stack before its GDT is loaded.
pub fn startup_stack_top(logical_id: usize) -> Result<u64, GdtError> {
    startup_stack_bounds(logical_id).map(|(_, stack_top)| stack_top)
}

/// Returns the top of a CPU's dedicated bootstrap kernel stack.
pub fn boot_stack_top(logical_id: usize) -> Result<u64, GdtError> {
    if logical_id >= MAX_LOCAL_APIC_CPUS {
        return Err(GdtError::InvalidLogicalCpu);
    }
    if !CPU_INITIALIZED[logical_id].load(Ordering::Acquire) {
        return Err(GdtError::NotInitialized);
    }

    // SAFETY: The stack is static storage in the selected CPU descriptor slot.
    let tables_ptr = unsafe {
        addr_of!(CPU_TABLES)
            .cast::<CpuDescriptorTables>()
            .add(logical_id)
    };
    // SAFETY: The selected slot is initialized and its stack has static storage.
    let stack_ptr = unsafe { addr_of!((*tables_ptr).stack) as *const KernelStack as *const u8 };
    Ok(unsafe { stack_ptr.add(KERNEL_STACK_SIZE) as u64 })
}
