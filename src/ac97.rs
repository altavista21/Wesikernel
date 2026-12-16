//! Intel ICH-compatible AC'97 PCM output using bounded, pinned DMA buffers.
//!
//! The driver only binds to PCI multimedia/audio functions exposing the
//! conventional I/O BAR pair. DMA is enabled only after VT-d mappings are
//! installed for every pinned descriptor and sample page.
use core::arch::asm;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};

use crate::pci::{self, BarKind, PciDevice};

const PAGE_SIZE: u64 = 4096;
const DMA_LIMIT: u64 = 1_u64 << 32;
const PCM_RATE: u32 = 48_000;
const MAX_PCM_FRAMES: usize = 2048;
const FRAMES_PER_PAGE: usize = 1024;
const GLOB_CNT: u16 = 0x2c;
const GLOB_STA: u16 = 0x30;
const PO_BDBAR: u16 = 0x10;
const PO_LVI: u16 = 0x15;
const PO_SR: u16 = 0x16;
const PO_CR: u16 = 0x1b;
const PO_RUN: u8 = 1;
const PO_BCIS: u16 = 1 << 3;
const PO_LVBCI: u16 = 1 << 2;
const CODEC_READY: u32 = 1 << 8;
const CODEC_POWER_READY: u16 = 0x000f;

#[repr(C)]
#[derive(Clone, Copy)]
struct BufferDescriptor {
    address: u32,
    sample_count: u16,
    control: u16,
}

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static INITIALIZING: AtomicBool = AtomicBool::new(false);
static MIXER_BASE: AtomicU16 = AtomicU16::new(0);
static VENDOR_ID: AtomicU16 = AtomicU16::new(0);
static DEVICE_ID: AtomicU16 = AtomicU16::new(0);
static BUS_MASTER_BASE: AtomicU16 = AtomicU16::new(0);
static REQUESTER: AtomicU64 = AtomicU64::new(0);
static BDL_PHYSICAL: AtomicU64 = AtomicU64::new(0);
static PCM_PHYSICAL: [AtomicU64; 2] =
    [const { AtomicU64::new(0) }; 2];
static BDL_VIRTUAL: AtomicU64 = AtomicU64::new(0);
static PCM_VIRTUAL: [AtomicU64; 2] =
    [const { AtomicU64::new(0) }; 2];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ac97Error {
    NotSupported,
    InvalidBar,
    Pci,
    DmaUnavailable,
    DmaMapping,
    CodecNotReady,
    InvalidWave,
    UnsupportedRate,
    EmptyWave,
    PlaybackTimeout,
    DeviceNotReady,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ac97Info {
    pub vendor_id: u16,
    pub device_id: u16,
    pub mixer_base: u16,
    pub bus_master_base: u16,
}

/// Probes one PCI AC'97 function. Safe to call for every discovered PCI device.
pub fn probe(device: &PciDevice) -> Result<bool, Ac97Error> {
    if device.class_code != 0x04 || device.subclass != 0x01 {
        return Ok(false);
    }
    if INITIALIZED.load(Ordering::Acquire) {
        return Ok(true);
    }
    if INITIALIZING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(Ac97Error::DeviceNotReady);
    }
    let result = initialize(device);
    INITIALIZING.store(false, Ordering::Release);
    result.map(|()| true)
}

