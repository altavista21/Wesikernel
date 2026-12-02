#![no_std]
#![no_main]

use core::arch::asm;
use core::panic::PanicInfo;

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    disable_interrupts();
    halt_forever()
}

#[inline]
fn disable_interrupts() {
    // SAFETY: CLI disables maskable interrupts on the current CPU.
    unsafe {
        asm!("cli", options(nomem, nostack));
    }
}

#[inline]
fn halt_forever() -> ! {
    loop {
        // SAFETY: HLT halts the current CPU until an interrupt or reset.
        unsafe {
            asm!("hlt", options(nomem, nostack));
        }
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    disable_interrupts();
    halt_forever()
}
