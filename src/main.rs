#![no_std]
#![no_main]

pub mod ac97;
pub mod acpi;
pub mod ahci;
pub mod apic;
pub mod block;
pub mod capability;
pub mod cert_store;
pub mod crypto_entropy;
pub mod deflate;
pub mod device_broker;
pub mod display;
pub mod dma_policy;
pub mod driver;
pub mod driver_protocol;
pub mod driver_response;
mod exception;
pub mod fat32;
pub mod gdt;
pub mod gpt;
mod hhdm;
pub mod http;
pub mod idt;
pub mod installer;
mod ioapic;
pub mod ipc;
pub mod keyboard;
pub mod kidang;
pub mod limine_boot;
pub mod media;
pub mod memory;
pub mod ne2000;
pub mod net;
pub mod net_runtime;
pub mod office;
mod pat;
pub mod pci;
pub mod pdf;
pub mod pic;
pub(crate) mod pit;
pub mod pmm;
pub mod rtc;
pub mod scheduler;
pub mod security;
mod serial;
pub mod settings;
pub mod smp;
pub mod syscall;
mod timer;
pub mod user_elf;

const AHCI_RING3_DRIVER_ELF: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ahci-driver.elf"));
const SAWITOS_SHELL_ELF: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/sawitos-shell.elf"));
mod usercopy;
mod usermode;
pub mod vfs;
pub mod vmm;
pub mod vtd;
pub mod window_manager;

use core::arch::asm;
use core::fmt::Write;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicU64, Ordering};

static SCHEDULER_TASK_A_STEPS: AtomicU64 = AtomicU64::new(0);
static SCHEDULER_CAPABILITY_CHECKS: AtomicU64 = AtomicU64::new(0);
static SCHEDULER_TASK_B_STEPS: AtomicU64 = AtomicU64::new(0);
static SCHEDULER_REUSED_TASK_STEPS: AtomicU64 = AtomicU64::new(0);
static SCHEDULER_BLOCKED_TASK_STEPS: AtomicU64 = AtomicU64::new(0);
static SCHEDULER_WAKER_TASK_STEPS: AtomicU64 = AtomicU64::new(0);
static mut SCHEDULER_BLOCKED_TASK_ID: Option<scheduler::TaskId> = None;
static SCHEDULER_AP_STEPS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static QEMU_FAT32_VOLUME: fat32::Fat32Volume = fat32::Fat32Volume::new();
static INSTALLED_SYSTEM_VOLUME: fat32::Fat32Volume = fat32::Fat32Volume::new();

fn run_ahci_block_rw_self_test(
    device: &ahci::AhciSataDeviceInfo,
) -> Result<u64, block::BlockError> {
    if !device.is_qemu_test_disk || device.sector_count == 0 {
        return Err(block::BlockError::InvalidDevice);
    }

    let lba = device.sector_count - 1;
    let length = device.sector_size as usize;
    let mut original = [0_u8; 4096];
    block::read(device.block_device_id, lba, 1, &mut original[..length])?;

    let mut pattern = [0_u8; 4096];
    for (index, byte) in pattern[..length].iter_mut().enumerate() {
        *byte = (index as u8).wrapping_mul(37).wrapping_add(0x5a);
    }

    let write_result = block::write(device.block_device_id, lba, 1, &pattern[..length]);
    let mut readback = [0_u8; 4096];
    let readback_result = block::read(device.block_device_id, lba, 1, &mut readback[..length]);
    let data_matches =
        write_result.is_ok() && readback_result.is_ok() && readback[..length] == pattern[..length];

    // Always attempt restoration after the test write, even if verification fails.
    block::write(device.block_device_id, lba, 1, &original[..length])?;
    let mut restored = [0_u8; 4096];
    block::read(device.block_device_id, lba, 1, &mut restored[..length])?;
    if !data_matches || restored[..length] != original[..length] {
        return Err(block::BlockError::IoFailure);
    }

    Ok(lba)
}

fn run_ahci_multisector_self_test(
    device: &ahci::AhciSataDeviceInfo,
) -> Result<(u64, u32), block::BlockError> {
    const TEST_SECTORS: u32 = 9;
    const TEST_BYTES: usize = 512 * TEST_SECTORS as usize;

    if !device.is_qemu_test_disk || device.sector_size != 512 {
        return Err(block::BlockError::InvalidDevice);
    }
    if device.sector_count < u64::from(TEST_SECTORS) {
        return Err(block::BlockError::OutOfRange);
    }

    let start_lba = device.sector_count - u64::from(TEST_SECTORS);
    let mut original = [0_u8; TEST_BYTES];
    let mut pattern = [0_u8; TEST_BYTES];
    let mut readback = [0_u8; TEST_BYTES];

    block::read(
        device.block_device_id,
        start_lba,
        TEST_SECTORS,
        &mut original,
    )?;
    for (index, byte) in pattern.iter_mut().enumerate() {
        *byte = (index as u8).wrapping_mul(29).wrapping_add(0xc3);
    }

    let write_result = block::write(device.block_device_id, start_lba, TEST_SECTORS, &pattern);
    let read_result = block::read(
        device.block_device_id,
        start_lba,
        TEST_SECTORS,
        &mut readback,
    );
    let data_matches = write_result.is_ok() && read_result.is_ok() && readback == pattern;

    // Restore the original sectors even when the write/readback check fails.
    block::write(device.block_device_id, start_lba, TEST_SECTORS, &original)?;
    readback.fill(0);
    block::read(
        device.block_device_id,
        start_lba,
        TEST_SECTORS,
        &mut readback,
    )?;
    if !data_matches || readback != original {
        return Err(block::BlockError::IoFailure);
    }

    Ok((start_lba, TEST_SECTORS))
}

fn verify_fat32_write(path: &[u8]) -> Result<(), &'static str> {
    const OFFSET: u64 = 4090;
    const LENGTH: usize = 32;
    let mut file =
        vfs::open(path, vfs::OpenFlags::READ_WRITE).map_err(|_| "FAT32 writable open failed")?;
    let mut original = [0_u8; LENGTH];
    let mut readback = [0_u8; LENGTH];
    let mut pattern = [0_u8; LENGTH];
    for (index, byte) in pattern.iter_mut().enumerate() {
        *byte = (index as u8).wrapping_mul(17).wrapping_add(0x63);
    }

    let original_count = file
        .read(OFFSET, &mut original)
        .map_err(|_| "FAT32 write test initial read failed")?;
    if original_count != LENGTH {
        return Err("FAT32 write test initial read was short");
    }
    let written = file
        .write(OFFSET, &pattern)
        .map_err(|_| "FAT32 in-place write failed")?;
    if written != LENGTH {
        return Err("FAT32 in-place write was short");
    }
    let read_count = file
        .read(OFFSET, &mut readback)
        .map_err(|_| "FAT32 write readback failed")?;
    if read_count != LENGTH || readback != pattern {
        let _ = file.write(OFFSET, &original);
        return Err("FAT32 write readback mismatch");
    }

    let restored = file
        .write(OFFSET, &original)
        .map_err(|_| "FAT32 write test restore failed")?;
    if restored != LENGTH {
        return Err("FAT32 write test restore was short");
    }
    readback.fill(0xff);
    let final_count = file
        .read(OFFSET, &mut readback)
        .map_err(|_| "FAT32 restored data read failed")?;
    if final_count != LENGTH || readback != original {
        return Err("FAT32 write test did not restore original data");
    }
    let extended = file
        .write(16_384, &pattern)
        .map_err(|_| "FAT32 extending write failed")?;
    if extended != LENGTH {
        return Err("FAT32 extending write was short");
    }
    file.close().map_err(|_| "FAT32 writable close failed")?;
    let metadata = vfs::stat(path).map_err(|_| "FAT32 extended stat failed")?;
    if metadata.size != 16_384 + LENGTH as u64 {
        return Err("FAT32 extended file size mismatch");
    }
    let mut extended_file =
        vfs::open(path, vfs::OpenFlags::READ_ONLY).map_err(|_| "FAT32 extended reopen failed")?;
    readback.fill(0);
    let extended_count = extended_file
        .read(16_384, &mut readback)
        .map_err(|_| "FAT32 extended readback failed")?;
    extended_file
        .close()
        .map_err(|_| "FAT32 extended close failed")?;
    if extended_count != LENGTH || readback != pattern {
        return Err("FAT32 extended data mismatch");
    }
    Ok(())
}

fn mount_installed_system_volume(device_id: usize) -> bool {
    if vfs::stat(b"/fat32").is_ok() {
        return false;
    }
    let Ok(table) = gpt::read(device_id) else {
        return false;
    };
    let partition = table.partitions[2];
    const BASIC_DATA_GUID: [u8; 16] = [
        0xa2, 0xa0, 0xd0, 0xeb, 0xe5, 0xb9, 0x33, 0x44, 0x87, 0xc0, 0x68, 0xb6, 0xb7, 0x26, 0x99,
        0xc7,
    ];
    if partition.type_guid != BASIC_DATA_GUID {
        return false;
    }
    let mut boot_sector = [0u8; 512];
    if block::read(device_id, partition.first_lba, 1, &mut boot_sector).is_err()
        || boot_sector[71..82] != *b"SAWITOS    "
        || boot_sector[82..90] != *b"FAT32   "
        || boot_sector[510..512] != [0x55, 0xaa]
    {
        return false;
    }
    let hidden_sectors = u32::from_le_bytes([
        boot_sector[28],
        boot_sector[29],
        boot_sector[30],
        boot_sector[31],
    ]);
    if u64::from(hidden_sectors) != partition.first_lba {
        return false;
    }
    if fat32::mount(
        device_id,
        partition.first_lba,
        b"/fat32",
        &INSTALLED_SYSTEM_VOLUME,
    )
    .is_err()
    {
        return false;
    }
    if settings::load() {
        let _ = serial::write_line("[OK] SawitOS user settings restored from SYSTEM.CFG");
    } else {
        let _ = serial::write_line("[INFO] No valid SYSTEM.CFG; using default settings");
    }
    true
}

fn run_pdf_qemu_self_test() -> Result<(), &'static str> {
    let mut file = vfs::open(b"/fat32/COMPRESS.PDF", vfs::OpenFlags::READ_ONLY)
        .map_err(|_| "compressed PDF test fixture is missing")?;
    let mut input = [0u8; 2048];
    let read = file
        .read(0, &mut input)
        .map_err(|_| "compressed PDF test fixture read failed")?;
    file.close()
        .map_err(|_| "compressed PDF test fixture close failed")?;
    let mut output = [0u8; 512];
    let info = pdf::inspect(&input[..read], &mut output)
        .map_err(|_| "FlateDecode parser rejected compressed PDF")?;
    let needle = b"SawitOS compressed PDF";
    if info.page_count != 1
        || info.flate_streams != 1
        || !output[..info.extracted_bytes]
            .windows(needle.len())
            .any(|window| window == needle)
    {
        return Err("compressed PDF page content mismatch");
    }
    Ok(())
}

fn run_ac97_qemu_self_test() -> Result<(), &'static str> {
    if ac97::info().is_none() {
        return Err("AC97 controller is not initialized");
    }
    let mut file = vfs::open(b"/fat32/AC97.WAV", vfs::OpenFlags::READ_ONLY)
        .map_err(|_| "AC97 test WAV is missing")?;
    let mut input = [0u8; 2048];
    let read = file
        .read(0, &mut input)
        .map_err(|_| "AC97 test WAV read failed")?;
    file.close().map_err(|_| "AC97 test WAV close failed")?;
    let info = media::inspect(&input[..read]).map_err(|_| "AC97 test WAV is invalid")?;
    if info.sample_rate != 48_000 || info.channels != 2 || info.bits_per_sample != 16 {
        return Err("AC97 test WAV geometry mismatch");
    }
    ac97::play_wav(&input[..read]).map_err(|_| "AC97 DMA playback failed")?;
    Ok(())
}

fn run_fat32_qemu_self_test(device: &ahci::AhciSataDeviceInfo) -> Result<(), &'static str> {
    fat32::mount_auto(device.block_device_id, b"/fat32", &QEMU_FAT32_VOLUME)
        .map_err(|_| "FAT32 mount failed")?;

    let root = vfs::stat(b"/fat32").map_err(|_| "FAT32 root stat failed")?;
    if root.node_type != vfs::NodeType::Directory {
        return Err("FAT32 root is not a directory");
    }

    let mut found_long_name = false;
    let mut name = [0_u8; vfs::MAX_PATH];
    for index in 0..128 {
        let length =
            vfs::read_dir(b"/fat32", index, &mut name).map_err(|_| "FAT32 readdir failed")?;
        if length == 0 {
            break;
        }
        if &name[..length] == b"Long Filename.txt" {
            found_long_name = true;
        }
    }
    if !found_long_name {
        return Err("FAT32 long filename missing from directory enumeration");
    }

    verify_fat32_file(b"/fat32/HELLO.TXT", b"Wesikernel FAT32 short-name test\n")?;
    verify_fat32_file(
        b"/fat32/Long Filename.txt",
        b"Wesikernel FAT32 long-name test\n",
    )?;
    verify_fat32_file(
        b"/fat32/docs/inside.txt",
        b"Wesikernel FAT32 nested-directory test\n",
    )?;
    verify_fat32_multicluster_file(b"/fat32/MULTI.BIN")?;
    verify_fat32_write(b"/fat32/MULTI.BIN")?;

    if vfs::stat(b"/fat32/missing.txt") != Err(vfs::VfsError::NotFound) {
        return Err("FAT32 missing path did not return NotFound");
    }
    let create_flags = vfs::OpenFlags {
        read: true,
        write: true,
        create: true,
        truncate: false,
        append: false,
    };
    let mut created =
        vfs::open(b"/fat32/SAWIT.TXT", create_flags).map_err(|_| "FAT32 create file failed")?;
    let mut payload = [0_u8; 700];
    for (index, byte) in payload.iter_mut().enumerate() {
        *byte = (index as u8).wrapping_mul(29).wrapping_add(7);
    }
    let written = created
        .write(0, &payload)
        .map_err(|_| "FAT32 extending write failed")?;
    if written != payload.len() {
        return Err("FAT32 extending write was short");
    }
    created
        .close()
        .map_err(|_| "FAT32 created file close failed")?;
    let metadata = vfs::stat(b"/fat32/SAWIT.TXT").map_err(|_| "FAT32 created file stat failed")?;
    if metadata.size != payload.len() as u64 {
        return Err("FAT32 created file size mismatch");
    }
    let mut verify = vfs::open(b"/fat32/SAWIT.TXT", vfs::OpenFlags::READ_ONLY)
        .map_err(|_| "FAT32 created file reopen failed")?;
    let mut readback = [0_u8; 700];
    let count = verify
        .read(0, &mut readback)
        .map_err(|_| "FAT32 created file read failed")?;
    verify
        .close()
        .map_err(|_| "FAT32 created file close failed")?;
    if count != payload.len() || readback != payload {
        return Err("FAT32 created file data mismatch");
    }

    let truncate_flags = vfs::OpenFlags {
        read: true,
        write: true,
        create: false,
        truncate: true,
        append: false,
    };
    let mut truncated =
        vfs::open(b"/fat32/SAWIT.TXT", truncate_flags).map_err(|_| "FAT32 truncate open failed")?;
    truncated
        .close()
        .map_err(|_| "FAT32 truncate close failed")?;
    if vfs::stat(b"/fat32/SAWIT.TXT")
        .map_err(|_| "FAT32 truncated file stat failed")?
        .size
        != 0
    {
        return Err("FAT32 truncate did not clear file size");
    }

    Ok(())
}

fn verify_fat32_file(path: &[u8], expected: &[u8]) -> Result<(), &'static str> {
    let mut file =
        vfs::open(path, vfs::OpenFlags::READ_ONLY).map_err(|_| "FAT32 file open failed")?;
    let mut contents = [0_u8; 128];
    let length = file
        .read(0, &mut contents)
        .map_err(|_| "FAT32 file read failed")?;
    file.close().map_err(|_| "FAT32 file close failed")?;
    if &contents[..length] != expected {
        return Err("FAT32 file contents mismatch");
    }
    Ok(())
}

fn verify_fat32_multicluster_file(path: &[u8]) -> Result<(), &'static str> {
    let metadata = vfs::stat(path).map_err(|_| "FAT32 multi-cluster stat failed")?;
    if metadata.size != 16_384 {
        return Err("FAT32 multi-cluster file size mismatch");
    }
    let mut file = vfs::open(path, vfs::OpenFlags::READ_ONLY)
        .map_err(|_| "FAT32 multi-cluster open failed")?;
    let mut contents = [0xff_u8; 2048];
    let length = file
        .read(4000, &mut contents)
        .map_err(|_| "FAT32 cross-cluster read failed")?;
    file.close()
        .map_err(|_| "FAT32 multi-cluster close failed")?;
    if length != contents.len() || contents.iter().any(|byte| *byte != 0) {
        return Err("FAT32 cross-cluster read contents mismatch");
    }
    Ok(())
}

fn scheduler_test_task_ap1() {
    SCHEDULER_AP_STEPS[0].fetch_add(1, Ordering::Release);
}

fn scheduler_test_task_ap2() {
    SCHEDULER_AP_STEPS[1].fetch_add(1, Ordering::Release);
}

fn scheduler_test_task_ap3() {
    SCHEDULER_AP_STEPS[2].fetch_add(1, Ordering::Release);
}

fn scheduler_test_task_a() {
    let owner = match scheduler::current_task_id() {
        Some(task_id) => task_id,
        None => scheduler::halt_current(),
    };
    if capability::self_check(owner).is_err() {
        scheduler::halt_current();
    }
    SCHEDULER_CAPABILITY_CHECKS.fetch_add(1, Ordering::Release);
    for _ in 0..3 {
        let observed_ticks = timer::ticks();
        while timer::ticks() == observed_ticks {
            core::hint::spin_loop();
        }
        SCHEDULER_TASK_A_STEPS.fetch_add(1, Ordering::Relaxed);
        if scheduler::yield_now().is_err() {
            scheduler::halt_current();
        }
    }
}

