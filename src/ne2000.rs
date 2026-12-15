//! Polling NE2000/RTL8029-compatible PCI Ethernet driver.
//! Uses the chipset's remote-DMA PIO engine, so PCI bus mastering stays disabled.

use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, Ordering};

use crate::pci::{self, BarKind, PciDevice};

const CR: u16 = 0x00;
const PSTART: u16 = 0x01;
const PSTOP: u16 = 0x02;
const BNRY: u16 = 0x03;
const TPSR: u16 = 0x04;
const TBCR0: u16 = 0x05;
const TBCR1: u16 = 0x06;
const ISR: u16 = 0x07;
const RSAR0: u16 = 0x08;
const RSAR1: u16 = 0x09;
const RBCR0: u16 = 0x0a;
const RBCR1: u16 = 0x0b;
const RCR: u16 = 0x0c;
const TCR: u16 = 0x0d;
const DCR: u16 = 0x0e;
const IMR: u16 = 0x0f;
const DATA: u16 = 0x10;
const RESET: u16 = 0x1f;

const ISR_RDC: u8 = 1 << 6;
const ISR_PTX: u8 = 1 << 1;
const ISR_TXE: u8 = 1 << 3;
const ISR_PRX: u8 = 1;
const RX_START_PAGE: u8 = 0x46;
const RX_STOP_PAGE: u8 = 0x80;
const TX_START_PAGE: u8 = 0x40;
const MAX_FRAME: usize = 1518;

static IO_BASE: AtomicU16 = AtomicU16::new(0);
static INITIALIZED: AtomicBool = AtomicBool::new(false);
static LOCKED: AtomicBool = AtomicBool::new(false);
static MAC: [AtomicU8; 6] = [const { AtomicU8::new(0) }; 6];
static CURRENT_PAGE: AtomicU8 = AtomicU8::new(RX_START_PAGE + 1);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ne2000Error {
    UnsupportedDevice,
    MissingIoBar,
    InvalidIoBar,
    Pci,
    ResetTimeout,
    RemoteDmaTimeout,
    TransmitTimeout,
    DeviceNotReady,
    InvalidFrame,
    BufferTooSmall,
}

struct Guard;

impl Guard {
    fn acquire() -> Self {
        while LOCKED
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        LOCKED.store(false, Ordering::Release);
    }
}

#[inline]
unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: Caller supplies a valid legacy NE2000 I/O register port.
    unsafe {
        asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack, preserves_flags));
    }
    value
}
#[inline]
unsafe fn outb(port: u16, value: u8) {
    // SAFETY: Caller supplies a valid legacy NE2000 I/O register port.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags));
    }
}
#[inline]
unsafe fn inw(port: u16) -> u16 {
    let value: u16;
    // SAFETY: Caller supplies the NE2000 data port.
    unsafe {
        asm!("in ax, dx", in("dx") port, out("ax") value, options(nomem, nostack, preserves_flags));
    }
    value
}
#[inline]
unsafe fn outw(port: u16, value: u16) {
    // SAFETY: Caller supplies the NE2000 data port.
    unsafe {
        asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack, preserves_flags));
    }
}

fn port(register: u16) -> u16 {
    IO_BASE.load(Ordering::Acquire).saturating_add(register)
}

fn write_register(register: u16, value: u8) {
    // SAFETY: IO_BASE is published only after validating an I/O BAR.
    unsafe { outb(port(register), value) };
}
fn read_register(register: u16) -> u8 {
    // SAFETY: IO_BASE is published only after validating an I/O BAR.
    unsafe { inb(port(register)) }
}

