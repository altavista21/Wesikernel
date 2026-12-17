//! Disk layout planning, GPT creation, and FAT32 formatting for the SawitOS installer.
//!
//! All writes are explicit and are never performed by the discovery path.
//! The caller must obtain a separate destructive-install confirmation.
use crate::block;

const SECTOR_SIZE: usize = 512;
const GPT_ENTRY_COUNT: usize = 128;
const GPT_ENTRY_SIZE: usize = 128;
const GPT_ENTRY_BYTES: usize = GPT_ENTRY_COUNT * GPT_ENTRY_SIZE;
const GPT_ENTRY_SECTORS: u64 = (GPT_ENTRY_BYTES / SECTOR_SIZE) as u64;
const MIN_DISK_SECTORS: u64 = 524_288;
const BIOS_PARTITION_SECTORS: u64 = 8_192;
const EFI_PARTITION_SECTORS: u64 = 262_144;
const ALIGNMENT_SECTORS: u64 = 2_048;
const FAT_RESERVED_SECTORS: u32 = 32;
const FAT_COUNT: u32 = 2;
const FAT_SECTORS_PER_WRITE: u32 = 8;
static INSTALL_EFI_VOLUME: crate::fat32::Fat32Volume = crate::fat32::Fat32Volume::new();
static INSTALL_SYSTEM_VOLUME: crate::fat32::Fat32Volume = crate::fat32::Fat32Volume::new();
const INSTALLED_LIMINE_CONFIG: &[u8] = b"# SawitOS installed boot configuration\ntimeout: 0\nserial: yes\n\n/SawitOS\n    protocol: limine\n    path: boot():/boot/wesikernel\n";