fn scheduler_test_task_b() {
    for _ in 0..3 {
        let observed_ticks = timer::ticks();
        while timer::ticks() == observed_ticks {
            core::hint::spin_loop();
        }
        SCHEDULER_TASK_B_STEPS.fetch_add(1, Ordering::Relaxed);
        if scheduler::yield_now().is_err() {
            scheduler::halt_current();
        }
    }
}

fn scheduler_test_task_reused() {
    SCHEDULER_REUSED_TASK_STEPS.fetch_add(1, Ordering::Release);
}

fn scheduler_test_task_blocked() {
    SCHEDULER_BLOCKED_TASK_STEPS.fetch_add(1, Ordering::Release);
    if scheduler::block_current().is_err() {
        scheduler::halt_current();
    }
    SCHEDULER_BLOCKED_TASK_STEPS.fetch_add(1, Ordering::Release);
}

fn scheduler_test_task_waker() {
    // SAFETY: The BSP publishes this immutable handle before scheduler::run().
    let blocked_task = unsafe { core::ptr::addr_of!(SCHEDULER_BLOCKED_TASK_ID).read() };
    let Some(blocked_task) = blocked_task else {
        scheduler::halt_current();
    };
    if scheduler::wake(blocked_task).is_err() {
        scheduler::halt_current();
    }
    SCHEDULER_WAKER_TASK_STEPS.fetch_add(1, Ordering::Release);
}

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

#[repr(C)]
struct LimineStackSizeResponse {
    revision: u64,
}

#[repr(C)]
struct LimineStackSizeRequest {
    id: [u64; 4],
    revision: u64,
    response: *mut LimineStackSizeResponse,
    stack_size: u64,
}

#[used]
#[unsafe(link_section = ".limine_requests")]
static mut STACK_SIZE_REQUEST: LimineStackSizeRequest = LimineStackSizeRequest {
    id: [
        0xc7b1_dd30_df4c_8b88,
        0x0a82_e883_a194_f07b,
        0x224e_f046_0a8e_8926,
        0xe1cb_0fc2_5f46_ea3d,
    ],
    revision: 0,
    response: core::ptr::null_mut(),
    stack_size: 256 * 1024,
};

#[used]
#[unsafe(link_section = ".limine_requests")]
static mut BASE_REVISION: [u64; 3] = [0xf956_2b2d_5c95_a6c8, 0x6a7b_3849_4453_6bdc, 6];

