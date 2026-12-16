//! Read-only GPT partition discovery used by the SawitOS installer.
//! This module never writes to a disk. It validates the primary GPT header and
//! partition-entry array before exposing bounded partition metadata.

use crate::block;

const SECTOR_SIZE: usize = 512;
const GPT_SIGNATURE: &[u8; 8] = b"EFI PART";
const MAX_PARTITIONS: usize = 128;
const ENTRY_SIZE: usize = 128;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GptError {
    Block(block::BlockError),
    UnsupportedSectorSize,
    InvalidDevice,
    MissingProtectiveMbr,
    InvalidHeader,
    InvalidHeaderCrc,
    UnsupportedEntryGeometry,
    InvalidEntryCrc,
    OutOfRange,
}

impl From<block::BlockError> for GptError {
    fn from(value: block::BlockError) -> Self {
        Self::Block(value)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Partition {
    pub type_guid: [u8; 16],
    pub unique_guid: [u8; 16],
    pub first_lba: u64,
    pub last_lba: u64,
    pub attributes: u64,
}

impl Partition {
    pub const EMPTY: Self = Self {
        type_guid: [0; 16],
        unique_guid: [0; 16],
        first_lba: 0,
        last_lba: 0,
        attributes: 0,
    };

    pub fn is_used(&self) -> bool {
        self.type_guid != [0; 16]
    }
    pub fn sector_count(&self) -> Option<u64> {
        self.last_lba.checked_sub(self.first_lba)?.checked_add(1)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PartitionTable {
    pub disk_guid: [u8; 16],
    pub first_usable_lba: u64,
    pub last_usable_lba: u64,
    pub partitions: [Partition; MAX_PARTITIONS],
    pub partition_count: usize,
}

pub fn read(device_id: usize) -> Result<PartitionTable, GptError> {
    let _ = crate::serial::write_line("[GPT READ] begin");
    let info = block::info(device_id)?;
    if info.sector_size != SECTOR_SIZE as u32 {
        return Err(GptError::UnsupportedSectorSize);
    }
    if info.sector_count < 3 {
        return Err(GptError::InvalidDevice);
    }

    let mut mbr = [0_u8; SECTOR_SIZE];
    block::read(device_id, 0, 1, &mut mbr)?;
    let _ = crate::serial::write_line("[GPT READ] protective MBR read");
    if mbr[510] != 0x55
        || mbr[511] != 0xaa
        || !(0..4).any(|index| mbr[446 + index * 16 + 4] == 0xee)
    {
        return Err(GptError::MissingProtectiveMbr);
    }

    let mut header = [0_u8; SECTOR_SIZE];
    block::read(device_id, 1, 1, &mut header)?;
    let _ = crate::serial::write_line("[GPT READ] primary header read");
    if &header[..8] != GPT_SIGNATURE {
        return Err(GptError::InvalidHeader);
    }
    if le32(&header, 8)? < 0x0001_0000 || le32(&header, 12)? != 92 || le64(&header, 24)? != 1 {
        return Err(GptError::InvalidHeader);
    }

    let stored_header_crc = le32(&header, 16)?;
    let mut crc_header = header;
    crc_header[16..20].fill(0);
    if crc32(&crc_header[..92]) != stored_header_crc {
        return Err(GptError::InvalidHeaderCrc);
    }

    let backup_lba = le64(&header, 32)?;
    let first_usable_lba = le64(&header, 40)?;
    let last_usable_lba = le64(&header, 48)?;
    let mut disk_guid = [0_u8; 16];
    disk_guid.copy_from_slice(&header[56..72]);
    let entries_lba = le64(&header, 72)?;
    let entry_count = le32(&header, 80)? as usize;
    let entry_size = le32(&header, 84)? as usize;
    let entries_crc = le32(&header, 88)?;

    if backup_lba >= info.sector_count
        || first_usable_lba < 2
        || first_usable_lba > last_usable_lba
        || last_usable_lba >= info.sector_count
        || entries_lba < 2
        || entry_count == 0
        || entry_count > MAX_PARTITIONS
        || entry_size != ENTRY_SIZE
    {
        return Err(GptError::UnsupportedEntryGeometry);
    }
    let entries_bytes = entry_count
        .checked_mul(entry_size)
        .ok_or(GptError::OutOfRange)?;
    let sectors = entries_bytes.div_ceil(SECTOR_SIZE);
    if entries_lba
        .checked_add(sectors as u64)
        .is_none_or(|end| end > info.sector_count)
    {
        return Err(GptError::OutOfRange);
    }

    // Keep the read workspace to one sector. The GPT result itself is a
    // fixed 128-entry table, so large temporary buffers needlessly amplify
    // stack pressure on the kernel's boot/test stack.
    const SECTORS_PER_READ: usize = 1;
    const READ_BYTES: usize = SECTORS_PER_READ * SECTOR_SIZE;
    let mut partitions = [Partition::EMPTY; MAX_PARTITIONS];
    let mut crc = Crc32::new();
    let mut entry_buffer = [0_u8; READ_BYTES];
    let _ = crate::serial::write_line("[GPT READ] primary entries read begin");
    let mut index = 0usize;
    let mut sector_offset = 0usize;
    while sector_offset < sectors {
        let count = (sectors - sector_offset).min(SECTORS_PER_READ);
        let byte_offset = sector_offset * SECTOR_SIZE;
        let valid = (entries_bytes - byte_offset).min(count * SECTOR_SIZE);
        block::read(
            device_id,
            entries_lba + sector_offset as u64,
            count as u32,
            &mut entry_buffer[..count * SECTOR_SIZE],
        )?;
        crc.update(&entry_buffer[..valid]);
        for chunk in entry_buffer[..valid].chunks_exact(ENTRY_SIZE) {
            let mut partition = Partition::EMPTY;
            partition.type_guid.copy_from_slice(&chunk[..16]);
            if partition.type_guid != [0; 16] {
                partition.unique_guid.copy_from_slice(&chunk[16..32]);
                partition.first_lba = u64::from_le_bytes(
                    chunk[32..40]
                        .try_into()
                        .map_err(|_| GptError::InvalidHeader)?,
                );
                partition.last_lba = u64::from_le_bytes(
                    chunk[40..48]
                        .try_into()
                        .map_err(|_| GptError::InvalidHeader)?,
                );
                partition.attributes = u64::from_le_bytes(
                    chunk[48..56]
                        .try_into()
                        .map_err(|_| GptError::InvalidHeader)?,
                );
                if partition.first_lba < first_usable_lba
                    || partition.last_lba > last_usable_lba
                    || partition.first_lba > partition.last_lba
                {
                    return Err(GptError::OutOfRange);
                }
                partitions[index] = partition;
            }
            index += 1;
        }
        sector_offset += count;
    }
    let _ = crate::serial::write_line("[GPT READ] primary entries read complete");
    if crc.finish() != entries_crc {
        return Err(GptError::InvalidEntryCrc);
    }

    let expected_backup_entries_lba = backup_lba
        .checked_sub(sectors as u64)
        .ok_or(GptError::OutOfRange)?;
    if backup_lba != info.sector_count - 1 || expected_backup_entries_lba < last_usable_lba + 1 {
        return Err(GptError::UnsupportedEntryGeometry);
    }

    let mut backup_header = [0_u8; SECTOR_SIZE];
    block::read(device_id, backup_lba, 1, &mut backup_header)?;
    let _ = crate::serial::write_line("[GPT READ] backup header read");
    if &backup_header[..8] != GPT_SIGNATURE
        || le32(&backup_header, 8)? != le32(&header, 8)?
        || le32(&backup_header, 12)? != 92
        || le64(&backup_header, 24)? != backup_lba
        || le64(&backup_header, 32)? != 1
        || le64(&backup_header, 40)? != first_usable_lba
        || le64(&backup_header, 48)? != last_usable_lba
        || backup_header[56..72] != disk_guid
        || le64(&backup_header, 72)? != expected_backup_entries_lba
        || le32(&backup_header, 80)? as usize != entry_count
        || le32(&backup_header, 84)? as usize != entry_size
        || le32(&backup_header, 88)? != entries_crc
    {
        return Err(GptError::InvalidHeader);
    }

    let backup_header_crc = le32(&backup_header, 16)?;
    let mut backup_crc_header = backup_header;
    backup_crc_header[16..20].fill(0);
    if crc32(&backup_crc_header[..92]) != backup_header_crc {
        return Err(GptError::InvalidHeaderCrc);
    }

    let _ = crate::serial::write_line("[GPT READ] backup entries read begin");
    let mut backup_entries_crc = Crc32::new();
    let mut sector_offset = 0usize;
    while sector_offset < sectors {
        let count = (sectors - sector_offset).min(SECTORS_PER_READ);
        let byte_offset = sector_offset * SECTOR_SIZE;
        let valid = (entries_bytes - byte_offset).min(count * SECTOR_SIZE);
        block::read(
            device_id,
            expected_backup_entries_lba + sector_offset as u64,
            count as u32,
            &mut entry_buffer[..count * SECTOR_SIZE],
        )?;
        backup_entries_crc.update(&entry_buffer[..valid]);
        sector_offset += count;
    }
    let _ = crate::serial::write_line("[GPT READ] backup entries read complete");
    if backup_entries_crc.finish() != entries_crc {
        return Err(GptError::InvalidEntryCrc);
    }

    let _ = crate::serial::write_line("[GPT READ] complete");
    Ok(PartitionTable {
        disk_guid,
        first_usable_lba,
        last_usable_lba,
        partitions,
        partition_count: entry_count,
    })
}

fn le32(bytes: &[u8], offset: usize) -> Result<u32, GptError> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or(GptError::InvalidHeader)?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}
fn le64(bytes: &[u8], offset: usize) -> Result<u64, GptError> {
    let slice = bytes
        .get(offset..offset + 8)
        .ok_or(GptError::InvalidHeader)?;
    Ok(u64::from_le_bytes(
        slice.try_into().map_err(|_| GptError::InvalidHeader)?,
    ))
}

struct Crc32(u32);
impl Crc32 {
    const fn new() -> Self {
        Self(!0)
    }
    fn update(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u32::from(*byte);
            for _ in 0..8 {
                self.0 = (self.0 >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(self.0 & 1)));
            }
        }
    }
    const fn finish(self) -> u32 {
        !self.0
    }
}
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(bytes);
    crc.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crc32_matches_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }
    #[test]
    fn empty_partition_has_no_extent() {
        assert_eq!(Partition::EMPTY.sector_count(), None);
        assert!(!Partition::EMPTY.is_used());
    }
}
