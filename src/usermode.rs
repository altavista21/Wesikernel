use core::arch::asm;
use core::convert::Infallible;

const PAGE_SIZE: u64 = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserModeError {
    NullEntry,
    NonUserAddress,
    MisalignedStack,
    NullStack,
    EntryNotExecutable,
    StackNotWritable,
    AddressSpace,
}

/// Validates the initial instruction and stack addresses for a lower-half user task.
pub fn validate(entry: u64, stack: u64) -> Result<(), UserModeError> {
    if entry == 0 {
        return Err(UserModeError::NullEntry);
    }
    let user_address_limit =
        crate::vmm::user_address_limit().map_err(|_| UserModeError::NonUserAddress)?;
    if entry >= user_address_limit || stack >= user_address_limit {
        return Err(UserModeError::NonUserAddress);
    }
    if stack & 0xf != 0 {
        return Err(UserModeError::MisalignedStack);
    }
    if stack < PAGE_SIZE || entry < PAGE_SIZE {
        return Err(UserModeError::NullStack);
    }
    Ok(())
}

/// Enters ring 3 using a specific address space after checking both mappings.
///
/// The instruction address must resolve through executable user pages and
/// the byte below the initial stack pointer must resolve through writable
/// user pages. The address space is activated before the privilege transition.
///
/// # Safety
/// The caller must provide a valid per-CPU TSS RSP0 stack, keep the address
/// space alive, and ensure the kernel's interrupt/exception policy is suitable
/// for running user code. `enter` enables maskable interrupts through the
pub unsafe fn enter_in_address_space(
    address_space: &crate::vmm::AddressSpace,
    entry: u64,
    stack: u64,
) -> Result<Infallible, UserModeError> {
    validate(entry, stack)?;
    address_space
        .validate_user_page(entry, false, true)
        .map_err(|_| UserModeError::EntryNotExecutable)?;

    let stack_byte = stack
        .checked_sub(1)
        .ok_or(UserModeError::StackNotWritable)?;
    address_space
        .validate_user_page(stack_byte, true, false)
        .map_err(|_| UserModeError::StackNotWritable)?;

    address_space
        .activate()
        .map_err(|_| UserModeError::AddressSpace)?;

    // SAFETY: The requested entry and stack pages were checked against this
    // address space; the caller still guarantees TSS and lifetime invariants.
    unsafe { enter(entry, stack) }
}

/// Transfers the current CPU from CPL0 to CPL3 using an IRETQ frame.
///
/// The caller must ensure that the entry points to executable user-accessible
/// memory, the stack points to writable user-accessible memory, the current CPU
/// has a valid TSS RSP0 stack, the IDT and APIC routing are initialized, and the
/// user-origin interrupt and syscall return paths are ready. The IRETQ frame
/// enables maskable interrupts after the privilege transition.
///
/// # Safety
/// The transition executes CLI before IRETQ. The user RFLAGS frame sets IF,
/// so maskable interrupts become enabled only after CPL3 is entered. The caller
/// must ensure the IDT, APIC routing, TSS RSP0 stack, and user interrupt-return
/// path are fully initialized before invoking this function. Invalid mappings
/// or a missing TSS kernel stack can fault during the transition.
pub unsafe fn enter(entry: u64, stack: u64) -> Result<Infallible, UserModeError> {
    validate(entry, stack)?;

    let user_data = u64::from(crate::gdt::USER_DATA_SELECTOR);
    let user_code = u64::from(crate::gdt::USER_CODE_SELECTOR);

    // SAFETY: The caller guarantees valid user mappings and a configured TSS
    // RSP0 stack. The IRETQ frame uses the ring-3 selectors installed in GDT.
    unsafe {
        asm!(
            "cli",
            "mov ax, {user_data:x}",
            "mov ds, ax",
            "mov es, ax",
            "push {user_data}",
            "push {user_stack}",
            "push 0x202",
            "push {user_code}",
            "push {user_entry}",
            "iretq",
            user_data = in(reg) user_data,
            user_stack = in(reg) stack,
            user_code = in(reg) user_code,
            user_entry = in(reg) entry,
            options(noreturn)
        );
    }
}