#[used]
#[unsafe(link_section = ".limine_requests_end")]
static REQUESTS_END_MARKER: [u64; 2] = LIMINE_REQUESTS_END;

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    disable_interrupts();
    let _ = serial::initialize();
    let _ = serial::write_line("Wesikernel: boot sequence started");

    // Limine's default 64 KiB stack is too small for the kernel's bounded
    // GPT metadata and integration-test call frames. Request 256 KiB for BSP
    // and protocol-managed AP stacks before entering the kernel workload.
    let stack_response = unsafe {
        core::ptr::addr_of!(STACK_SIZE_REQUEST.response).read_volatile()
    };
    if stack_response.is_null() {
        let _ = serial::write_line("[WARN] Limine stack-size request was not acknowledged");
    } else {
        let _ = serial::write_line("[OK] Limine 256 KiB bootstrap stacks granted");
    }

    // SAFETY: Limine updates the base-revision tag before transferring control.
    let loaded_revision = unsafe {
        core::ptr::addr_of!(BASE_REVISION)
            .cast::<u64>()
            .add(2)
            .read_volatile()
    };

    if loaded_revision != 0 {
        let _ = serial::write_line("ERROR: unsupported Limine base revision");
        halt_forever();
    }

    if let Err(error) = gdt::initialize() {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: BSP GDT/TSS initialization: {:?}",
            error
        );
        halt_forever();
    }
    let _ = serial::write_line("[OK] BSP GDT and TSS");

    idt::initialize();
    let _ = serial::write_line("[OK] IDT");

    pic::initialize();
    let (master_mask, slave_mask) = pic::irq_masks();
    let _ = writeln!(
        serial::SerialWriter,
        "[OK] PIC 8259 remapped: vectors 0x20-0x2f, masks {:#04x}/{:#04x}",
        master_mask,
        slave_mask
    );

    match memory::initialize() {
        Ok(summary) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] memory map: {} entries, {} usable regions",
                summary.entry_count,
                summary.usable_region_count
            );
        }
        Err(_) => {
            let _ = serial::write_line("ERROR: memory map initialization");
            halt_forever();
        }
    }

    if hhdm::initialize().is_err() {
        let _ = serial::write_line("ERROR: HHDM initialization");
        halt_forever();
    }
    let _ = serial::write_line("[OK] HHDM");

    if display::initialize() {
        if keyboard::initialize_mouse() {
            let _ = serial::write_line(
                "[OK] PS/2 mouse: auxiliary port enabled; desktop pointer active",
            );
        } else {
            let _ = serial::write_line(
                "[INFO] PS/2 mouse unavailable; keyboard desktop controls remain active",
            );
        }
        let _ = serial::write_line("[OK] SawitOS framebuffer desktop initialized");
    } else {
        let _ = serial::write_line(
            "[INFO] SawitOS graphical framebuffer unavailable; serial console remains active",
        );
    }

    let acpi_summary = match acpi::initialize() {
        Ok(summary) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] ACPI: RSDP rev {}, {} root tables, MADT LAPIC {:#x}, IOAPIC {}, overrides {}, CPUs {} (enabled {}, online-capable {})",
                summary.rsdp_revision,
                summary.root_table_count,
                summary.local_apic_address,
                summary.io_apic_count,
                summary.interrupt_override_count,
                summary.local_apic_cpu_count,
                summary.enabled_cpu_count(),
                summary.online_capable_cpu_count()
            );
            summary
        }
        Err(error) => {
            let _ = writeln!(serial::SerialWriter, "ERROR: ACPI discovery: {:?}", error);
            halt_forever();
        }
    };

    if !acpi::dmar_parser_self_check() {
        let _ = serial::write_line("ERROR: ACPI DMAR parser self-check");
        halt_forever();
    }
    let _ = serial::write_line(
        "[OK] ACPI DMAR parser: DRHD, RMRR, bounded PCI scope paths, and malformed input verified",
    );
    if !dma_policy::self_check() {
        let _ = serial::write_line("ERROR: DMA isolation policy self-check");
        halt_forever();
    }
    let _ =
        serial::write_line("[OK] DMA policy: user DMA denied unless device isolation is verified");
    if let Some(dmar) = acpi_summary.dmar {
        let _ = writeln!(
            serial::SerialWriter,
            "[OK] ACPI DMAR: host width {} bits, {} remapping units, {} reserved regions, flags {:#04x}",
            dmar.host_address_width,
            dmar.remapping_unit_count,
            dmar.reserved_region_count,
            dmar.flags
        );
    } else {
        let _ = serial::write_line("[INFO] ACPI DMAR unavailable; user DMA remains disabled");
    }

    let apic_info = match apic::probe(&acpi_summary) {
        Ok(info) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] Local APIC probe: base {:#x}, enabled {}, x2APIC {}, BSP {}",
                info.physical_base,
                info.global_enabled,
                info.x2apic_enabled,
                info.is_bsp
            );
            info
        }
        Err(error) => {
            let _ = writeln!(serial::SerialWriter, "ERROR: Local APIC probe: {:?}", error);
            halt_forever();
        }
    };

    let pat_info = match pat::initialize() {
        Ok(info) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] PAT: uncached memory type index {}",
                info.uncached_index.unwrap_or(0)
            );
            info
        }
        Err(error) => {
            let _ = writeln!(serial::SerialWriter, "ERROR: PAT inspection: {:?}", error);
            halt_forever();
        }
    };

    match pmm::initialize() {
        Ok(stats) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] PMM: {} free frames, bitmap at {:#x}",
                stats.free_frames,
                stats.bitmap_physical_base
            );
        }
        Err(_) => {
            let _ = serial::write_line("ERROR: PMM initialization");
            halt_forever();
        }
    }

    if !pmm::pin_state_self_check() {
        let _ = serial::write_line("ERROR: PMM frame pin-state self-check");
        halt_forever();
    }
    let _ = serial::write_line(
        "[OK] PMM DMA frame pinning: allocated/pinned state transitions verified",
    );

    match vmm::initialize() {
        Ok(levels) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] VMM: {}-level paging, NX enabled",
                levels
            );
        }
        Err(_) => {
            let _ = serial::write_line("ERROR: VMM initialization");
            halt_forever();
        }
    }

    if !ahci::quiescence_validation_self_check() {
        let _ = serial::write_line("ERROR: AHCI quiescence validation self-check");
        halt_forever();
    }
    let _ = serial::write_line(
        "[OK] AHCI quiescence adversarial checks: BME, CI, SACT, CR, and FR restart states rejected",
    );

    if !vtd::self_check() {
        let _ = serial::write_line("ERROR: VT-d capability parser self-check");
        halt_forever();
    }
    let _ = serial::write_line(
        "[OK] VT-d multi-unit rollback fault injection: delayed, immediate, and stuck TES-clear acknowledgements verified; all units attempted",
    );
    let _ = serial::write_line(
        "[OK] VT-d capability and requester-domain self-check: endpoint/sub-hierarchy PCI paths, address widths, and bounded domain IDs verified",
    );
    let _ = serial::write_line(
        "[OK] VT-d DMA permission encodings: AHCI command, FIS, and data page access directions verified",
    );
    let _ = serial::write_line(
        "[OK] VT-d RMRR non-empty model: three-page identity mapping, overlap idempotence, conflict rejection, and preflight atomicity verified",
    );
    let _ = serial::write_line(
        "[OK] VT-d QI descriptor encoders: context, IOTLB, wait, and reserved-bit validation verified; runtime QI queue enabled only after coherent preflight",
    );
    let _ = serial::write_line(
        "[OK] VT-d QI register layout: IQH/IQT offsets and IQA reserved-bit masks validated; QI MMIO is programmed by the guarded activation path",
    );
    let _ = serial::write_line(
        "[OK] VT-d QI tail validation: IQT byte offsets, sequential advance, ring wrap, and full-ring rejection verified; bounded runtime IQT publication is enabled after queue activation",
    );

    match security::initialize() {
        Ok(status) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] security hardening: CR0.WP {}, SMEP {}, SMAP {}",
                status.write_protect,
                status.smep,
                status.smap
            );
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: security hardening: {:?}",
                error
            );
            halt_forever();
        }
    }

    let _ = serial::write_line("[VT-d DEBUG] entering hardware initialization");
    match vtd::initialize(acpi_summary.dmar.as_ref(), &pat_info) {
        Ok(Some(summary)) => {
            let _ = serial::write_line("[VT-d DEBUG] hardware initialization completed");
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] VT-d hardware discovery: {} remapping unit(s); translation remains disabled",
                summary.unit_count
            );
            for (index, unit) in summary.units.iter().take(summary.unit_count).enumerate() {
                if unit.capabilities.queued_invalidation {
                    let _ = writeln!(
                        serial::SerialWriter,
                        "[VT-d QI] unit {} register state: IQH {:#x}, IQT {:#x}, IQA {:#x}, QIES {}; runtime submission enabled only after coherent queue activation",
                        index,
                        unit.qi_hardware_head,
                        unit.qi_hardware_tail,
                        unit.qi_hardware_address,
                        unit.global_status & (1 << 26) != 0
                    );
                }
                let _ = writeln!(
                    serial::SerialWriter,
                    "[VT-d] unit {} base {:#x}, version {:#x}, domains {}, SAGAW {:#04x}, MGAW {}, QI {}, IR {}, coherent {}, GSTS {:#010x}, FSTS {:#010x}",
                    index,
                    unit.register_base,
                    unit.version,
                    unit.capabilities.domain_count,
                    unit.capabilities.sagaw_mask,
                    unit.capabilities.maximum_guest_address_width,
                    unit.capabilities.queued_invalidation,
                    unit.capabilities.interrupt_remapping,
                    unit.capabilities.coherent,
                    unit.global_status,
                    unit.fault_status
                );
            }
            let second_level_roots: usize = summary
                .units
                .iter()
                .take(summary.unit_count)
                .map(|unit| unit.endpoint_domain_count)
                .sum();
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] VT-d second-level roots: {} zeroed per-domain root page(s), all entries non-present; translation disabled",
                second_level_roots
            );
            let endpoint_domains: usize = summary
                .units
                .iter()
                .take(summary.unit_count)
                .map(|unit| unit.endpoint_domain_count)
                .sum();
            let unresolved_scopes: usize = summary
                .units
                .iter()
                .take(summary.unit_count)
                .map(|unit| unit.unresolved_endpoint_scope_count)
                .sum();
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] VT-d root/context tables: {} root table(s), {} context tables per unit, all device contexts non-present",
                summary.unit_count,
                summary.units[0].context_table_count
            );
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] VT-d per-device domains: {} endpoint domain ID(s) reserved, {} unresolved endpoint scope(s); contexts remain non-present",
                endpoint_domains,
                unresolved_scopes
            );
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] VT-d non-present context templates: {} endpoint requester(s) encoded with Present=0",
                endpoint_domains
            );
            let qi_hardware_units = summary
                .units
                .iter()
                .take(summary.unit_count)
                .filter(|unit| unit.capabilities.queued_invalidation)
                .count();
            let qi_active_units = summary
                .units
                .iter()
                .take(summary.unit_count)
                .filter(|unit| unit.global_status & (1 << 26) != 0)
                .count();
            if qi_hardware_units > 0 {
                let _ = writeln!(
                    serial::SerialWriter,
                    "[OK] VT-d QI activation: {} of {} QI-capable unit(s) active; initial context/IOTLB invalidation batch completed",
                    qi_active_units,
                    qi_hardware_units
                );
            }
            let qi_queues = summary
                .units
                .iter()
                .take(summary.unit_count)
                .filter(|unit| unit.qi_queue_physical != 0)
                .count();
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] VT-d QI queue storage: {} zeroed {}-entry queue(s) pinned; units without cache-flush support remain inactive",
                qi_queues,
                summary
                    .units
                    .iter()
                    .take(summary.unit_count)
                    .map(|unit| unit.qi_queue_entries)
                    .max()
                    .unwrap_or(0)
            );
            let staged_queues = summary
                .units
                .iter()
                .take(summary.unit_count)
                .filter(|unit| {
                    unit.qi_descriptor_staging_verified && unit.global_status & (1 << 26) != 0
                })
                .count();
            if staged_queues > 0 {
                let _ = writeln!(
                    serial::SerialWriter,
                    "[OK] VT-d QI descriptor staging: {} queue(s), context/IOTLB/wait descriptors submitted and completion-fenced",
                    staged_queues
                );
            }
            if qi_active_units > 0 && endpoint_domains > 0 {
                if vtd::runtime_dma_mapping_self_check() {
                    let _ = serial::write_line(
                        "[OK] VT-d runtime DMA mappings: read-only/write-only/read-write pages, domain IOTLB invalidation, unmap fence, and PMM release verified",
                    );
                } else {
                    let _ = serial::write_line(
                        "[ERROR] VT-d runtime DMA mapping self-check failed; all device contexts remain non-present and DMA remains denied",
                    );
                }
            } else {
                let _ = serial::write_line(
                    "[INFO] VT-d runtime DMA mapping self-check skipped: no active coherent QI endpoint domain",
                );
            }
        }
        Ok(None) => {
            let _ = serial::write_line("[VT-d DEBUG] no DMAR unit supplied");
            let _ =
                serial::write_line("[INFO] VT-d hardware unavailable; user DMA remains disabled");
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[WARN] VT-d capability discovery rejected; user DMA remains disabled: {:?}",
                error
            );
        }
    }

    match pci::disable_endpoint_bus_mastering_before_drivers() {
        Ok(disabled) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] PCI boot handoff: {} bus-master requester(s) disabled and read back before VT-d activation",
                disabled
            );
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[WARN] PCI boot handoff could not verify every bus-master bit: {:?}; VT-d activation will fail closed",
                error
            );
        }
    }

    match vtd::activate_translation_after_global_quiescence() {
        Ok(true) => {
            let _ = serial::write_line(
                "[OK] VT-d TES activation completed before AHCI bus mastering; requester DMA is IOMMU-confined",
            );
        }
        Ok(false) => {
            let _ = serial::write_line(
                "[WARN] VT-d unavailable; AHCI DMA initialization will remain disabled",
            );
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[WARN] VT-d activation failed; AHCI bus mastering will remain disabled: {:?}",
                error
            );
        }
    }
    match apic::map_mmio(&apic_info, &pat_info) {
        Ok(virtual_address) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] Local APIC MMIO mapped uncached at {:#x}",
                virtual_address
            );
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Local APIC MMIO mapping: {:?}",
                error
            );
            halt_forever();
        }
    }

    let apic_registers = match apic::read_registers(&apic_info) {
        Ok(registers) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] Local APIC registers: ID {}, version {:#04x}, max LVT {}",
                registers.apic_id,
                registers.version,
                registers.max_lvt_entry
            );
            registers
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Local APIC register validation: {:?}",
                error
            );
            halt_forever();
        }
    };

    let bsp_apic_id = u32::from(apic_registers.apic_id);
    match acpi_summary.cpu_by_apic_id(bsp_apic_id) {
        Some(cpu) if cpu.is_enabled() => {
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] BSP topology: APIC ID {}, processor UID {}, {:?}",
                cpu.apic_id,
                cpu.processor_uid,
                cpu.kind
            );
        }
        Some(_) => {
            let _ = serial::write_line("ERROR: BSP is marked disabled in ACPI MADT");
            halt_forever();
        }
        None => {
            let _ = serial::write_line("ERROR: BSP APIC ID is missing from ACPI MADT");
            halt_forever();
        }
    }

    let smp_summary = match smp::initialize(&acpi_summary, bsp_apic_id) {
        Ok(summary) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] SMP topology: {} eligible CPUs, {} APs pending, {} unaddressable skipped; BSP logical CPU {}",
                summary.eligible_cpus,
                summary.application_processors,
                summary.skipped_unaddressable_cpus,
                summary.bsp_logical_id
            );
            summary
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: SMP topology initialization: {:?}",
                error
            );
            halt_forever();
        }
    };

    if !smp::limine_bootstrap_available(smp_summary.eligible_cpus, bsp_apic_id) {
        let _ = serial::write_line(
            "ERROR: Limine SMP response missing or inconsistent with ACPI topology",
        );
        halt_forever();
    }
    let _ = serial::write_line(
        "[OK] Limine SMP: secondary CPUs bootstrapped and parked with protocol-managed stacks",
    );

    let _ = smp_summary;

    if let Err(error) = ahci::register_driver() {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: AHCI driver registration: {:?}",
            error
        );
        halt_forever();
    }
    driver::freeze_registry();
    let _ = serial::write_line(
        "[OK] Trusted driver registry frozen; late driver registration and pre-freeze probing are blocked",
    );
    let _ = serial::write_line(
        "[OK] AHCI kernel driver registered; DMA uses pinned kernel buffers while VT-d translation remains disabled",
    );

    let mut bus_master_enabled_count = 0_usize;
    let mut bus_master_domain_count = 0_usize;
    let pci_summary = pci::scan(|device| {
        match ac97::probe(&device) {
            Ok(true) => {
                if let Some(info) = ac97::info() {
                    let _ = writeln!(
                        serial::SerialWriter,
                        "[OK] AC97 audio: PCI {:04x}:{:04x}, mixer IO={:#06x}, bus-master IO={:#06x}, VT-d DMA isolated",
                        info.vendor_id,
                        info.device_id,
                        info.mixer_base,
                        info.bus_master_base
                    );
                }
            }
            Ok(false) => {}
            Err(error) => {
                let _ = writeln!(
                    serial::SerialWriter,
                    "[WARN] AC97 audio probe failed: {:?}",
                    error
                );
            }
        }
        match ne2000::probe(&device) {
            Ok(true) => {
                if let Some(mac) = ne2000::mac_address() {
                    let _ = writeln!(
                        serial::SerialWriter,
                        "[OK] NE2000 Ethernet PIO driver active at {:02x}:{:02x}.{} IO={:#06x} MAC={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}; PCI bus mastering remains disabled",
                        device.address.bus,
                        device.address.device,
                        device.address.function,
                        pci::read_bar(&device, 0).map(|bar| bar.base).unwrap_or(0),
                        mac[0],
                        mac[1],
                        mac[2],
                        mac[3],
                        mac[4],
                        mac[5]
                    );
                }
            }
            Err(error) => {
                let _ = writeln!(
                    serial::SerialWriter,
                    "[WARN] NE2000 probe failed: {:?}",
                    error
                );
            }
            Ok(false) => {}
        }
        if device.command & (1 << 2) != 0 {
            bus_master_enabled_count += 1;
            match vtd::domain_for_pci_requester(device.address) {
                Some((unit_index, domain_id)) => {
                    bus_master_domain_count += 1;
                    let _ = writeln!(
                        serial::SerialWriter,
                        "[DMA INVENTORY] BME requester {:02x}:{:02x}.{} -> unit {}, DID {}; context non-present",
                        device.address.bus,
                        device.address.device,
                        device.address.function,
                        unit_index,
                        domain_id
                    );
                }
                None => {
                    let _ = writeln!(
                        serial::SerialWriter,
                        "[WARN] DMA INVENTORY: BME requester {:02x}:{:02x}.{} has no unique DMAR domain; VT-d translation remains disabled and user DMA denied",
                        device.address.bus,
                        device.address.device,
                        device.address.function
                    );
                }
            }
        }
        if ahci::is_ahci_device(&device) {
            match ahci::discover(&device) {
                Ok(controller) => {
                    let _ = writeln!(
                        serial::SerialWriter,
                        "[AHCI] controller matched at {:02x}:{:02x}.{} ABAR=0x{:016x} BAR{}",
                        controller.pci_address.bus,
                        controller.pci_address.device,
                        controller.pci_address.function,
                        controller.register_base,
                        controller.register_bar
                    );
                    match ahci::map_registers(&controller, &pat_info) {
                        Ok(window) => {
                            let _ = writeln!(
                                serial::SerialWriter,
                                "[OK] AHCI MMIO mapped uncached: physical {:#x}, virtual {:#x}, {} bytes",
                                window.physical_base,
                                window.virtual_base,
                                window.length
                            );
                            match ahci::read_registers(&window) {
                                Ok(registers) => {
                                    let _ = writeln!(
                                        serial::SerialWriter,
                                        "[OK] AHCI HBA: version {}.{}, ports {}, slots {}, 64-bit DMA {}, AHCI enabled {}, BIOS owned {}, PI={:#010x}, connected {}",
                                        registers.version_major,
                                        registers.version_minor,
                                        registers.port_count,
                                        registers.command_slots,
                                        registers.supports_64bit_dma,
                                        registers.ahci_enabled,
                                        registers.bios_owned,
                                        registers.implemented_ports,
                                        registers.connected_port_count
                                    );
                                    if registers.bios_owned {
                                        let _ = serial::write_line(
                                            "[WARN] AHCI BIOS ownership is active; port registers were not read",
                                        );
                                    } else if registers.ahci_enabled {
                                        match vtd::domain_for_pci_requester(controller.pci_address)
                                        {
                                            Some((unit_index, domain_id)) => {
                                                let _ = writeln!(
                                                    serial::SerialWriter,
                                                    "[OK] VT-d AHCI requester domain: {:02x}:{:02x}.{} -> unit {}, DID {}; context remains non-present",
                                                    controller.pci_address.bus,
                                                    controller.pci_address.device,
                                                    controller.pci_address.function,
                                                    unit_index,
                                                    domain_id
                                                );
                                            }
                                            None => {
                                                let _ = serial::write_line(
                                                    "[WARN] VT-d has no unique DMAR domain for AHCI requester; device DMA remains unisolated and user DMA denied",
                                                );
                                            }
                                        }
                                        let mut initialized_sata_devices = 0_u32;
                                        let mut qemu_test_controller = false;
                                        let mut all_initialized_sata_devices_are_qemu_test = true;
                                        for port_index in 0..usize::from(registers.port_count) {
                                            if registers.implemented_ports & (1_u32 << port_index)
                                                == 0
                                            {
                                                continue;
                                            }
                                            let port = registers.ports[port_index];
                                            let _ = writeln!(
                                                serial::SerialWriter,
                                                "[AHCI] port {}: DET={}, IPM={}, device={:?}, CMD={:#010x}, TFD={:#010x}, IS={:#010x}, SERR={:#010x}, SACT={:#010x}, CI={:#010x}",
                                                port.port,
                                                port.sata_status & 0x0f,
                                                (port.sata_status >> 8) & 0x0f,
                                                port.device_type,
                                                port.command,
                                                port.task_file_data,
                                                port.interrupt_status,
                                                port.sata_error,
                                                port.sata_active,
                                                port.command_issue
                                            );

                                            if port.device_type == ahci::AhciDeviceType::Sata {
                                                match ahci::initialize_sata_device(
                                                    &controller,
                                                    &window,
                                                    &registers,
                                                    &port,
                                                ) {
                                                    Ok(device_info) => {
                                                        if !device_info.is_qemu_test_disk {
                                                            all_initialized_sata_devices_are_qemu_test =
                                                                false;
                                                        }
                                                        match device_broker::bind_block_device(
                                                            controller.pci_address,
                                                            device_info.block_device_id,
                                                        ) {
                                                            Ok(()) => {
                                                                let _ = serial::write_line(
                                                                    "[OK] device broker: AHCI block device bound behind kernel broker",
                                                                );
                                                            }
                                                            Err(error) => {
                                                                let _ = writeln!(
                                                                    serial::SerialWriter,
                                                                    "[WARN] device broker could not bind AHCI block device: {:?}",
                                                                    error
                                                                );
                                                            }
                                                        }
                                                        let _ = writeln!(
                                                            serial::SerialWriter,
                                                            "[OK] AHCI command engine: port {}, CLB={:#x}, FB={:#x}, CTBA={:#x}, DMA buffer={:#x}",
                                                            device_info.port,
                                                            device_info.dma.command_list_physical,
                                                            device_info.dma.received_fis_physical,
                                                            device_info.dma.command_table_physical,
                                                            device_info.dma.data_buffer_physical
                                                        );
                                                        let _ = writeln!(
                                                            serial::SerialWriter,
                                                            "[OK] AHCI IDENTIFY DEVICE: {} sectors, {} bytes/sector, serial={:?}",
                                                            device_info.sector_count,
                                                            device_info.sector_size,
                                                            device_info.serial
                                                        );
                                                        initialized_sata_devices += 1;
                                                        if device_info.serial
                                                            == *b"WESIKERNEL-INSTALL  "
                                                        {
                                                            let _ = serial::write_line(
                                                                "[DEBUG] installer disk GPT probe starting",
                                                            );
                                                            let target_gpt = gpt::read(
                                                                device_info.block_device_id,
                                                            );
                                                            let _ = serial::write_line(
                                                                "[DEBUG] installer disk GPT probe completed",
                                                            );
                                                            if target_gpt.is_err() {
                                                                let _ = serial::write_line(
                                                                    "[INFO] SawitOS installer integration test starting on disposable QEMU disk",
                                                                );
                                                                match installer::qemu_self_test(
                                                                    device_info.block_device_id,
                                                                ) {
                                                                    Ok(layout) => {
                                                                        let _ = writeln!(
                                                                            serial::SerialWriter,
                                                                            "[OK] SawitOS installer QEMU test: GPT, FAT32, kernel, Limine BIOS stage1/stage2, UEFI loader; EFI LBA {}, system LBA {}",
                                                                            layout.efi_start,
                                                                            layout.system_start
                                                                        );
                                                                    }
                                                                    Err(error) => {
                                                                        let _ = writeln!(
                                                                            serial::SerialWriter,
                                                                            "ERROR: SawitOS installer QEMU test failed: {:?}",
                                                                            error
                                                                        );
                                                                    }
                                                                }
                                                            } else {
                                                                let _ = serial::write_line(
                                                                    "[OK] SawitOS installer disk already partitioned; destructive integration test skipped",
                                                                );
                                                            }
                                                        }
                                                        if mount_installed_system_volume(
                                                            device_info.block_device_id,
                                                        ) {
                                                            let _ = serial::write_line(
                                                                "[OK] SawitOS system volume mounted at /fat32",
                                                            );
                                                        }
                                                        let _ = writeln!(
                                                            serial::SerialWriter,
                                                            "[OK] AHCI block device registered: id {}, {} sectors",
                                                            device_info.block_device_id,
                                                            device_info.sector_count
                                                        );
                                                        let _ = writeln!(
                                                            serial::SerialWriter,
                                                            "[OK] AHCI SATA device initialized: port {}, block id {}",
                                                            device_info.port,
                                                            device_info.block_device_id
                                                        );

                                                        let mut sector = [0_u8; 4096];
                                                        let sector_length =
                                                            device_info.sector_size as usize;
                                                        match block::read(
                                                            device_info.block_device_id,
                                                            0,
                                                            1,
                                                            &mut sector[..sector_length],
                                                        ) {
                                                            Ok(()) => {
                                                                let _ = serial::write_line(
                                                                    "[OK] AHCI block read: LBA 0, one sector transferred",
                                                                );
                                                            }
                                                            Err(error) => {
                                                                let _ = writeln!(
                                                                    serial::SerialWriter,
                                                                    "[WARN] AHCI block read self-check failed: {:?}",
                                                                    error
                                                                );
                                                            }
                                                        }

                                                        if device_info.is_qemu_test_disk
                                                            && device_info.serial
                                                                == *b"WESIKERNEL-TEST-DISK"
                                                        {
                                                            qemu_test_controller = true;
                                                            match run_fat32_qemu_self_test(
                                                                &device_info,
                                                            ) {
                                                                Ok(()) => {
                                                                    let _ = serial::write_line(
                                                                        "[OK] FAT32 QEMU integration: lookup, directory enumeration, nested reads, in-place writes, file create, 700-byte cluster-extending write/readback, truncate and metadata verified",
                                                                    );
                                                                    match run_pdf_qemu_self_test() {
                                                                        Ok(()) => {
                                                                            let _ =
                                                                                serial::write_line(
                                                                                    "[OK] PDF FlateDecode QEMU test: compressed page text extracted",
                                                                                );
                                                                        }
                                                                        Err(error) => {
                                                                            let _ = writeln!(
                                                                                serial::SerialWriter,
                                                                                "ERROR: PDF FlateDecode QEMU test failed: {}",
                                                                                error
                                                                            );
                                                                            halt_forever();
                                                                        }
                                                                    }
                                                                    match run_ac97_qemu_self_test()
                                                                    {
                                                                        Ok(()) => {
                                                                            let _ =
                                                                                serial::write_line(
                                                                                    "[OK] AC97 PCM playback test: WAV decoded and DMA completion verified",
                                                                                );
                                                                        }
                                                                        Err(error) => {
                                                                            let _ = writeln!(serial::SerialWriter, "ERROR: AC97 PCM playback test failed: {}", error);
                                                                            halt_forever();
                                                                        }
                                                                    }
                                                                }
                                                                Err(error) => {
                                                                    let _ = writeln!(
                                                                        serial::SerialWriter,
                                                                        "ERROR: FAT32 QEMU integration failed: {}",
                                                                        error
                                                                    );
                                                                    halt_forever();
                                                                }
                                                            }
                                                            if !ahci::dma_retirement_gate_self_check(
                                                            ) {
                                                                let _ = serial::write_line(
                                                                    "ERROR: AHCI DMA retirement gate self-check failed",
                                                                );
                                                                halt_forever();
                                                            }
                                                            let _ = serial::write_line(
                                                                "[OK] AHCI DMA retirement gate: all 15 unsafe fence combinations reject frame release",
                                                            );
                                                            if !ahci::dma_recovery_quarantine_self_check() {
                                                                let _ = serial::write_line(
                                                                    "ERROR: AHCI DMA recovery quarantine self-check failed",
                                                                );
                                                                halt_forever();
                                                            }
                                                            if !ahci::recovery_fault_injection_self_check() {
                                                                let _ = serial::write_line(
                                                                    "ERROR: AHCI recovery fault-injection self-check failed",
                                                                );
                                                                halt_forever();
                                                            }
                                                            let _ = serial::write_line(
                                                                "[OK] AHCI recovery fault injection: all 14 recovery boundaries fail closed and stop subsequent stages",
                                                            );
                                                            let _ = serial::write_line(
                                                                "[OK] AHCI DMA failure containment: READY/PREPARING slots quarantined and EMPTY slots preserved",
                                                            );
                                                            match ahci::run_qemu_link_reset_self_test(
                                                                &device_info,
                                                            ) {
                                                                Ok(()) => {
                                                                    let mut recovery_sector = [0_u8; 4096];
                                                                    match block::read(
                                                                        device_info.block_device_id,
                                                                        0,
                                                                        1,
                                                                        &mut recovery_sector[..sector_length],
                                                                    ) {
                                                                        Ok(()) => {
                                                                            let _ = serial::write_line(
                                                                                "[OK] AHCI command-engine restart: idle stop/start and subsequent block read verified",
                                                                            );
                                                                        }
                                                                        Err(error) => {
                                                                            let _ = writeln!(
                                                                                serial::SerialWriter,
                                                                                "[WARN] AHCI post-recovery block read failed: {:?}",
                                                                                error
                                                                            );
                                                                        }
                                                                    }
                                                                }
                                                                Err(error) => {
                                                                    let _ = writeln!(
                                                                        serial::SerialWriter,
                                                                        "[WARN] AHCI SATA link-reset self-check failed: {:?}",
                                                                        error
                                                                    );
                                                                }
                                                            }

                                                            match run_ahci_multisector_self_test(
                                                                &device_info,
                                                            ) {
                                                                Ok((start_lba, sectors)) => {
                                                                    let _ = writeln!(
                                                                        serial::SerialWriter,
                                                                        "[OK] AHCI multi-sector block I/O: LBA {}..{}, {} sectors verified across DMA chunks and restored",
                                                                        start_lba,
                                                                        start_lba
                                                                            + u64::from(sectors)
                                                                            - 1,
                                                                        sectors
                                                                    );
                                                                }
                                                                Err(error) => {
                                                                    let _ = writeln!(
                                                                        serial::SerialWriter,
                                                                        "[WARN] AHCI multi-sector self-check failed: {:?}",
                                                                        error
                                                                    );
                                                                }
                                                            }
                                                            match run_ahci_block_rw_self_test(
                                                                &device_info,
                                                            ) {
                                                                Ok(lba) => {
                                                                    let _ = writeln!(
                                                                        serial::SerialWriter,
                                                                        "[OK] AHCI block write/readback: LBA {}, data verified and original sector restored",
                                                                        lba
                                                                    );
                                                                }
                                                                Err(error) => {
                                                                    let _ = writeln!(
                                                                        serial::SerialWriter,
                                                                        "[WARN] AHCI block write/readback self-check failed: {:?}",
                                                                        error
                                                                    );
                                                                }
                                                            }
                                                        }
                                                    }
                                                    Err(error) => {
                                                        all_initialized_sata_devices_are_qemu_test =
                                                            false;
                                                        let _ = writeln!(
                                                            serial::SerialWriter,
                                                            "[WARN] AHCI command engine or SATA initialization deferred safely: {:?}",
                                                            error
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                        if qemu_test_controller
                                            && all_initialized_sata_devices_are_qemu_test
                                            && initialized_sata_devices >= 2
                                        {
                                            ahci::register_qemu_test_controller_for_late_quiesce(
                                                controller,
                                            );
                                        }
                                        if initialized_sata_devices >= 2 {
                                            let _ = writeln!(
                                                serial::SerialWriter,
                                                "[OK] AHCI multi-disk: {} SATA devices registered independently",
                                                initialized_sata_devices
                                            );
                                        } else {
                                            let _ = writeln!(
                                                serial::SerialWriter,
                                                "[WARN] AHCI multi-disk test requires at least 2 SATA devices; found {}",
                                                initialized_sata_devices
                                            );
                                        }
                                    } else {
                                        let _ = serial::write_line(
                                            "[WARN] AHCI mode is disabled; port registers were not read",
                                        );
                                    }
                                }
                                Err(error) => {
                                    let _ = writeln!(
                                        serial::SerialWriter,
                                        "[WARN] AHCI register inspection deferred: {:?}",
                                        error
                                    );
                                }
                            }
                        }
                        Err(error) => {
                            let _ = writeln!(
                                serial::SerialWriter,
                                "[WARN] AHCI MMIO mapping deferred safely: {:?}",
                                error
                            );
                        }
                    }
                }
                Err(error) => {
                    let _ = writeln!(
                        serial::SerialWriter,
                        "[AHCI] controller discovery rejected: {:?}",
                        error
                    );
                }
            }
        }
        let _ = writeln!(
            serial::SerialWriter,
            "[PCI] {:02x}:{:02x}.{} vendor={:04x} device={:04x} class={:02x}:{:02x}:{:02x} command={:04x} irq={}",
            device.address.bus,
            device.address.device,
            device.address.function,
            device.vendor_id,
            device.device_id,
            device.class_code,
            device.subclass,
            device.programming_interface,
            device.command,
            device.interrupt_line
        );
    });
    let _ = writeln!(
        serial::SerialWriter,
        "[OK] PCI bus discovery: {} device(s), {} storage, {} network, {} display, {} bridges; {} driver(s) bound",
        pci_summary.devices,
        pci_summary.storage_controllers,
        pci_summary.network_controllers,
        pci_summary.display_controllers,
        pci_summary.bridges,
        pci_summary.drivers_bound
    );
    let _ = writeln!(
        serial::SerialWriter,
        "[DMA INVENTORY] {} PCI requester(s) currently have bus mastering enabled; {} have a unique prepared VT-d domain (all contexts remain non-present)",
        bus_master_enabled_count,
        bus_master_domain_count
    );

    if ne2000::mac_address().is_some() {
        match net_runtime::acquire_dhcp(100_000) {
            Some(lease) => {
                if net_runtime::install_lease(lease) {
                    let _ = serial::write_line(
                        "[OK] IPv4 configuration installed in the network runtime",
                    );
                } else {
                    let _ = serial::write_line(
                        "[WARN] DHCP ACK rejected: invalid network configuration",
                    );
                }
                if let Some(answer) = net_runtime::resolve_dns(b"example.com", 100_000) {
                    let _ = writeln!(
                        serial::SerialWriter,
                        "[OK] DNS A lookup example.com: {}.{}.{}.{} (TTL {}s)",
                        answer.address[0],
                        answer.address[1],
                        answer.address[2],
                        answer.address[3],
                        answer.ttl
                    );
                } else {
                    let _ = serial::write_line(
                        "[WARN] DNS runtime lookup did not complete during bounded startup validation",
                    );
                }
                let _ = writeln!(
                    serial::SerialWriter,
                    "[OK] DHCPv4 lease acquired: {}.{}.{}.{}; router {}.{}.{}.{}; DNS {}.{}.{}.{}; lease {} seconds",
                    lease.address[0],
                    lease.address[1],
                    lease.address[2],
                    lease.address[3],
                    lease.router[0],
                    lease.router[1],
                    lease.router[2],
                    lease.router[3],
                    lease.dns[0],
                    lease.dns[1],
                    lease.dns[2],
                    lease.dns[3],
                    lease.lease_seconds
                );
            }
            None => {
                let _ = serial::write_line(
                    "[WARN] DHCPv4 did not complete within the bounded startup poll; network configuration remains unavailable",
                );
            }
        }
    }

    if let Err(error) = apic::initialize(&apic_info, &apic_registers) {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Local APIC initialization: {:?}",
            error
        );
        halt_forever();
    }
    let _ = serial::write_line(
        "[OK] Local APIC initialized: TPR blocked, supported LVT entries masked, SVR enabled",
    );

    let ioapic_summary = match ioapic::initialize(&acpi_summary, &pat_info) {
        Ok(summary) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] IOAPIC: {} controllers, {} redirection entries masked",
                summary.controller_count,
                summary.masked_redirection_entries
            );
            summary
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: IOAPIC initialization: {:?}",
                error
            );
            halt_forever();
        }
    };

    // Program one route per unique GSI. Firmware overrides can alias an ISA
    // source to another source's GSI (notably IRQ0 -> GSI2 while IRQ2 defaults
    // to GSI2); programming both would overwrite the first vector.
    let mut configured_gsis = [u32::MAX; 16];
    let mut configured_gsi_count = 0_usize;
    let mut configured_routes = 0_u8;
    let mut skipped_gsi_aliases = 0_u8;
    for irq in 0..16_u8 {
        let route = match ioapic::resolve_isa_irq(&acpi_summary, &ioapic_summary, irq) {
            Ok(route) => route,
            Err(ioapic::IoApicError::GsiNotCovered) => continue,
            Err(error) => {
                let _ = writeln!(
                    serial::SerialWriter,
                    "ERROR: ISA IRQ {} route resolution: {:?}",
                    irq,
                    error
                );
                halt_forever();
            }
        };

        if configured_gsis[..configured_gsi_count].contains(&route.global_system_interrupt) {
            skipped_gsi_aliases += 1;
            continue;
        }

        if let Err(error) =
            ioapic::configure_route_masked(&ioapic_summary, &route, apic_registers.apic_id)
        {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: ISA IRQ {} masked route configuration: {:?}",
                irq,
                error
            );
            halt_forever();
        }
        configured_gsis[configured_gsi_count] = route.global_system_interrupt;
        configured_gsi_count += 1;
        configured_routes += 1;
    }

    let _ = writeln!(
        serial::SerialWriter,
        "[OK] IOAPIC: {} unique legacy ISA routes configured, {} duplicate GSI aliases skipped, all remain masked",
        configured_routes,
        skipped_gsi_aliases
    );

    // Install a minimal, non-blocking one-shot PIT handler before opening IRQ0.
    let irq0_route = match ioapic::resolve_isa_irq(&acpi_summary, &ioapic_summary, 0) {
        Ok(route) => route,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: IRQ0 route resolution: {:?}",
                error
            );
            halt_forever();
        }
    };
    if let Err(error) = exception::register_irq_handler(0, pit::interrupt_handler) {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: IRQ0 handler registration: {:?}",
            error
        );
        halt_forever();
    }
    if let Err(error) =
        exception::register_vector_handler(timer::LAPIC_TIMER_VECTOR, timer::interrupt_handler)
    {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: LAPIC timer vector registration: {:?}",
            error
        );
        halt_forever();
    }
    let _ =
        serial::write_line("[OK] LAPIC timer vector 0x40 registered; timer source remains masked");

    if let Err(error) = pit::initialize_one_shot(11_932) {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: PIT initialization: {:?}",
            error
        );
        halt_forever();
    }

    // TPR is lowered only after every other IOAPIC entry has been verified masked.
    if let Err(error) = apic::set_task_priority(0) {
        let _ = writeln!(serial::SerialWriter, "ERROR: Local APIC TPR: {:?}", error);
        halt_forever();
    }
    if let Err(error) = ioapic::unmask_irq0(
        &acpi_summary,
        &ioapic_summary,
        &irq0_route,
        apic_registers.apic_id,
    ) {
        let _ = writeln!(serial::SerialWriter, "ERROR: IRQ0 unmask: {:?}", error);
        halt_forever();
    }

    let _ = serial::write_line(
        "[OK] IRQ0 armed: one-shot PIT, dedicated handler, all other IOAPIC routes masked",
    );
    // STI's interrupt shadow makes the following HLT an atomic wait:
    // a pending IRQ0 cannot be serviced before the CPU reaches HLT.
    // CLI immediately after wake keeps the rest of early boot single-threaded.
    // SAFETY: IDT, handler, LAPIC, and the single IRQ0 route are ready; all
    // other device routes remain masked and the PIT is programmed one-shot.
    unsafe {
        asm!("sti", "hlt", "cli", options(nostack));
    }

    let delivered = pit::interrupt_count();
    if delivered == 0 {
        let _ = serial::write_line("ERROR: IRQ0 self-check woke without a PIT callback");
        halt_forever();
    }
    let _ = writeln!(
        serial::SerialWriter,
        "[OK] IRQ0 delivery self-check: {} PIT interrupt(s) received",
        delivered
    );

    let calibration = match timer::calibrate_with_pit() {
        Ok(calibration) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] LAPIC timer calibration: {} ticks/10ms, estimated {} Hz (divider 16)",
                calibration.elapsed_lapic_ticks,
                calibration.ticks_per_second
            );
            calibration
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: LAPIC timer calibration: {:?}",
                error
            );
            halt_forever();
        }
    };

    if let Err(error) = timer::start_default_periodic(calibration) {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: LAPIC periodic timer start: {:?}",
            error
        );
        halt_forever();
    }

    // STI's interrupt shadow makes HLT an atomic wait for the first LAPIC tick.
    // CLI immediately after wake keeps the timer stop and verification atomic.
    // SAFETY: The timer vector is registered, the LVT is programmed and unmasked,
    // and the dispatcher sends EOI after the callback.
    unsafe {
        asm!("sti", "hlt", "cli", options(nostack));
    }

    if let Err(error) = timer::stop() {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: LAPIC timer stop after self-check: {:?}",
            error
        );
        halt_forever();
    }

    let timer_ticks = timer::ticks();
    if timer_ticks == 0 {
        let _ = serial::write_line("ERROR: LAPIC timer self-check received no tick");
        halt_forever();
    }
    let _ = writeln!(
        serial::SerialWriter,
        "[OK] LAPIC periodic timer self-check: {} tick(s) at 100 Hz; timer masked",
        timer_ticks
    );

    // Start APs only after BSP interrupt routing, the PIT delay source, and
    // the local APIC have passed their runtime self-checks. Startup is
    // serialized because every AP temporarily shares one trampoline handoff.
    match pit::delay_microseconds(10_000) {
        Ok(()) => {
            let _ = serial::write_line("[OK] PIT channel 2 delay self-check");
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: PIT channel 2 delay self-check: {:?}",
                error
            );
            halt_forever();
        }
    }
    match scheduler::runqueue_self_check() {
        Ok(cpu_queues) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] per-CPU run queues: {} queues, FIFO and capacity verified",
                cpu_queues
            );
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: per-CPU run queue self-check: {:?}",
                error
            );
            halt_forever();
        }
    }

    let mut online_cpus = 1_usize;
    for logical_id in 1..smp_summary.eligible_cpus {
        match smp::start_application_processor(logical_id) {
            Ok(()) => {
                online_cpus += 1;
                let _ = writeln!(
                    serial::SerialWriter,
                    "[OK] AP logical CPU {} online",
                    logical_id
                );
            }
            Err(error) => {
                let _ = writeln!(
                    serial::SerialWriter,
                    "ERROR: AP logical CPU {} startup: {:?}",
                    logical_id,
                    error
                );
            }
        }
    }

    if online_cpus != smp_summary.eligible_cpus {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: SMP startup incomplete: {}/{} CPUs online",
            online_cpus,
            smp_summary.eligible_cpus
        );
        halt_forever();
    }

    let _ = writeln!(
        serial::SerialWriter,
        "[OK] SMP AP startup self-check: {}/{} CPUs online",
        online_cpus,
        smp_summary.eligible_cpus
    );

    match vmm::tlb_shootdown_self_check() {
        Ok(acknowledged) if acknowledged == online_cpus.saturating_sub(1) => {
            let _ = writeln!(
                serial::SerialWriter,
                "[OK] SMP TLB shootdown: IPI 0x41 acknowledged by {}/{} remote CPUs",
                acknowledged,
                online_cpus.saturating_sub(1)
            );
        }
        Ok(acknowledged) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: SMP TLB shootdown acknowledged {}/{} remote CPUs",
                acknowledged,
                online_cpus.saturating_sub(1)
            );
            halt_forever();
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: SMP TLB shootdown self-check: {:?}",
                error
            );
            halt_forever();
        }
    }

    if let Err(error) = user_elf::self_check() {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 ELF loader self-check: {:?}",
            error
        );
        halt_forever();
    }
    let _ = serial::write_line(
        "[OK] Ring 3 ELF loader: ELF64 x86_64 header, bounded PT_LOAD parsing, and W^X rejection verified",
    );
    if let Err(error) = driver_response::self_check() {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: driver response protocol self-check: {:?}",
            error
        );
        halt_forever();
    }
    let _ = serial::write_line(
        "[OK] Driver response ABI: bounded 24-byte IPC completion encoding verified",
    );

    let task_a_id = match scheduler::spawn(scheduler_test_task_a) {
        Ok(task_id) => task_id,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: scheduler task A creation failed: {:?}",
                error
            );
            halt_forever();
        }
    };
    if let Err(error) = device_broker::self_check(task_a_id) {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: device broker capability and block dispatch self-check failed: {:?}",
            error
        );
        halt_forever();
    }
    let _ = serial::write_line(
        "[OK] device broker: PCI identity, capability rights, block read dispatch, and write denial verified",
    );

    let task_b_id = match scheduler::spawn(scheduler_test_task_b) {
        Ok(task_id) => task_id,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: scheduler task B creation failed: {:?}",
                error
            );
            halt_forever();
        }
    };

    if let Err(error) = capability::adversarial_self_check(task_a_id, task_b_id) {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: DRI-6 capability adversarial self-check: {:?}",
            error
        );
        halt_forever();
    }
    let _ = serial::write_line(
        "[OK] DRI-6 capability adversarial checks: 32 forged-generation variants, owner/object spoofing, and 32 stale-generation reuse cycles rejected",
    );

    if let Err(error) = ipc::adversarial_endpoint_self_check(task_a_id, task_b_id) {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: DRI-6 endpoint adversarial self-check: {:?}",
            error
        );
        halt_forever();
    }
    let _ = serial::write_line(
        "[OK] DRI-6 endpoint adversarial checks: generation exhaustion, forged IDs, owner spoofing, stale IDs, and 32 endpoint reuse cycles verified",
    );

    let ap_tasks: [fn(); 3] = [
        scheduler_test_task_ap1,
        scheduler_test_task_ap2,
        scheduler_test_task_ap3,
    ];
    let mut ap_task_ids = [None; 3];
    for (logical_id, task) in ap_tasks.iter().enumerate() {
        if logical_id + 1 >= online_cpus {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: scheduler task assignment missing CPU {}",
                logical_id + 1
            );
            halt_forever();
        }
        ap_task_ids[logical_id] = match scheduler::spawn_on(logical_id + 1, *task) {
            Ok(task_id) => Some(task_id),
            Err(error) => {
                let _ = writeln!(
                    serial::SerialWriter,
                    "ERROR: scheduler task assignment failed for CPU {}: {:?}",
                    logical_id + 1,
                    error
                );
                halt_forever();
            }
        };
    }

    let premature_yield_rejected = scheduler::yield_now()
        == Err(scheduler::SchedulerError::NotRunning)
        && matches!(
            scheduler::task_statistics(task_a_id),
            Some(stats) if stats.voluntary_yields == 0
        );
    if !premature_yield_rejected {
        let _ = serial::write_line("ERROR: scheduler accepted yield before run");
        halt_forever();
    }
    let _ = serial::write_line("[OK] scheduler rejects yield before run");

    let unfinished_task_rejection_valid = scheduler::reap_finished(task_a_id)
        == Err(scheduler::SchedulerError::InvalidTaskState)
        && scheduler::reap_finished(task_b_id) == Err(scheduler::SchedulerError::InvalidTaskState)
        && matches!(
            scheduler::task_statistics(task_a_id),
            Some(stats) if !stats.completed
        );
    if !unfinished_task_rejection_valid {
        let _ = serial::write_line("ERROR: scheduler accepted reclamation of unfinished task");
        halt_forever();
    }

    if !scheduler::idle_task_reclamation_self_check() {
        let _ =
            serial::write_line("ERROR: scheduler allowed reclamation of the reserved idle task");
        halt_forever();
    }
    let _ = serial::write_line("[OK] scheduler lifecycle: reserved idle task cannot be reclaimed");

    if let Err(error) = timer::start_default_periodic(calibration) {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: scheduler timer start: {:?}",
            error
        );
        halt_forever();
    }
    let _ =
        serial::write_line("[OK] scheduler task execution: interrupts enabled, LAPIC timer active");

    match scheduler::run() {
        Ok(2)
            if SCHEDULER_TASK_A_STEPS.load(Ordering::Acquire) == 3
                && SCHEDULER_TASK_B_STEPS.load(Ordering::Acquire) == 3
                && SCHEDULER_CAPABILITY_CHECKS.load(Ordering::Acquire) == 1 =>
        {
            if let Err(error) = timer::stop() {
                let _ = writeln!(
                    serial::SerialWriter,
                    "ERROR: scheduler timer stop: {:?}",
                    error
                );
                halt_forever();
            }
            let mut ap_tasks_completed = true;
            for counter in SCHEDULER_AP_STEPS.iter() {
                for _ in 0..10_000_000 {
                    if counter.load(Ordering::Acquire) == 1 {
                        break;
                    }
                    core::hint::spin_loop();
                }
                if counter.load(Ordering::Acquire) != 1 {
                    ap_tasks_completed = false;
                }
            }

            if !ap_tasks_completed {
                let _ = serial::write_line("ERROR: AP scheduler task distribution incomplete");
                halt_forever();
            }

            let task_a_stats = scheduler::task_statistics(task_a_id);
            let task_b_stats = scheduler::task_statistics(task_b_id);
            let bsp_statistics_valid = matches!(
                task_a_stats,
                Some(stats)
                    if stats.dispatches == 4
                        && stats.voluntary_yields == 3
                        && stats.timer_interrupts > 0
                        && stats.completed
            ) && matches!(
                task_b_stats,
                Some(stats)
                    if stats.dispatches == 4
                        && stats.voluntary_yields == 3
                        && stats.timer_interrupts > 0
                        && stats.completed
            );
            if !bsp_statistics_valid {
                let _ = writeln!(
                    serial::SerialWriter,
                    "ERROR: BSP task statistics invalid: A={:?}, B={:?}",
                    task_a_stats,
                    task_b_stats
                );
                halt_forever();
            }

            let mut ap_statistics_valid = true;
            for task_id in ap_task_ids.iter().flatten() {
                let mut completed = false;
                for _ in 0..10_000_000 {
                    if matches!(
                        scheduler::task_statistics(*task_id),
                        Some(stats) if stats.dispatches == 1 && stats.completed
                    ) {
                        completed = true;
                        break;
                    }
                    core::hint::spin_loop();
                }
                if !completed {
                    ap_statistics_valid = false;
                }
            }
            if !ap_statistics_valid {
                let _ = serial::write_line("ERROR: AP task statistics invalid");
                halt_forever();
            }

            if scheduler::join(task_a_id).is_err() || scheduler::join(task_b_id).is_err() {
                let _ = serial::write_line("ERROR: scheduler join failed for completed tasks");
                halt_forever();
            }
            let _ =
                serial::write_line("[OK] scheduler task join: completed task handles acknowledged");

            let _ = serial::write_line(
                "[OK] scheduler task statistics: BSP dispatch/yield/completion and AP completion verified",
            );
            let _ = serial::write_line(
                "[OK] scheduler interrupt accounting: both BSP tasks received LAPIC timer interrupts",
            );
            let _ = serial::write_line(
                "[OK] scheduler cooperative context-switch: 2 tasks, 6 yields, 2 completed",
            );
            let _ = serial::write_line(
                "[OK] per-CPU scheduler dispatch: AP CPUs 1, 2, 3 each completed 1 task",
            );

            if scheduler::reap_finished(task_a_id).is_err()
                || scheduler::reap_finished(task_b_id).is_err()
                || scheduler::task_statistics(task_b_id).is_some()
                || scheduler::join(task_a_id) != Err(scheduler::SchedulerError::InvalidTaskState)
            {
                let _ = serial::write_line("ERROR: completed task reclamation failed");
                halt_forever();
            }

            let reused_task_id = match scheduler::spawn(scheduler_test_task_reused) {
                Ok(task_id) => task_id,
                Err(error) => {
                    let _ = writeln!(
                        serial::SerialWriter,
                        "ERROR: task slot reuse spawn failed: {:?}",
                        error
                    );
                    halt_forever();
                }
            };
            if reused_task_id.index() != task_a_id.index()
                || reused_task_id == task_a_id
                || scheduler::task_statistics(task_a_id).is_some()
                || scheduler::reap_finished(task_a_id)
                    != Err(scheduler::SchedulerError::InvalidTaskState)
            {
                let _ =
                    serial::write_line("ERROR: stale task handle remained valid after slot reuse");
                halt_forever();
            }

            match scheduler::run() {
                Ok(1) if SCHEDULER_REUSED_TASK_STEPS.load(Ordering::Acquire) == 1 => {}
                Ok(completed) => {
                    let _ = writeln!(
                        serial::SerialWriter,
                        "ERROR: reused task execution incomplete: {} tasks completed",
                        completed
                    );
                    halt_forever();
                }
                Err(error) => {
                    let _ = writeln!(
                        serial::SerialWriter,
                        "ERROR: reused task scheduler run failed: {:?}",
                        error
                    );
                    halt_forever();
                }
            }

            let reused_stats = scheduler::task_statistics(reused_task_id);
            if !matches!(
                reused_stats,
                Some(stats)
                    if stats.dispatches == 1
                        && stats.voluntary_yields == 0
                        && stats.timer_interrupts == 0
                        && stats.completed
            ) {
                let _ = writeln!(
                    serial::SerialWriter,
                    "ERROR: reused task statistics were not reset: {:?}",
                    reused_stats
                );
                halt_forever();
            }

            let _ = serial::write_line(
                "[OK] scheduler task lifecycle: finished slots reclaimed, stack cleared, slot reused with reset statistics",
            );

            let blocked_task_id = match scheduler::spawn(scheduler_test_task_blocked) {
                Ok(task_id) => task_id,
                Err(error) => {
                    let _ = writeln!(
                        serial::SerialWriter,
                        "ERROR: blocked task spawn failed: {:?}",
                        error
                    );
                    halt_forever();
                }
            };
            // SAFETY: The handle is written before either test task is dispatched.
            unsafe {
                core::ptr::addr_of_mut!(SCHEDULER_BLOCKED_TASK_ID).write(Some(blocked_task_id));
            }
            if scheduler::spawn(scheduler_test_task_waker).is_err() {
                let _ = serial::write_line("ERROR: waker task spawn failed");
                halt_forever();
            }
            match scheduler::run() {
                Ok(2)
                    if SCHEDULER_BLOCKED_TASK_STEPS.load(Ordering::Acquire) == 2
                        && SCHEDULER_WAKER_TASK_STEPS.load(Ordering::Acquire) == 1 =>
                {
                    let _ = serial::write_line(
                        "[OK] scheduler blocking/wakeup: blocked task resumed after explicit wake",
                    );
                }
                Ok(completed) => {
                    let _ = writeln!(
                        serial::SerialWriter,
                        "ERROR: blocking/wakeup test incomplete: {} tasks completed, blocked steps {}, waker steps {}",
                        completed,
                        SCHEDULER_BLOCKED_TASK_STEPS.load(Ordering::Acquire),
                        SCHEDULER_WAKER_TASK_STEPS.load(Ordering::Acquire)
                    );
                    halt_forever();
                }
                Err(error) => {
                    let _ = writeln!(
                        serial::SerialWriter,
                        "ERROR: blocking/wakeup scheduler failed: {:?}",
                        error
                    );
                    halt_forever();
                }
            }
        }
        Ok(completed) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: scheduler self-check incomplete: {} tasks completed",
                completed
            );
            halt_forever();
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: scheduler self-check: {:?}",
                error
            );
            halt_forever();
        }
    }

    let _ = serial::write_line(
        "[OK] driver capability table: owner, rights, generation, revocation verified",
    );
    run_ring3_smoke_test();
    run_ring3_ahci_driver_launch_test();
    run_ring3_ipc_process_test();
    run_ring3_exception_isolation_test();
    run_ring3_ipc_blocking_test();
    run_ring3_preemption_test(calibration);
    run_ring3_block_driver_test();

    if let Err(error) = scheduler::shutdown_application_processors() {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: application processor shutdown failed before device quiescence: {:?}",
            error
        );
        halt_forever();
    }
    let _ = serial::write_line(
        "[OK] SMP scheduler shutdown: all AP workers stopped after user services completed",
    );

    // Keep the AHCI controller and its DMA resources active: SawitOS uses the
    // mounted FAT32 volume after the kernel self-checks have completed.
    // VT-d translation was activated before any AHCI bus mastering.

    run_sawitos_shell()
}

