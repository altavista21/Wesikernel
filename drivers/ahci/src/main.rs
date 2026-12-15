#![no_std]
#![no_main]

//! Ring 3 AHCI block-service client.
//! Hardware access stays behind the kernel broker; this task submits a
//! capability-checked block read through syscall 10 and never receives MMIO/DMA.

use core::arch::asm;
use core::panic::PanicInfo;
use core::ptr;

const SYSCALL_PING: u64 = 0;
const SYSCALL_ABI_VERSION: u64 = 1;
const SYSCALL_EXIT: u64 = 6;
const SYSCALL_DRIVER_BLOCK_REQUEST: u64 = 10;
const PING_MAGIC: u64 = 0x5753_494b;
const REQUEST_ADDRESS: u64 = 0x0060_0000;
const EXPECTED_TRANSFER: u64 = 512;
const EXPECTED_REQUEST_ID: u64 = 1;
const OPERATION_READ: u16 = 1;
const OPERATION_WRITE: u16 = 2;
const SYSCALL_EINVAL: u64 = (-22_i64) as u64;

#[inline(always)]
fn syscall0(number: u64) -> u64 {
    let result: u64;
    // SAFETY: int 0x80 is the kernel's documented Ring 3 syscall gate.
    unsafe {
        asm!(
            "int 0x80",
            inlateout("rax") number => result,
            lateout("rsi") _,
            lateout("rdx") _,
            options(nostack)
        );
    }
    result
}

#[inline(always)]
fn submit_block_request(request_address: u64) -> (u64, u64) {
    let result: u64;
    let request_id: u64;
    // SAFETY: The request resides in a mapped user page. The kernel validates
    // the complete request and data-buffer ranges before broker dispatch.
    unsafe {
        asm!(
            "int 0x80",
            inlateout("rax") SYSCALL_DRIVER_BLOCK_REQUEST => result,
            in("rdi") request_address,
            lateout("rsi") _,
            lateout("rdx") request_id,
            options(nostack)
        );
    }
    (result, request_id)
}

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    let abi_version = syscall0(SYSCALL_ABI_VERSION);
    let ping = syscall0(SYSCALL_PING);
    if abi_version != SYSCALL_ABI_VERSION || ping != PING_MAGIC {
        loop {
            core::hint::spin_loop();
        }
    }

    // A READ-only capability must reject a write through the actual Ring 3 syscall path.
    // SAFETY: REQUEST_ADDRESS is the writable user request page mapped for this task.
    unsafe {
        ptr::write_volatile((REQUEST_ADDRESS + 2) as *mut u16, OPERATION_WRITE);
    }
    let (write_result, _) = submit_block_request(REQUEST_ADDRESS);
    if write_result != SYSCALL_EINVAL {
        loop {
            core::hint::spin_loop();
        }
    }

    // SAFETY: The same user-owned request page remains mapped and writable.
    unsafe {
        ptr::write_volatile((REQUEST_ADDRESS + 2) as *mut u16, OPERATION_READ);
    }
    let (transferred, request_id) = submit_block_request(REQUEST_ADDRESS);
    if transferred != EXPECTED_TRANSFER || request_id != EXPECTED_REQUEST_ID {
        loop {
            core::hint::spin_loop();
        }
    }

    let _ = syscall0(SYSCALL_EXIT);
    loop {
        core::hint::spin_loop();
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
