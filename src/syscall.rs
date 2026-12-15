const SYSCALL_VECTOR: u64 = 0x80;
const SYSCALL_PING: u64 = 0;
const SYSCALL_ABI_VERSION: u64 = 1;
const SYSCALL_IPC_SEND_INLINE: u64 = 2;
const SYSCALL_IPC_RECEIVE_INLINE: u64 = 3;
const SYSCALL_IPC_SEND_USER: u64 = 4;
const SYSCALL_IPC_RECEIVE_USER: u64 = 5;
const SYSCALL_EXIT: u64 = 6;
const SYSCALL_IPC_RECEIVE_BLOCKING: u64 = 7;
const SYSCALL_DRIVER_ENDPOINT_SEND: u64 = 8;
const SYSCALL_DRIVER_ENDPOINT_RECEIVE: u64 = 9;
const SYSCALL_DRIVER_BLOCK_REQUEST: u64 = 10;
const SYSCALL_CONSOLE_WRITE: u64 = 11;
const SYSCALL_CONSOLE_READ: u64 = 12;
const SYSCALL_FS_READ: u64 = 13;
const SYSCALL_FS_WRITE: u64 = 14;
const SYSCALL_FS_TRUNCATE: u64 = 15;
const SYSCALL_FS_APPEND: u64 = 16;
const SYSCALL_FS_READDIR: u64 = 17;
const SYSCALL_FS_STAT: u64 = 18;
const SYSCALL_FS_MKDIR: u64 = 19;
const SYSCALL_FS_REMOVE: u64 = 20;
const SYSCALL_FS_RENAME: u64 = 21;
const SYSCALL_NET_HTTP_GET: u64 = 22;
const MAX_NET_URL: usize = 512;
const MAX_NET_PAGE: usize = 4096;
const MAX_CONSOLE_WRITE: usize = 256;
const MAX_FS_PATH: usize = crate::vfs::MAX_PATH;
const MAX_FS_TRANSFER: usize = 512;
static SAWITOS_TASK_ID: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Restricts the initial user filesystem ABI to the explicitly launched SawitOS process.
pub fn register_sawitos_task(task_id: crate::scheduler::TaskId) {
    SAWITOS_TASK_ID.store(task_id.as_u64(), core::sync::atomic::Ordering::Release);
}

pub fn unregister_sawitos_task(task_id: crate::scheduler::TaskId) {
    let _ = SAWITOS_TASK_ID.compare_exchange(
        task_id.as_u64(),
        0,
        core::sync::atomic::Ordering::AcqRel,
        core::sync::atomic::Ordering::Acquire,
    );
}

fn sawitos_filesystem_authorized() -> bool {
    let expected = SAWITOS_TASK_ID.load(core::sync::atomic::Ordering::Acquire);
    expected != 0
        && crate::scheduler::current_task_id().is_some_and(|task| task.as_u64() == expected)
}
const MAX_USER_IPC_MESSAGE: usize = crate::ipc::MAX_MESSAGE_SIZE;
const ENOSYS: u64 = (-38_i64) as u64;
const EAGAIN: u64 = (-11_i64) as u64;
const EINVAL: u64 = (-22_i64) as u64;
const EMSGSIZE: u64 = (-90_i64) as u64;
const EFAULT: u64 = (-14_i64) as u64;
const PING_MAGIC: u64 = 0x5753_494b;