fn initialize(device: &PciDevice) -> Result<(), Ac97Error> {
    let mixer = pci::read_bar(device, 0).ok_or(Ac97Error::InvalidBar)?;
    let bus_master = pci::read_bar(device, 1).ok_or(Ac97Error::InvalidBar)?;
    let (mixer_base, bus_master_base) = match (mixer.kind, bus_master.kind) {
        (BarKind::Io, BarKind::Io)
            if mixer.base != 0
                && bus_master.base != 0
                && mixer.base <= u16::MAX as u64
                && bus_master.base <= u16::MAX as u64 =>
        {
            (mixer.base as u16, bus_master.base as u16)
        }
        _ => return Err(Ac97Error::InvalidBar),
    };
    pci::enable_decoding(device.address, true, false).map_err(|_| Ac97Error::Pci)?;

    let mut frames = [0_u64; 3];
    for index in 0..frames.len() {
        let physical = crate::pmm::allocate_zeroed_frame_below(DMA_LIMIT)
            .map_err(|_| Ac97Error::DmaUnavailable)?
            .ok_or(Ac97Error::DmaUnavailable)?;
        if physical == 0 || physical >= DMA_LIMIT {
            let _ = crate::pmm::free_frame(physical);
            release_unmapped_frames(&frames, index);
            return Err(Ac97Error::DmaUnavailable);
        }
        if crate::pmm::pin_frame(physical).is_err() {
            let _ = crate::pmm::free_frame(physical);
            release_unmapped_frames(&frames, index);
            return Err(Ac97Error::DmaUnavailable);
        }
        frames[index] = physical;
    }

    let requester = device.address;
    let mappings = [
        (frames[0], true, false),
        (frames[1], true, false),
        (frames[2], true, false),
    ];
    for (physical, readable, writable) in mappings {
        crate::vtd::map_dma_page_for_requester(
            requester,
            physical,
            physical,
            readable,
            writable,
        )
        .map_err(|_| Ac97Error::DmaMapping)?;
    }

    let bdl_virtual = crate::hhdm::physical_range_to_virtual(frames[0], PAGE_SIZE)
        .map_err(|_| Ac97Error::DmaUnavailable)?;
    let pcm0_virtual = crate::hhdm::physical_range_to_virtual(frames[1], PAGE_SIZE)
        .map_err(|_| Ac97Error::DmaUnavailable)?;
    let pcm1_virtual = crate::hhdm::physical_range_to_virtual(frames[2], PAGE_SIZE)
        .map_err(|_| Ac97Error::DmaUnavailable)?;

    BDL_PHYSICAL.store(frames[0], Ordering::Relaxed);
    PCM_PHYSICAL[0].store(frames[1], Ordering::Relaxed);
    PCM_PHYSICAL[1].store(frames[2], Ordering::Relaxed);
    BDL_VIRTUAL.store(bdl_virtual, Ordering::Relaxed);
    PCM_VIRTUAL[0].store(pcm0_virtual, Ordering::Relaxed);
    PCM_VIRTUAL[1].store(pcm1_virtual, Ordering::Relaxed);
    MIXER_BASE.store(mixer_base, Ordering::Relaxed);
    VENDOR_ID.store(device.vendor_id, Ordering::Relaxed);
    DEVICE_ID.store(device.device_id, Ordering::Relaxed);
    BUS_MASTER_BASE.store(bus_master_base, Ordering::Relaxed);
    REQUESTER.store(
        (u64::from(requester.bus) << 16)
            | (u64::from(requester.device) << 8)
            | u64::from(requester.function),
        Ordering::Relaxed,
    );

    pci::enable_bus_mastering(requester).map_err(|_| Ac97Error::Pci)?;

    // Release AC_RESET# and allow the codec's analog references to settle.
    io_outl(bus_master_base + GLOB_CNT, 0x02);
    for _ in 0..12 {
        if crate::pit::delay_microseconds(50_000).is_err() {
            let _ = pci::disable_bus_mastering(requester);
            return Err(Ac97Error::CodecNotReady);
        }
    }
    if io_inl(bus_master_base + GLOB_STA) & CODEC_READY == 0 {
        let _ = pci::disable_bus_mastering(requester);
        return Err(Ac97Error::CodecNotReady);
    }

    // Reset mixer defaults, power the analog sections and external amplifier.
    io_outw(mixer_base, 0x0000);
    io_outw(mixer_base + 0x26, 0x8000);
    let mut power_ready = false;
    for _ in 0..12 {
        if crate::pit::delay_microseconds(50_000).is_err() {
            let _ = pci::disable_bus_mastering(requester);
            return Err(Ac97Error::CodecNotReady);
        }
        if io_inw(mixer_base + 0x26) & CODEC_POWER_READY == CODEC_POWER_READY {
            power_ready = true;
            break;
        }
    }
    if !power_ready {
        let _ = pci::disable_bus_mastering(requester);
        return Err(Ac97Error::CodecNotReady);
    }

    // Unmute master output and leave PCM headroom.
    io_outw(mixer_base + 0x02, 0x0000);
    io_outw(mixer_base + 0x18, 0x0808);
    io_outw(bus_master_base + PO_SR, 0x001c);
    INITIALIZED.store(true, Ordering::Release);
    Ok(())
}