const BIOS_BOOT_GUID: [u8; 16] = [
    0x48, 0x61, 0x68, 0x21, 0x49, 0x64, 0x6f, 0x6e, 0x74, 0x4e, 0x65, 0x65, 0x64, 0x45, 0x46, 0x49,
];
const EFI_SYSTEM_GUID: [u8; 16] = [
    0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9, 0x3b,
];
const BASIC_DATA_GUID: [u8; 16] = [
    0xa2, 0xa0, 0xd0, 0xeb, 0xe5, 0xb9, 0x33, 0x44, 0x87, 0xc0, 0x68, 0xb6, 0xb7, 0x26, 0x99, 0xc7,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InstallError {
    Block(block::BlockError),
    InvalidDevice,
    DiskTooSmall,
    UnsupportedSectorSize,
    InvalidLayout,
    GptWriteFailed,
    Fat32Geometry,
    Fat32WriteFailed,
    VerificationFailed,
    InvalidConfirmation,
    BootDeviceTarget,
    MissingBootAsset,
    FileSystem,
    BootloaderWrite,
    FileCopy,
}

impl From<block::BlockError> for InstallError {
    fn from(error: block::BlockError) -> Self {
        Self::Block(error)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PartitionPlan {
    pub first_lba: u64,
    pub last_lba: u64,
    pub sector_count: u64,
    pub bios_start: u64,
    pub bios_sectors: u64,
    pub efi_start: u64,
    pub efi_sectors: u64,
    pub system_start: u64,
    pub system_sectors: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Fat32Info {
    pub total_sectors: u32,
    pub sectors_per_cluster: u8,
    pub fat_sectors: u32,
    pub cluster_count: u32,
    pub data_start_lba: u64,
}

/// Computes a GPT layout without modifying the disk.
pub fn plan(device_id: usize) -> Result<PartitionPlan, InstallError> {
    let device = block::info(device_id)?;
    if device.sector_size != SECTOR_SIZE as u32 {
        return Err(InstallError::UnsupportedSectorSize);
    }
    if device.read_only {
        return Err(InstallError::Block(block::BlockError::ReadOnly));
    }
    if device.sector_count < MIN_DISK_SECTORS {
        return Err(InstallError::DiskTooSmall);
    }

    let last_lba = device.sector_count - 1;
    let last_usable = last_lba
        .checked_sub(GPT_ENTRY_SECTORS + 1)
        .ok_or(InstallError::InvalidLayout)?;
    let bios_start = ALIGNMENT_SECTORS;
    let bios_end = bios_start
        .checked_add(BIOS_PARTITION_SECTORS)
        .ok_or(InstallError::InvalidLayout)?;
    let efi_start = align_up(bios_end, ALIGNMENT_SECTORS)?;
    let efi_end = efi_start
        .checked_add(EFI_PARTITION_SECTORS)
        .ok_or(InstallError::InvalidLayout)?;
    let system_start = align_up(efi_end, ALIGNMENT_SECTORS)?;
    if system_start >= last_usable {
        return Err(InstallError::DiskTooSmall);
    }

    Ok(PartitionPlan {
        first_lba: 2,
        last_lba,
        sector_count: device.sector_count,
        bios_start,
        bios_sectors: BIOS_PARTITION_SECTORS,
        efi_start,
        efi_sectors: EFI_PARTITION_SECTORS,
        system_start,
        system_sectors: last_usable - system_start + 1,
    })
}

/// Writes a protective MBR and matching primary/backup GPT structures.
pub fn write_gpt(device_id: usize, layout: PartitionPlan) -> Result<(), InstallError> {
    let _ = crate::serial::write_line("[GPT DEBUG] entered");
    let device = block::info(device_id)?;
    if device.read_only || device.sector_size != SECTOR_SIZE as u32 {
        return Err(InstallError::InvalidDevice);
    }
    if layout.sector_count != device.sector_count
        || layout.last_lba != device.sector_count - 1
        || layout.bios_start < ALIGNMENT_SECTORS
        || layout.efi_start <= layout.bios_start
        || layout.system_start <= layout.efi_start
        || layout.system_start + layout.system_sectors > layout.last_lba - GPT_ENTRY_SECTORS
    {
        return Err(InstallError::InvalidLayout);
    }

    let entries_crc = gpt_entries_crc(device_id, layout);
    let _ = crate::serial::write_line("[GPT DEBUG] entries CRC ready");

    let mut mbr = [0u8; SECTOR_SIZE];
    mbr[446] = 0;
    mbr[447..450].copy_from_slice(&[0x00, 0x02, 0x00]);
    mbr[450] = 0xee;
    mbr[451..454].copy_from_slice(&[0xff, 0xff, 0xff]);
    mbr[454..458].copy_from_slice(&1u32.to_le_bytes());
    mbr[458..462].copy_from_slice(
        &(layout
            .sector_count
            .saturating_sub(1)
            .min(u64::from(u32::MAX)) as u32)
            .to_le_bytes(),
    );
    mbr[510..512].copy_from_slice(&[0x55, 0xaa]);
    let _ = crate::serial::write_line("[GPT DEBUG] writing protective MBR");
    block::write(device_id, 0, 1, &mbr)?;
    let _ = crate::serial::write_line("[GPT DEBUG] protective MBR written");

    let _ = crate::serial::write_line("[GPT DEBUG] writing primary entries");
    write_gpt_entries(device_id, 2, layout)?;
    let _ = crate::serial::write_line("[GPT DEBUG] primary entries written");
    let backup_entries_lba = layout.last_lba - GPT_ENTRY_SECTORS;
    let _ = crate::serial::write_line("[GPT DEBUG] writing backup entries");
    write_gpt_entries(device_id, backup_entries_lba, layout)?;
    let _ = crate::serial::write_line("[GPT DEBUG] backup entries written");

    let disk_guid = make_guid(device_id as u64, layout.sector_count);
    let mut primary = [0u8; SECTOR_SIZE];
    write_gpt_header(
        &mut primary,
        disk_guid,
        1,
        layout.last_lba,
        2,
        entries_crc,
        layout.last_lba - GPT_ENTRY_SECTORS - 1,
    );
    let _ = crate::serial::write_line("[GPT DEBUG] writing primary header");
    block::write(device_id, 1, 1, &primary)?;
    let _ = crate::serial::write_line("[GPT DEBUG] primary header written");

    let mut backup = [0u8; SECTOR_SIZE];
    write_gpt_header(
        &mut backup,
        disk_guid,
        layout.last_lba,
        1,
        backup_entries_lba,
        entries_crc,
        layout.last_lba - GPT_ENTRY_SECTORS - 1,
    );
    let _ = crate::serial::write_line("[GPT DEBUG] writing backup header");
    block::write(device_id, layout.last_lba, 1, &backup)?;
    let _ = crate::serial::write_line("[GPT DEBUG] backup header written");

    let verified = match crate::gpt::read(device_id) {
        Ok(table) => {
            let _ = crate::serial::write_line("[GPT DEBUG] primary and backup GPT readback passed");
            table
        }
        Err(crate::gpt::GptError::Block(_)) => {
            let _ = crate::serial::write_line("[GPT ERROR] readback block I/O failed");
            return Err(InstallError::VerificationFailed);
        }
        Err(crate::gpt::GptError::UnsupportedSectorSize) => {
            let _ = crate::serial::write_line("[GPT ERROR] readback sector size unsupported");
            return Err(InstallError::VerificationFailed);
        }
        Err(crate::gpt::GptError::InvalidDevice) => {
            let _ = crate::serial::write_line("[GPT ERROR] readback device invalid");
            return Err(InstallError::VerificationFailed);
        }
        Err(crate::gpt::GptError::MissingProtectiveMbr) => {
            let _ = crate::serial::write_line("[GPT ERROR] protective MBR readback invalid");
            return Err(InstallError::VerificationFailed);
        }
        Err(crate::gpt::GptError::InvalidHeader) => {
            let _ = crate::serial::write_line("[GPT ERROR] GPT header fields invalid");
            return Err(InstallError::VerificationFailed);
        }
        Err(crate::gpt::GptError::InvalidHeaderCrc) => {
            let _ = crate::serial::write_line("[GPT ERROR] GPT header CRC mismatch");
            return Err(InstallError::VerificationFailed);
        }
        Err(crate::gpt::GptError::UnsupportedEntryGeometry) => {
            let _ = crate::serial::write_line("[GPT ERROR] GPT entry geometry invalid");
            return Err(InstallError::VerificationFailed);
        }
        Err(crate::gpt::GptError::InvalidEntryCrc) => {
            let _ = crate::serial::write_line("[GPT ERROR] GPT entry array CRC mismatch");
            return Err(InstallError::VerificationFailed);
        }
        Err(crate::gpt::GptError::OutOfRange) => {
            let _ = crate::serial::write_line("[GPT ERROR] GPT partition extent out of range");
            return Err(InstallError::VerificationFailed);
        }
    };
    let expected_disk_guid = make_guid(device_id as u64, layout.sector_count);
    let expected_partitions = [
        (
            BIOS_BOOT_GUID,
            make_guid(device_id as u64, layout.bios_start),
            layout.bios_start,
            layout.bios_start + layout.bios_sectors - 1,
        ),
        (
            EFI_SYSTEM_GUID,
            make_guid(device_id as u64, layout.efi_start),
            layout.efi_start,
            layout.efi_start + layout.efi_sectors - 1,
        ),
        (
            BASIC_DATA_GUID,
            make_guid(device_id as u64, layout.system_start),
            layout.system_start,
            layout.system_start + layout.system_sectors - 1,
        ),
    ];

    if verified.disk_guid != expected_disk_guid
        || verified.first_usable_lba != 34
        || verified.last_usable_lba != layout.last_lba - GPT_ENTRY_SECTORS - 1
        || verified.partition_count != GPT_ENTRY_COUNT
    {
        let _ = crate::serial::write_line("[GPT ERROR] readback geometry/GUID mismatch");
        let _ = crate::serial::write_line(if verified.disk_guid != expected_disk_guid {
            "[GPT ERROR] disk GUID differs"
        } else if verified.first_usable_lba != 34 {
            "[GPT ERROR] first usable LBA differs"
        } else if verified.last_usable_lba != layout.last_lba - GPT_ENTRY_SECTORS - 1 {
            "[GPT ERROR] last usable LBA differs"
        } else {
            "[GPT ERROR] partition entry count differs"
        });
        return Err(InstallError::VerificationFailed);
    }

    for (index, (type_guid, unique_guid, first_lba, last_lba)) in
        expected_partitions.iter().enumerate()
    {
        let actual = verified.partitions[index];
        if actual.type_guid != *type_guid
            || actual.unique_guid != *unique_guid
            || actual.first_lba != *first_lba
            || actual.last_lba != *last_lba
            || actual.attributes != 0
        {
            let _ = crate::serial::write_line(match index {
                0 => "[GPT ERROR] BIOS partition entry mismatch",
                1 => "[GPT ERROR] EFI partition entry mismatch",
                _ => "[GPT ERROR] system partition entry mismatch",
            });
            return Err(InstallError::VerificationFailed);
        }
    }

    let mut verified_mbr = [0u8; SECTOR_SIZE];
    block::read(device_id, 0, 1, &mut verified_mbr)?;
    let protective_entry = &verified_mbr[446..462];
    let expected_mbr_sectors = layout
        .sector_count
        .saturating_sub(1)
        .min(u64::from(u32::MAX)) as u32;
    if verified_mbr[510..512] != [0x55, 0xaa]
        || protective_entry[0..4] != [0x00, 0x02, 0x00, 0xee]
        || protective_entry[4..7] != [0xff, 0xff, 0xff]
        || u32::from_le_bytes([
            protective_entry[8],
            protective_entry[9],
            protective_entry[10],
            protective_entry[11],
        ]) != 1
        || u32::from_le_bytes([
            protective_entry[12],
            protective_entry[13],
            protective_entry[14],
            protective_entry[15],
        ]) != expected_mbr_sectors
        || verified_mbr[462..510].iter().any(|byte| *byte != 0)
    {
        let _ = crate::serial::write_line("[GPT ERROR] protective MBR field mismatch");
        return Err(InstallError::VerificationFailed);
    }

    let _ = crate::serial::write_line(
        "[OK] primary and backup GPT headers, entry arrays, CRCs and protective MBR verified",
    );
    Ok(())
}

/// Creates a fresh FAT32 volume at the start of an existing partition.
pub fn format_fat32(
    device_id: usize,
    partition_start: u64,
    partition_sectors: u64,
    volume_label: &[u8; 11],
) -> Result<Fat32Info, InstallError> {
    let device = block::info(device_id)?;
    if device.read_only || device.sector_size != SECTOR_SIZE as u32 {
        return Err(InstallError::InvalidDevice);
    }
    let partition_end = partition_start
        .checked_add(partition_sectors)
        .ok_or(InstallError::Fat32Geometry)?;
    if partition_start > u64::from(u32::MAX)
        || partition_sectors > u64::from(u32::MAX)
        || partition_end > device.sector_count
        || partition_sectors < 65_600
    {
        return Err(InstallError::Fat32Geometry);
    }

    let total_sectors = partition_sectors as u32;
    let sectors_per_cluster = 1u8;
    let mut fat_sectors = 1u32;
    let mut cluster_count = 0u32;
    for _ in 0..16 {
        let overhead = FAT_RESERVED_SECTORS
            .checked_add(
                FAT_COUNT
                    .checked_mul(fat_sectors)
                    .ok_or(InstallError::Fat32Geometry)?,
            )
            .ok_or(InstallError::Fat32Geometry)?;
        if overhead >= total_sectors {
            return Err(InstallError::Fat32Geometry);
        }
        cluster_count = total_sectors - overhead;
        let needed = cluster_count
            .checked_add(2)
            .and_then(|clusters| clusters.checked_mul(4))
            .ok_or(InstallError::Fat32Geometry)?
            .div_ceil(SECTOR_SIZE as u32);
        if needed == fat_sectors {
            break;
        }
        fat_sectors = needed;
    }
    if cluster_count < 65_525 || cluster_count > 0x0fff_fff5 {
        return Err(InstallError::Fat32Geometry);
    }
    let data_start_lba = partition_start
        + u64::from(FAT_RESERVED_SECTORS)
        + u64::from(FAT_COUNT) * u64::from(fat_sectors);

    let mut boot = [0u8; SECTOR_SIZE];
    boot[..3].copy_from_slice(&[0xeb, 0x58, 0x90]);
    boot[3..11].copy_from_slice(b"SAWITOS ");
    boot[11..13].copy_from_slice(&(SECTOR_SIZE as u16).to_le_bytes());
    boot[13] = sectors_per_cluster;
    boot[14..16].copy_from_slice(&(FAT_RESERVED_SECTORS as u16).to_le_bytes());
    boot[16] = FAT_COUNT as u8;
    boot[21] = 0xf8;
    boot[24..26].copy_from_slice(&63u16.to_le_bytes());
    boot[26..28].copy_from_slice(&255u16.to_le_bytes());
    boot[28..32].copy_from_slice(&(partition_start as u32).to_le_bytes());
    boot[32..36].copy_from_slice(&total_sectors.to_le_bytes());
    boot[36..40].copy_from_slice(&fat_sectors.to_le_bytes());
    boot[40..42].copy_from_slice(&0u16.to_le_bytes());
    boot[42..44].copy_from_slice(&0u16.to_le_bytes());
    boot[44..48].copy_from_slice(&2u32.to_le_bytes());
    boot[48..50].copy_from_slice(&1u16.to_le_bytes());
    boot[50..52].copy_from_slice(&6u16.to_le_bytes());
    boot[64] = 0x80;
    boot[66] = 0x29;
    boot[67..71].copy_from_slice(&make_guid(device_id as u64, partition_start)[..4]);
    boot[71..82].copy_from_slice(volume_label);
    boot[82..90].copy_from_slice(b"FAT32   ");
    boot[510..512].copy_from_slice(&[0x55, 0xaa]);
    block::write(device_id, partition_start, 1, &boot)?;
    block::write(device_id, partition_start + 6, 1, &boot)?;

    let mut fsinfo = [0u8; SECTOR_SIZE];
    fsinfo[0..4].copy_from_slice(&0x4161_5252u32.to_le_bytes());
    fsinfo[484..488].copy_from_slice(&0x6141_7272u32.to_le_bytes());
    fsinfo[488..492].copy_from_slice(&(cluster_count - 1).to_le_bytes());
    fsinfo[492..496].copy_from_slice(&3u32.to_le_bytes());
    fsinfo[508..512].copy_from_slice(&0xaa55_0000u32.to_le_bytes());
    block::write(device_id, partition_start + 1, 1, &fsinfo)?;
    block::write(device_id, partition_start + 7, 1, &fsinfo)?;

    let zeroes = [0u8; SECTOR_SIZE * FAT_SECTORS_PER_WRITE as usize];
    for fat_index in 0..FAT_COUNT {
        let fat_start = partition_start
            + u64::from(FAT_RESERVED_SECTORS)
            + u64::from(fat_index) * u64::from(fat_sectors);
        let mut written = 0u32;
        while written < fat_sectors {
            let count = (fat_sectors - written).min(FAT_SECTORS_PER_WRITE);
            block::write(
                device_id,
                fat_start + u64::from(written),
                count,
                &zeroes[..count as usize * SECTOR_SIZE],
            )?;
            written += count;
        }
        let mut fat_header = [0u8; SECTOR_SIZE];
        fat_header[0..4].copy_from_slice(&0x0fff_fff8u32.to_le_bytes());
        fat_header[4..8].copy_from_slice(&0xffff_ffffu32.to_le_bytes());
        fat_header[8..12].copy_from_slice(&0x0fff_ffffu32.to_le_bytes());
        block::write(device_id, fat_start, 1, &fat_header)?;
    }
    let zero_sector = [0u8; SECTOR_SIZE];
    block::write(device_id, data_start_lba, 1, &zero_sector)?;

    let mut verify_boot = [0u8; SECTOR_SIZE];
    let mut verify_backup_boot = [0u8; SECTOR_SIZE];
    block::read(device_id, partition_start, 1, &mut verify_boot)?;
    block::read(device_id, partition_start + 6, 1, &mut verify_backup_boot)?;

    let read_u16 =
        |bytes: &[u8], offset: usize| u16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
    let read_u32 = |bytes: &[u8], offset: usize| {
        u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ])
    };

    if verify_boot != verify_backup_boot
        || verify_boot[510..512] != [0x55, 0xaa]
        || &verify_boot[3..11] != b"SAWITOS "
        || read_u16(&verify_boot, 11) != SECTOR_SIZE as u16
        || verify_boot[13] != sectors_per_cluster
        || read_u16(&verify_boot, 14) != FAT_RESERVED_SECTORS as u16
        || u32::from(verify_boot[16]) != FAT_COUNT
        || read_u32(&verify_boot, 28) != partition_start as u32
        || read_u32(&verify_boot, 32) != total_sectors
        || read_u32(&verify_boot, 36) != fat_sectors
        || read_u32(&verify_boot, 44) != 2
        || read_u16(&verify_boot, 48) != 1
        || read_u16(&verify_boot, 50) != 6
        || &verify_boot[71..82] != volume_label
        || &verify_boot[82..90] != b"FAT32   "
    {
        return Err(InstallError::VerificationFailed);
    }

    let mut verify_fsinfo = [0u8; SECTOR_SIZE];
    let mut verify_backup_fsinfo = [0u8; SECTOR_SIZE];
    block::read(device_id, partition_start + 1, 1, &mut verify_fsinfo)?;
    block::read(device_id, partition_start + 7, 1, &mut verify_backup_fsinfo)?;
    if verify_fsinfo != verify_backup_fsinfo
        || read_u32(&verify_fsinfo, 0) != 0x4161_5252
        || read_u32(&verify_fsinfo, 484) != 0x6141_7272
        || read_u32(&verify_fsinfo, 488) != cluster_count - 1
        || read_u32(&verify_fsinfo, 492) != 3
        || read_u32(&verify_fsinfo, 508) != 0xaa55_0000
    {
        return Err(InstallError::VerificationFailed);
    }

    let first_fat_lba = partition_start + u64::from(FAT_RESERVED_SECTORS);
    let second_fat_lba = first_fat_lba + u64::from(fat_sectors);
    let mut first_fat = [0u8; SECTOR_SIZE];
    let mut second_fat = [0u8; SECTOR_SIZE];
    block::read(device_id, first_fat_lba, 1, &mut first_fat)?;
    block::read(device_id, second_fat_lba, 1, &mut second_fat)?;
    if first_fat != second_fat
        || read_u32(&first_fat, 0) != 0x0fff_fff8
        || read_u32(&first_fat, 4) != 0xffff_ffff
        || read_u32(&first_fat, 8) != 0x0fff_ffff
        || first_fat[12..] != [0; SECTOR_SIZE - 12]
    {
        return Err(InstallError::VerificationFailed);
    }

    let mut verify_root = [0u8; SECTOR_SIZE];
    block::read(device_id, data_start_lba, 1, &mut verify_root)?;
    if verify_root != [0; SECTOR_SIZE] {
        return Err(InstallError::VerificationFailed);
    }

    let _ = crate::serial::write_line(
        "[OK] FAT32 primary/backup boot sectors, FSInfo, FAT copies and root cluster verified",
    );
    Ok(Fat32Info {
        total_sectors,
        sectors_per_cluster,
        fat_sectors,
        cluster_count,
        data_start_lba,
    })
}

/// Creates the GPT layout and formats the EFI and system partitions as FAT32.
pub fn prepare_disk(device_id: usize) -> Result<PartitionPlan, InstallError> {
    let layout = plan(device_id)?;
    let _ = crate::serial::write_line("[INSTALL DEBUG] writing GPT");
    write_gpt(device_id, layout)?;
    let _ = crate::serial::write_line("[INSTALL DEBUG] GPT written");
    format_fat32(
        device_id,
        layout.efi_start,
        layout.efi_sectors,
        b"SAWIT_EFI  ",
    )?;
    let _ = crate::serial::write_line("[INSTALL DEBUG] EFI FAT32 formatted");
    format_fat32(
        device_id,
        layout.system_start,
        layout.system_sectors,
        b"SAWITOS    ",
    )?;
    Ok(layout)
}

/// Performs a permanent installation after the UI supplies the exact confirmation phrase.
pub fn install_disk(device_id: usize, confirmation: &[u8]) -> Result<PartitionPlan, InstallError> {
    let _ = crate::serial::write_line("[INSTALL DEBUG] install_disk entered");
    if confirmation != b"INSTALL SAWITOS" {
        return Err(InstallError::InvalidConfirmation);
    }

    let kernel = crate::limine_boot::executable_file().ok_or(InstallError::MissingBootAsset)?;
    let bios_stage1 = crate::limine_boot::module(b"sawitos-limine-bios-stage1")
        .ok_or(InstallError::MissingBootAsset)?;
    let bios_stage2 = crate::limine_boot::module(b"sawitos-limine-bios-stage2")
        .ok_or(InstallError::MissingBootAsset)?;
    let efi_loader =
        crate::limine_boot::module(b"sawitos-bootx64-efi").ok_or(InstallError::MissingBootAsset)?;
    let bios_sys = crate::limine_boot::module(b"sawitos-limine-bios-sys")
        .ok_or(InstallError::MissingBootAsset)?;

    let _ = crate::serial::write_line("[INSTALL DEBUG] boot assets resolved");
    let boot_file = crate::limine_boot::executable_file().ok_or(InstallError::MissingBootAsset)?;
    if boot_file.gpt_disk_uuid != [0; 16] {
        if let Ok(current_disk) = crate::gpt::read(device_id) {
            if current_disk.disk_guid == boot_file.gpt_disk_uuid {
                return Err(InstallError::BootDeviceTarget);
            }
        }
    }
    if boot_file.mbr_disk_id != 0 {
        let mut sector = [0u8; SECTOR_SIZE];
        block::read(device_id, 0, 1, &mut sector)?;
        if u32::from_le_bytes([sector[440], sector[441], sector[442], sector[443]])
            == boot_file.mbr_disk_id
        {
            return Err(InstallError::BootDeviceTarget);
        }
    }

    let _ = crate::serial::write_line("[INSTALL DEBUG] boot target checks passed");
    let layout = plan(device_id)?;
    let _ = crate::serial::write_line("[INSTALL DEBUG] disk plan computed");
    let bios_capacity = layout.bios_sectors as usize * SECTOR_SIZE;
    if bios_stage1.size != 440
        || bios_stage2.size > bios_capacity
        || kernel.size > 64 * 1024 * 1024
        || efi_loader.size > layout.efi_sectors as usize * SECTOR_SIZE
    {
        return Err(InstallError::MissingBootAsset);
    }

    write_gpt(device_id, layout)?;
    format_fat32(
        device_id,
        layout.efi_start,
        layout.efi_sectors,
        b"SAWIT_EFI  ",
    )?;
    format_fat32(
        device_id,
        layout.system_start,
        layout.system_sectors,
        b"SAWITOS    ",
    )?;
    let _ = crate::serial::write_line("[INSTALL DEBUG] system FAT32 formatted");

    crate::fat32::mount(
        device_id,
        layout.efi_start,
        b"/installer-efi",
        &INSTALL_EFI_VOLUME,
    )
    .map_err(|_| InstallError::FileSystem)?;
    let _ = crate::serial::write_line("[INSTALL DEBUG] EFI volume mounted");
    crate::fat32::mount(
        device_id,
        layout.system_start,
        b"/installer-root",
        &INSTALL_SYSTEM_VOLUME,
    )
    .map_err(|_| InstallError::FileSystem)?;
    let _ = crate::serial::write_line("[INSTALL DEBUG] system volume mounted");

    for directory in [
        b"/installer-efi/boot".as_slice(),
        b"/installer-efi/EFI".as_slice(),
        b"/installer-efi/EFI/BOOT".as_slice(),
        b"/installer-root/boot".as_slice(),
    ] {
        crate::vfs::create_dir(directory).map_err(|_| InstallError::FileSystem)?;
    }

    let kernel_bytes = unsafe { core::slice::from_raw_parts(kernel.address, kernel.size) };
    let efi_bytes = unsafe { core::slice::from_raw_parts(efi_loader.address, efi_loader.size) };
    let bios_sys_bytes = unsafe { core::slice::from_raw_parts(bios_sys.address, bios_sys.size) };

    let _ = crate::serial::write_line("[INSTALL DEBUG] copying kernel");
    write_vfs_file(b"/installer-efi/boot/wesikernel", kernel_bytes)?;
    verify_vfs_file(b"/installer-efi/boot/wesikernel", kernel_bytes)?;
    write_vfs_file(b"/installer-root/boot/wesikernel", kernel_bytes)?;
    verify_vfs_file(b"/installer-root/boot/wesikernel", kernel_bytes)?;
    let _ = crate::serial::write_line(
        "[OK] installed kernel readback verified on EFI and system FAT32 volumes",
    );
    write_vfs_file(b"/installer-root/boot/limine.conf", INSTALLED_LIMINE_CONFIG)?;
    verify_vfs_file(b"/installer-root/boot/limine.conf", INSTALLED_LIMINE_CONFIG)?;
    write_vfs_file(b"/installer-efi/EFI/BOOT/BOOTX64.EFI", efi_bytes)?;
    verify_vfs_file(b"/installer-efi/EFI/BOOT/BOOTX64.EFI", efi_bytes)?;
    let _ = crate::serial::write_line("[OK] EFI loader readback verified");
    write_vfs_file(
        b"/installer-efi/EFI/BOOT/limine.conf",
        INSTALLED_LIMINE_CONFIG,
    )?;
    verify_vfs_file(
        b"/installer-efi/EFI/BOOT/limine.conf",
        INSTALLED_LIMINE_CONFIG,
    )?;
    write_vfs_file(b"/installer-efi/limine.conf", INSTALLED_LIMINE_CONFIG)?;
    verify_vfs_file(b"/installer-efi/limine.conf", INSTALLED_LIMINE_CONFIG)?;
    write_vfs_file(b"/installer-efi/limine-bios.sys", bios_sys_bytes)?;
    verify_vfs_file(b"/installer-efi/limine-bios.sys", bios_sys_bytes)?;

    let stage2 = unsafe { core::slice::from_raw_parts(bios_stage2.address, bios_stage2.size) };
    let _ = crate::serial::write_line("[INSTALL DEBUG] writing BIOS stage2");
    write_partition_bytes(device_id, layout.bios_start, layout.bios_sectors, stage2)?;
    verify_partition_bytes(device_id, layout.bios_start, stage2)?;
    let _ = crate::serial::write_line("[OK] BIOS stage2 readback verified");

    let mut mbr = [0u8; SECTOR_SIZE];
    block::read(device_id, 0, 1, &mut mbr)?;
    let stage1 = unsafe { core::slice::from_raw_parts(bios_stage1.address, bios_stage1.size) };
    mbr[..440].copy_from_slice(stage1);
    block::write(device_id, 0, 1, &mbr)?;
    let _ = crate::serial::write_line("[INSTALL DEBUG] BIOS stage1 written");

    let mut verify = [0u8; SECTOR_SIZE];
    block::read(device_id, 0, 1, &mut verify)?;
    if verify[..440] != stage1[..] || verify[510..512] != [0x55, 0xaa] {
        return Err(InstallError::VerificationFailed);
    }
    Ok(layout)
}

fn write_partition_bytes(
    device_id: usize,
    partition_start: u64,
    partition_sectors: u64,
    bytes: &[u8],
) -> Result<(), InstallError> {
    if bytes.len() as u64 > partition_sectors * SECTOR_SIZE as u64 {
        return Err(InstallError::BootloaderWrite);
    }
    let mut buffer = [0u8; SECTOR_SIZE * FAT_SECTORS_PER_WRITE as usize];
    let mut offset = 0usize;
    while offset < bytes.len() {
        buffer.fill(0);
        let count = (bytes.len() - offset).min(buffer.len());
        buffer[..count].copy_from_slice(&bytes[offset..offset + count]);
        let sectors = count.div_ceil(SECTOR_SIZE) as u32;
        block::write(
            device_id,
            partition_start + (offset / SECTOR_SIZE) as u64,
            sectors,
            &buffer[..sectors as usize * SECTOR_SIZE],
        )
        .map_err(|_| InstallError::BootloaderWrite)?;
        offset += count;
    }
    Ok(())
}

fn write_vfs_file(path: &[u8], bytes: &[u8]) -> Result<(), InstallError> {
    let flags = crate::vfs::OpenFlags {
        read: false,
        write: true,
        create: true,
        truncate: true,
        append: false,
    };
    let mut file = crate::vfs::open(path, flags).map_err(|_| InstallError::FileCopy)?;
    let mut offset = 0u64;
    for chunk in bytes.chunks(2048) {
        let written = file
            .write(offset, chunk)
            .map_err(|_| InstallError::FileCopy)?;
        if written != chunk.len() {
            let _ = file.close();
            return Err(InstallError::FileCopy);
        }
        offset += written as u64;
    }
    file.close().map_err(|_| InstallError::FileCopy)
}

fn verify_vfs_file(path: &[u8], expected: &[u8]) -> Result<(), InstallError> {
    let metadata = crate::vfs::stat(path).map_err(|_| InstallError::VerificationFailed)?;
    if metadata.size != expected.len() as u64 {
        return Err(InstallError::VerificationFailed);
    }
    let mut file = crate::vfs::open(path, crate::vfs::OpenFlags::READ_ONLY)
        .map_err(|_| InstallError::VerificationFailed)?;
    let mut buffer = [0u8; 2048];
    let mut offset = 0usize;
    while offset < expected.len() {
        let chunk_len = (expected.len() - offset).min(buffer.len());
        let count = file
            .read(offset as u64, &mut buffer[..chunk_len])
            .map_err(|_| InstallError::VerificationFailed)?;
        if count == 0 || buffer[..count] != expected[offset..offset + count] {
            let _ = file.close();
            return Err(InstallError::VerificationFailed);
        }
        offset += count;
    }
    file.close().map_err(|_| InstallError::VerificationFailed)
}

fn verify_partition_bytes(
    device_id: usize,
    partition_start: u64,
    expected: &[u8],
) -> Result<(), InstallError> {
    let mut sector = [0u8; SECTOR_SIZE];
    let mut offset = 0usize;
    while offset < expected.len() {
        block::read(
            device_id,
            partition_start + (offset / SECTOR_SIZE) as u64,
            1,
            &mut sector,
        )?;
        let count = (expected.len() - offset).min(SECTOR_SIZE);
        if sector[..count] != expected[offset..offset + count] {
            return Err(InstallError::VerificationFailed);
        }
        if count < SECTOR_SIZE && sector[count..].iter().any(|byte| *byte != 0) {
            return Err(InstallError::VerificationFailed);
        }
        offset += count;
    }
    Ok(())
}

/// Destructive integration test intended only for an explicitly attached disposable QEMU disk.
pub fn qemu_self_test(device_id: usize) -> Result<PartitionPlan, InstallError> {
    let _ = crate::serial::write_line("[INSTALL DEBUG] qemu_self_test entered");
    let layout = install_disk(device_id, b"INSTALL SAWITOS")?;
    let _ = crate::serial::write_line("[INSTALL DEBUG] install_disk returned");
    let gpt = crate::gpt::read(device_id).map_err(|_| InstallError::VerificationFailed)?;
    if gpt.partitions[0].type_guid != BIOS_BOOT_GUID
        || gpt.partitions[1].type_guid != EFI_SYSTEM_GUID
        || gpt.partitions[2].type_guid != BASIC_DATA_GUID
    {
        return Err(InstallError::VerificationFailed);
    }
    let mut boot = [0u8; SECTOR_SIZE];
    block::read(device_id, layout.efi_start, 1, &mut boot)?;
    if boot[510..512] != [0x55, 0xaa] {
        return Err(InstallError::VerificationFailed);
    }
    Ok(layout)
}

fn write_partition_entry(
    entry: &mut [u8],
    type_guid: [u8; 16],
    unique_guid: [u8; 16],
    first_lba: u64,
    last_lba: u64,
    name: &str,
) {
    entry.fill(0);
    entry[..16].copy_from_slice(&type_guid);
    entry[16..32].copy_from_slice(&unique_guid);
    entry[32..40].copy_from_slice(&first_lba.to_le_bytes());
    entry[40..48].copy_from_slice(&last_lba.to_le_bytes());
    for (index, unit) in name.encode_utf16().take(36).enumerate() {
        let offset = 56 + index * 2;
        entry[offset..offset + 2].copy_from_slice(&unit.to_le_bytes());
    }
}

fn fill_gpt_entry_sector(
    device_id: usize,
    layout: PartitionPlan,
    sector_index: usize,
    sector: &mut [u8; SECTOR_SIZE],
) {
    sector.fill(0);
    if sector_index != 0 {
        return;
    }
    write_partition_entry(
        &mut sector[0..GPT_ENTRY_SIZE],
        BIOS_BOOT_GUID,
        make_guid(device_id as u64, layout.bios_start),
        layout.bios_start,
        layout.bios_start + layout.bios_sectors - 1,
        "SAWIT BIOS",
    );
    write_partition_entry(
        &mut sector[GPT_ENTRY_SIZE..GPT_ENTRY_SIZE * 2],
        EFI_SYSTEM_GUID,
        make_guid(device_id as u64, layout.efi_start),
        layout.efi_start,
        layout.efi_start + layout.efi_sectors - 1,
        "SAWIT EFI",
    );
    write_partition_entry(
        &mut sector[GPT_ENTRY_SIZE * 2..GPT_ENTRY_SIZE * 3],
        BASIC_DATA_GUID,
        make_guid(device_id as u64, layout.system_start),
        layout.system_start,
        layout.system_start + layout.system_sectors - 1,
        "SAWITOS",
    );
    write_partition_entry(
        &mut sector[GPT_ENTRY_SIZE * 3..GPT_ENTRY_SIZE * 4],
        [0; 16],
        [0; 16],
        0,
        0,
        "",
    );
}

fn gpt_entries_crc(device_id: usize, layout: PartitionPlan) -> u32 {
    let mut crc = !0u32;
    let mut sector = [0u8; SECTOR_SIZE];
    for sector_index in 0..GPT_ENTRY_SECTORS as usize {
        fill_gpt_entry_sector(device_id, layout, sector_index, &mut sector);
        for byte in &sector {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)));
            }
        }
    }
    !crc
}

