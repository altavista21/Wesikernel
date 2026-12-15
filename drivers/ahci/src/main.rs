#![no_std]
#![no_main]

//! First standalone Ring 3 AHCI-driver image.
//! This bootstrap verifies the syscall ABI only; it does not access hardware.

use core::arch::asm;
use core::panic::PanicInfo;

const SYSCALL_PING: u64 = 0;
const SYSCALL_ABI_VERSION: u64 = 1;
const SYSCALL_EXIT: u64 = 6;
const PING_MAGIC: u64 = 0x5753_494b;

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

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    let abi_version = syscall0(SYSCALL_ABI_VERSION);
    let ping = syscall0(SYSCALL_PING);
    if abi_version != SYSCALL_ABI_VERSION || ping != PING_MAGIC {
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