fn release_unmapped_frames(frames: &[u64; 3], count: usize) {
    for physical in frames.iter().take(count).copied() {
        if physical != 0 {
            if crate::pmm::is_frame_pinned(physical) == Ok(true) {
                let _ = crate::pmm::unpin_frame(physical);
            }
            let _ = crate::pmm::free_frame(physical);
        }
    }
}

/// Plays one bounded PCM WAV buffer through the AC'97 PCM-out DMA engine.
/// The driver resamples to 48 kHz and duplicates mono samples to stereo.
pub fn play_wav(input: &[u8]) -> Result<usize, Ac97Error> {
    if !INITIALIZED.load(Ordering::Acquire) {
        return Err(Ac97Error::DeviceNotReady);
    }
    let info = crate::media::inspect(input).map_err(|_| Ac97Error::InvalidWave)?;
    let source_frames = info.data_length / usize::from(info.block_align);
    if source_frames == 0 {
        return Err(Ac97Error::EmptyWave);
    }

    let source_chunk_frames = ((MAX_PCM_FRAMES as u64 * u64::from(info.sample_rate))
        / u64::from(PCM_RATE))
        .clamp(1, MAX_PCM_FRAMES as u64) as usize;
    let mut decoded = [0_i16; MAX_PCM_FRAMES];
    let mut source_offset = 0usize;
    let mut total_output_frames = 0usize;
    while source_offset < source_frames {
        let requested = (source_frames - source_offset).min(source_chunk_frames);
        let decoded_count = crate::media::decode_mono(
            input,
            info,
            source_offset,
            &mut decoded[..requested],
        )
        .map_err(|_| Ac97Error::InvalidWave)?;
        if decoded_count == 0 {
            break;
        }
        let output_frames = ((decoded_count as u64 * u64::from(PCM_RATE))
            / u64::from(info.sample_rate))
            .clamp(1, MAX_PCM_FRAMES as u64) as usize;
        play_chunk(&decoded[..decoded_count], output_frames, info.sample_rate)?;
        source_offset += decoded_count;
        total_output_frames = total_output_frames.saturating_add(output_frames);
    }
    if total_output_frames == 0 {
        return Err(Ac97Error::EmptyWave);
    }
    Ok(total_output_frames)
}