fn write_gpt_entries(
    device_id: usize,
    start_lba: u64,
    layout: PartitionPlan,
) -> Result<(), InstallError> {
    let mut sector = [0u8; SECTOR_SIZE];
    for sector_index in 0..GPT_ENTRY_SECTORS as usize {
        fill_gpt_entry_sector(device_id, layout, sector_index, &mut sector);
        block::write(device_id, start_lba + sector_index as u64, 1, &sector)?;
    }
    Ok(())
}

fn write_gpt_header(
    header: &mut [u8; SECTOR_SIZE],
    disk_guid: [u8; 16],
    current_lba: u64,
    backup_lba: u64,
    entries_lba: u64,
    entries_crc: u32,
    last_usable_lba: u64,
) {
    header.fill(0);
    header[..8].copy_from_slice(b"EFI PART");
    header[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    header[12..16].copy_from_slice(&92u32.to_le_bytes());
    header[24..32].copy_from_slice(&current_lba.to_le_bytes());
    header[32..40].copy_from_slice(&backup_lba.to_le_bytes());
    header[40..48].copy_from_slice(&34u64.to_le_bytes());
    header[48..56].copy_from_slice(&last_usable_lba.to_le_bytes());
    header[56..72].copy_from_slice(&disk_guid);
    header[72..80].copy_from_slice(&entries_lba.to_le_bytes());
    header[80..84].copy_from_slice(&(GPT_ENTRY_COUNT as u32).to_le_bytes());
    header[84..88].copy_from_slice(&(GPT_ENTRY_SIZE as u32).to_le_bytes());
    header[88..92].copy_from_slice(&entries_crc.to_le_bytes());
    let checksum = crc32(&header[..92]);
    header[16..20].copy_from_slice(&checksum.to_le_bytes());
}

fn make_guid(seed: u64, salt: u64) -> [u8; 16] {
    let mut state = seed
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .wrapping_add(salt)
        .wrapping_add(0x517c_c1b7_2722_0a95);
    let mut output = [0u8; 16];
    for byte in &mut output {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        *byte = state.wrapping_mul(0x2545_f491_4f6c_dd1d) as u8;
    }
    output[6] = (output[6] & 0x0f) | 0x40;
    output[8] = (output[8] & 0x3f) | 0x80;
    output
}

fn align_up(value: u64, alignment: u64) -> Result<u64, InstallError> {
    value
        .checked_add(alignment - 1)
        .map(|aligned| aligned & !(alignment - 1))
        .ok_or(InstallError::InvalidLayout)
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)));
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guid_crc_and_alignment_are_stable() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(align_up(2049, 2048), Ok(4096));
        assert_ne!(make_guid(1, 2), make_guid(1, 3));
    }

    #[test]
    fn fat32_geometry_requires_a_real_fat32_volume() {
        let mut fat_sectors = 1u32;
        let total = 262_144u32;
        let mut clusters = 0u32;
        for _ in 0..16 {
            clusters = total - FAT_RESERVED_SECTORS - FAT_COUNT * fat_sectors;
            let needed = (clusters + 2) * 4_u32 / SECTOR_SIZE as u32
                + u32::from((clusters + 2) * 4 % SECTOR_SIZE as u32 != 0);
            if needed == fat_sectors {
                break;
            }
            fat_sectors = needed;
        }
        assert!(clusters >= 65_525);
        assert!(fat_sectors > 0);
    }
}
