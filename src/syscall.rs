use crate::idt::InterruptFrame;

const SYSCALL_VECTOR: u64 = 0x80;
const SYSCALL_PING: u64 = 0;
const SYSCALL_ABI_VERSION: u64 = 1;
const ENOSYS: u64 = (-38_i64) as u64;
const PING_MAGIC: u64 = 0x5753_494b;

#[repr(C)]
struct UserSyscallFrame {
    r15: u64,
    r14: u64,
    r13: u64,
    r12: u64,
    r11: u64,
    r10: u64,
    r9: u64,
    r8: u64,
    rbp: u64,
    rdi: u64,
    rsi: u64,
    rdx: u64,
    rcx: u64,
    rbx: u64,
    rax: u64,
    vector: u64,
    error_code: u64,
    instruction_pointer: u64,
    code_segment: u64,
    rflags: u64,
    user_stack_pointer: u64,
    user_stack_segment: u64,
}

/// Handles the initial ring-3 software-interrupt syscall ABI.
///
/// RAX selects the call. RAX is also the return register. The first ABI only
/// exposes pointer-free calls so user memory is never trusted or dereferenced.
#[unsafe(no_mangle)]
pub extern "C" fn wesikernel_syscall_handler(
    frame: *mut UserSyscallFrame,
) -> *mut UserSyscallFrame {
    if frame.is_null() {
        return core::ptr::null_mut();
    }

    // SAFETY: The dedicated assembly stub passes the saved frame on the
    // current CPU's TSS RSP0 stack. The layout is asserted below.
    let saved = unsafe { &mut *frame };
    if saved.vector != SYSCALL_VECTOR
        || saved.error_code != 0
        || saved.code_segment != u64::from(crate::gdt::USER_CODE_SELECTOR)
        || saved.user_stack_segment != u64::from(crate::gdt::USER_DATA_SELECTOR)
        || saved.instruction_pointer == 0
        || saved.user_stack_pointer < 4096
    {
        return core::ptr::null_mut();
    }

    let user_limit = match crate::vmm::user_address_limit() {
        Ok(limit) => limit,
        Err(_) => return core::ptr::null_mut(),
    };
    if saved.instruction_pointer >= user_limit || saved.user_stack_pointer >= user_limit {
        return core::ptr::null_mut();
    }
    let stack_byte = match saved.user_stack_pointer.checked_sub(1) {
        Some(address) => address,
        None => return core::ptr::null_mut(),
    };
    if crate::vmm::validate_active_user_page(saved.instruction_pointer, false, true).is_err()
        || crate::vmm::validate_active_user_page(stack_byte, true, false).is_err()
    {
        return core::ptr::null_mut();
    }

    // Keep user mode non-interruptible until user-origin IRQ/exception frames
    // and a scheduler-safe return path are implemented. Also clear privileged
    // RFLAGS bits before IRETQ and force the architectural reserved bit 1.
    const RFLAGS_IOPL: u64 = 3 << 12;
    const RFLAGS_NT: u64 = 1 << 14;
    const RFLAGS_VM: u64 = 1 << 17;
    const RFLAGS_VIF: u64 = 1 << 19;
    const RFLAGS_VIP: u64 = 1 << 20;
    const RFLAGS_IF: u64 = 1 << 9;
    saved.rflags &= !(RFLAGS_IOPL | RFLAGS_NT | RFLAGS_VM | RFLAGS_VIF | RFLAGS_VIP | RFLAGS_IF);
    saved.rflags |= 1 << 1;

    saved.rax = match saved.rax {
        SYSCALL_PING => PING_MAGIC,
        SYSCALL_ABI_VERSION => 1,
        _ => ENOSYS,
    };

    frame
}

const _: () = {
    assert!(core::mem::offset_of!(UserSyscallFrame, rax) == 112);
    assert!(core::mem::offset_of!(UserSyscallFrame, vector) == 120);
    assert!(core::mem::offset_of!(UserSyscallFrame, error_code) == 128);
    assert!(core::mem::offset_of!(UserSyscallFrame, instruction_pointer) == 136);
    assert!(core::mem::offset_of!(UserSyscallFrame, code_segment) == 144);
    assert!(core::mem::offset_of!(UserSyscallFrame, rflags) == 152);
    assert!(core::mem::offset_of!(UserSyscallFrame, user_stack_pointer) == 160);
    assert!(core::mem::offset_of!(UserSyscallFrame, user_stack_segment) == 168);
    assert!(core::mem::size_of::<UserSyscallFrame>() == 176);
};