fn wait_interrupt(mask: u8) -> bool {
    for _ in 0..2_000_000 {
        if read_register(ISR) & mask != 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

fn remote_read(address: u16, output: &mut [u8]) -> Result<(), Ne2000Error> {
    if output.is_empty() || output.len() > u16::MAX as usize {
        return Err(Ne2000Error::InvalidFrame);
    }
    write_register(CR, 0x22);
    write_register(ISR, ISR_RDC);
    write_register(RSAR0, address as u8);
    write_register(RSAR1, (address >> 8) as u8);
    write_register(RBCR0, output.len() as u8);
    write_register(RBCR1, (output.len() >> 8) as u8);
    write_register(CR, 0x0a);
    let mut offset = 0;
    while offset < output.len() {
        // SAFETY: Remote DMA is active and the data register is ready for a word.
        let word = unsafe { inw(port(DATA)) }.to_le_bytes();
        output[offset] = word[0];
        if offset + 1 < output.len() {
            output[offset + 1] = word[1];
        }
        offset += 2;
    }
    if !wait_interrupt(ISR_RDC) {
        return Err(Ne2000Error::RemoteDmaTimeout);
    }
    write_register(ISR, ISR_RDC);
    Ok(())
}

fn remote_write(address: u16, input: &[u8]) -> Result<(), Ne2000Error> {
    if input.is_empty() || input.len() > u16::MAX as usize {
        return Err(Ne2000Error::InvalidFrame);
    }
    write_register(CR, 0x22);
    write_register(ISR, ISR_RDC);
    write_register(RSAR0, address as u8);
    write_register(RSAR1, (address >> 8) as u8);
    write_register(RBCR0, input.len() as u8);
    write_register(RBCR1, (input.len() >> 8) as u8);
    write_register(CR, 0x12);
    for pair in input.chunks(2) {
        let word = u16::from_le_bytes([pair[0], *pair.get(1).unwrap_or(&0)]);
        // SAFETY: Remote DMA is active and the data register accepts a word.
        unsafe { outw(port(DATA), word) };
    }
    if !wait_interrupt(ISR_RDC) {
        return Err(Ne2000Error::RemoteDmaTimeout);
    }
    write_register(ISR, ISR_RDC);
    Ok(())
}

/// Matches an NE2000-compatible PCI NIC and initializes its PIO datapath.
/// Supported IDs include Realtek RTL8029 (10ec:8029) and Winbond 89C940 (1050:0940).
pub fn probe(device: &PciDevice) -> Result<bool, Ne2000Error> {
    if device.class_code != 0x02 || device.subclass != 0x00 {
        return Ok(false);
    }
    let supported = (device.vendor_id == 0x10ec && device.device_id == 0x8029)
        || (device.vendor_id == 0x1050 && device.device_id == 0x0940);
    if !supported {
        return Ok(false);
    }
    if INITIALIZED.load(Ordering::Acquire) {
        return Ok(true);
    }
    let bar = pci::read_bar(device, 0).ok_or(Ne2000Error::MissingIoBar)?;
    let base = match bar.kind {
        BarKind::Io => u16::try_from(bar.base).map_err(|_| Ne2000Error::InvalidIoBar)?,
        _ => return Err(Ne2000Error::InvalidIoBar),
    };
    if base < 0x100 || base > 0xff00 {
        return Err(Ne2000Error::InvalidIoBar);
    }
    pci::enable_decoding(device.address, true, false).map_err(|_| Ne2000Error::Pci)?;
    IO_BASE.store(base, Ordering::Release);

    // Reset through the chipset reset port, then wait for the reset-complete ISR bit.
    let reset_value = read_register(RESET);
    write_register(RESET, reset_value);
    if !wait_interrupt(0x80) {
        IO_BASE.store(0, Ordering::Release);
        return Err(Ne2000Error::ResetTimeout);
    }
    write_register(ISR, 0xff);
    write_register(CR, 0x21);
    write_register(DCR, 0x49); // 16-bit transfers, FIFO threshold 8, normal byte order.
    write_register(RBCR0, 0);
    write_register(RBCR1, 0);
    write_register(RCR, 0x20); // Monitor mode during setup.
    write_register(TCR, 0x02); // Internal loopback while configuring.
    write_register(PSTART, RX_START_PAGE);
    write_register(PSTOP, RX_STOP_PAGE);
    write_register(BNRY, RX_START_PAGE);
    write_register(TPSR, TX_START_PAGE);
    write_register(IMR, 0);

    // Read the PROM through remote DMA. RTL8029 exposes each PROM byte twice.
    let mut prom = [0_u8; 32];
    remote_read(0, &mut prom)?;
    for index in 0..6 {
        MAC[index].store(prom[index * 2], Ordering::Relaxed);
    }

    // Program station address and multicast filter on register page 1.
    write_register(CR, 0x61);
    for index in 0..6 {
        write_register(1 + index as u16, MAC[index].load(Ordering::Relaxed));
    }
    for index in 0..8 {
        write_register(8 + index as u16, 0);
    }
    let initial_page = RX_START_PAGE + 1;
    write_register(7, initial_page);
    CURRENT_PAGE.store(initial_page, Ordering::Release);

    // Return to page 0, start receiver and transmitter, accept unicast+broadcast.
    write_register(CR, 0x22);
    write_register(BNRY, RX_START_PAGE);
    write_register(TCR, 0);
    write_register(RCR, 0x06);
    write_register(ISR, 0xff);
    write_register(IMR, ISR_PRX | ISR_PTX | ISR_TXE);
    INITIALIZED.store(true, Ordering::Release);
    Ok(true)
}

/// Returns the station MAC address when the NIC has been initialized.
pub fn mac_address() -> Option<[u8; 6]> {
    if !INITIALIZED.load(Ordering::Acquire) {
        return None;
    }
    Some(core::array::from_fn(|index| {
        MAC[index].load(Ordering::Acquire)
    }))
}

/// Transmits one Ethernet frame using the NE2000 remote-DMA engine.
pub fn transmit(frame: &[u8]) -> Result<(), Ne2000Error> {
    if !INITIALIZED.load(Ordering::Acquire) {
        return Err(Ne2000Error::DeviceNotReady);
    }
    if frame.len() < 14 || frame.len() > MAX_FRAME {
        return Err(Ne2000Error::InvalidFrame);
    }
    let _guard = Guard::acquire();
    let mut packet = [0_u8; MAX_FRAME];
    let length = frame.len().max(60);
    packet[..frame.len()].copy_from_slice(frame);
    remote_write(u16::from(TX_START_PAGE) << 8, &packet[..length])?;
    write_register(TBCR0, length as u8);
    write_register(TBCR1, (length >> 8) as u8);
    write_register(ISR, ISR_PTX | ISR_TXE);
    write_register(CR, 0x26);
    if !wait_interrupt(ISR_PTX | ISR_TXE) {
        return Err(Ne2000Error::TransmitTimeout);
    }
    let status = read_register(ISR);
    write_register(ISR, ISR_PTX | ISR_TXE);
    if status & ISR_TXE != 0 {
        Err(Ne2000Error::TransmitTimeout)
    } else {
        Ok(())
    }
}

fn ring_read(page: u8, offset: u8, output: &mut [u8]) -> Result<(), Ne2000Error> {
    let mut address = (u16::from(page) << 8) | u16::from(offset);
    let mut copied = 0;
    while copied < output.len() {
        let page_end = u16::from(RX_STOP_PAGE) << 8;
        if address >= page_end {
            address = u16::from(RX_START_PAGE) << 8;
        }
        let until_wrap = (page_end - address) as usize;
        let count = (output.len() - copied).min(until_wrap);
        remote_read(address, &mut output[copied..copied + count])?;
        copied += count;
        address = address.saturating_add(count as u16);
    }
    Ok(())
}

/// Polls and copies one received Ethernet frame into the caller's buffer.
pub fn receive(output: &mut [u8]) -> Result<Option<usize>, Ne2000Error> {
    if !INITIALIZED.load(Ordering::Acquire) {
        return Err(Ne2000Error::DeviceNotReady);
    }
    let _guard = Guard::acquire();
    // CURR is a hardware-owned register on page 1. Never trust a cached
    // software copy: the NIC advances CURR asynchronously as frames arrive.
    write_register(CR, 0x62);
    let current = read_register(7);
    write_register(CR, 0x22);
    if !(RX_START_PAGE + 1..RX_STOP_PAGE).contains(&current) {
        return Err(Ne2000Error::InvalidFrame);
    }
    CURRENT_PAGE.store(current, Ordering::Release);
    let boundary = read_register(BNRY);
    let next_boundary = if boundary + 1 >= RX_STOP_PAGE {
        RX_START_PAGE
    } else {
        boundary + 1
    };
    if next_boundary == current {
        return Ok(None);
    }

    let mut header = [0_u8; 4];
    ring_read(next_boundary, 0, &mut header)?;
    let next_page = header[1];
    let packet_length = usize::from(u16::from_le_bytes([header[2], header[3]]));
    if next_page < RX_START_PAGE + 1
        || next_page >= RX_STOP_PAGE
        || !(64..=MAX_FRAME + 4).contains(&packet_length)
    {
        write_register(
            BNRY,
            if current == RX_START_PAGE + 1 {
                RX_STOP_PAGE - 1
            } else {
                current - 1
            },
        );
        CURRENT_PAGE.store(current, Ordering::Release);
        return Err(Ne2000Error::InvalidFrame);
    }
    let frame_length = packet_length - 4; // Strip the Ethernet CRC.
    if output.len() < frame_length {
        return Err(Ne2000Error::BufferTooSmall);
    }
    let mut page = next_boundary;
    let mut offset = 4_u8;
    let mut copied = 0;
    while copied < frame_length {
        let address = (u16::from(page) << 8) | u16::from(offset);
        let count = (frame_length - copied).min(256 - usize::from(offset));
        remote_read(address, &mut output[copied..copied + count])?;
        copied += count;
        page = page.wrapping_add(1);
        if page >= RX_STOP_PAGE {
            page = RX_START_PAGE;
        }
        offset = 0;
    }
    let new_boundary = if next_page == RX_START_PAGE {
        RX_STOP_PAGE - 1
    } else {
        next_page - 1
    };
    write_register(BNRY, new_boundary);
    CURRENT_PAGE.store(next_page, Ordering::Release);
    Ok(Some(frame_length))
}