fn run_sawitos_shell() -> ! {
    const STACK_TOP: u64 = 0x0080_0000;
    const STACK_PAGES: u64 = 16;
    const STACK_BASE: u64 = STACK_TOP - STACK_PAGES * 4096;
    let mut address_space = match vmm::create_address_space() {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: SawitOS address space: {:?}",
                error
            );
            halt_forever();
        }
    };
    let loaded = match unsafe { user_elf::load(SAWITOS_SHELL_ELF, &address_space) } {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: SawitOS shell ELF load: {:?}",
                error
            );
            halt_forever();
        }
    };
    let mut stack_frames = [0_u64; STACK_PAGES as usize];
    for page in 0..STACK_PAGES {
        let virtual_address = STACK_BASE + page * 4096;
        let stack_frame = allocate_ring3_test_frame("SawitOS shell stack");
        stack_frames[page as usize] = stack_frame;
        if let Err(error) = unsafe {
            address_space.map_page(virtual_address, stack_frame, vmm::PageFlags::USER_DATA)
        } {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: SawitOS shell stack mapping at {:#x}: {:?}",
                virtual_address,
                error
            );
            halt_forever();
        }
    }
    let task = match unsafe {
        scheduler::spawn_user_in_address_space(loaded.entry, STACK_TOP, &address_space)
    } {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: SawitOS shell task creation: {:?}",
                error
            );
            halt_forever();
        }
    };
    syscall::register_sawitos_task(task);
    let _ = serial::write_line("[OK] SawitOS shell: Ring 3 process launched; COM1 console ready");
    if let Err(error) = scheduler::run() {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: SawitOS shell scheduler: {:?}",
            error
        );
        halt_forever();
    }
    syscall::unregister_sawitos_task(task);
    if scheduler::reap_finished(task).is_err() {
        let _ = serial::write_line("ERROR: SawitOS shell task reaping failed");
        halt_forever();
    }
    if unsafe { user_elf::unload(SAWITOS_SHELL_ELF, &address_space, loaded) }.is_err() {
        let _ = serial::write_line("ERROR: SawitOS shell ELF cleanup failed");
        halt_forever();
    }
    for page in 0..STACK_PAGES {
        let virtual_address = STACK_BASE + page * 4096;
        unmap_ring3_test_page(&address_space, virtual_address, stack_frames[page as usize]);
    }
    if unsafe { address_space.destroy() }.is_err() {
        let _ = serial::write_line("ERROR: SawitOS shell address-space cleanup failed");
        halt_forever();
    }
    for frame in stack_frames {
        if pmm::free_frame(frame).is_err() {
            let _ = serial::write_line("ERROR: SawitOS shell stack-frame cleanup failed");
            halt_forever();
        }
    }
    halt_forever()
}