fn play_chunk(
    decoded: &[i16],
    output_frames: usize,
    source_rate: u32,
) -> Result<(), Ac97Error> {
    let output_pages = PCM_VIRTUAL[0].load(Ordering::Acquire) as *mut u8;
    let output_pages_1 = PCM_VIRTUAL[1].load(Ordering::Acquire) as *mut u8;
    if output_pages.is_null() || output_pages_1.is_null() {
        return Err(Ac97Error::DeviceNotReady);
    }
    // SAFETY: These are two pinned, HHDM-mapped pages reserved for AC'97 DMA.
    unsafe {
        ptr::write_bytes(output_pages, 0, PAGE_SIZE as usize);
        ptr::write_bytes(output_pages_1, 0, PAGE_SIZE as usize);
        for frame in 0..output_frames {
            let source_index = (frame as u64 * u64::from(source_rate)
                / u64::from(PCM_RATE)) as usize;
            let sample = decoded[source_index.min(decoded.len() - 1)];
            let page = frame / FRAMES_PER_PAGE;
            let local_frame = frame % FRAMES_PER_PAGE;
            let destination = if page == 0 {
                output_pages
            } else {
                output_pages_1
            }
            .add(local_frame * 4);
            ptr::write_unaligned(destination as *mut i16, sample);
            ptr::write_unaligned(destination.add(2) as *mut i16, sample);
        }

        let bdl = BDL_VIRTUAL.load(Ordering::Acquire) as *mut BufferDescriptor;
        if bdl.is_null() {
            return Err(Ac97Error::DeviceNotReady);
        }
        ptr::write(
            bdl,
            BufferDescriptor {
                address: PCM_PHYSICAL[0].load(Ordering::Acquire) as u32,
                sample_count: (output_frames.min(FRAMES_PER_PAGE) * 2) as u16,
                control: if output_frames > FRAMES_PER_PAGE { 0 } else { 1 << 15 },
            },
        );
        if output_frames > FRAMES_PER_PAGE {
            ptr::write(
                bdl.add(1),
                BufferDescriptor {
                    address: PCM_PHYSICAL[1].load(Ordering::Acquire) as u32,
                    sample_count: ((output_frames - FRAMES_PER_PAGE) * 2) as u16,
                    control: 1 << 15,
                },
            );
        }
    }

    let base = BUS_MASTER_BASE.load(Ordering::Acquire);
    let descriptor_count = if output_frames > FRAMES_PER_PAGE { 2 } else { 1 };
    io_outb(base + PO_CR, 1 << 1);
    let mut reset = false;
    for _ in 0..100_000 {
        if io_inb(base + PO_CR) & (1 << 1) == 0 {
            reset = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !reset {
        return Err(Ac97Error::PlaybackTimeout);
    }
    io_outb(base + PO_CR, 0);
    io_outw(base + PO_SR, PO_BCIS | PO_LVBCI);
    io_outl(base + PO_BDBAR, BDL_PHYSICAL.load(Ordering::Acquire) as u32);
    io_outb(base + PO_LVI, (descriptor_count - 1) as u8);
    io_outb(base + PO_CR, PO_RUN);

    let mut completed = false;
    for _ in 0..20_000_000 {
        let status = io_inw(base + PO_SR);
        if status & (PO_BCIS | PO_LVBCI) != 0 {
            completed = true;
            break;
        }
        core::hint::spin_loop();
    }
    io_outb(base + PO_CR, 0);
    let mut stopped = false;
    for _ in 0..100_000 {
        if io_inb(base + PO_CR) & PO_RUN == 0 {
            stopped = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !stopped || !completed {
        // Keep every DMA page pinned and bus mastering enabled: the controller
        // may still own the buffers, so no frame can be reclaimed here.
        return Err(Ac97Error::PlaybackTimeout);
    }
    Ok(())
}

pub fn info() -> Option<Ac97Info> {
    if !INITIALIZED.load(Ordering::Acquire) {
        return None;
    }
    let _requester = REQUESTER.load(Ordering::Acquire);
    Some(Ac97Info {
        vendor_id: VENDOR_ID.load(Ordering::Acquire),
        device_id: DEVICE_ID.load(Ordering::Acquire),
        mixer_base: MIXER_BASE.load(Ordering::Acquire),
        bus_master_base: BUS_MASTER_BASE.load(Ordering::Acquire),
    })
}

fn io_inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: Access is restricted to validated PCI I/O BAR registers.
    unsafe {
        asm!("in al, dx", in("dx") port, out("al") value, options(nomem, nostack, preserves_flags));
    }
    value
}

fn io_inw(port: u16) -> u16 {
    let value: u16;
    // SAFETY: Access is restricted to validated PCI I/O BAR registers.
    unsafe {
        asm!("in ax, dx", in("dx") port, out("ax") value, options(nomem, nostack, preserves_flags));
    }
    value
}

fn io_inl(port: u16) -> u32 {
    let value: u32;
    // SAFETY: Access is restricted to validated PCI I/O BAR registers.
    unsafe {
        asm!("in eax, dx", in("dx") port, out("eax") value, options(nomem, nostack, preserves_flags));
    }
    value
}

fn io_outb(port: u16, value: u8) {
    // SAFETY: Access is restricted to validated PCI I/O BAR registers.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags));
    }
}

fn io_outw(port: u16, value: u16) {
    // SAFETY: Access is restricted to validated PCI I/O BAR registers.
    unsafe {
        asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack, preserves_flags));
    }
}

fn io_outl(port: u16, value: u32) {
    // SAFETY: Access is restricted to validated PCI I/O BAR registers.
    unsafe {
        asm!("out dx, eax", in("dx") port, in("eax") value, options(nomem, nostack, preserves_flags));
    }
}
