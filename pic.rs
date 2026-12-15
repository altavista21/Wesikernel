use core::arch::asm;

const PIC1_COMMAND: u16 = 0x20;
const PIC1_DATA: u16 = 0x21;
const PIC2_COMMAND: u16 = 0xa0;
const PIC2_DATA: u16 = 0xa1;
const PIC1_VECTOR_OFFSET: u8 = 0x20;
const PIC2_VECTOR_OFFSET: u8 = 0x28;
const PIC_EOI: u8 = 0x20;
const PIC_READ_ISR: u8 = 0x0b;
const PIC_MASK_ALL: u8 = 0xff;

/// Errors returned by the legacy 8259 PIC interface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PicError {
    InvalidIrq,
}

/// Remaps both 8259 PICs and masks every IRQ line.
///
/// The caller must have disabled CPU interrupts before initialization.
/// IRQ delivery remains disabled until individual handlers are installed.
pub fn initialize() {
    // SAFETY: The caller disables CPU interrupts; these are the standard legacy PIC ports.
    unsafe {
        outb(PIC1_DATA, PIC_MASK_ALL);
        outb(PIC2_DATA, PIC_MASK_ALL);

        outb(PIC1_COMMAND, 0x11);
        io_wait();
        outb(PIC2_COMMAND, 0x11);
        io_wait();

        outb(PIC1_DATA, PIC1_VECTOR_OFFSET);
        io_wait();
        outb(PIC2_DATA, PIC2_VECTOR_OFFSET);
        io_wait();

        outb(PIC1_DATA, 0x04);
        io_wait();
        outb(PIC2_DATA, 0x02);
        io_wait();

        outb(PIC1_DATA, 0x01);
        io_wait();
        outb(PIC2_DATA, 0x01);
        io_wait();

        outb(PIC1_DATA, PIC_MASK_ALL);
        outb(PIC2_DATA, PIC_MASK_ALL);
    }
}

/// Masks or unmasks one legacy IRQ line without changing other mask bits.
pub fn set_irq_mask(irq: u8, masked: bool) -> Result<(), PicError> {
    if irq >= 16 {
        return Err(PicError::InvalidIrq);
    }

    // SAFETY: The selected PIC data port is valid and the mask is read-modify-written.
    unsafe {
        let (port, bit) = if irq < 8 {
            (PIC1_DATA, irq)
        } else {
            (PIC2_DATA, irq - 8)
        };
        let current = inb(port);
        let mask = 1u8 << bit;
        let updated = if masked {
            current | mask
        } else {
            current & !mask
        };
        outb(port, updated);
    }

    Ok(())
}

/// Returns the currently programmed mask for IRQs 0-7 and 8-15.
pub fn irq_masks() -> (u8, u8) {
    // SAFETY: Reading both PIC data ports returns their interrupt masks.
    unsafe { (inb(PIC1_DATA), inb(PIC2_DATA)) }
}

/// Sends the required EOI for a real IRQ.
///
/// Returns false for an invalid IRQ or a spurious IRQ 7/15.
pub fn end_of_interrupt(irq: u8) -> bool {
    if irq >= 16 {
        return false;
    }

    // SAFETY: OCW3 selects the in-service register on the selected PIC.
    if irq == 7 && unsafe { read_isr(PIC1_COMMAND) } & (1 << 7) == 0 {
        return false;
    }

    if irq == 15 && unsafe { read_isr(PIC2_COMMAND) } & (1 << 7) == 0 {
        // A spurious IRQ 15 was acknowledged by the master cascade only.
        // SAFETY: The master PIC accepts a non-specific EOI command.
        unsafe {
            outb(PIC1_COMMAND, PIC_EOI);
        }
        return false;
    }

    // SAFETY: Slave IRQs require EOI to the slave first, then the master cascade.
    unsafe {
        if irq >= 8 {
            outb(PIC2_COMMAND, PIC_EOI);
        }
        outb(PIC1_COMMAND, PIC_EOI);
    }
    true
}

unsafe fn read_isr(command_port: u16) -> u8 {
    // SAFETY: OCW3 0x0b selects ISR reads; the following IN reads that PIC's ISR.
    unsafe {
        outb(command_port, PIC_READ_ISR);
        inb(command_port)
    }
}

unsafe fn io_wait() {
    // SAFETY: Port 0x80 is traditionally used for a short legacy I/O delay.
    unsafe {
        outb(0x80, 0);
    }
}

unsafe fn outb(port: u16, value: u8) {
    // SAFETY: The caller supplies a valid x86 I/O port and byte value.
    unsafe {
        asm!(
            "out dx, al",
            in("dx") port,
            in("al") value,
            options(nomem, nostack, preserves_flags)
        );
    }
}

unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: The caller supplies a valid x86 I/O port.
    unsafe {
        asm!(
            "in al, dx",
            in("dx") port,
            out("al") value,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}