fn run_ring3_ahci_driver_launch_test() {
    const DRIVER_DATA_PAGE: u64 = 0x0050_0000;
    const DRIVER_REQUEST_PAGE: u64 = 0x0060_0000;
    const DRIVER_STACK_PAGE: u64 = 0x007f_f000;
    const DRIVER_STACK_TOP: u64 = 0x0080_0000;
    const DRIVER_REQUEST_ID: u64 = 1;
    const DRIVER_TRANSFER_LENGTH: u32 = 512;

    let device = device_broker::first_bound_block_device_id().unwrap_or_else(|| {
        let _ = serial::write_line("ERROR: AHCI Ring 3 driver has no bound block device");
        halt_forever();
    });
    let mut address_space = match vmm::create_address_space() {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: AHCI Ring 3 address space: {:?}",
                error
            );
            halt_forever();
        }
    };
    let loaded = match unsafe { user_elf::load(AHCI_RING3_DRIVER_ELF, &address_space) } {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: AHCI Ring 3 ELF load: {:?}",
                error
            );
            halt_forever();
        }
    };
    let data_frame = allocate_ring3_test_frame("AHCI driver data");
    let request_frame = allocate_ring3_test_frame("AHCI driver request");
    let stack_frame = allocate_ring3_test_frame("AHCI driver stack");
    let mapped = unsafe {
        address_space
            .map_page(DRIVER_DATA_PAGE, data_frame, vmm::PageFlags::USER_DATA)
            .and_then(|()| {
                address_space.map_page(
                    DRIVER_REQUEST_PAGE,
                    request_frame,
                    vmm::PageFlags::USER_DATA,
                )
            })
            .and_then(|()| {
                address_space.map_page(DRIVER_STACK_PAGE, stack_frame, vmm::PageFlags::USER_DATA)
            })
    };
    if let Err(error) = mapped {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: AHCI Ring 3 user memory mapping: {:?}",
            error
        );
        halt_forever();
    }

    let task_id = match unsafe {
        scheduler::spawn_user_in_address_space(loaded.entry, DRIVER_STACK_TOP, &address_space)
    } {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: AHCI Ring 3 task launch: {:?}",
                error
            );
            halt_forever();
        }
    };
    let capability = match device_broker::grant_block_access(task_id, device, false) {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: AHCI Ring 3 block capability grant: {:?}",
                error
            );
            halt_forever();
        }
    };

    // Fixed-width protocol request: READ LBA 0, 512 bytes, request ID 1.
    // The data and request pages are user-mapped, while the capability is
    // scoped to this task and carries READ rights only.
    write_ring3_test_u64(
        request_frame,
        0,
        u64::from(driver_protocol::DRIVER_PROTOCOL_VERSION)
            | (u64::from(driver_protocol::DriverOperation::Read as u16) << 16),
        "AHCI driver request header",
    );
    write_ring3_test_u64(
        request_frame,
        8,
        capability.as_raw(),
        "AHCI driver request capability",
    );
    write_ring3_test_u64(
        request_frame,
        16,
        DRIVER_REQUEST_ID,
        "AHCI driver request ID",
    );
    write_ring3_test_u64(request_frame, 24, 0, "AHCI driver request LBA");
    write_ring3_test_u64(
        request_frame,
        32,
        DRIVER_DATA_PAGE,
        "AHCI driver request buffer",
    );
    write_ring3_test_u64(
        request_frame,
        40,
        u64::from(DRIVER_TRANSFER_LENGTH),
        "AHCI driver request length",
    );

    if let Err(error) = scheduler::run() {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: AHCI Ring 3 scheduler run: {:?}",
            error
        );
        halt_forever();
    }
    if !matches!(scheduler::task_statistics(task_id), Some(stats) if stats.completed) {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: AHCI Ring 3 block request did not complete: {:?}",
            scheduler::task_statistics(task_id)
        );
        halt_forever();
    }
    if scheduler::reap_finished(task_id).is_err() {
        let _ = serial::write_line("ERROR: AHCI Ring 3 driver task reaping failed");
        halt_forever();
    }
    if unsafe { user_elf::unload(AHCI_RING3_DRIVER_ELF, &address_space, loaded) }.is_err() {
        let _ = serial::write_line("ERROR: AHCI Ring 3 driver ELF cleanup failed");
        halt_forever();
    }
    unmap_ring3_test_page(&address_space, DRIVER_STACK_PAGE, stack_frame);
    unmap_ring3_test_page(&address_space, DRIVER_REQUEST_PAGE, request_frame);
    unmap_ring3_test_page(&address_space, DRIVER_DATA_PAGE, data_frame);
    if unsafe { address_space.destroy() }.is_err()
        || pmm::free_frame(stack_frame).is_err()
        || pmm::free_frame(request_frame).is_err()
        || pmm::free_frame(data_frame).is_err()
    {
        let _ = serial::write_line("ERROR: AHCI Ring 3 driver address-space cleanup failed");
        halt_forever();
    }
    let _ = serial::write_line(
        "[OK] AHCI Ring 3 ELF: rejected a write with READ-only capability, completed a capability-checked 512-byte block read, exited, and released private frames",
    );
}

