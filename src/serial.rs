use core::arch::asm;
use core::fmt;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, Ordering};

const COM1: u16 = 0x3f8;
const DATA: u16 = COM1;
const INTERRUPT_ENABLE: u16 = COM1 + 1;
const FIFO_CONTROL: u16 = COM1 + 2;
const LINE_CONTROL: u16 = COM1 + 3;
const MODEM_CONTROL: u16 = COM1 + 4;
const LINE_STATUS: u16 = COM1 + 5;
const DATA_READY: u8 = 1 << 0;
const TRANSMITTER_EMPTY: u8 = 1 << 5;
const UART_TIMEOUT: u32 = 1_000_000;

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static WRITE_LOCK: AtomicBool = AtomicBool::new(false);

struct SerialLock {
    restore_interrupts: bool,
}

impl Drop for SerialLock {
    fn drop(&mut self) {
        WRITE_LOCK.store(false, Ordering::Release);

        if self.restore_interrupts {
            // SAFETY: Interrupts were enabled before this guard disabled them.
            unsafe {
                asm!("sti", options(nomem, nostack));
            }
        }
    }
}

fn acquire_write_lock() -> SerialLock {
    // SAFETY: Save IF and disable local interrupts to prevent same-CPU UART lock re-entry.
    let flags = unsafe {
        let value: u64;
        asm!("pushfq", "pop {}", "cli", out(reg) value);
        value
    };

    while WRITE_LOCK
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        spin_loop();
    }

    SerialLock {
        restore_interrupts: flags & (1 << 9) != 0,
    }
}

/// Initializes COM1 as an 115200 baud, 8-N-1 serial port.
pub fn initialize() -> bool {
    // SAFETY: COM1 is the conventional legacy UART I/O port range on x86 PCs.
    unsafe {
        outb(INTERRUPT_ENABLE, 0x00);
        outb(LINE_CONTROL, 0x80);
        outb(DATA, 0x01);
        outb(INTERRUPT_ENABLE, 0x00);
        outb(LINE_CONTROL, 0x03);
        outb(FIFO_CONTROL, 0xc7);
        outb(MODEM_CONTROL, 0x0b);
    }

    let ready = wait_transmitter_ready();
    INITIALIZED.store(ready, Ordering::Release);
    ready
}

/// Writes a string to COM1. Returns false if the UART is unavailable.
pub fn write_str(message: &str) -> bool {
    crate::display::write_str(message);
    if !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }

    let _guard = acquire_write_lock();
    for byte in message.bytes() {
        if byte == b'\n' && !write_byte(b'\r') {
            return false;
        }
        if !write_byte(byte) {
            return false;
        }
    }
    true
}

/// Writes one complete line to COM1.
pub fn write_line(message: &str) -> bool {
    write_str(message) && write_str("\n")
}

/// Writes diagnostic text without taking the normal UART lock.
///
/// Only use from fatal exception paths where the interrupted context may own the lock.
pub fn write_emergency(message: &str) -> bool {
    if !INITIALIZED.load(Ordering::Acquire) {
        return false;
    }

    for byte in message.bytes() {
        if byte == b'\n' && !write_byte(b'\r') {
            return false;
        }
        if !write_byte(byte) {
            return false;
        }
    }
    true
}

pub struct EmergencyWriter;

impl fmt::Write for EmergencyWriter {
    fn write_str(&mut self, message: &str) -> fmt::Result {
        if write_emergency(message) {
            Ok(())
        } else {
            Err(fmt::Error)
        }
    }
}

pub struct SerialWriter;

impl fmt::Write for SerialWriter {
    fn write_str(&mut self, message: &str) -> fmt::Result {
        if write_str(message) {
            Ok(())
        } else {
            Err(fmt::Error)
        }
    }
}

fn write_byte(value: u8) -> bool {
    if !wait_transmitter_ready() {
        return false;
    }

    // SAFETY: The UART data register accepts one byte when the transmitter is empty.
    unsafe {
        outb(DATA, value);
    }
    true
}

fn wait_transmitter_ready() -> bool {
    for _ in 0..UART_TIMEOUT {
        // SAFETY: Reading the COM1 line-status register is a valid UART I/O operation.
        let status = unsafe { inb(LINE_STATUS) };
        if status & TRANSMITTER_EMPTY != 0 {
            return true;
        }
        spin_loop();
    }
    false
}

#[allow(dead_code)]
pub fn receive_byte() -> Option<u8> {
    for _ in 0..UART_TIMEOUT {
        // SAFETY: Reading the COM1 line-status register is a valid UART I/O operation.
        let status = unsafe { inb(LINE_STATUS) };
        if status & DATA_READY != 0 {
            // SAFETY: DATA_READY indicates that the UART data register contains a byte.
            return Some(unsafe { inb(DATA) });
        }
        spin_loop();
    }
    None
}

unsafe fn outb(port: u16, value: u8) {
    // SAFETY: The caller supplies a valid x86 I/O port and byte value.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags));
    }
}

unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: The caller supplies a valid x86 I/O port.
    unsafe {
        asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack, preserves_flags));
    }
    value
}