#[repr(C)]
pub struct UserSyscallFrame {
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

fn authorize_driver_endpoint(
    endpoint_raw: u64,
    capability_raw: u64,
    required_rights: crate::capability::CapabilityRights,
) -> Result<(crate::scheduler::TaskId, crate::ipc::EndpointId), u64> {
    let task_id = crate::scheduler::current_task_id().ok_or(EINVAL)?;
    let endpoint = crate::ipc::EndpointId::from_raw(endpoint_raw).ok_or(EINVAL)?;
    let capability = crate::capability::CapabilityHandle::from_raw(capability_raw).ok_or(EINVAL)?;
    let object_id = crate::capability::with_authorized(
        task_id,
        capability,
        crate::capability::CapabilityObjectKind::IpcEndpoint,
        required_rights,
        |grant| grant.object_id,
    )
    .map_err(|_| EINVAL)?;
    if object_id != endpoint.as_u64() {
        return Err(EINVAL);
    }
    Ok((task_id, endpoint))
}

/// Handles the initial ring-3 software-interrupt syscall ABI.
///
/// RAX selects the call. Calls 0 and 1 are Ping and ABI version. Call 2 sends
/// up to eight inline bytes (RDI=channel, RSI=payload, RDX=length). Call 3
/// receives one message (RDI=channel; RAX=payload, RSI=sender, RDX=length).
/// Receive returns EMSGSIZE without dequeuing messages longer than eight bytes.
/// Call 4 sends a user buffer (RDI=channel, RSI=pointer, RDX=length), up to
/// MAX_MESSAGE_SIZE bytes. Call 5 receives into a user buffer (RDI=channel,
/// RSI=destination, RDX=capacity); RAX/RDX return length and RSI returns sender.
/// Failed delivery does not dequeue the message. Call 6 exits the current task;
/// call 7 blocks until a user-buffer IPC message is delivered. Call 8 sends
/// through a task-owned driver endpoint (RDI=endpoint, RSI=capability,
/// RDX=user buffer, RCX=length). Call 9 receives using the same arguments,
/// with RCX as destination capacity. Call 10 submits a bounded block request
/// (RDI=user pointer to the 48-byte request); the kernel broker validates the
/// device capability and copies data through a bounded kernel staging buffer.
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
    const RFLAGS_AC: u64 = 1 << 18;
    const RFLAGS_VIP: u64 = 1 << 20;
    saved.rflags &= !(RFLAGS_IOPL | RFLAGS_NT | RFLAGS_VM | RFLAGS_VIF | RFLAGS_VIP | RFLAGS_AC);
    saved.rflags |= 1 << 1;