fn run_ring3_smoke_test() {
    const USER_CODE: u64 = 0x0040_0000;
    const USER_STATUS: u64 = 0x0050_0000;
    const USER_STACK_PAGE: u64 = 0x007f_f000;
    const USER_STACK_TOP: u64 = 0x0080_0000;

    let mut address_space = match vmm::create_address_space() {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 address-space creation: {:?}",
                error
            );
            halt_forever();
        }
    };

    let code_frame = match pmm::allocate_zeroed_frame_below(u64::MAX) {
        Ok(Some(frame)) => frame,
        Ok(None) => {
            let _ = serial::write_line("ERROR: Ring 3 code frame allocation failed");
            halt_forever();
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 code frame allocation: {:?}",
                error
            );
            halt_forever();
        }
    };
    let status_frame = match pmm::allocate_zeroed_frame_below(u64::MAX) {
        Ok(Some(frame)) => frame,
        Ok(None) => {
            let _ = serial::write_line("ERROR: Ring 3 status frame allocation failed");
            halt_forever();
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 status frame allocation: {:?}",
                error
            );
            halt_forever();
        }
    };
    let stack_frame = match pmm::allocate_zeroed_frame_below(u64::MAX) {
        Ok(Some(frame)) => frame,
        Ok(None) => {
            let _ = serial::write_line("ERROR: Ring 3 stack frame allocation failed");
            halt_forever();
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 stack frame allocation: {:?}",
                error
            );
            halt_forever();
        }
    };

    // Exercise Ping, ABI version, errno paths, inline IPC, user-buffer IPC, and exit.
    // Any unexpected result branches to UD2; status=2 is written only on full success.
    let user_program: [u8; 443] = [
        0xb8, 0x00, 0x00, 0x00, 0x00, 0xcd, 0x80, 0x48, 0x3d, 0x4b, 0x49, 0x53, 0x57, 0x0f, 0x85,
        0xa6, 0x01, 0x00, 0x00, 0xb8, 0x01, 0x00, 0x00, 0x00, 0xcd, 0x80, 0x3d, 0x01, 0x00, 0x00,
        0x00, 0x0f, 0x85, 0x94, 0x01, 0x00, 0x00, 0xb8, 0x63, 0x00, 0x00, 0x00, 0xcd, 0x80, 0x48,
        0x3d, 0xda, 0xff, 0xff, 0xff, 0x0f, 0x85, 0x81, 0x01, 0x00, 0x00, 0xb8, 0x02, 0x00, 0x00,
        0x00, 0xbf, 0x63, 0x00, 0x00, 0x00, 0xbe, 0x42, 0x00, 0x00, 0x00, 0xba, 0x01, 0x00, 0x00,
        0x00, 0xcd, 0x80, 0x48, 0x3d, 0xea, 0xff, 0xff, 0xff, 0x0f, 0x85, 0x5f, 0x01, 0x00, 0x00,
        0xb8, 0x02, 0x00, 0x00, 0x00, 0xbf, 0x00, 0x00, 0x00, 0x00, 0xbe, 0x42, 0x00, 0x00, 0x00,
        0xba, 0x09, 0x00, 0x00, 0x00, 0xcd, 0x80, 0x48, 0x3d, 0xa6, 0xff, 0xff, 0xff, 0x0f, 0x85,
        0x3d, 0x01, 0x00, 0x00, 0xb8, 0x02, 0x00, 0x00, 0x00, 0xbf, 0x00, 0x00, 0x00, 0x00, 0xbe,
        0x42, 0x00, 0x00, 0x00, 0xba, 0x01, 0x00, 0x00, 0x00, 0xcd, 0x80, 0x3d, 0x00, 0x00, 0x00,
        0x00, 0x0f, 0x85, 0x1c, 0x01, 0x00, 0x00, 0xb8, 0x03, 0x00, 0x00, 0x00, 0xbf, 0x00, 0x00,
        0x00, 0x00, 0xcd, 0x80, 0x3d, 0x42, 0x00, 0x00, 0x00, 0x0f, 0x85, 0x05, 0x01, 0x00, 0x00,
        0x48, 0x83, 0xfa, 0x01, 0x0f, 0x85, 0xfb, 0x00, 0x00, 0x00, 0x48, 0x85, 0xf6, 0x0f, 0x84,
        0xf2, 0x00, 0x00, 0x00, 0xb8, 0x03, 0x00, 0x00, 0x00, 0xbf, 0x00, 0x00, 0x00, 0x00, 0xcd,
        0x80, 0x48, 0x3d, 0xf5, 0xff, 0xff, 0xff, 0x0f, 0x85, 0xda, 0x00, 0x00, 0x00, 0xc6, 0x04,
        0x25, 0x10, 0x00, 0x50, 0x00, 0x5a, 0xb8, 0x04, 0x00, 0x00, 0x00, 0xbf, 0x00, 0x00, 0x00,
        0x00, 0xbe, 0x00, 0x00, 0x60, 0x00, 0xba, 0x01, 0x00, 0x00, 0x00, 0xcd, 0x80, 0x48, 0x3d,
        0xf2, 0xff, 0xff, 0xff, 0x0f, 0x85, 0xb0, 0x00, 0x00, 0x00, 0xb8, 0x04, 0x00, 0x00, 0x00,
        0xbf, 0x00, 0x00, 0x00, 0x00, 0xbe, 0x10, 0x00, 0x50, 0x00, 0xba, 0x01, 0x00, 0x00, 0x00,
        0xcd, 0x80, 0x3d, 0x00, 0x00, 0x00, 0x00, 0x0f, 0x85, 0x8f, 0x00, 0x00, 0x00, 0xb8, 0x05,
        0x00, 0x00, 0x00, 0xbf, 0x00, 0x00, 0x00, 0x00, 0xbe, 0x00, 0x00, 0x60, 0x00, 0xba, 0x40,
        0x00, 0x00, 0x00, 0xcd, 0x80, 0x48, 0x3d, 0xf2, 0xff, 0xff, 0xff, 0x0f, 0x85, 0x6d, 0x00,
        0x00, 0x00, 0xb8, 0x05, 0x00, 0x00, 0x00, 0xbf, 0x00, 0x00, 0x00, 0x00, 0xbe, 0x20, 0x00,
        0x50, 0x00, 0xba, 0x40, 0x00, 0x00, 0x00, 0xcd, 0x80, 0x3d, 0x01, 0x00, 0x00, 0x00, 0x0f,
        0x85, 0x4c, 0x00, 0x00, 0x00, 0x48, 0x83, 0xfa, 0x01, 0x0f, 0x85, 0x42, 0x00, 0x00, 0x00,
        0x80, 0x3c, 0x25, 0x20, 0x00, 0x50, 0x00, 0x5a, 0x0f, 0x85, 0x34, 0x00, 0x00, 0x00, 0xb8,
        0x05, 0x00, 0x00, 0x00, 0xbf, 0x00, 0x00, 0x00, 0x00, 0xbe, 0x20, 0x00, 0x50, 0x00, 0xba,
        0x40, 0x00, 0x00, 0x00, 0xcd, 0x80, 0x48, 0x3d, 0xf5, 0xff, 0xff, 0xff, 0x0f, 0x85, 0x12,
        0x00, 0x00, 0x00, 0xc7, 0x04, 0x25, 0x00, 0x00, 0x50, 0x00, 0x02, 0x00, 0x00, 0x00, 0xb8,
        0x06, 0x00, 0x00, 0x00, 0xcd, 0x80, 0x0f, 0x0b,
    ];

    let code_virtual = match hhdm::physical_range_to_virtual(code_frame, 4096) {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 code HHDM mapping: {:?}",
                error
            );
            halt_forever();
        }
    };
    // SAFETY: PMM owns this zeroed frame exclusively until it is mapped below.
    unsafe {
        core::ptr::copy_nonoverlapping(
            user_program.as_ptr(),
            code_virtual as *mut u8,
            user_program.len(),
        );
    }

    let map_result = unsafe {
        address_space
            .map_page(USER_CODE, code_frame, vmm::PageFlags::USER_CODE)
            .and_then(|()| {
                address_space.map_page(USER_STATUS, status_frame, vmm::PageFlags::USER_DATA)
            })
            .and_then(|()| {
                address_space.map_page(USER_STACK_PAGE, stack_frame, vmm::PageFlags::USER_DATA)
            })
    };
    if let Err(error) = map_result {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 user-page mapping: {:?}",
            error
        );
        halt_forever();
    }

    let task_id = match unsafe {
        scheduler::spawn_user_in_address_space(USER_CODE, USER_STACK_TOP, &address_space)
    } {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 task creation: {:?}",
                error
            );
            halt_forever();
        }
    };
    let lifecycle_capability = match capability::grant(
        task_id,
        0x4452_4952_4e4f_524d,
        capability::CapabilityObjectKind::Device,
        capability::CapabilityRights::READ,
    ) {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 lifecycle capability grant: {:?}",
                error
            );
            halt_forever();
        }
    };

    match scheduler::run() {
        Ok(1) => {}
        Ok(completed) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 scheduler completed {} tasks, expected 1",
                completed
            );
            halt_forever();
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 scheduler run: {:?}",
                error
            );
            halt_forever();
        }
    }

    let status_virtual = match hhdm::physical_range_to_virtual(status_frame, 4096) {
        Ok(value) => value as *const u32,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 status HHDM mapping: {:?}",
                error
            );
            halt_forever();
        }
    };
    // SAFETY: The task has exited and the scheduler returned to the kernel address space.
    let status = unsafe { core::ptr::read_volatile(status_virtual) };
    if capability::with_authorized(
        task_id,
        lifecycle_capability,
        capability::CapabilityObjectKind::Device,
        capability::CapabilityRights::READ,
        |_| (),
    ) != Err(capability::CapabilityError::InvalidHandle)
    {
        let _ = serial::write_line("ERROR: Ring 3 normal exit did not revoke task capabilities");
        halt_forever();
    }
    if status != 2 || !matches!(scheduler::task_statistics(task_id), Some(stats) if stats.completed)
    {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 Ping/exit verification failed: status={}, task={:?}",
            status,
            scheduler::task_statistics(task_id)
        );
        halt_forever();
    }
    if scheduler::reap_finished(task_id).is_err() {
        let _ = serial::write_line("ERROR: Ring 3 task reaping failed");
        halt_forever();
    }

    // The task is finished and no CPU is using this private address space.
    let unmap_result = unsafe {
        address_space
            .unmap_page(USER_CODE)
            .and_then(|frame| {
                if frame == code_frame {
                    Ok(())
                } else {
                    Err(vmm::VmmError::PhysicalAddressOutOfRange)
                }
            })
            .and_then(|()| address_space.unmap_page(USER_STATUS))
            .and_then(|frame| {
                if frame == status_frame {
                    Ok(())
                } else {
                    Err(vmm::VmmError::PhysicalAddressOutOfRange)
                }
            })
            .and_then(|()| address_space.unmap_page(USER_STACK_PAGE))
            .and_then(|frame| {
                if frame == stack_frame {
                    Ok(())
                } else {
                    Err(vmm::VmmError::PhysicalAddressOutOfRange)
                }
            })
    };
    if let Err(error) = unmap_result {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 user-page cleanup: {:?}",
            error
        );
        halt_forever();
    }
    if unsafe { address_space.destroy() }.is_err()
        || pmm::free_frame(code_frame).is_err()
        || pmm::free_frame(status_frame).is_err()
        || pmm::free_frame(stack_frame).is_err()
    {
        let _ = serial::write_line("ERROR: Ring 3 memory cleanup failed");
        halt_forever();
    }

    let _ = serial::write_line(
        "[OK] Ring 3 lifecycle: normal exit revoked capabilities before task reaping; syscall ABI and IPC verified",
    );
}

fn allocate_ring3_test_frame(label: &str) -> u64 {
    match pmm::allocate_zeroed_frame_below(u64::MAX) {
        Ok(Some(frame)) => frame,
        Ok(None) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 {} frame allocation failed",
                label
            );
            halt_forever();
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 {} frame allocation: {:?}",
                label,
                error
            );
            halt_forever();
        }
    }
}

fn write_ring3_test_program(frame: u64, program: &[u8], label: &str) {
    let virtual_address = match hhdm::physical_range_to_virtual(frame, 4096) {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 {} HHDM mapping: {:?}",
                label,
                error
            );
            halt_forever();
        }
    };
    // SAFETY: The frame is exclusively allocated and remains owned by this test.
    unsafe {
        core::ptr::copy_nonoverlapping(program.as_ptr(), virtual_address as *mut u8, program.len());
    }
}

fn write_ring3_test_u64(frame: u64, offset: usize, value: u64, label: &str) {
    if offset > 4096 - core::mem::size_of::<u64>() {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 {} data offset is out of bounds",
            label
        );
        halt_forever();
    }
    let virtual_address = match hhdm::physical_range_to_virtual(frame, 4096) {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 {} data HHDM mapping: {:?}",
                label,
                error
            );
            halt_forever();
        }
    };
    let bytes = value.to_le_bytes();
    // SAFETY: The frame is exclusively owned by this test and the offset is bounded.
    unsafe {
        core::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            (virtual_address as *mut u8).add(offset),
            bytes.len(),
        );
    }
}

fn unmap_ring3_test_page(
    address_space: &vmm::AddressSpace,
    virtual_address: u64,
    expected_frame: u64,
) {
    let actual_frame = match unsafe { address_space.unmap_page(virtual_address) } {
        Ok(frame) => frame,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 IPC unmap at {:#x}: {:?}",
                virtual_address,
                error
            );
            halt_forever();
        }
    };
    if actual_frame != expected_frame {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 IPC frame mismatch at {:#x}",
            virtual_address
        );
        halt_forever();
    }
}

