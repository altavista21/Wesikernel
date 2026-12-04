use core::arch::asm;
use core::convert::Infallible;

const PAGE_SIZE: u64 = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserModeError {
    NullEntry,
    NonUserAddress,
    MisalignedStack,
    NullStack,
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

/// Transfers the current CPU from CPL0 to CPL3 using an IRETQ frame.
///
/// The caller must ensure that the entry points to executable user-accessible
/// memory, the stack points to writable user-accessible memory, the current CPU
/// has a valid TSS RSP0 stack, and the user mappings remain alive. Interrupts
/// are deliberately disabled because user-origin interrupt-frame handling and
/// the syscall return path are not yet installed.
///
/// # Safety
/// Invalid mappings or a missing TSS kernel stack can fault during the privilege
/// transition and leave the CPU unable to recover.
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
            "push 0x2",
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