    match saved.rax {
        SYSCALL_PING => {
            saved.rax = PING_MAGIC;
        }
        SYSCALL_ABI_VERSION => {
            saved.rax = 1;
        }
        SYSCALL_IPC_SEND_INLINE => {
            let length = match usize::try_from(saved.rdx) {
                Ok(value) if value <= 8 => value,
                _ => {
                    saved.rax = EMSGSIZE;
                    return frame;
                }
            };
            let channel = match usize::try_from(saved.rdi)
                .ok()
                .and_then(|index| crate::ipc::channel(index).ok())
            {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let sender = match crate::scheduler::current_task_id() {
                Some(task_id) => task_id.as_u64(),
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let payload = saved.rsi.to_le_bytes();
            saved.rax = match crate::ipc::send(channel, sender, &payload[..length]) {
                Ok(()) => 0,
                Err(crate::ipc::IpcError::QueueFull) => EAGAIN,
                Err(crate::ipc::IpcError::MessageTooLarge) => EMSGSIZE,
                Err(crate::ipc::IpcError::InvalidChannel)
                | Err(crate::ipc::IpcError::BufferTooSmall)
                | Err(crate::ipc::IpcError::DeliveryFailed)
                | Err(crate::ipc::IpcError::EndpointOwnerMismatch)
                | Err(crate::ipc::IpcError::SelfCheckStaleEndpoint)
                | Err(crate::ipc::IpcError::SelfCheckEndpointGeneration) => EINVAL,
                Err(crate::ipc::IpcError::NoCurrentTask)
                | Err(crate::ipc::IpcError::WaiterBusy)
                | Err(crate::ipc::IpcError::WakeFailed)
                | Err(crate::ipc::IpcError::EndpointClosed)
                | Err(crate::ipc::IpcError::NoEndpointSlots)
                | Err(crate::ipc::IpcError::EndpointGenerationExhausted) => EAGAIN,
            };
        }
        SYSCALL_IPC_SEND_USER => {
            let length = match usize::try_from(saved.rdx) {
                Ok(value) if value <= MAX_USER_IPC_MESSAGE => value,
                _ => {
                    saved.rax = EMSGSIZE;
                    return frame;
                }
            };
            if length == 0 {
                saved.rax = EINVAL;
                return frame;
            }
            let channel = match usize::try_from(saved.rdi)
                .ok()
                .and_then(|index| crate::ipc::channel(index).ok())
            {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let sender = match crate::scheduler::current_task_id() {
                Some(task_id) => task_id.as_u64(),
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let mut payload = [0_u8; MAX_USER_IPC_MESSAGE];
            // SAFETY: The current task remains executing on this CPU with
            // interrupts disabled; address-space mutation is excluded by the
            // unsafe VMM mapping contract while this task is active.
            let copy_result = unsafe {
                crate::usercopy::copy_from_user(&address_space, saved.rsi, &mut payload[..length])
            };
            if copy_result.is_err() {
                saved.rax = EFAULT;
                return frame;
            }
            saved.rax = match crate::ipc::send(channel, sender, &payload[..length]) {
                Ok(()) => 0,
                Err(crate::ipc::IpcError::QueueFull)
                | Err(crate::ipc::IpcError::NoCurrentTask)
                | Err(crate::ipc::IpcError::WaiterBusy)
                | Err(crate::ipc::IpcError::WakeFailed) => EAGAIN,
                Err(crate::ipc::IpcError::MessageTooLarge) => EMSGSIZE,
                Err(_) => EINVAL,
            };
        }
        SYSCALL_EXIT => {
            crate::scheduler::exit_current();
        }
        SYSCALL_IPC_RECEIVE_USER => {
            let capacity = match usize::try_from(saved.rdx) {
                Ok(value) if (1..=MAX_USER_IPC_MESSAGE).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    saved.rsi = 0;
                    saved.rdx = 0;
                    return frame;
                }
            };
            let channel = match usize::try_from(saved.rdi)
                .ok()
                .and_then(|index| crate::ipc::channel(index).ok())
            {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    saved.rsi = 0;
                    saved.rdx = 0;
                    return frame;
                }
            };
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    saved.rsi = 0;
                    saved.rdx = 0;
                    return frame;
                }
            };
            if address_space
                .validate_user_range(saved.rsi, capacity as u64, true, false)
                .is_err()
            {
                saved.rax = EFAULT;
                saved.rsi = 0;
                saved.rdx = 0;
                return frame;
            }
            let mut sender = 0_u64;
            let mut length = 0_u64;
            let result = crate::ipc::receive_with(channel, capacity, |message| {
                // SAFETY: The task remains running with interrupts disabled.
                // The queue retains the message until this bounded copy succeeds.
                let copied = if message.as_bytes().is_empty() {
                    Ok(())
                } else {
                    // SAFETY: The task's address space remains stable during this syscall.
                    unsafe {
                        crate::usercopy::copy_to_user(&address_space, saved.rsi, message.as_bytes())
                    }
                };
                if copied.is_ok() {
                    sender = message.sender;
                    length = message.length as u64;
                    true
                } else {
                    false
                }
            });
            match result {
                Ok(Some(_)) => {
                    saved.rax = length;
                    saved.rsi = sender;
                    saved.rdx = length;
                }
                Ok(None) => {
                    saved.rax = EAGAIN;
                    saved.rsi = 0;
                    saved.rdx = 0;
                }
                Err(crate::ipc::IpcError::BufferTooSmall) => {
                    saved.rax = EMSGSIZE;
                    saved.rsi = 0;
                    saved.rdx = 0;
                }
                Err(crate::ipc::IpcError::DeliveryFailed) => {
                    saved.rax = EFAULT;
                    saved.rsi = 0;
                    saved.rdx = 0;
                }
                Err(_) => {
                    saved.rax = EINVAL;
                    saved.rsi = 0;
                    saved.rdx = 0;
                }
            }
        }
        SYSCALL_IPC_RECEIVE_BLOCKING => {
            let capacity = match usize::try_from(saved.rdx) {
                Ok(value) if (1..=MAX_USER_IPC_MESSAGE).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    saved.rsi = 0;
                    saved.rdx = 0;
                    return frame;
                }
            };
            let channel = match usize::try_from(saved.rdi)
                .ok()
                .and_then(|index| crate::ipc::channel(index).ok())
            {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    saved.rsi = 0;
                    saved.rdx = 0;
                    return frame;
                }
            };
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    saved.rsi = 0;
                    saved.rdx = 0;
                    return frame;
                }
            };
            if address_space
                .validate_user_range(saved.rsi, capacity as u64, true, false)
                .is_err()
            {
                saved.rax = EFAULT;
                saved.rsi = 0;
                saved.rdx = 0;
                return frame;
            }
            let mut sender = 0_u64;
            let mut length = 0_u64;
            let result = crate::ipc::receive_blocking_with(channel, capacity, |message| {
                // SAFETY: The current task remains blocked or running with its
                // address space retained until this bounded copy completes.
                let copied = if message.as_bytes().is_empty() {
                    Ok(())
                } else {
                    // SAFETY: The task's address space remains stable during delivery.
                    unsafe {
                        crate::usercopy::copy_to_user(&address_space, saved.rsi, message.as_bytes())
                    }
                };
                if copied.is_ok() {
                    sender = message.sender;
                    length = message.length as u64;
                    true
                } else {
                    false
                }
            });
            match result {
                Ok(_) => {
                    saved.rax = length;
                    saved.rsi = sender;
                    saved.rdx = length;
                }
                Err(crate::ipc::IpcError::BufferTooSmall) => {
                    saved.rax = EMSGSIZE;
                    saved.rsi = 0;
                    saved.rdx = 0;
                }
                Err(crate::ipc::IpcError::DeliveryFailed) => {
                    saved.rax = EFAULT;
                    saved.rsi = 0;
                    saved.rdx = 0;
                }
                Err(crate::ipc::IpcError::EndpointOwnerMismatch)
                | Err(crate::ipc::IpcError::SelfCheckStaleEndpoint)
                | Err(crate::ipc::IpcError::SelfCheckEndpointGeneration) => {
                    saved.rax = EINVAL;
                    saved.rsi = 0;
                    saved.rdx = 0;
                }
                Err(crate::ipc::IpcError::WakeFailed)
                | Err(crate::ipc::IpcError::NoCurrentTask)
                | Err(crate::ipc::IpcError::WaiterBusy)
                | Err(crate::ipc::IpcError::InvalidChannel)
                | Err(crate::ipc::IpcError::MessageTooLarge)
                | Err(crate::ipc::IpcError::QueueFull)
                | Err(crate::ipc::IpcError::EndpointClosed)
                | Err(crate::ipc::IpcError::NoEndpointSlots)
                | Err(crate::ipc::IpcError::EndpointGenerationExhausted) => {
                    saved.rax = EAGAIN;
                    saved.rsi = 0;
                    saved.rdx = 0;
                }
            }
        }
        SYSCALL_DRIVER_ENDPOINT_SEND => {
            let length = match usize::try_from(saved.rcx) {
                Ok(value) if (1..=MAX_USER_IPC_MESSAGE).contains(&value) => value,
                _ => {
                    saved.rax = EMSGSIZE;
                    return frame;
                }
            };
            let (task_id, endpoint) = match authorize_driver_endpoint(
                saved.rdi,
                saved.rsi,
                crate::capability::CapabilityRights::WRITE,
            ) {
                Ok(value) => value,
                Err(error) => {
                    saved.rax = error;
                    return frame;
                }
            };
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let mut payload = [0_u8; MAX_USER_IPC_MESSAGE];
            // SAFETY: The current task remains active on this CPU and its
            // address-space mappings cannot be reclaimed during this syscall.
            if unsafe {
                crate::usercopy::copy_from_user(&address_space, saved.rdx, &mut payload[..length])
            }
            .is_err()
            {
                saved.rax = EFAULT;
                return frame;
            }
            saved.rax = match crate::ipc::send_endpoint(task_id, endpoint, &payload[..length]) {
                Ok(()) => 0,
                Err(crate::ipc::IpcError::QueueFull)
                | Err(crate::ipc::IpcError::EndpointClosed)
                | Err(crate::ipc::IpcError::NoEndpointSlots) => EAGAIN,
                Err(crate::ipc::IpcError::MessageTooLarge) => EMSGSIZE,
                Err(_) => EINVAL,
            };
        }
        SYSCALL_DRIVER_ENDPOINT_RECEIVE => {
            let capacity = match usize::try_from(saved.rcx) {
                Ok(value) if (1..=MAX_USER_IPC_MESSAGE).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    saved.rsi = 0;
                    saved.rdx = 0;
                    return frame;
                }
            };
            let (task_id, endpoint) = match authorize_driver_endpoint(
                saved.rdi,
                saved.rsi,
                crate::capability::CapabilityRights::READ,
            ) {
                Ok(value) => value,
                Err(error) => {
                    saved.rax = error;
                    saved.rsi = 0;
                    saved.rdx = 0;
                    return frame;
                }
            };
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    saved.rsi = 0;
                    saved.rdx = 0;
                    return frame;
                }
            };
            if address_space
                .validate_user_range(saved.rdx, capacity as u64, true, false)
                .is_err()
            {
                saved.rax = EFAULT;
                saved.rsi = 0;
                saved.rdx = 0;
                return frame;
            }
            let mut sender = 0_u64;
            let mut length = 0_u64;
            let result =
                crate::ipc::receive_endpoint_with(task_id, endpoint, capacity, |message| {
                    // SAFETY: The endpoint queue retains this message until
                    // the bounded copy succeeds; this task's mappings stay live.
                    let copied = if message.as_bytes().is_empty() {
                        Ok(())
                    } else {
                        // SAFETY: The endpoint queue retains this message until
                        // the bounded copy succeeds; this task's mappings stay live.
                        unsafe {
                            crate::usercopy::copy_to_user(
                                &address_space,
                                saved.rdx,
                                message.as_bytes(),
                            )
                        }
                    };
                    if copied.is_ok() {
                        sender = message.sender;
                        length = message.length as u64;
                        true
                    } else {
                        false
                    }
                });
            match result {
                Ok(Some(_)) => {
                    saved.rax = length;
                    saved.rsi = sender;
                    saved.rdx = length;
                }
                Ok(None) => {
                    saved.rax = EAGAIN;
                    saved.rsi = 0;
                    saved.rdx = 0;
                }
                Err(crate::ipc::IpcError::BufferTooSmall) => {
                    saved.rax = EMSGSIZE;
                    saved.rsi = 0;
                    saved.rdx = 0;
                }
                Err(crate::ipc::IpcError::DeliveryFailed) => {
                    saved.rax = EFAULT;
                    saved.rsi = 0;
                    saved.rdx = 0;
                }
                Err(crate::ipc::IpcError::EndpointClosed) => {
                    saved.rax = EAGAIN;
                    saved.rsi = 0;
                    saved.rdx = 0;
                }
                Err(_) => {
                    saved.rax = EINVAL;
                    saved.rsi = 0;
                    saved.rdx = 0;
                }
            }
        }
        SYSCALL_IPC_RECEIVE_INLINE => {
            let channel = match usize::try_from(saved.rdi)
                .ok()
                .and_then(|index| crate::ipc::channel(index).ok())
            {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            match crate::ipc::receive_limited(channel, 8) {
                Ok(Some(message)) => {
                    let mut payload = [0_u8; 8];
                    let length = message.as_bytes().len();
                    payload[..length].copy_from_slice(message.as_bytes());
                    saved.rax = u64::from_le_bytes(payload);
                    saved.rsi = message.sender;
                    saved.rdx = length as u64;
                }
                Ok(None) => {
                    saved.rax = EAGAIN;
                    saved.rsi = 0;
                    saved.rdx = 0;
                }
                Err(crate::ipc::IpcError::BufferTooSmall) => {
                    saved.rax = EMSGSIZE;
                    saved.rsi = 0;
                    saved.rdx = 0;
                }
                Err(_) => {
                    saved.rax = EINVAL;
                    saved.rsi = 0;
                    saved.rdx = 0;
                }
            }
        }
        SYSCALL_CONSOLE_WRITE => {
            let length = match usize::try_from(saved.rsi) {
                Ok(value) if (1..=MAX_CONSOLE_WRITE).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let mut bytes = [0_u8; MAX_CONSOLE_WRITE];
            if unsafe {
                crate::usercopy::copy_from_user(&address_space, saved.rdi, &mut bytes[..length])
            }
            .is_err()
            {
                saved.rax = EFAULT;
                return frame;
            }
            match core::str::from_utf8(&bytes[..length]) {
                Ok(message) if crate::serial::write_str(message) => saved.rax = length as u64,
                _ => saved.rax = EINVAL,
            }
        }
        SYSCALL_CONSOLE_READ => {
            if saved.rsi != 1 {
                saved.rax = EINVAL;
                return frame;
            }
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            if address_space
                .validate_user_range(saved.rdi, 1, true, false)
                .is_err()
            {
                saved.rax = EFAULT;
                return frame;
            }
            match crate::keyboard::receive_byte().or_else(crate::serial::receive_byte) {
                Some(byte) => {
                    if unsafe { crate::usercopy::copy_to_user(&address_space, saved.rdi, &[byte]) }
                        .is_ok()
                    {
                        saved.rax = 1;
                    } else {
                        saved.rax = EFAULT;
                    }
                }
                None => saved.rax = EAGAIN,
            }
        }
        SYSCALL_FS_READ => {
            if !sawitos_filesystem_authorized() {
                saved.rax = EINVAL;
                return frame;
            }
            let path_length = match usize::try_from(saved.rsi) {
                Ok(value) if (1..=MAX_FS_PATH).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let capacity = match usize::try_from(saved.r8) {
                Ok(value) if (1..=MAX_FS_TRANSFER).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let mut path = [0_u8; MAX_FS_PATH];
            if unsafe {
                crate::usercopy::copy_from_user(&address_space, saved.rdi, &mut path[..path_length])
            }
            .is_err()
            {
                saved.rax = EFAULT;
                return frame;
            }
            let mut output = [0_u8; MAX_FS_TRANSFER];
            let mut file =
                match crate::vfs::open(&path[..path_length], crate::vfs::OpenFlags::READ_ONLY) {
                    Ok(value) => value,
                    Err(_) => {
                        saved.rax = EINVAL;
                        return frame;
                    }
                };
            let read_result = file.read(saved.rdx, &mut output[..capacity]);
            let close_result = file.close();
            let count = match (read_result, close_result) {
                (Ok(value), Ok(())) => value,
                _ => {
                    saved.rax = EAGAIN;
                    return frame;
                }
            };
            if count != 0
                && unsafe {
                    crate::usercopy::copy_to_user(&address_space, saved.rcx, &output[..count])
                }
                .is_err()
            {
                saved.rax = EFAULT;
                return frame;
            }
            saved.rax = count as u64;
        }
        SYSCALL_FS_WRITE => {
            if !sawitos_filesystem_authorized() {
                saved.rax = EINVAL;
                return frame;
            }
            let path_length = match usize::try_from(saved.rsi) {
                Ok(value) if (1..=MAX_FS_PATH).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let length = match usize::try_from(saved.r8) {
                Ok(value) if (1..=MAX_FS_TRANSFER).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let mut path = [0_u8; MAX_FS_PATH];
            let mut input = [0_u8; MAX_FS_TRANSFER];
            if unsafe {
                crate::usercopy::copy_from_user(&address_space, saved.rdi, &mut path[..path_length])
            }
            .is_err()
                || unsafe {
                    crate::usercopy::copy_from_user(&address_space, saved.rcx, &mut input[..length])
                }
                .is_err()
            {
                saved.rax = EFAULT;
                return frame;
            }
            let mut file = match crate::vfs::open(
                &path[..path_length],
                crate::vfs::OpenFlags {
                    read: true,
                    write: true,
                    create: true,
                    truncate: false,
                    append: false,
                },
            ) {
                Ok(value) => value,
                Err(_) => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let write_result = file.write(saved.rdx, &input[..length]);
            let close_result = file.close();
            match (write_result, close_result) {
                (Ok(count), Ok(())) => saved.rax = count as u64,
                _ => saved.rax = EAGAIN,
            }
        }
        SYSCALL_FS_TRUNCATE => {
            if !sawitos_filesystem_authorized() {
                saved.rax = EINVAL;
                return frame;
            }
            let path_length = match usize::try_from(saved.rsi) {
                Ok(value) if (1..=MAX_FS_PATH).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let mut path = [0_u8; MAX_FS_PATH];
            if unsafe {
                crate::usercopy::copy_from_user(&address_space, saved.rdi, &mut path[..path_length])
            }
            .is_err()
            {
                saved.rax = EFAULT;
                return frame;
            }
            let mut file = match crate::vfs::open(
                &path[..path_length],
                crate::vfs::OpenFlags {
                    read: false,
                    write: true,
                    create: true,
                    truncate: true,
                    append: false,
                },
            ) {
                Ok(value) => value,
                Err(_) => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            saved.rax = if file.close().is_ok() { 0 } else { EAGAIN };
        }
        SYSCALL_FS_APPEND => {
            if !sawitos_filesystem_authorized() {
                saved.rax = EINVAL;
                return frame;
            }
            let path_length = match usize::try_from(saved.rsi) {
                Ok(value) if (1..=MAX_FS_PATH).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let length = match usize::try_from(saved.r8) {
                Ok(value) if (1..=MAX_FS_TRANSFER).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let mut path = [0_u8; MAX_FS_PATH];
            let mut input = [0_u8; MAX_FS_TRANSFER];
            if unsafe {
                crate::usercopy::copy_from_user(&address_space, saved.rdi, &mut path[..path_length])
            }
            .is_err()
                || unsafe {
                    crate::usercopy::copy_from_user(&address_space, saved.rcx, &mut input[..length])
                }
                .is_err()
            {
                saved.rax = EFAULT;
                return frame;
            }
            let mut file = match crate::vfs::open(
                &path[..path_length],
                crate::vfs::OpenFlags {
                    read: false,
                    write: true,
                    create: true,
                    truncate: false,
                    append: true,
                },
            ) {
                Ok(value) => value,
                Err(_) => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let write_result = file.write(0, &input[..length]);
            let close_result = file.close();
            match (write_result, close_result) {
                (Ok(count), Ok(())) => saved.rax = count as u64,
                _ => saved.rax = EAGAIN,
            }
        }
        SYSCALL_FS_READDIR => {
            if !sawitos_filesystem_authorized() {
                saved.rax = EINVAL;
                return frame;
            }
            let path_length = match usize::try_from(saved.rsi) {
                Ok(value) if (1..=MAX_FS_PATH).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let capacity = match usize::try_from(saved.r8) {
                Ok(value) if (1..=255).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let mut path = [0_u8; MAX_FS_PATH];
            if unsafe {
                crate::usercopy::copy_from_user(&address_space, saved.rdi, &mut path[..path_length])
            }
            .is_err()
            {
                saved.rax = EFAULT;
                return frame;
            }
            let mut name = [0_u8; 255];
            let count = match crate::vfs::read_dir(
                &path[..path_length],
                saved.rdx as usize,
                &mut name[..capacity],
            ) {
                Ok(value) => value,
                Err(_) => {
                    saved.rax = EAGAIN;
                    return frame;
                }
            };
            if count != 0
                && unsafe {
                    crate::usercopy::copy_to_user(&address_space, saved.rcx, &name[..count])
                }
                .is_err()
            {
                saved.rax = EFAULT;
                return frame;
            }
            saved.rax = count as u64;
        }
        SYSCALL_FS_STAT => {
            if !sawitos_filesystem_authorized() {
                saved.rax = EINVAL;
                return frame;
            }
            let path_length = match usize::try_from(saved.rsi) {
                Ok(value) if (1..=MAX_FS_PATH).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let mut path = [0_u8; MAX_FS_PATH];
            if unsafe {
                crate::usercopy::copy_from_user(&address_space, saved.rdi, &mut path[..path_length])
            }
            .is_err()
            {
                saved.rax = EFAULT;
                return frame;
            }
            match crate::vfs::stat(&path[..path_length]) {
                Ok(metadata) => {
                    let directory = metadata.node_type == crate::vfs::NodeType::Directory;
                    saved.rax = metadata.size | if directory { 1_u64 << 62 } else { 0 };
                }
                Err(_) => saved.rax = EAGAIN,
            }
        }
        SYSCALL_FS_MKDIR | SYSCALL_FS_REMOVE => {
            if !sawitos_filesystem_authorized() {
                saved.rax = EINVAL;
                return frame;
            }
            let path_length = match usize::try_from(saved.rsi) {
                Ok(value) if (1..=MAX_FS_PATH).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let mut path = [0_u8; MAX_FS_PATH];
            if unsafe {
                crate::usercopy::copy_from_user(&address_space, saved.rdi, &mut path[..path_length])
            }
            .is_err()
            {
                saved.rax = EFAULT;
                return frame;
            }
            let result = if saved.rax == SYSCALL_FS_MKDIR {
                crate::vfs::create_dir(&path[..path_length])
            } else {
                crate::vfs::remove(&path[..path_length])
            };
            saved.rax = if result.is_ok() { 0 } else { EAGAIN };
        }
        SYSCALL_FS_RENAME => {
            if !sawitos_filesystem_authorized() {
                saved.rax = EINVAL;
                return frame;
            }
            let source_length = match usize::try_from(saved.rsi) {
                Ok(value) if (1..=MAX_FS_PATH).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let destination_length = match usize::try_from(saved.r8) {
                Ok(value) if (1..=MAX_FS_PATH).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let mut source = [0_u8; MAX_FS_PATH];
            let mut destination = [0_u8; MAX_FS_PATH];
            if unsafe {
                crate::usercopy::copy_from_user(
                    &address_space,
                    saved.rdi,
                    &mut source[..source_length],
                )
            }
            .is_err()
                || unsafe {
                    crate::usercopy::copy_from_user(
                        &address_space,
                        saved.rcx,
                        &mut destination[..destination_length],
                    )
                }
                .is_err()
            {
                saved.rax = EFAULT;
                return frame;
            }
            saved.rax =
                if crate::vfs::rename(&source[..source_length], &destination[..destination_length])
                    .is_ok()
                {
                    0
                } else {
                    EAGAIN
                };
        }
        SYSCALL_NET_HTTP_GET => {
            if !sawitos_filesystem_authorized() {
                saved.rax = EINVAL;
                return frame;
            }
            let url_length = match usize::try_from(saved.rsi) {
                Ok(value) if (1..=MAX_NET_URL).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let capacity = match usize::try_from(saved.rcx) {
                Ok(value) if (1..=MAX_NET_PAGE).contains(&value) => value,
                _ => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let mut url = [0_u8; MAX_NET_URL];
            if unsafe {
                crate::usercopy::copy_from_user(&address_space, saved.rdi, &mut url[..url_length])
            }
            .is_err()
            {
                saved.rax = EFAULT;
                return frame;
            }
            let mut html = [0_u8; 8192];
            let html_length = match crate::kidang::fetch_http(&url[..url_length], &mut html) {
                Ok(value) => value,
                Err(_) => {
                    saved.rax = EAGAIN;
                    return frame;
                }
            };
            let mut page = [0_u8; MAX_NET_PAGE];
            let page_length =
                match crate::kidang::html_to_text(&html[..html_length], &mut page[..capacity]) {
                    Ok(value) => value,
                    Err(_) => {
                        saved.rax = EMSGSIZE;
                        return frame;
                    }
                };
            if unsafe {
                crate::usercopy::copy_to_user(&address_space, saved.rdx, &page[..page_length])
            }
            .is_err()
            {
                saved.rax = EFAULT;
                return frame;
            }
            crate::display::show_browser_page(&url[..url_length], &page[..page_length]);
            saved.rax = page_length as u64;
        }
        SYSCALL_DRIVER_BLOCK_REQUEST => {
            let task_id = match crate::scheduler::current_task_id() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let address_space = match crate::scheduler::current_task_address_space() {
                Some(value) => value,
                None => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let mut request_bytes = [0_u8; crate::driver_protocol::DRIVER_REQUEST_SIZE];
            // SAFETY: The current task and its mappings remain live for this
            // syscall; usercopy validates the complete request range.
            if unsafe {
                crate::usercopy::copy_from_user(&address_space, saved.rdi, &mut request_bytes)
            }
            .is_err()
            {
                saved.rax = EFAULT;
                return frame;
            }
            let request = match crate::driver_protocol::DriverRequest::decode(&request_bytes) {
                Ok(value) => value,
                Err(_) => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let operation = match request.validate() {
                Ok(value) => value,
                Err(_) => {
                    saved.rax = EINVAL;
                    return frame;
                }
            };
            let length = request.buffer_length as usize;
            if !matches!(
                operation,
                crate::driver_protocol::DriverOperation::Read
                    | crate::driver_protocol::DriverOperation::Write
            ) || length == 0
                || length > crate::driver_protocol::MAX_DRIVER_TRANSFER as usize
            {
                saved.rax = ENOSYS;
                return frame;
            }

            let mut staging = [0_u8; crate::driver_protocol::MAX_DRIVER_TRANSFER as usize];
            if operation == crate::driver_protocol::DriverOperation::Write {
                // SAFETY: The request is bound to the current address space and
                // the exact transfer range is checked by usercopy.
                if unsafe {
                    crate::usercopy::copy_from_user(
                        &address_space,
                        request.buffer_address,
                        &mut staging[..length],
                    )
                }
                .is_err()
                {
                    saved.rax = EFAULT;
                    return frame;
                }
            }

            let response = match crate::device_broker::dispatch_block_request(
                task_id,
                &request_bytes,
                &mut staging[..length],
            ) {
                Ok(value) => value,
                Err(crate::device_broker::BrokerError::Capability(_))
                | Err(crate::device_broker::BrokerError::InvalidCapability)
                | Err(crate::device_broker::BrokerError::InvalidDevice)
                | Err(crate::device_broker::BrokerError::DeviceNotBound) => {
                    saved.rax = EINVAL;
                    return frame;
                }
                Err(_) => {
                    saved.rax = EAGAIN;
                    return frame;
                }
            };

            if operation == crate::driver_protocol::DriverOperation::Read {
                // SAFETY: The destination range is checked by usercopy; the
                // task's address space cannot be reclaimed during this syscall.
                if unsafe {
                    crate::usercopy::copy_to_user(
                        &address_space,
                        request.buffer_address,
                        &staging[..length],
                    )
                }
                .is_err()
                {
                    saved.rax = EFAULT;
                    return frame;
                }
            }
            saved.rax = u64::from(response.bytes_transferred);
            saved.rdx = response.request_id;
        }
        _ => {
            saved.rax = ENOSYS;
        }
    }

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
