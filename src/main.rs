#![no_std]
#![no_main]

mod gdt;
mod hhdm;
mod idt;
mod memory;
mod pmm;
mod vmm;

use core::arch::asm;
use core::panic::PanicInfo;

const LIMINE_REQUESTS_START: [u64; 4] = [
    0xf6b8_f4b3_9de7_d1ae,
    0xfab9_1a69_40fc_b9cf,
    0x785c_6ed0_15d3_e316,
    0x181e_920a_7852_b9d9,
];

const LIMINE_REQUESTS_END: [u64; 2] = [0xadc0_e053_1bb1_0d03, 0x9572_709f_3176_4c62];

#[used]
#[unsafe(link_section = ".limine_requests_start")]
static REQUESTS_START_MARKER: [u64; 4] = LIMINE_REQUESTS_START;

#[used]
#[unsafe(link_section = ".limine_requests")]
static mut BASE_REVISION: [u64; 3] = [0xf956_2b2d_5c95_a6c8, 0x6a7b_3849_4453_6bdc, 6];

#[used]
#[unsafe(link_section = ".limine_requests_end")]
static REQUESTS_END_MARKER: [u64; 2] = LIMINE_REQUESTS_END;

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    disable_interrupts();

    // SAFETY: Limine updates the base-revision tag before transferring control.
    let loaded_revision = unsafe {
        core::ptr::addr_of!(BASE_REVISION)
            .cast::<u64>()
            .add(2)
            .read_volatile()
    };

    if loaded_revision != 0 {
        halt_forever();
    }

    gdt::initialize();
    idt::initialize();

    if memory::initialize().is_err() {
        halt_forever();
    }

    if hhdm::initialize().is_err() {
        halt_forever();
    }

    if pmm::initialize().is_err() {
        halt_forever();
    }

    if vmm::initialize().is_err() {
        halt_forever();
    }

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
