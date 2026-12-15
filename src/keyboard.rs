//! Polled PS/2 keyboard input for the initial SawitOS console.
//!
//! Uses controller output-buffer polling so the first console can accept a
//! physical keyboard without depending on an interrupt-routing setup.

use core::arch::asm;
use core::sync::atomic::{AtomicBool, Ordering};

const STATUS_PORT: u16 = 0x64;
const DATA_PORT: u16 = 0x60;
const OUTPUT_FULL: u8 = 1;
const SHIFT: AtomicBool = AtomicBool::new(false);
const CAPS_LOCK: AtomicBool = AtomicBool::new(false);

/// Returns one translated ASCII byte when a PS/2 key is waiting.
pub fn receive_byte() -> Option<u8> {
    for _ in 0..100_000 {
        // SAFETY: 0x64 and 0x60 are the legacy PS/2 controller status/data ports.
        let status = unsafe { inb(STATUS_PORT) };
        if status & OUTPUT_FULL == 0 {
            core::hint::spin_loop();
            continue;
        }
        // SAFETY: OUTPUT_FULL indicates that the controller data port is readable.
        let scan = unsafe { inb(DATA_PORT) };
        if scan == 0xe0 || scan == 0xe1 {
            continue;
        }
        if scan & 0x80 != 0 {
            let key = scan & 0x7f;
            if key == 0x2a || key == 0x36 {
                SHIFT.store(false, Ordering::Release);
            }
            continue;
        }
        if scan == 0x2a || scan == 0x36 {
            SHIFT.store(true, Ordering::Release);
            continue;
        }
        if scan == 0x3a {
            CAPS_LOCK.fetch_xor(true, Ordering::AcqRel);
            continue;
        }
        let shifted = SHIFT.load(Ordering::Acquire);
        let caps = CAPS_LOCK.load(Ordering::Acquire);
        let byte = translate(scan, shifted, caps);
        if byte != 0 {
            return Some(byte);
        }
    }
    None
}

fn translate(scan: u8, shifted: bool, caps: bool) -> u8 {
    let (normal, upper) = match scan {
        0x02 => (b'1', b'!'),
        0x03 => (b'2', b'@'),
        0x04 => (b'3', b'#'),
        0x05 => (b'4', b'$'),
        0x06 => (b'5', b'%'),
        0x07 => (b'6', b'^'),
        0x08 => (b'7', b'&'),
        0x09 => (b'8', b'*'),
        0x0a => (b'9', b'('),
        0x0b => (b'0', b')'),
        0x0c => (b'-', b'_'),
        0x0d => (b'=', b'+'),
        0x0e => (8, 8),
        0x0f => (b'\\t', b'\\t'),
        0x10 => (b'q', b'Q'),
        0x11 => (b'w', b'W'),
        0x12 => (b'e', b'E'),
        0x13 => (b'r', b'R'),
        0x14 => (b't', b'T'),
        0x15 => (b'y', b'Y'),
        0x16 => (b'u', b'U'),
        0x17 => (b'i', b'I'),
        0x18 => (b'o', b'O'),
        0x19 => (b'p', b'P'),
        0x1a => (b'[', b'{'),
        0x1b => (b']', b'}'),
        0x1c => (b'\\n', b'\\n'),
        0x1e => (b'a', b'A'),
        0x1f => (b's', b'S'),
        0x20 => (b'd', b'D'),
        0x21 => (b'f', b'F'),
        0x22 => (b'g', b'G'),
        0x23 => (b'h', b'H'),
        0x24 => (b'j', b'J'),
        0x25 => (b'k', b'K'),
        0x26 => (b'l', b'L'),
        0x27 => (b';', b':'),
        0x28 => (b'\\'', b'"'),
        0x29 => (b'`', b'~'),
        0x2b => (b'\\\\', b'|'),
        0x2c => (b'z', b'Z'),
        0x2d => (b'x', b'X'),
        0x2e => (b'c', b'C'),
        0x2f => (b'v', b'V'),
        0x30 => (b'b', b'B'),
        0x31 => (b'n', b'N'),
        0x32 => (b'm', b'M'),
        0x33 => (b',', b'<'),
        0x34 => (b'.', b'>'),
        0x35 => (b'/', b'?'),
        0x39 => (b' ', b' '),
        _ => (0, 0),
    };
    if normal.is_ascii_lowercase() {
        if shifted ^ caps { upper } else { normal }
    } else if shifted {
        upper
    } else {
        normal
    }
}

unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: Caller uses only the legacy PS/2 controller ports.
    unsafe {
        asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack, preserves_flags));
    }
    value
}
