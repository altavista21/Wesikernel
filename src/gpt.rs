use crate::block::{self, BlockDeviceInfo, BlockError};

const GPT_SIGNATURE: &[u8; 8] = b"EFI PART";
const MAX_GPT_ENTRIES: u32 = 16_384;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GptError {
    Block(BlockError),
    UnsupportedSectorSize,
    InvalidSignature,
    InvalidHeaderSize,
    HeaderCrcMismatch,
    InvalidHeaderLocation,
    InvalidUsableRange,
    InvalidEntryGeometry,
    EntryArrayOutOfRange,
    EntryArrayCrcMismatch,
    PrimaryBackupMismatch,
    AddressOverflow,
}

impl From<BlockError> for GptError {
    fn from(error: BlockError) -> Self {
        Self::Block(error)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GptInfo {
    pub disk_guid: [u8; 16],
    pub first_usable_lba: u64,
    pub last_usable_lba: u64,
    pub entry_count: u32,
    pub entry_size: u32,
    pub entries_lba: u64,
    pub backup_entries_lba: u64,
}

#[derive(Clone, Copy)]
struct Header {
    current_lba: u64,
    backup_lba: u64,
    first_usable: u64,
    last_usable: u64,
    disk_guid: [u8; 16],
    entries_lba: u64,
    entry_count: u32,
    entry_size: u32,
    entries_crc: u32,
}

fn read_header(
    device_id: usize,
    info: BlockDeviceInfo,
    lba: u64,
    expected_current: u64,
) -> Result<Header, GptError> {
    let sector_size = info.sector_size as usize;
    if !(512..=4096).contains(&sector_size) || !sector_size.is_power_of_two() {
        return Err(GptError::UnsupportedSectorSize);
    }
    let mut sector = [0_u8; 4096];
    block::read(device_id, lba, 1, &mut sector[..sector_size])?;
    if &sector[..8] != GPT_SIGNATURE {
        return Err(GptError::InvalidSignature);
    }

    let header_size = read_u32(&sector, 12)? as usize;
    if !(92..=sector_size).contains(&header_size) {
        return Err(GptError::InvalidHeaderSize);
    }
    let stored_crc = read_u32(&sector, 16)?;
    sector[16..20].fill(0);
    if crc32(&sector[..header_size]) != stored_crc {
        return Err(GptError::HeaderCrcMismatch);
    }
    sector[16..20].copy_from_slice(&stored_crc.to_le_bytes());

    let current_lba = read_u64(&sector, 24)?;
    let backup_lba = read_u64(&sector, 32)?;
    let first_usable = read_u64(&sector, 40)?;
    let last_usable = read_u64(&sector, 48)?;
    let mut disk_guid = [0_u8; 16];
    disk_guid.copy_from_slice(&sector[56..72]);
    let entries_lba = read_u64(&sector, 72)?;
    let entry_count = read_u32(&sector, 80)?;
    let entry_size = read_u32(&sector, 84)?;
    let entries_crc = read_u32(&sector, 88)?;

    if current_lba != expected_current
        || current_lba >= info.sector_count
        || backup_lba >= info.sector_count
        || current_lba == backup_lba
    {
        return Err(GptError::InvalidHeaderLocation);
    }
    let first_header = core::cmp::min(current_lba, backup_lba);
    let last_header = core::cmp::max(current_lba, backup_lba);
    if first_usable > last_usable || first_usable <= first_header || last_usable >= last_header {
        return Err(GptError::InvalidUsableRange);
    }
    if entry_count == 0 || entry_count > MAX_GPT_ENTRIES || entry_size < 128 || entry_size % 8 != 0
    {
        return Err(GptError::InvalidEntryGeometry);
    }
    let bytes = u64::from(entry_count)
        .checked_mul(u64::from(entry_size))
        .ok_or(GptError::AddressOverflow)?;
    let sectors = bytes
        .checked_add(u64::from(info.sector_size) - 1)
        .ok_or(GptError::AddressOverflow)?
        / u64::from(info.sector_size);
    let end = entries_lba
        .checked_add(sectors)
        .ok_or(GptError::AddressOverflow)?;
    if entries_lba == 0
        || end > info.sector_count
        || (entries_lba <= current_lba && current_lba < end)
        || (entries_lba <= backup_lba && backup_lba < end)
        || !(end <= first_usable || entries_lba > last_usable)
    {
        return Err(GptError::EntryArrayOutOfRange);
    }

    Ok(Header {
        current_lba,
        backup_lba,
        first_usable,
        last_usable,
        disk_guid,
        entries_lba,
        entry_count,
        entry_size,
        entries_crc,
    })
}

fn validate_entry_array(
    device_id: usize,
    info: BlockDeviceInfo,
    header: Header,
) -> Result<(), GptError> {
    let total_bytes = u64::from(header.entry_count) * u64::from(header.entry_size);
    let sector_size = info.sector_size as usize;
    let mut sector = [0_u8; 4096];
    let mut remaining = total_bytes;
    let mut lba = header.entries_lba;
    let mut crc = !0_u32;
    while remaining != 0 {
        block::read(device_id, lba, 1, &mut sector[..sector_size])?;
        let count = core::cmp::min(remaining, sector_size as u64) as usize;
        crc = crc32_update(crc, &sector[..count]);
        remaining -= count as u64;
        lba = lba.checked_add(1).ok_or(GptError::AddressOverflow)?;
    }
    if !crc != header.entries_crc {
        return Err(GptError::EntryArrayCrcMismatch);
    }
    Ok(())
}

/// A validated partition entry from the GPT Microsoft Basic Data type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GptPartition {
    pub type_guid: [u8; 16],
    pub unique_guid: [u8; 16],
    pub first_lba: u64,
    pub last_lba: u64,
    pub attributes: u64,
}

/// Finds the first Microsoft Basic Data partition after validating both GPT copies.
pub fn first_basic_data_partition(device_id: usize) -> Result<Option<GptPartition>, GptError> {
    let validated = validate(device_id)?;
    let info = block::info(device_id)?;
    let sector_size = info.sector_size as usize;
    let entry_size = validated.entry_size as usize;
    if entry_size < 128 || entry_size > sector_size || sector_size % entry_size != 0 {
        return Err(GptError::InvalidEntryGeometry);
    }

    const BASIC_DATA_GUID: [u8; 16] = [
        0xa2, 0xa0, 0xd0, 0xeb, 0xe5, 0xb9, 0x33, 0x44, 0x87, 0xc0, 0x68, 0xb6, 0xb7, 0x26, 0x99,
        0xc7,
    ];

    let entries_per_sector = sector_size / entry_size;
    let mut sector = [0_u8; 4096];
    let mut entry_index = 0_u32;
    let mut sector_lba = validated.entries_lba;

    while entry_index < validated.entry_count {
        block::read(device_id, sector_lba, 1, &mut sector[..sector_size])?;
        let entries_this_sector = core::cmp::min(
            entries_per_sector,
            (validated.entry_count - entry_index) as usize,
        );
        for slot in 0..entries_this_sector {
            let offset = slot * entry_size;
            let entry = &sector[offset..offset + entry_size];
            let mut type_guid = [0_u8; 16];
            type_guid.copy_from_slice(&entry[..16]);
            if type_guid == [0; 16] {
                entry_index += 1;
                continue;
            }
            let mut unique_guid = [0_u8; 16];
            unique_guid.copy_from_slice(&entry[16..32]);
            let first_lba = read_u64(entry, 32)?;
            let last_lba = read_u64(entry, 40)?;
            let attributes = read_u64(entry, 48)?;
            if first_lba > last_lba
                || first_lba < validated.first_usable_lba
                || last_lba > validated.last_usable_lba
            {
                return Err(GptError::InvalidUsableRange);
            }
            if type_guid == BASIC_DATA_GUID {
                return Ok(Some(GptPartition {
                    type_guid,
                    unique_guid,
                    first_lba,
                    last_lba,
                    attributes,
                }));
            }
            entry_index += 1;
        }
        sector_lba = sector_lba.checked_add(1).ok_or(GptError::AddressOverflow)?;
    }

    Ok(None)
}


/// Finds the first EFI System partition after validating both GPT copies.
pub fn first_efi_system_partition(device_id: usize) -> Result<Option<GptPartition>, GptError> {
    let validated = validate(device_id)?;
    let info = block::info(device_id)?;
    let sector_size = info.sector_size as usize;
    let entry_size = validated.entry_size as usize;
    if entry_size < 128 || entry_size > sector_size || sector_size % entry_size != 0 {
        return Err(GptError::InvalidEntryGeometry);
    }

    const EFI_SYSTEM_GUID: [u8; 16] = [
        0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9,
        0x3b,
    ];

    let entries_per_sector = sector_size / entry_size;
    let mut sector = [0_u8; 4096];
    let mut entry_index = 0_u32;
    let mut sector_lba = validated.entries_lba;

    while entry_index < validated.entry_count {
        block::read(device_id, sector_lba, 1, &mut sector[..sector_size])?;
        let entries_this_sector = core::cmp::min(
            entries_per_sector,
            (validated.entry_count - entry_index) as usize,
        );
        for slot in 0..entries_this_sector {
            let offset = slot * entry_size;
            let entry = &sector[offset..offset + entry_size];
            let mut type_guid = [0_u8; 16];
            type_guid.copy_from_slice(&entry[..16]);
            if type_guid == [0; 16] {
                entry_index += 1;
                continue;
            }
            let mut unique_guid = [0_u8; 16];
            unique_guid.copy_from_slice(&entry[16..32]);
            let first_lba = read_u64(entry, 32)?;
            let last_lba = read_u64(entry, 40)?;
            let attributes = read_u64(entry, 48)?;
            if first_lba > last_lba
                || first_lba < validated.first_usable_lba
                || last_lba > validated.last_usable_lba
            {
                return Err(GptError::InvalidUsableRange);
            }
            if type_guid == EFI_SYSTEM_GUID {
                return Ok(Some(GptPartition {
                    type_guid,
                    unique_guid,
                    first_lba,
                    last_lba,
                    attributes,
                }));
            }
            entry_index += 1;
        }
        sector_lba = sector_lba.checked_add(1).ok_or(GptError::AddressOverflow)?;
    }

    Ok(None)
}

/// Validates both GPT headers and both partition-entry arrays without allocating.
pub fn validate(device_id: usize) -> Result<GptInfo, GptError> {
    let info = block::info(device_id)?;
    if info.sector_count < 3 || !(512..=4096).contains(&(info.sector_size as usize)) {
        return Err(GptError::UnsupportedSectorSize);
    }
    let primary = read_header(device_id, info, 1, 1)?;
    let backup = read_header(
        device_id,
        info,
        info.sector_count - 1,
        info.sector_count - 1,
    )?;
    if primary.backup_lba != backup.current_lba
        || backup.backup_lba != primary.current_lba
        || primary.first_usable != backup.first_usable
        || primary.last_usable != backup.last_usable
        || primary.disk_guid != backup.disk_guid
        || primary.entry_count != backup.entry_count
        || primary.entry_size != backup.entry_size
        || primary.entries_crc != backup.entries_crc
        || primary.entries_lba == backup.entries_lba
    {
        return Err(GptError::PrimaryBackupMismatch);
    }
    validate_entry_array(device_id, info, primary)?;
    validate_entry_array(device_id, info, backup)?;
    Ok(GptInfo {
        disk_guid: primary.disk_guid,
        first_usable_lba: primary.first_usable,
        last_usable_lba: primary.last_usable,
        entry_count: primary.entry_count,
        entry_size: primary.entry_size,
        entries_lba: primary.entries_lba,
        backup_entries_lba: backup.entries_lba,
    })
}

/// Creates a fresh GPT containing one aligned Microsoft Basic Data partition.
///
/// This is destructive: callers must select the target block device explicitly
/// and supply unique, non-zero disk and partition GUIDs. The disk must be at
/// least 70,000 512-byte sectors so the resulting partition can hold FAT32.
pub fn create_single_basic_data_partition(
    device_id: usize,
    disk_guid: [u8; 16],
    partition_guid: [u8; 16],
) -> Result<GptPartition, GptError> {
    let info = block::info(device_id)?;
    if info.read_only {
        return Err(GptError::Block(BlockError::ReadOnly));
    }
    if info.sector_size != 512 || info.sector_count < 70_000 {
        return Err(GptError::UnsupportedSectorSize);
    }
    if disk_guid == [0; 16] || partition_guid == [0; 16] || disk_guid == partition_guid {
        return Err(GptError::InvalidEntryGeometry);
    }

    const ENTRY_COUNT: u32 = 128;
    const ENTRY_SIZE: usize = 128;
    const ENTRY_SECTORS: u64 = 32;
    const FIRST_PARTITION_LBA: u64 = 2048;
    const BASIC_DATA_GUID: [u8; 16] = [
        0xa2, 0xa0, 0xd0, 0xeb, 0xe5, 0xb9, 0x33, 0x44, 0x87, 0xc0, 0x68, 0xb6, 0xb7, 0x26, 0x99,
        0xc7,
    ];

    let last_usable_lba = info
        .sector_count
        .checked_sub(ENTRY_SECTORS + 2)
        .ok_or(GptError::AddressOverflow)?;
    if FIRST_PARTITION_LBA > last_usable_lba {
        return Err(GptError::InvalidUsableRange);
    }
    let backup_entries_lba = info
        .sector_count
        .checked_sub(ENTRY_SECTORS + 1)
        .ok_or(GptError::AddressOverflow)?;

    let mut entry = [0_u8; ENTRY_SIZE];
    entry[..16].copy_from_slice(&BASIC_DATA_GUID);
    entry[16..32].copy_from_slice(&partition_guid);
    entry[32..40].copy_from_slice(&FIRST_PARTITION_LBA.to_le_bytes());
    entry[40..48].copy_from_slice(&last_usable_lba.to_le_bytes());
    for (index, character) in "WESIKERNEL".encode_utf16().enumerate() {
        let offset = 56 + index * 2;
        entry[offset..offset + 2].copy_from_slice(&character.to_le_bytes());
    }

    let mut first_entry_sector = [0_u8; 512];
    first_entry_sector[..ENTRY_SIZE].copy_from_slice(&entry);
    let zero_sector = [0_u8; 512];
    let mut entries_crc = crc32_update(!0_u32, &first_entry_sector);
    for _ in 1..ENTRY_SECTORS {
        entries_crc = crc32_update(entries_crc, &zero_sector);
    }
    entries_crc = !entries_crc;

    let mut mbr = [0_u8; 512];
    let partition = &mut mbr[446..462];
    partition[1..4].copy_from_slice(&[0x00, 0x02, 0x00]);
    partition[4] = 0xee;
    partition[5..8].copy_from_slice(&[0xff, 0xff, 0xff]);
    partition[8..12].copy_from_slice(&1_u32.to_le_bytes());
    let protective_size = core::cmp::min(info.sector_count - 1, u64::from(u32::MAX)) as u32;
    partition[12..16].copy_from_slice(&protective_size.to_le_bytes());
    mbr[510..512].copy_from_slice(&[0x55, 0xaa]);
    block::write(device_id, 0, 1, &mbr)?;

    for base_lba in [backup_entries_lba, 2] {
        for index in 0..ENTRY_SECTORS {
            let lba = base_lba
                .checked_add(index)
                .ok_or(GptError::AddressOverflow)?;
            let sector = if index == 0 {
                &first_entry_sector
            } else {
                &zero_sector
            };
            block::write(device_id, lba, 1, sector)?;
        }
    }

    write_gpt_header(
        device_id,
        info.sector_count - 1,
        info.sector_count - 1,
        1,
        backup_entries_lba,
        disk_guid,
        entries_crc,
    )?;
    write_gpt_header(
        device_id,
        1,
        1,
        info.sector_count - 1,
        2,
        disk_guid,
        entries_crc,
    )?;

    let verified = validate(device_id)?;
    if verified.disk_guid != disk_guid
        || verified.first_usable_lba != 34
        || verified.last_usable_lba != last_usable_lba
    {
        return Err(GptError::PrimaryBackupMismatch);
    }
    Ok(GptPartition {
        type_guid: BASIC_DATA_GUID,
        unique_guid: partition_guid,
        first_lba: FIRST_PARTITION_LBA,
        last_lba: last_usable_lba,
        attributes: 0,
    })
}

/// Creates a GPT layout with a FAT32 EFI System Partition and a FAT32 data partition.
///
/// This operation is destructive. The target must be an explicitly selected,
/// writable 512-byte-sector disk with enough space for two FAT32 volumes.
pub fn create_efi_system_layout(
    device_id: usize,
    disk_guid: [u8; 16],
    efi_partition_guid: [u8; 16],
    data_partition_guid: [u8; 16],
) -> Result<[GptPartition; 2], GptError> {
    let info = block::info(device_id)?;
    if info.read_only {
        return Err(GptError::Block(BlockError::ReadOnly));
    }
    if info.sector_size != 512 || info.sector_count < 150_000 {
        return Err(GptError::UnsupportedSectorSize);
    }
    if disk_guid == [0; 16]
        || efi_partition_guid == [0; 16]
        || data_partition_guid == [0; 16]
        || disk_guid == efi_partition_guid
        || disk_guid == data_partition_guid
        || efi_partition_guid == data_partition_guid
    {
        return Err(GptError::InvalidEntryGeometry);
    }

    const ENTRY_COUNT: u32 = 128;
    const ENTRY_SIZE: usize = 128;
    const ENTRY_SECTORS: u64 = 32;
    const EFI_FIRST_LBA: u64 = 2048;
    const EFI_SECTORS: u64 = 70_000;
    const DATA_FIRST_LBA: u64 = 73_728;
    const EFI_SYSTEM_GUID: [u8; 16] = [
        0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9,
        0x3b,
    ];
    const BASIC_DATA_GUID: [u8; 16] = [
        0xa2, 0xa0, 0xd0, 0xeb, 0xe5, 0xb9, 0x33, 0x44, 0x87, 0xc0, 0x68, 0xb6, 0xb7, 0x26, 0x99,
        0xc7,
    ];

    let last_usable_lba = info
        .sector_count
        .checked_sub(ENTRY_SECTORS + 2)
        .ok_or(GptError::AddressOverflow)?;
    let efi_last_lba = EFI_FIRST_LBA
        .checked_add(EFI_SECTORS - 1)
        .ok_or(GptError::AddressOverflow)?;
    if efi_last_lba >= DATA_FIRST_LBA || DATA_FIRST_LBA > last_usable_lba {
        return Err(GptError::InvalidUsableRange);
    }

    let mut entries = [0_u8; 512];
    entries[..16].copy_from_slice(&EFI_SYSTEM_GUID);
    entries[16..32].copy_from_slice(&efi_partition_guid);
    entries[32..40].copy_from_slice(&EFI_FIRST_LBA.to_le_bytes());
    entries[40..48].copy_from_slice(&efi_last_lba.to_le_bytes());
    for (index, character) in "WESI-EFI".encode_utf16().enumerate() {
        let offset = 56 + index * 2;
        entries[offset..offset + 2].copy_from_slice(&character.to_le_bytes());
    }

    let data_entry = &mut entries[ENTRY_SIZE..ENTRY_SIZE * 2];
    data_entry[..16].copy_from_slice(&BASIC_DATA_GUID);
    data_entry[16..32].copy_from_slice(&data_partition_guid);
    data_entry[32..40].copy_from_slice(&DATA_FIRST_LBA.to_le_bytes());
    data_entry[40..48].copy_from_slice(&last_usable_lba.to_le_bytes());
    for (index, character) in "WESIKERNEL".encode_utf16().enumerate() {
        let offset = 56 + index * 2;
        data_entry[offset..offset + 2].copy_from_slice(&character.to_le_bytes());
    }

    let zero_sector = [0_u8; 512];
    let mut entries_crc = crc32_update(!0_u32, &entries);
    for _ in 1..ENTRY_SECTORS {
        entries_crc = crc32_update(entries_crc, &zero_sector);
    }
    entries_crc = !entries_crc;
    let backup_entries_lba = info
        .sector_count
        .checked_sub(ENTRY_SECTORS + 1)
        .ok_or(GptError::AddressOverflow)?;

    let mut mbr = [0_u8; 512];
    let protective = &mut mbr[446..462];
    protective[1..4].copy_from_slice(&[0x00, 0x02, 0x00]);
    protective[4] = 0xee;
    protective[5..8].copy_from_slice(&[0xff, 0xff, 0xff]);
    protective[8..12].copy_from_slice(&1_u32.to_le_bytes());
    protective[12..16].copy_from_slice(
        &core::cmp::min(info.sector_count - 1, u64::from(u32::MAX)).to_le_bytes()[..4],
    );
    mbr[510..512].copy_from_slice(&[0x55, 0xaa]);
    block::write(device_id, 0, 1, &mbr)?;

    for base_lba in [backup_entries_lba, 2] {
        for index in 0..ENTRY_SECTORS {
            let lba = base_lba
                .checked_add(index)
                .ok_or(GptError::AddressOverflow)?;
            let sector = if index == 0 { &entries } else { &zero_sector };
            block::write(device_id, lba, 1, sector)?;
        }
    }

    write_gpt_header(
        device_id,
        info.sector_count - 1,
        info.sector_count - 1,
        1,
        backup_entries_lba,
        disk_guid,
        entries_crc,
    )?;
    write_gpt_header(
        device_id,
        1,
        1,
        info.sector_count - 1,
        2,
        disk_guid,
        entries_crc,
    )?;

    let verified = validate(device_id)?;
    if verified.disk_guid != disk_guid
        || verified.first_usable_lba != 34
        || verified.last_usable_lba != last_usable_lba
        || verified.entry_count != ENTRY_COUNT
        || verified.entry_size as usize != ENTRY_SIZE
    {
        return Err(GptError::PrimaryBackupMismatch);
    }

    Ok([
        GptPartition {
            type_guid: EFI_SYSTEM_GUID,
            unique_guid: efi_partition_guid,
            first_lba: EFI_FIRST_LBA,
            last_lba: efi_last_lba,
            attributes: 0,
        },
        GptPartition {
            type_guid: BASIC_DATA_GUID,
            unique_guid: data_partition_guid,
            first_lba: DATA_FIRST_LBA,
            last_lba: last_usable_lba,
            attributes: 0,
        },
    ])
}

fn write_gpt_header(
    device_id: usize,
    lba: u64,
    current_lba: u64,
    backup_lba: u64,
    entries_lba: u64,
    disk_guid: [u8; 16],
    entries_crc: u32,
) -> Result<(), GptError> {
    let info = block::info(device_id)?;
    let mut sector = [0_u8; 512];
    sector[..8].copy_from_slice(GPT_SIGNATURE);
    sector[8..12].copy_from_slice(&0x0001_0000_u32.to_le_bytes());
    sector[12..16].copy_from_slice(&92_u32.to_le_bytes());
    sector[24..32].copy_from_slice(&current_lba.to_le_bytes());
    sector[32..40].copy_from_slice(&backup_lba.to_le_bytes());
    sector[40..48].copy_from_slice(&34_u64.to_le_bytes());
    sector[48..56].copy_from_slice(&(info.sector_count - 34).to_le_bytes());
    sector[56..72].copy_from_slice(&disk_guid);
    sector[72..80].copy_from_slice(&entries_lba.to_le_bytes());
    sector[80..84].copy_from_slice(&128_u32.to_le_bytes());
    sector[84..88].copy_from_slice(&128_u32.to_le_bytes());
    sector[88..92].copy_from_slice(&entries_crc.to_le_bytes());
    let header_crc = crc32(&sector[..92]);
    sector[16..20].copy_from_slice(&header_crc.to_le_bytes());
    block::write(device_id, lba, 1, &sector)?;
    Ok(())
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, GptError> {
    let end = offset.checked_add(4).ok_or(GptError::AddressOverflow)?;
    let slice = bytes.get(offset..end).ok_or(GptError::InvalidHeaderSize)?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, GptError> {
    let end = offset.checked_add(8).ok_or(GptError::AddressOverflow)?;
    let slice = bytes.get(offset..end).ok_or(GptError::InvalidHeaderSize)?;
    Ok(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn crc32(bytes: &[u8]) -> u32 {
    !crc32_update(!0_u32, bytes)
}

fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (0_u32.wrapping_sub(crc & 1)));
        }
    }
    crc
}
