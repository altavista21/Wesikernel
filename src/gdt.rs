use core::arch::asm;
use core::mem::size_of;
use core::ptr::{addr_of, addr_of_mut};

const KERNEL_CODE_SELECTOR: u16 = 0x08;
const KERNEL_DATA_SELECTOR: u16 = 0x10;
const TSS_SELECTOR: u16 = 0x18;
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
struct KernelStack([u8; KERNEL_STACK_SIZE]);

static mut GDT: [u64; 5] = [
    0,
    0x00af_9a00_0000_ffff,
    0x00cf_9200_0000_ffff,
    0,
    0,
];

static mut TSS: TaskStateSegment = TaskStateSegment::new();
static mut RING0_STACK: KernelStack = KernelStack([0; KERNEL_STACK_SIZE]);

/// Installs the kernel GDT and TSS on the current CPU.
///
/// Interrupts must remain disabled until a valid IDT has been installed.
pub fn initialize() {
    let tss_ptr = addr_of_mut!(TSS);
    let stack_ptr = addr_of_mut!(RING0_STACK).cast::<u8>();

    // SAFETY: RING0_STACK is a static, exclusively initialized kernel stack.
    let stack_top = unsafe { stack_ptr.add(KERNEL_STACK_SIZE) as u64 };

    // SAFETY: TSS is static writable storage and its packed RSP0 field is written unaligned.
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

    // SAFETY: GDT is static writable storage; entries 3 and 4 form the 16-byte TSS descriptor.
    unsafe {
        let gdt_ptr = addr_of_mut!(GDT).cast::<u64>();
        gdt_ptr.add(3).write(tss_low);
        gdt_ptr.add(4).write(tss_high);
    }

    let gdtr = DescriptorTablePointer {
        limit: (size_of::<[u64; 5]>() - 1) as u16,
        base: addr_of!(GDT) as u64,
    };

    // SAFETY: GDTR points to the initialized static GDT; selectors match its descriptor layout.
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
            data_selector = const KERNEL_DATA_SELECTOR,
            tss_selector = const TSS_SELECTOR,
            out("rax") _,
        );
    }
}