fn run_ring3_ipc_process_test() {
    const USER_CODE: u64 = 0x0040_0000;
    const USER_DATA: u64 = 0x0050_0000;
    const USER_STACK_PAGE: u64 = 0x007f_f000;
    const USER_STACK_TOP: u64 = 0x0080_0000;

    const SENDER_PROGRAM: [u8; 110] = [
        0xc6, 0x04, 0x25, 0x10, 0x00, 0x50, 0x00, 0xa7, 0xb8, 0x08, 0x00, 0x00, 0x00, 0x48, 0x8b,
        0x3c, 0x25, 0x30, 0x00, 0x50, 0x00, 0x31, 0xf6, 0x48, 0xba, 0x10, 0x00, 0x50, 0x00, 0x00,
        0x00, 0x00, 0x00, 0xb9, 0x01, 0x00, 0x00, 0x00, 0xcd, 0x80, 0x48, 0x83, 0xf8, 0xea, 0x0f,
        0x85, 0x3a, 0x00, 0x00, 0x00, 0xb8, 0x08, 0x00, 0x00, 0x00, 0x48, 0x8b, 0x34, 0x25, 0x38,
        0x00, 0x50, 0x00, 0x48, 0xba, 0x10, 0x00, 0x50, 0x00, 0x00, 0x00, 0x00, 0x00, 0xb9, 0x01,
        0x00, 0x00, 0x00, 0xcd, 0x80, 0x48, 0x83, 0xf8, 0x00, 0x0f, 0x85, 0x12, 0x00, 0x00, 0x00,
        0xc7, 0x04, 0x25, 0x00, 0x00, 0x50, 0x00, 0x01, 0x00, 0x00, 0x00, 0xb8, 0x06, 0x00, 0x00,
        0x00, 0xcd, 0x80, 0x0f, 0x0b,
    ];
    const RECEIVER_PROGRAM: [u8; 164] = [
        0xb8, 0x09, 0x00, 0x00, 0x00, 0x48, 0x8b, 0x3c, 0x25, 0x30, 0x00, 0x50, 0x00, 0x31, 0xf6,
        0x48, 0xba, 0x10, 0x00, 0x50, 0x00, 0x00, 0x00, 0x00, 0x00, 0xb9, 0x40, 0x00, 0x00, 0x00,
        0xcd, 0x80, 0x48, 0x83, 0xf8, 0xea, 0x0f, 0x85, 0x78, 0x00, 0x00, 0x00, 0xb8, 0x09, 0x00,
        0x00, 0x00, 0x48, 0x8b, 0x34, 0x25, 0x38, 0x00, 0x50, 0x00, 0x48, 0xba, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0xb9, 0x40, 0x00, 0x00, 0x00, 0xcd, 0x80, 0x48, 0x83, 0xf8,
        0xf2, 0x0f, 0x85, 0x50, 0x00, 0x00, 0x00, 0xb8, 0x09, 0x00, 0x00, 0x00, 0x48, 0x8b, 0x34,
        0x25, 0x38, 0x00, 0x50, 0x00, 0x48, 0xba, 0x10, 0x00, 0x50, 0x00, 0x00, 0x00, 0x00, 0x00,
        0xb9, 0x40, 0x00, 0x00, 0x00, 0xcd, 0x80, 0x48, 0x83, 0xf8, 0x01, 0x0f, 0x85, 0x28, 0x00,
        0x00, 0x00, 0x48, 0x89, 0x34, 0x25, 0x20, 0x00, 0x50, 0x00, 0x80, 0x3c, 0x25, 0x10, 0x00,
        0x50, 0x00, 0xa7, 0x0f, 0x85, 0x12, 0x00, 0x00, 0x00, 0xc7, 0x04, 0x25, 0x00, 0x00, 0x50,
        0x00, 0x01, 0x00, 0x00, 0x00, 0xb8, 0x06, 0x00, 0x00, 0x00, 0xcd, 0x80, 0x0f, 0x0b,
    ];

    let mut sender_space = match vmm::create_address_space() {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 IPC sender address space: {:?}",
                error
            );
            halt_forever();
        }
    };
    let mut receiver_space = match vmm::create_address_space() {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 IPC receiver address space: {:?}",
                error
            );
            halt_forever();
        }
    };

    let sender_code = allocate_ring3_test_frame("sender code");
    let sender_data = allocate_ring3_test_frame("sender data");
    let sender_stack = allocate_ring3_test_frame("sender stack");
    let receiver_code = allocate_ring3_test_frame("receiver code");
    let receiver_data = allocate_ring3_test_frame("receiver data");
    let receiver_stack = allocate_ring3_test_frame("receiver stack");

    write_ring3_test_program(sender_code, &SENDER_PROGRAM, "sender code");
    write_ring3_test_program(receiver_code, &RECEIVER_PROGRAM, "receiver code");

    let sender_map = unsafe {
        sender_space
            .map_page(USER_CODE, sender_code, vmm::PageFlags::USER_CODE)
            .and_then(|()| sender_space.map_page(USER_DATA, sender_data, vmm::PageFlags::USER_DATA))
            .and_then(|()| {
                sender_space.map_page(USER_STACK_PAGE, sender_stack, vmm::PageFlags::USER_DATA)
            })
    };
    if let Err(error) = sender_map {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 IPC sender mappings: {:?}",
            error
        );
        halt_forever();
    }

    let receiver_map = unsafe {
        receiver_space
            .map_page(USER_CODE, receiver_code, vmm::PageFlags::USER_CODE)
            .and_then(|()| {
                receiver_space.map_page(USER_DATA, receiver_data, vmm::PageFlags::USER_DATA)
            })
            .and_then(|()| {
                receiver_space.map_page(USER_STACK_PAGE, receiver_stack, vmm::PageFlags::USER_DATA)
            })
    };
    if let Err(error) = receiver_map {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 IPC receiver mappings: {:?}",
            error
        );
        halt_forever();
    }

    // FIFO dispatch is deliberate: the sender queues a message and exits
    // before the receiver runs in its separate address space.
    let sender_task = match unsafe {
        scheduler::spawn_user_in_address_space(USER_CODE, USER_STACK_TOP, &sender_space)
    } {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 IPC sender task: {:?}",
                error
            );
            halt_forever();
        }
    };
    let receiver_task = match unsafe {
        scheduler::spawn_user_in_address_space(USER_CODE, USER_STACK_TOP, &receiver_space)
    } {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 IPC receiver task: {:?}",
                error
            );
            halt_forever();
        }
    };

    let endpoint_pair = match ipc::create_endpoint_pair(sender_task, receiver_task) {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Driver IPC endpoint pair creation: {:?}",
                error
            );
            halt_forever();
        }
    };
    let sender_descriptor =
        match scheduler::attach_driver_endpoint(sender_task, endpoint_pair.first) {
            Ok(value) => value,
            Err(error) => {
                let _ = writeln!(
                    serial::SerialWriter,
                    "ERROR: Driver sender descriptor: {:?}",
                    error
                );
                halt_forever();
            }
        };
    let receiver_descriptor =
        match scheduler::attach_driver_endpoint(receiver_task, endpoint_pair.second) {
            Ok(value) => value,
            Err(error) => {
                let _ = writeln!(
                    serial::SerialWriter,
                    "ERROR: Driver receiver descriptor: {:?}",
                    error
                );
                halt_forever();
            }
        };
    write_ring3_test_u64(
        sender_data,
        48,
        sender_descriptor.endpoint.as_u64(),
        "sender endpoint",
    );
    write_ring3_test_u64(
        sender_data,
        56,
        sender_descriptor.endpoint_capability.as_raw(),
        "sender endpoint capability",
    );
    write_ring3_test_u64(
        receiver_data,
        48,
        receiver_descriptor.endpoint.as_u64(),
        "receiver endpoint",
    );
    write_ring3_test_u64(
        receiver_data,
        56,
        receiver_descriptor.endpoint_capability.as_raw(),
        "receiver endpoint capability",
    );

    if scheduler::driver_process_descriptor(sender_task) != Some(sender_descriptor)
        || scheduler::driver_process_descriptor(receiver_task) != Some(receiver_descriptor)
        || ipc::send_endpoint(receiver_task, endpoint_pair.first, b"forbidden")
            != Err(ipc::IpcError::EndpointOwnerMismatch)
        || ipc::send_endpoint(sender_task, endpoint_pair.first, b"driver").is_err()
    {
        let _ =
            serial::write_line("ERROR: Driver endpoint ownership or descriptor validation failed");
        halt_forever();
    }
    let endpoint_message = match ipc::receive_endpoint(receiver_task, endpoint_pair.second) {
        Ok(Some(value)) => value,
        Ok(None) | Err(_) => {
            let _ = serial::write_line("ERROR: Driver endpoint delivery failed");
            halt_forever();
        }
    };
    if endpoint_message.sender != sender_task.as_u64() || endpoint_message.as_bytes() != b"driver" {
        let _ = serial::write_line("ERROR: Driver endpoint message identity or payload mismatch");
        halt_forever();
    }

    match scheduler::run() {
        Ok(2) => {}
        Ok(completed) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 IPC completed {} tasks, expected 2",
                completed
            );
            halt_forever();
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 IPC scheduler: {:?}",
                error
            );
            halt_forever();
        }
    }

    let sender_data_virtual = match hhdm::physical_range_to_virtual(sender_data, 4096) {
        Ok(value) => value as *const u32,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 IPC sender data HHDM: {:?}",
                error
            );
            halt_forever();
        }
    };
    let receiver_data_virtual = match hhdm::physical_range_to_virtual(receiver_data, 4096) {
        Ok(value) => value as *const u8,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 IPC receiver data HHDM: {:?}",
                error
            );
            halt_forever();
        }
    };

    // SAFETY: Both tasks have exited, so neither private address space is active.
    let sender_status = unsafe { core::ptr::read_volatile(sender_data_virtual) };
    let receiver_status = unsafe { core::ptr::read_volatile(receiver_data_virtual.cast::<u32>()) };
    let received_sender =
        unsafe { core::ptr::read_volatile(receiver_data_virtual.add(32).cast::<u64>()) };
    let received_payload = unsafe { core::ptr::read_volatile(receiver_data_virtual.add(16)) };
    if ipc::send_endpoint(sender_task, endpoint_pair.first, b"after-exit")
        != Err(ipc::IpcError::EndpointClosed)
        || capability::with_authorized(
            sender_task,
            sender_descriptor.endpoint_capability,
            capability::CapabilityObjectKind::IpcEndpoint,
            capability::CapabilityRights::READ,
            |_| (),
        ) != Err(capability::CapabilityError::InvalidHandle)
        || capability::with_authorized(
            receiver_task,
            receiver_descriptor.endpoint_capability,
            capability::CapabilityObjectKind::IpcEndpoint,
            capability::CapabilityRights::READ,
            |_| (),
        ) != Err(capability::CapabilityError::InvalidHandle)
    {
        let _ = serial::write_line("ERROR: Driver endpoint or capability teardown failed");
        halt_forever();
    }
    if sender_status != 1
        || receiver_status != 1
        || received_sender != sender_task.as_u64()
        || received_payload != 0xa7
        || !matches!(scheduler::task_statistics(sender_task), Some(stats) if stats.completed)
        || !matches!(scheduler::task_statistics(receiver_task), Some(stats) if stats.completed)
    {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 IPC verification failed: sender={}, receiver={}, sender_id={:#x}, expected={:#x}, payload={:#x}",
            sender_status,
            receiver_status,
            received_sender,
            sender_task.as_u64(),
            received_payload
        );
        halt_forever();
    }

    let _ = serial::write_line(
        "[OK] Ring 3 driver endpoint syscalls: authorized send/receive, invalid capability, and invalid buffer rejection verified",
    );

    if scheduler::reap_finished(sender_task).is_err()
        || scheduler::reap_finished(receiver_task).is_err()
    {
        let _ = serial::write_line("ERROR: Ring 3 IPC task reaping failed");
        halt_forever();
    }

    unmap_ring3_test_page(&sender_space, USER_CODE, sender_code);
    unmap_ring3_test_page(&sender_space, USER_DATA, sender_data);
    unmap_ring3_test_page(&sender_space, USER_STACK_PAGE, sender_stack);
    unmap_ring3_test_page(&receiver_space, USER_CODE, receiver_code);
    unmap_ring3_test_page(&receiver_space, USER_DATA, receiver_data);
    unmap_ring3_test_page(&receiver_space, USER_STACK_PAGE, receiver_stack);

    if unsafe { sender_space.destroy() }.is_err()
        || unsafe { receiver_space.destroy() }.is_err()
        || pmm::free_frame(sender_code).is_err()
        || pmm::free_frame(sender_data).is_err()
        || pmm::free_frame(sender_stack).is_err()
        || pmm::free_frame(receiver_code).is_err()
        || pmm::free_frame(receiver_data).is_err()
        || pmm::free_frame(receiver_stack).is_err()
    {
        let _ = serial::write_line("ERROR: Ring 3 IPC address-space cleanup failed");
        halt_forever();
    }

    let _ = serial::write_line(
        "[OK] Driver process descriptors: endpoint ownership, capability grant, cross-owner rejection, and teardown verified",
    );
    let _ = serial::write_line(
        "[OK] Ring 3 IPC process test: separate address spaces, payload, sender identity verified",
    );
}

fn run_ring3_preemption_test(calibration: timer::TimerCalibration) {
    if let Err(error) = timer::start_default_periodic(calibration) {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 preemption timer start: {:?}",
            error
        );
        halt_forever();
    }
    const USER_CODE: u64 = 0x0040_0000;
    const USER_STATUS: u64 = 0x0050_0000;
    const USER_STACK_PAGE: u64 = 0x007f_f000;
    const USER_STACK_TOP: u64 = 0x0080_0000;
    const BUSY_PROGRAM: [u8; 27] = [
        0xb9, 0x00, 0xe1, 0xf5, 0x05, // mov ecx, 100_000_000
        0xff, 0xc9, // dec ecx
        0x75, 0xfc, // jnz loop
        0xc7, 0x04, 0x25, 0x00, 0x00, 0x50, 0x00, 0x01, 0x00, 0x00, 0x00, 0xb8, 0x06, 0x00, 0x00,
        0x00, 0xcd, 0x80,
    ];

    let mut spaces = [
        vmm::create_address_space().unwrap_or_else(|error| {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 preemption address space: {:?}",
                error
            );
            halt_forever();
        }),
        vmm::create_address_space().unwrap_or_else(|error| {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 preemption address space: {:?}",
                error
            );
            halt_forever();
        }),
    ];
    let mut frames = [[0_u64; 3]; 2];
    let mut tasks = [None; 2];

    for index in 0..2 {
        frames[index][0] = allocate_ring3_test_frame("preemption code");
        frames[index][1] = allocate_ring3_test_frame("preemption status");
        frames[index][2] = allocate_ring3_test_frame("preemption stack");
        write_ring3_test_program(frames[index][0], &BUSY_PROGRAM, "preemption code");
        let mapped = unsafe {
            spaces[index]
                .map_page(USER_CODE, frames[index][0], vmm::PageFlags::USER_CODE)
                .and_then(|()| {
                    spaces[index].map_page(USER_STATUS, frames[index][1], vmm::PageFlags::USER_DATA)
                })
                .and_then(|()| {
                    spaces[index].map_page(
                        USER_STACK_PAGE,
                        frames[index][2],
                        vmm::PageFlags::USER_DATA,
                    )
                })
        };
        if let Err(error) = mapped {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 preemption mapping: {:?}",
                error
            );
            halt_forever();
        }
        tasks[index] = Some(
            unsafe {
                scheduler::spawn_user_in_address_space(USER_CODE, USER_STACK_TOP, &spaces[index])
            }
            .unwrap_or_else(|error| {
                let _ = writeln!(
                    serial::SerialWriter,
                    "ERROR: Ring 3 preemption spawn: {:?}",
                    error
                );
                halt_forever();
            }),
        );
    }

    match scheduler::run() {
        Ok(2) => {}
        Ok(completed) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 preemption completed {} tasks, expected 2",
                completed
            );
            halt_forever();
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 preemption scheduler: {:?}",
                error
            );
            halt_forever();
        }
    }

    if let Err(error) = timer::stop() {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 preemption timer stop: {:?}",
            error
        );
        halt_forever();
    }

    for index in 0..2 {
        let status =
            hhdm::physical_range_to_virtual(frames[index][1], 4096).unwrap_or_else(|error| {
                let _ = writeln!(
                    serial::SerialWriter,
                    "ERROR: Ring 3 preemption status HHDM: {:?}",
                    error
                );
                halt_forever();
            }) as *const u32;
        let value = unsafe { core::ptr::read_volatile(status) };
        let task = tasks[index].unwrap_or_else(|| halt_forever());
        let stats = scheduler::task_statistics(task).unwrap_or_else(|| halt_forever());
        if value != 1 || !stats.completed || stats.timer_interrupts == 0 || stats.dispatches < 2 {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 preemption verification failed: task={}, status={}, ticks={}, dispatches={}",
                index,
                value,
                stats.timer_interrupts,
                stats.dispatches
            );
            halt_forever();
        }
    }

    for index in 0..2 {
        let task = tasks[index].unwrap_or_else(|| halt_forever());
        if scheduler::reap_finished(task).is_err() {
            let _ = serial::write_line("ERROR: Ring 3 preemption task reaping failed");
            halt_forever();
        }
        for (address, frame) in [
            (USER_CODE, frames[index][0]),
            (USER_STATUS, frames[index][1]),
            (USER_STACK_PAGE, frames[index][2]),
        ] {
            unmap_ring3_test_page(&spaces[index], address, frame);
        }
        if unsafe { spaces[index].destroy() }.is_err()
            || frames[index]
                .iter()
                .any(|frame| pmm::free_frame(*frame).is_err())
        {
            let _ = serial::write_line("ERROR: Ring 3 preemption resource cleanup failed");
            halt_forever();
        }
    }

    let _ = serial::write_line(
        "[OK] Ring 3 timer preemption: two isolated user tasks were time-sliced, resumed, and completed",
    );
}

fn run_ring3_block_driver_test() {
    const USER_CODE: u64 = 0x0040_0000;
    const USER_DATA: u64 = 0x0050_0000;
    const USER_STACK_PAGE: u64 = 0x007f_f000;
    const USER_STACK_TOP: u64 = 0x0080_0000;
    const USER_BUFFER: u64 = USER_DATA + 0x80;
    const USER_STATUS: u64 = USER_DATA + 0x300;
    const DRIVER_PROGRAM: [u8; 44] = [
        0xb8, 0x0a, 0x00, 0x00, 0x00, 0xbf, 0x00, 0x00, 0x50, 0x00, 0xcd, 0x80, 0x48, 0x3d, 0x00,
        0x02, 0x00, 0x00, 0x0f, 0x85, 0x12, 0x00, 0x00, 0x00, 0xc7, 0x04, 0x25, 0x00, 0x03, 0x50,
        0x00, 0x01, 0x00, 0x00, 0x00, 0xb8, 0x06, 0x00, 0x00, 0x00, 0xcd, 0x80, 0x0f, 0x0b,
    ];

    let mut spaces = [
        vmm::create_address_space().unwrap_or_else(|error| {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 block driver address space 0: {:?}",
                error
            );
            halt_forever();
        }),
        vmm::create_address_space().unwrap_or_else(|error| {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 block driver address space 1: {:?}",
                error
            );
            halt_forever();
        }),
    ];
    let mut frames = [[0_u64; 3]; 2];
    let mut tasks = [None; 2];
    let mut capabilities = [None; 2];
    let device = device_broker::first_bound_block_device_id().unwrap_or_else(|| {
        let _ = serial::write_line("ERROR: Ring 3 block driver has no bound block device");
        halt_forever();
    });

    for index in 0..2 {
        frames[index][0] = allocate_ring3_test_frame("concurrent block driver code");
        frames[index][1] = allocate_ring3_test_frame("concurrent block driver data");
        frames[index][2] = allocate_ring3_test_frame("concurrent block driver stack");
        write_ring3_test_program(
            frames[index][0],
            &DRIVER_PROGRAM,
            "concurrent block driver code",
        );

        let mapped = unsafe {
            spaces[index]
                .map_page(USER_CODE, frames[index][0], vmm::PageFlags::USER_CODE)
                .and_then(|()| {
                    spaces[index].map_page(USER_DATA, frames[index][1], vmm::PageFlags::USER_DATA)
                })
                .and_then(|()| {
                    spaces[index].map_page(
                        USER_STACK_PAGE,
                        frames[index][2],
                        vmm::PageFlags::USER_DATA,
                    )
                })
        };
        if let Err(error) = mapped {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 concurrent block driver mapping {}: {:?}",
                index,
                error
            );
            halt_forever();
        }

        tasks[index] = Some(
            unsafe {
                if index == 0 {
                    scheduler::spawn_user_on_in_address_space(
                        0,
                        USER_CODE,
                        USER_STACK_TOP,
                        &spaces[index],
                    )
                } else {
                    scheduler::spawn_user_on_in_address_space(
                        1,
                        USER_CODE,
                        USER_STACK_TOP,
                        &spaces[index],
                    )
                }
            }
            .unwrap_or_else(|error| {
                let _ = writeln!(
                    serial::SerialWriter,
                    "ERROR: Ring 3 concurrent block driver spawn on CPU {}: {:?}",
                    index,
                    error
                );
                halt_forever();
            }),
        );

        capabilities[index] = Some(
            device_broker::grant_block_access(
                tasks[index].unwrap_or_else(|| halt_forever()),
                device,
                false,
            )
            .unwrap_or_else(|error| {
                let _ = writeln!(
                    serial::SerialWriter,
                    "ERROR: Ring 3 concurrent block driver capability {}: {:?}",
                    index,
                    error
                );
                halt_forever();
            }),
        );

        let mut request = [0_u8; driver_protocol::DRIVER_REQUEST_SIZE];
        request[0..2].copy_from_slice(&driver_protocol::DRIVER_PROTOCOL_VERSION.to_le_bytes());
        request[2..4]
            .copy_from_slice(&(driver_protocol::DriverOperation::Read as u16).to_le_bytes());
        request[8..16].copy_from_slice(
            &capabilities[index]
                .unwrap_or_else(|| halt_forever())
                .as_raw()
                .to_le_bytes(),
        );
        request[16..24].copy_from_slice(&1_u64.to_le_bytes());
        request[24..32].copy_from_slice(&0_u64.to_le_bytes());
        request[32..40].copy_from_slice(&USER_BUFFER.to_le_bytes());
        request[40..44].copy_from_slice(&512_u32.to_le_bytes());

        let data_virtual =
            hhdm::physical_range_to_virtual(frames[index][1], 4096).unwrap_or_else(|error| {
                let _ = writeln!(
                    serial::SerialWriter,
                    "ERROR: Ring 3 concurrent block driver data HHDM {}: {:?}",
                    index,
                    error
                );
                halt_forever();
            }) as *mut u8;
        unsafe {
            core::ptr::copy_nonoverlapping(request.as_ptr(), data_virtual, request.len());
        }
    }

    // One Ring 3 client runs on the BSP and the other on an AP. The broker's
    // per-controller lock must serialize their shared AHCI command resources.
    match scheduler::run() {
        Ok(1) => {}
        Ok(completed) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 BSP block driver completed {} tasks, expected 1",
                completed
            );
            halt_forever();
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 BSP block driver scheduler: {:?}",
                error
            );
            halt_forever();
        }
    }

    let mut ap_completed = false;
    for _ in 0..50_000_000 {
        if matches!(
            scheduler::task_statistics(tasks[1].unwrap_or_else(|| halt_forever())),
            Some(stats) if stats.completed
        ) {
            ap_completed = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !ap_completed {
        let stats = scheduler::task_statistics(tasks[1].unwrap_or_else(|| halt_forever()));
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 AP block driver did not complete: {:?}",
            stats
        );
        halt_forever();
    }

    for index in 0..2 {
        let data_virtual =
            hhdm::physical_range_to_virtual(frames[index][1], 4096).unwrap_or_else(|error| {
                let _ = writeln!(
                    serial::SerialWriter,
                    "ERROR: Ring 3 block driver status HHDM {}: {:?}",
                    index,
                    error
                );
                halt_forever();
            }) as *const u8;
        let status = unsafe {
            core::ptr::read_volatile(
                data_virtual
                    .add((USER_STATUS - USER_DATA) as usize)
                    .cast::<u32>(),
            )
        };
        let task = tasks[index].unwrap_or_else(|| halt_forever());
        if status != 1
            || !matches!(scheduler::task_statistics(task), Some(stats) if stats.completed)
        {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 concurrent block driver request {} failed: status={}",
                index,
                status
            );
            halt_forever();
        }
        let handle = capabilities[index].unwrap_or_else(|| halt_forever());
        if capability::with_authorized(
            task,
            handle,
            capability::CapabilityObjectKind::Device,
            capability::CapabilityRights::READ,
            |_| (),
        )
        .is_ok()
        {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 block driver capability {} survived task exit",
                index
            );
            halt_forever();
        }
    }

    // The AP must leave its current-task slot before its stack/address space is reclaimed.
    let ap_task = tasks[1].unwrap_or_else(|| halt_forever());
    let mut ap_reaped = false;
    for _ in 0..1_000_000 {
        if scheduler::reap_finished(ap_task).is_ok() {
            ap_reaped = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !ap_reaped {
        let _ = serial::write_line("ERROR: Ring 3 AP block driver task could not be safely reaped");
        halt_forever();
    }
    if scheduler::reap_finished(tasks[0].unwrap_or_else(|| halt_forever())).is_err() {
        let _ = serial::write_line("ERROR: Ring 3 BSP block driver task reaping failed");
        halt_forever();
    }

    for index in 0..2 {
        unmap_ring3_test_page(&spaces[index], USER_CODE, frames[index][0]);
        unmap_ring3_test_page(&spaces[index], USER_DATA, frames[index][1]);
        unmap_ring3_test_page(&spaces[index], USER_STACK_PAGE, frames[index][2]);
        if unsafe { spaces[index].destroy() }.is_err()
            || pmm::free_frame(frames[index][0]).is_err()
            || pmm::free_frame(frames[index][1]).is_err()
            || pmm::free_frame(frames[index][2]).is_err()
        {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 block driver resource cleanup {} failed",
                index
            );
            halt_forever();
        }
    }

    let _ = serial::write_line(
        "[OK] Ring 3 block driver service: simultaneous BSP/AP clients completed capability-checked reads through the serialized kernel AHCI broker",
    );
}

fn run_ring3_ipc_blocking_test() {
    const USER_CODE: u64 = 0x0040_0000;
    const USER_DATA: u64 = 0x0050_0000;
    const USER_STACK_PAGE: u64 = 0x007f_f000;
    const USER_STACK_TOP: u64 = 0x0080_0000;

    const SENDER_PROGRAM: [u8; 62] = [
        0xc6, 0x04, 0x25, 0x10, 0x00, 0x50, 0x00, 0x5c, 0xb8, 0x04, 0x00, 0x00, 0x00, 0xbf, 0x02,
        0x00, 0x00, 0x00, 0xbe, 0x10, 0x00, 0x50, 0x00, 0xba, 0x01, 0x00, 0x00, 0x00, 0xcd, 0x80,
        0x48, 0x3d, 0x00, 0x00, 0x00, 0x00, 0x0f, 0x85, 0x12, 0x00, 0x00, 0x00, 0xc7, 0x04, 0x25,
        0x00, 0x00, 0x50, 0x00, 0x01, 0x00, 0x00, 0x00, 0xb8, 0x06, 0x00, 0x00, 0x00, 0xcd, 0x80,
        0x0f, 0x0b,
    ];
    const RECEIVER_PROGRAM: [u8; 86] = [
        0xb8, 0x07, 0x00, 0x00, 0x00, 0xbf, 0x02, 0x00, 0x00, 0x00, 0xbe, 0x10, 0x00, 0x50, 0x00,
        0xba, 0x40, 0x00, 0x00, 0x00, 0xcd, 0x80, 0x48, 0x3d, 0x01, 0x00, 0x00, 0x00, 0x0f, 0x85,
        0x32, 0x00, 0x00, 0x00, 0x48, 0x83, 0xfa, 0x01, 0x0f, 0x85, 0x28, 0x00, 0x00, 0x00, 0x80,
        0x3c, 0x25, 0x10, 0x00, 0x50, 0x00, 0x5c, 0x0f, 0x85, 0x1a, 0x00, 0x00, 0x00, 0xc7, 0x04,
        0x25, 0x00, 0x00, 0x50, 0x00, 0x01, 0x00, 0x00, 0x00, 0x48, 0x89, 0x34, 0x25, 0x20, 0x00,
        0x50, 0x00, 0xb8, 0x06, 0x00, 0x00, 0x00, 0xcd, 0x80, 0x0f, 0x0b,
    ];

    let mut sender_space = match vmm::create_address_space() {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 blocking IPC sender address space: {:?}",
                error
            );
            halt_forever();
        }
    };
    let mut receiver_space = match vmm::create_address_space() {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 IPC receiver address space: {:?}",
                error
            );
            halt_forever();
        }
    };

    let sender_code = allocate_ring3_test_frame("sender code");
    let sender_data = allocate_ring3_test_frame("sender data");
    let sender_stack = allocate_ring3_test_frame("sender stack");
    let receiver_code = allocate_ring3_test_frame("receiver code");
    let receiver_data = allocate_ring3_test_frame("receiver data");
    let receiver_stack = allocate_ring3_test_frame("receiver stack");

    write_ring3_test_program(sender_code, &SENDER_PROGRAM, "sender code");
    write_ring3_test_program(receiver_code, &RECEIVER_PROGRAM, "receiver code");

    let sender_map = unsafe {
        sender_space
            .map_page(USER_CODE, sender_code, vmm::PageFlags::USER_CODE)
            .and_then(|()| sender_space.map_page(USER_DATA, sender_data, vmm::PageFlags::USER_DATA))
            .and_then(|()| {
                sender_space.map_page(USER_STACK_PAGE, sender_stack, vmm::PageFlags::USER_DATA)
            })
    };
    if let Err(error) = sender_map {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 IPC sender mappings: {:?}",
            error
        );
        halt_forever();
    }

    let receiver_map = unsafe {
        receiver_space
            .map_page(USER_CODE, receiver_code, vmm::PageFlags::USER_CODE)
            .and_then(|()| {
                receiver_space.map_page(USER_DATA, receiver_data, vmm::PageFlags::USER_DATA)
            })
            .and_then(|()| {
                receiver_space.map_page(USER_STACK_PAGE, receiver_stack, vmm::PageFlags::USER_DATA)
            })
    };
    if let Err(error) = receiver_map {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 IPC receiver mappings: {:?}",
            error
        );
        halt_forever();
    }

    // FIFO dispatch is deliberate: the receiver blocks first; the sender then
    // queues a message and wakes it from a separate address space.
    let receiver_task = match unsafe {
        scheduler::spawn_user_in_address_space(USER_CODE, USER_STACK_TOP, &receiver_space)
    } {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 IPC receiver task: {:?}",
                error
            );
            halt_forever();
        }
    };
    let sender_task = match unsafe {
        scheduler::spawn_user_in_address_space(USER_CODE, USER_STACK_TOP, &sender_space)
    } {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 IPC sender task: {:?}",
                error
            );
            halt_forever();
        }
    };

    match scheduler::run() {
        Ok(2) => {}
        Ok(completed) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 IPC completed {} tasks, expected 2",
                completed
            );
            halt_forever();
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 IPC scheduler: {:?}",
                error
            );
            halt_forever();
        }
    }

    let sender_data_virtual = match hhdm::physical_range_to_virtual(sender_data, 4096) {
        Ok(value) => value as *const u32,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 IPC sender data HHDM: {:?}",
                error
            );
            halt_forever();
        }
    };
    let receiver_data_virtual = match hhdm::physical_range_to_virtual(receiver_data, 4096) {
        Ok(value) => value as *const u8,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 IPC receiver data HHDM: {:?}",
                error
            );
            halt_forever();
        }
    };

    // SAFETY: Both tasks have exited, so neither private address space is active.
    let sender_status = unsafe { core::ptr::read_volatile(sender_data_virtual) };
    let receiver_status = unsafe { core::ptr::read_volatile(receiver_data_virtual.cast::<u32>()) };
    let received_sender =
        unsafe { core::ptr::read_volatile(receiver_data_virtual.add(32).cast::<u64>()) };
    let received_payload = unsafe { core::ptr::read_volatile(receiver_data_virtual.add(16)) };
    if sender_status != 1
        || receiver_status != 1
        || received_sender != sender_task.as_u64()
        || received_payload != 0x5c
        || !matches!(scheduler::task_statistics(sender_task), Some(stats) if stats.completed)
        || !matches!(scheduler::task_statistics(receiver_task), Some(stats) if stats.completed && stats.dispatches >= 2)
    {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 IPC verification failed: sender={}, receiver={}, sender_id={:#x}, expected={:#x}, payload={:#x}",
            sender_status,
            receiver_status,
            received_sender,
            sender_task.as_u64(),
            received_payload
        );
        halt_forever();
    }

    if scheduler::reap_finished(sender_task).is_err()
        || scheduler::reap_finished(receiver_task).is_err()
    {
        let _ = serial::write_line("ERROR: Ring 3 IPC task reaping failed");
        halt_forever();
    }

    unmap_ring3_test_page(&sender_space, USER_CODE, sender_code);
    unmap_ring3_test_page(&sender_space, USER_DATA, sender_data);
    unmap_ring3_test_page(&sender_space, USER_STACK_PAGE, sender_stack);
    unmap_ring3_test_page(&receiver_space, USER_CODE, receiver_code);
    unmap_ring3_test_page(&receiver_space, USER_DATA, receiver_data);
    unmap_ring3_test_page(&receiver_space, USER_STACK_PAGE, receiver_stack);

    if unsafe { sender_space.destroy() }.is_err()
        || unsafe { receiver_space.destroy() }.is_err()
        || pmm::free_frame(sender_code).is_err()
        || pmm::free_frame(sender_data).is_err()
        || pmm::free_frame(sender_stack).is_err()
        || pmm::free_frame(receiver_code).is_err()
        || pmm::free_frame(receiver_data).is_err()
        || pmm::free_frame(receiver_stack).is_err()
    {
        let _ = serial::write_line("ERROR: Ring 3 IPC address-space cleanup failed");
        halt_forever();
    }

    let _ = serial::write_line(
        "[OK] Ring 3 blocking IPC: receiver blocked, sender woke it, payload and identity verified",
    );
}

fn run_ring3_exception_isolation_test() {
    const USER_CODE: u64 = 0x0040_0000;
    const USER_STATUS: u64 = 0x0050_0000;
    const USER_STACK_PAGE: u64 = 0x007f_f000;
    const USER_STACK_TOP: u64 = 0x0080_0000;

    const FAULT_PROGRAM: [u8; 2] = [0x0f, 0x0b];
    const SURVIVOR_PROGRAM: [u8; 18] = [
        0xc7, 0x04, 0x25, 0x00, 0x00, 0x50, 0x00, 0x01, 0x00, 0x00, 0x00, 0xb8, 0x06, 0x00, 0x00,
        0x00, 0xcd, 0x80,
    ];

    let mut fault_space = match vmm::create_address_space() {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 fault address space: {:?}",
                error
            );
            halt_forever();
        }
    };
    let mut survivor_space = match vmm::create_address_space() {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 survivor address space: {:?}",
                error
            );
            halt_forever();
        }
    };

    let fault_code = allocate_ring3_test_frame("fault code");
    let fault_stack = allocate_ring3_test_frame("fault stack");
    let survivor_code = allocate_ring3_test_frame("survivor code");
    let survivor_data = allocate_ring3_test_frame("survivor data");
    let survivor_stack = allocate_ring3_test_frame("survivor stack");

    write_ring3_test_program(fault_code, &FAULT_PROGRAM, "fault code");
    write_ring3_test_program(survivor_code, &SURVIVOR_PROGRAM, "survivor code");

    let fault_map = unsafe {
        fault_space
            .map_page(USER_CODE, fault_code, vmm::PageFlags::USER_CODE)
            .and_then(|()| {
                fault_space.map_page(USER_STACK_PAGE, fault_stack, vmm::PageFlags::USER_DATA)
            })
    };
    if let Err(error) = fault_map {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 fault mappings: {:?}",
            error
        );
        halt_forever();
    }

    let survivor_map = unsafe {
        survivor_space
            .map_page(USER_CODE, survivor_code, vmm::PageFlags::USER_CODE)
            .and_then(|()| {
                survivor_space.map_page(USER_STATUS, survivor_data, vmm::PageFlags::USER_DATA)
            })
            .and_then(|()| {
                survivor_space.map_page(USER_STACK_PAGE, survivor_stack, vmm::PageFlags::USER_DATA)
            })
    };
    if let Err(error) = survivor_map {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 survivor mappings: {:?}",
            error
        );
        halt_forever();
    }

    // FIFO dispatch makes the faulting task run first; the survivor must still run afterward.
    let fault_task = match unsafe {
        scheduler::spawn_user_in_address_space(USER_CODE, USER_STACK_TOP, &fault_space)
    } {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 fault task: {:?}",
                error
            );
            halt_forever();
        }
    };
    let survivor_task = match unsafe {
        scheduler::spawn_user_in_address_space(USER_CODE, USER_STACK_TOP, &survivor_space)
    } {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 survivor task: {:?}",
                error
            );
            halt_forever();
        }
    };
    let block_device = device_broker::first_bound_block_device_id().unwrap_or_else(|| {
        let _ = serial::write_line("ERROR: Ring 3 crash test has no bound block device");
        halt_forever();
    });
    let fault_capability = match device_broker::grant_block_access(fault_task, block_device, false)
    {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 fault lifecycle block capability grant: {:?}",
                error
            );
            halt_forever();
        }
    };

    match scheduler::run() {
        Ok(2) => {}
        Ok(completed) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 exception test completed {} tasks, expected 2",
                completed
            );
            halt_forever();
        }
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 exception scheduler: {:?}",
                error
            );
            halt_forever();
        }
    }

    let survivor_status_virtual = match hhdm::physical_range_to_virtual(survivor_data, 4096) {
        Ok(value) => value as *const u32,
        Err(error) => {
            let _ = writeln!(
                serial::SerialWriter,
                "ERROR: Ring 3 survivor status HHDM: {:?}",
                error
            );
            halt_forever();
        }
    };
    // SAFETY: Both tasks have left the scheduler and neither address space is active.
    let survivor_status = unsafe { core::ptr::read_volatile(survivor_status_virtual) };
    if capability::with_authorized(
        fault_task,
        fault_capability,
        capability::CapabilityObjectKind::Device,
        capability::CapabilityRights::READ,
        |_| (),
    ) != Err(capability::CapabilityError::InvalidHandle)
    {
        let _ = serial::write_line("ERROR: Ring 3 exception did not revoke task capabilities");
        halt_forever();
    }
    if survivor_status != 1
        || !matches!(scheduler::task_statistics(fault_task), Some(stats) if stats.completed)
        || !matches!(scheduler::task_statistics(survivor_task), Some(stats) if stats.completed)
    {
        let _ = writeln!(
            serial::SerialWriter,
            "ERROR: Ring 3 exception isolation failed: survivor_status={}, fault={:?}, survivor={:?}",
            survivor_status,
            scheduler::task_statistics(fault_task),
            scheduler::task_statistics(survivor_task)
        );
        halt_forever();
    }

    if scheduler::reap_finished(fault_task).is_err()
        || scheduler::reap_finished(survivor_task).is_err()
    {
        let _ = serial::write_line("ERROR: Ring 3 exception task reaping failed");
        halt_forever();
    }

    unmap_ring3_test_page(&fault_space, USER_CODE, fault_code);
    unmap_ring3_test_page(&fault_space, USER_STACK_PAGE, fault_stack);
    unmap_ring3_test_page(&survivor_space, USER_CODE, survivor_code);
    unmap_ring3_test_page(&survivor_space, USER_STATUS, survivor_data);
    unmap_ring3_test_page(&survivor_space, USER_STACK_PAGE, survivor_stack);

    if unsafe { fault_space.destroy() }.is_err()
        || unsafe { survivor_space.destroy() }.is_err()
        || pmm::free_frame(fault_code).is_err()
        || pmm::free_frame(fault_stack).is_err()
        || pmm::free_frame(survivor_code).is_err()
        || pmm::free_frame(survivor_data).is_err()
        || pmm::free_frame(survivor_stack).is_err()
    {
        let _ = serial::write_line("ERROR: Ring 3 exception address-space cleanup failed");
        halt_forever();
    }

    let _ = serial::write_line(
        "[OK] Ring 3 exception isolation: UD2 task terminated, block capability revoked, survivor completed, memory reclaimed",
    );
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
fn panic(info: &PanicInfo) -> ! {
    disable_interrupts();
    // EmergencyWriter avoids deadlocking if the panic interrupted code that
    // already held the normal serial-output lock.
    let mut writer = serial::EmergencyWriter;
    let _ = writeln!(writer, "KERNEL PANIC: {}", info);
    halt_forever()
}
