//! FAT32 filesystem backend for the allocation-free VFS.
//!
//! Supports MBR FAT32 partitions and superfloppy FAT32 volumes, short 8.3
//! names, validated ASCII long filenames, nested directories, directory
//! enumeration, random-access reads, and bounded in-place writes to existing files.
//! File creation, truncation, append, and file-size changes are not supported yet.

use core::fmt::Write;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

use crate::block::{self, BlockDeviceInfo, BlockError};
use crate::vfs::{self, FilesystemOps, Metadata, NodeType, OpenFlags, VfsError};

const SECTOR_SIZE: usize = 512;
const FAT32_PARTITION_TYPES: [u8; 2] = [0x0b, 0x0c];
const EOC_MIN: u32 = 0x0fff_fff8;
const BAD_CLUSTER: u32 = 0x0fff_fff7;
const MAX_SECTORS_PER_CLUSTER: u8 = 128;
const MAX_FAT32_CLUSTERS: u32 = 0x0fff_fff5;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Fat32Error {
    Block(BlockError),
    Gpt(crate::gpt::GptError),
    InvalidDevice,
    InvalidBootSector,
    UnsupportedGeometry,
    NotFat32,
    OutOfRange,
    CorruptFilesystem,
    AlreadyInitialized,
    AlreadyExists,
    NoSpace,
    NotInitialized,
    InvalidName,
    NotFound,
    IsDirectory,
    NotDirectory,
    ReadOnly,
    Vfs(VfsError),
}

impl From<crate::gpt::GptError> for Fat32Error {
    fn from(error: crate::gpt::GptError) -> Self {
        Self::Gpt(error)
    }
}

impl From<BlockError> for Fat32Error {
    fn from(error: BlockError) -> Self {
        Self::Block(error)
    }
}

#[derive(Clone, Copy)]
struct Geometry {
    partition_lba: u64,
    total_sectors: u32,
    fat_start: u64,
    fat_sectors: u32,
    data_start: u64,
    sectors_per_cluster: u8,
    root_cluster: u32,
    cluster_count: u32,
}

pub struct Fat32Volume {
    state: AtomicU8,
    device_id: AtomicU32,
    partition_lba: AtomicU64,
    total_sectors: AtomicU32,
    fat_start: AtomicU64,
    fat_sectors: AtomicU32,
    data_start: AtomicU64,
    sectors_per_cluster: AtomicU8,
    root_cluster: AtomicU32,
    cluster_count: AtomicU32,
    write_lock: AtomicBool,
    read_cursor_first_cluster: AtomicU32,
    read_cursor_index: AtomicU32,
    read_cursor_cluster: AtomicU32,
    read_fat_cache_index: AtomicU32,
    read_fat_cache: [AtomicU8; SECTOR_SIZE],
}

impl Fat32Volume {
    pub const fn new() -> Self {
        Self {
            state: AtomicU8::new(0),
            device_id: AtomicU32::new(0),
            partition_lba: AtomicU64::new(0),
            total_sectors: AtomicU32::new(0),
            fat_start: AtomicU64::new(0),
            fat_sectors: AtomicU32::new(0),
            data_start: AtomicU64::new(0),
            sectors_per_cluster: AtomicU8::new(0),
            root_cluster: AtomicU32::new(0),
            cluster_count: AtomicU32::new(0),
            write_lock: AtomicBool::new(false),
            read_cursor_first_cluster: AtomicU32::new(0),
            read_cursor_index: AtomicU32::new(0),
            read_cursor_cluster: AtomicU32::new(0),
            read_fat_cache_index: AtomicU32::new(u32::MAX),
            read_fat_cache: [const { AtomicU8::new(0) }; SECTOR_SIZE],
        }
    }

    fn geometry(&self) -> Result<(u32, Geometry), Fat32Error> {
        if self.state.load(Ordering::Acquire) != 2 {
            return Err(Fat32Error::NotInitialized);
        }
        let geometry = Geometry {
            partition_lba: self.partition_lba.load(Ordering::Relaxed),
            total_sectors: self.total_sectors.load(Ordering::Relaxed),
            fat_start: self.fat_start.load(Ordering::Relaxed),
            fat_sectors: self.fat_sectors.load(Ordering::Relaxed),
            data_start: self.data_start.load(Ordering::Relaxed),
            sectors_per_cluster: self.sectors_per_cluster.load(Ordering::Relaxed),
            root_cluster: self.root_cluster.load(Ordering::Relaxed),
            cluster_count: self.cluster_count.load(Ordering::Relaxed),
        };
        Ok((self.device_id.load(Ordering::Relaxed), geometry))
    }
}

impl Default for Fat32Volume {
    fn default() -> Self {
        Self::new()
    }
}

static FAT32_VFS_OPS: FilesystemOps = FilesystemOps {
    open: vfs_open,
    close: vfs_close,
    read: vfs_read,
    write: vfs_write,
    stat: vfs_stat,
    readdir: vfs_readdir,
};

/// Destructively formats an explicitly selected partition as FAT32.
///
/// Uses 512-byte sectors, one sector per cluster, two FAT copies, and a
/// 32-sector reserved area. The partition must be large enough to meet the
/// FAT32 minimum cluster count. No partition table is modified by this call.
pub fn format(
    device_id: usize,
    partition_lba: u64,
    total_sectors: u32,
    volume_id: u32,
) -> Result<u32, Fat32Error> {
    let info = block::info(device_id)?;
    if info.read_only {
        return Err(Fat32Error::ReadOnly);
    }
    if info.sector_size != SECTOR_SIZE as u32
        || partition_lba > u64::from(u32::MAX)
        || total_sectors == 0
    {
        return Err(Fat32Error::UnsupportedGeometry);
    }
    let end_lba = partition_lba
        .checked_add(u64::from(total_sectors))
        .ok_or(Fat32Error::OutOfRange)?;
    if end_lba > info.sector_count {
        return Err(Fat32Error::OutOfRange);
    }

    const RESERVED_SECTORS: u32 = 32;
    const FAT_COUNT: u32 = 2;
    const SECTORS_PER_CLUSTER: u32 = 1;
    const FAT_ENTRIES_PER_SECTOR: u32 = (SECTOR_SIZE / 4) as u32;
    if total_sectors <= RESERVED_SECTORS {
        return Err(Fat32Error::NotFat32);
    }

    let mut fat_sectors = 1_u32;
    let cluster_count = loop {
        let fat_area = fat_sectors
            .checked_mul(FAT_COUNT)
            .ok_or(Fat32Error::OutOfRange)?;
        let data_sectors = total_sectors
            .checked_sub(RESERVED_SECTORS)
            .and_then(|value| value.checked_sub(fat_area))
            .ok_or(Fat32Error::NotFat32)?;
        let clusters = data_sectors / SECTORS_PER_CLUSTER;
        let required_fat_sectors = clusters
            .checked_add(2)
            .and_then(|value| value.checked_add(FAT_ENTRIES_PER_SECTOR - 1))
            .ok_or(Fat32Error::OutOfRange)?
            / FAT_ENTRIES_PER_SECTOR;
        if required_fat_sectors == fat_sectors {
            break clusters;
        }
        fat_sectors = required_fat_sectors;
    };
    if !(65_525..=MAX_FAT32_CLUSTERS).contains(&cluster_count) {
        return Err(Fat32Error::NotFat32);
    }

    let fat_start = partition_lba
        .checked_add(u64::from(RESERVED_SECTORS))
        .ok_or(Fat32Error::OutOfRange)?;
    let fat_area = fat_sectors
        .checked_mul(FAT_COUNT)
        .ok_or(Fat32Error::OutOfRange)?;
    let data_start = fat_start
        .checked_add(u64::from(fat_area))
        .ok_or(Fat32Error::OutOfRange)?;

    let mut zeroes = [0_u8; SECTOR_SIZE * 8];
    let mut zero_lba = partition_lba;
    let mut zero_remaining = RESERVED_SECTORS;
    while zero_remaining != 0 {
        let count = core::cmp::min(zero_remaining, 8);
        let bytes = count as usize * SECTOR_SIZE;
        block::write(device_id, zero_lba, count, &zeroes[..bytes])?;
        zero_lba += u64::from(count);
        zero_remaining -= count;
    }

    for copy in 0..FAT_COUNT {
        let copy_start = fat_start
            .checked_add(u64::from(copy * fat_sectors))
            .ok_or(Fat32Error::OutOfRange)?;
        let mut written = 0_u32;
        while written < fat_sectors {
            let count = core::cmp::min(fat_sectors - written, 8);
            let bytes = count as usize * SECTOR_SIZE;
            block::write(
                device_id,
                copy_start + u64::from(written),
                count,
                &zeroes[..bytes],
            )?;
            written += count;
        }
        let mut first_fat_sector = [0_u8; SECTOR_SIZE];
        first_fat_sector[0..4].copy_from_slice(&0x0fff_fff8_u32.to_le_bytes());
        first_fat_sector[4..8].copy_from_slice(&0xffff_ffff_u32.to_le_bytes());
        first_fat_sector[8..12].copy_from_slice(&0x0fff_ffff_u32.to_le_bytes());
        block::write(device_id, copy_start, 1, &first_fat_sector)?;
    }

    let mut boot = [0_u8; SECTOR_SIZE];
    boot[0..3].copy_from_slice(&[0xeb, 0x58, 0x90]);
    boot[3..11].copy_from_slice(b"WESIKERN");
    boot[11..13].copy_from_slice(&(SECTOR_SIZE as u16).to_le_bytes());
    boot[13] = SECTORS_PER_CLUSTER as u8;
    boot[14..16].copy_from_slice(&(RESERVED_SECTORS as u16).to_le_bytes());
    boot[16] = FAT_COUNT as u8;
    boot[21] = 0xf8;
    boot[24..26].copy_from_slice(&63_u16.to_le_bytes());
    boot[26..28].copy_from_slice(&255_u16.to_le_bytes());
    boot[28..32].copy_from_slice(&(partition_lba as u32).to_le_bytes());
    boot[32..36].copy_from_slice(&total_sectors.to_le_bytes());
    boot[36..40].copy_from_slice(&fat_sectors.to_le_bytes());
    boot[44..48].copy_from_slice(&2_u32.to_le_bytes());
    boot[48..50].copy_from_slice(&1_u16.to_le_bytes());
    boot[50..52].copy_from_slice(&6_u16.to_le_bytes());
    boot[64] = 0x80;
    boot[66] = 0x29;
    boot[67..71].copy_from_slice(&volume_id.to_le_bytes());
    boot[71..82].copy_from_slice(b"WESIKERNEL ");
    boot[82..90].copy_from_slice(b"FAT32   ");
    boot[510..512].copy_from_slice(&[0x55, 0xaa]);

    let mut fs_info = [0_u8; SECTOR_SIZE];
    fs_info[0..4].copy_from_slice(&0x4161_5252_u32.to_le_bytes());
    fs_info[484..488].copy_from_slice(&0x6141_7272_u32.to_le_bytes());
    fs_info[488..492].copy_from_slice(&(cluster_count - 1).to_le_bytes());
    fs_info[492..496].copy_from_slice(&3_u32.to_le_bytes());
    fs_info[508..512].copy_from_slice(&0xaa55_0000_u32.to_le_bytes());

    block::write(device_id, partition_lba, 1, &boot)?;
    block::write(device_id, partition_lba + 1, 1, &fs_info)?;
    block::write(device_id, partition_lba + 6, 1, &boot)?;
    block::write(device_id, partition_lba + 7, 1, &fs_info)?;

    let mut root_directory = [0_u8; SECTOR_SIZE];
    block::write(device_id, data_start, 1, &root_directory)?;

    let geometry = initialize_geometry(device_id, partition_lba)?;
    if geometry.1.cluster_count != cluster_count || geometry.1.fat_sectors != fat_sectors {
        return Err(Fat32Error::CorruptFilesystem);
    }
    Ok(cluster_count)
}

/// Creates a new short-name file in the root directory of a freshly formatted
/// two-FAT volume. The directory entry is published only after its data chain
/// has been written successfully.
pub fn create_root_file(
    device_id: usize,
    partition_lba: u64,
    name: &[u8],
    contents: &[u8],
) -> Result<(), Fat32Error> {
    static INSTALL_LOCK: AtomicBool = AtomicBool::new(false);
    let _guard = WriteGuard::acquire(&INSTALL_LOCK);
    let _ = crate::serial::write_emergency("[FAT32 CREATE] entered\n");
    let info = block::info(device_id)?;
    if info.read_only {
        return Err(Fat32Error::ReadOnly);
    }
    if contents.is_empty() || contents.len() > u32::MAX as usize {
        return Err(Fat32Error::OutOfRange);
    }
    let short = short_name(name)?;
    let (device, geometry) = initialize_geometry(device_id, partition_lba)?;
    let mut boot = [0_u8; SECTOR_SIZE];
    read_sector(device, partition_lba, &mut boot)?;
    if boot[16] != 2 {
        return Err(Fat32Error::UnsupportedGeometry);
    }
    match find_entry(device, &geometry, geometry.root_cluster, name) {
        Ok(_) => return Err(Fat32Error::AlreadyExists),
        Err(Fat32Error::NotFound) => {}
        Err(error) => return Err(error),
    }

    let _ = crate::serial::write_emergency(
        "[FAT32 CREATE] geometry and existing-entry checks passed\n",
    );
    let (directory_lba, directory_offset) = find_free_root_slot(device, &geometry)?;
    let _ = crate::serial::write_emergency("[FAT32 CREATE] free root directory slot found\n");
    let cluster_bytes = usize::from(geometry.sectors_per_cluster) * SECTOR_SIZE;
    let needed_clusters = contents.len().div_ceil(cluster_bytes);
    let _ = writeln!(
        crate::serial::SerialWriter,
        "[FAT32 CREATE] payload bytes={} cluster_bytes={} needed_clusters={}",
        contents.len(),
        cluster_bytes,
        needed_clusters
    );
    if needed_clusters > geometry.cluster_count as usize {
        return Err(Fat32Error::NoSpace);
    }

    let mut first_cluster = 0_u32;
    let mut previous_cluster = 0_u32;
    let mut next_free_cluster = 2_u32;
    let mut cached_fat_sector_index = u32::MAX;
    let mut cached_fat_sector = [0_u8; SECTOR_SIZE];
    let mut write_fat_sector_index = u32::MAX;
    let mut write_fat_primary = [0_u8; SECTOR_SIZE];
    let mut write_fat_secondary = [0_u8; SECTOR_SIZE];
    let mut data_offset = 0_usize;
    let mut allocated_clusters = 0_usize;
    while allocated_clusters < needed_clusters {
        let batch_count = (needed_clusters - allocated_clusters).min(8);
        let report_progress = allocated_clusters < 32
            || allocated_clusters % 128 == 0
            || allocated_clusters + batch_count == needed_clusters;
        if report_progress {
            let _ = writeln!(
                crate::serial::SerialWriter,
                "[FAT32 CREATE] allocation batch starts at {}/{} clusters",
                allocated_clusters,
                needed_clusters
            );
        }
        let mut batch = [0_u32; 8];
        for slot in batch.iter_mut().take(batch_count) {
            let cluster = find_free_cluster_from(
                device,
                &geometry,
                next_free_cluster,
                &mut cached_fat_sector_index,
                &mut cached_fat_sector,
            )?;
            update_fat_write_cache(
                device,
                &geometry,
                cluster,
                0x0fff_ffff,
                &mut write_fat_sector_index,
                &mut write_fat_primary,
                &mut write_fat_secondary,
            )?;
            update_cached_fat_entry(
                cluster,
                0x0fff_ffff,
                cached_fat_sector_index,
                &mut cached_fat_sector,
            );
            if previous_cluster != 0 {
                update_fat_write_cache(
                    device,
                    &geometry,
                    previous_cluster,
                    cluster,
                    &mut write_fat_sector_index,
                    &mut write_fat_primary,
                    &mut write_fat_secondary,
                )?;
                update_cached_fat_entry(
                    previous_cluster,
                    cluster,
                    cached_fat_sector_index,
                    &mut cached_fat_sector,
                );
            }
            if first_cluster == 0 {
                first_cluster = cluster;
            }
            previous_cluster = cluster;
            next_free_cluster = if cluster + 1 < geometry.cluster_count + 2 {
                cluster + 1
            } else {
                2
            };
            *slot = cluster;
        }

        if report_progress {
            let _ = writeln!(
                crate::serial::SerialWriter,
                "[FAT32 CREATE] FAT entries prepared through {} clusters",
                allocated_clusters + batch_count
            );
        }
        let contiguous = geometry.sectors_per_cluster == 1
            && batch[..batch_count]
                .windows(2)
                .all(|pair| pair[1] == pair[0] + 1);
        if contiguous {
            let mut sectors = [0_u8; SECTOR_SIZE * 8];
            let remaining = contents.len().saturating_sub(data_offset);
            let byte_count = remaining.min(batch_count * SECTOR_SIZE);
            sectors[..byte_count].copy_from_slice(&contents[data_offset..data_offset + byte_count]);
            block::write(
                device as usize,
                cluster_lba(&geometry, batch[0])?,
                batch_count as u32,
                &sectors[..batch_count * SECTOR_SIZE],
            )?;
            data_offset += byte_count;
        } else {
            for cluster in batch.iter().take(batch_count) {
                write_cluster_contents(device, &geometry, *cluster, contents, &mut data_offset)?;
            }
        }
        allocated_clusters += batch_count;
        if report_progress {
            let _ = writeln!(
                crate::serial::SerialWriter,
                "[FAT32 CREATE] data writes completed through {}/{} clusters",
                allocated_clusters,
                needed_clusters
            );
        }
    }
    let _ = crate::serial::write_emergency("[FAT32 CREATE] flushing final FAT cache\n");
    flush_fat_write_cache(
        device,
        &geometry,
        write_fat_sector_index,
        &write_fat_primary,
        &write_fat_secondary,
    )?;

    let _ = crate::serial::write_emergency(
        "[FAT32 CREATE] FAT cache flush completed; publishing directory entry\n",
    );
    let mut directory_sector = [0_u8; SECTOR_SIZE];
    read_sector(device, directory_lba, &mut directory_sector)?;
    let entry = &mut directory_sector[directory_offset..directory_offset + 32];
    if entry[0] != 0 && entry[0] != 0xe5 {
        return Err(Fat32Error::CorruptFilesystem);
    }
    entry.fill(0);
    entry[..11].copy_from_slice(&short);
    entry[11] = 0x20;
    entry[20..22].copy_from_slice(&((first_cluster >> 16) as u16).to_le_bytes());
    entry[26..28].copy_from_slice(&(first_cluster as u16).to_le_bytes());
    entry[28..32].copy_from_slice(&(contents.len() as u32).to_le_bytes());
    block::write(device as usize, directory_lba, 1, &directory_sector)?;

    let _ = crate::serial::write_emergency(
        "[FAT32 CREATE] directory entry published; updating FSInfo\n",
    );
    update_fsinfo_after_allocation(device, &geometry, needed_clusters as u32, previous_cluster)?;
    let _ = crate::serial::write_emergency("[FAT32 CREATE] completed successfully\n");
    Ok(())
}

fn find_free_root_slot(device: u32, geometry: &Geometry) -> Result<(u64, usize), Fat32Error> {
    let mut cluster = geometry.root_cluster;
    let mut traversed = 0_u32;
    loop {
        let first_lba = cluster_lba(geometry, cluster)?;
        for sector_index in 0..u64::from(geometry.sectors_per_cluster) {
            let lba = first_lba
                .checked_add(sector_index)
                .ok_or(Fat32Error::OutOfRange)?;
            let mut sector = [0_u8; SECTOR_SIZE];
            read_sector(device, lba, &mut sector)?;
            for offset in (0..SECTOR_SIZE).step_by(32) {
                if sector[offset] == 0 || sector[offset] == 0xe5 {
                    return Ok((lba, offset));
                }
            }
        }
        traversed += 1;
        if traversed > geometry.cluster_count {
            return Err(Fat32Error::CorruptFilesystem);
        }
        cluster = next_cluster(device, geometry, cluster)?.ok_or(Fat32Error::NoSpace)?;
    }
}

fn find_free_cluster_from(
    device: u32,
    geometry: &Geometry,
    start_cluster: u32,
    cached_index: &mut u32,
    sector: &mut [u8; SECTOR_SIZE],
) -> Result<u32, Fat32Error> {
    let entries_per_sector = (SECTOR_SIZE / 4) as u32;
    let first_cluster = start_cluster.clamp(2, geometry.cluster_count + 1);
    for range in [first_cluster..geometry.cluster_count + 2, 2..first_cluster] {
        for cluster in range {
            let sector_index = cluster / entries_per_sector;
            if sector_index >= geometry.fat_sectors {
                return Err(Fat32Error::CorruptFilesystem);
            }
            if sector_index != *cached_index {
                let lba = geometry
                    .fat_start
                    .checked_add(u64::from(sector_index))
                    .ok_or(Fat32Error::OutOfRange)?;
                read_sector(device, lba, sector)?;
                *cached_index = sector_index;
            }
            let offset = (cluster % entries_per_sector) as usize * 4;
            if le32(sector, offset)? & 0x0fff_ffff == 0 {
                return Ok(cluster);
            }
        }
    }
    Err(Fat32Error::NoSpace)
}

fn update_cached_fat_entry(
    cluster: u32,
    value: u32,
    cached_index: u32,
    sector: &mut [u8; SECTOR_SIZE],
) {
    let entries_per_sector = (SECTOR_SIZE / 4) as u32;
    if cluster / entries_per_sector != cached_index {
        return;
    }
    let offset = (cluster % entries_per_sector) as usize * 4;
    let old = u32::from_le_bytes([
        sector[offset],
        sector[offset + 1],
        sector[offset + 2],
        sector[offset + 3],
    ]);
    sector[offset..offset + 4].copy_from_slice(&((old & 0xf000_0000) | value).to_le_bytes());
}

fn update_fat_write_cache(
    device: u32,
    geometry: &Geometry,
    cluster: u32,
    value: u32,
    cached_index: &mut u32,
    primary: &mut [u8; SECTOR_SIZE],
    secondary: &mut [u8; SECTOR_SIZE],
) -> Result<(), Fat32Error> {
    if cluster < 2 || cluster >= geometry.cluster_count + 2 || value > 0x0fff_ffff {
        return Err(Fat32Error::OutOfRange);
    }
    let offset_bytes = u64::from(cluster) * 4;
    let sector_index =
        u32::try_from(offset_bytes / SECTOR_SIZE as u64).map_err(|_| Fat32Error::OutOfRange)?;
    if sector_index >= geometry.fat_sectors {
        return Err(Fat32Error::CorruptFilesystem);
    }

    if *cached_index != sector_index {
        flush_fat_write_cache(device, geometry, *cached_index, primary, secondary)?;
        let primary_lba = geometry
            .fat_start
            .checked_add(u64::from(sector_index))
            .ok_or(Fat32Error::OutOfRange)?;
        let secondary_lba = primary_lba
            .checked_add(u64::from(geometry.fat_sectors))
            .ok_or(Fat32Error::OutOfRange)?;
        read_sector(device, primary_lba, primary)?;
        read_sector(device, secondary_lba, secondary)?;
        *cached_index = sector_index;
    }

    let offset = (offset_bytes % SECTOR_SIZE as u64) as usize;
    for sector in [primary, secondary] {
        let old = le32(sector, offset)?;
        let updated = (old & 0xf000_0000) | value;
        sector[offset..offset + 4].copy_from_slice(&updated.to_le_bytes());
    }
    Ok(())
}

fn flush_fat_write_cache(
    device: u32,
    geometry: &Geometry,
    cached_index: u32,
    primary: &[u8; SECTOR_SIZE],
    secondary: &[u8; SECTOR_SIZE],
) -> Result<(), Fat32Error> {
    if cached_index == u32::MAX {
        return Ok(());
    }
    let primary_lba = geometry
        .fat_start
        .checked_add(u64::from(cached_index))
        .ok_or(Fat32Error::OutOfRange)?;
    let secondary_lba = primary_lba
        .checked_add(u64::from(geometry.fat_sectors))
        .ok_or(Fat32Error::OutOfRange)?;
    block::write(device as usize, primary_lba, 1, primary)?;
    block::write(device as usize, secondary_lba, 1, secondary)?;
    Ok(())
}

fn write_cluster_contents(
    device: u32,
    geometry: &Geometry,
    cluster: u32,
    contents: &[u8],
    data_offset: &mut usize,
) -> Result<(), Fat32Error> {
    let first_lba = cluster_lba(geometry, cluster)?;
    for sector_index in 0..u64::from(geometry.sectors_per_cluster) {
        let mut sector = [0_u8; SECTOR_SIZE];
        let remaining = contents.len().saturating_sub(*data_offset);
        let count = remaining.min(SECTOR_SIZE);
        if count != 0 {
            sector[..count].copy_from_slice(&contents[*data_offset..*data_offset + count]);
            *data_offset += count;
        }
        let lba = first_lba
            .checked_add(sector_index)
            .ok_or(Fat32Error::OutOfRange)?;
        block::write(device as usize, lba, 1, &sector)?;
    }
    Ok(())
}

fn update_fsinfo_after_allocation(
    device: u32,
    geometry: &Geometry,
    allocated: u32,
    last_cluster: u32,
) -> Result<(), Fat32Error> {
    for relative_lba in [1_u64, 7_u64] {
        let lba = geometry
            .partition_lba
            .checked_add(relative_lba)
            .ok_or(Fat32Error::OutOfRange)?;
        let mut sector = [0_u8; SECTOR_SIZE];
        read_sector(device, lba, &mut sector)?;
        let free = le32(&sector, 488)?;
        if free != u32::MAX {
            sector[488..492].copy_from_slice(&free.saturating_sub(allocated).to_le_bytes());
        }
        let next = if last_cluster + 1 < geometry.cluster_count + 2 {
            last_cluster + 1
        } else {
            0xffff_ffff
        };
        sector[492..496].copy_from_slice(&next.to_le_bytes());
        block::write(device as usize, lba, 1, &sector)?;
    }
    Ok(())
}

/// Initializes a volume from a FAT32 boot sector at partition_lba.
/// The volume must have static storage and may only be initialized once.
/// Writes currently overwrite bytes inside existing files without changing file size.
pub fn mount(
    device_id: usize,
    partition_lba: u64,
    mount_path: &[u8],
    volume: &'static Fat32Volume,
) -> Result<(), Fat32Error> {
    if device_id > u32::MAX as usize {
        return Err(Fat32Error::InvalidDevice);
    }
    if volume
        .state
        .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(Fat32Error::AlreadyInitialized);
    }

    let result = initialize_geometry(device_id, partition_lba);
    let (device, geometry) = match result {
        Ok(value) => value,
        Err(error) => {
            volume.state.store(0, Ordering::Release);
            return Err(error);
        }
    };

    volume.device_id.store(device, Ordering::Relaxed);
    volume
        .partition_lba
        .store(geometry.partition_lba, Ordering::Relaxed);
    volume
        .total_sectors
        .store(geometry.total_sectors, Ordering::Relaxed);
    volume
        .fat_start
        .store(geometry.fat_start, Ordering::Relaxed);
    volume
        .fat_sectors
        .store(geometry.fat_sectors, Ordering::Relaxed);
    volume
        .data_start
        .store(geometry.data_start, Ordering::Relaxed);
    volume
        .sectors_per_cluster
        .store(geometry.sectors_per_cluster, Ordering::Relaxed);
    volume
        .root_cluster
        .store(geometry.root_cluster, Ordering::Relaxed);
    volume
        .cluster_count
        .store(geometry.cluster_count, Ordering::Relaxed);
    volume.read_cursor_first_cluster.store(0, Ordering::Relaxed);
    volume.read_cursor_index.store(0, Ordering::Relaxed);
    volume.read_cursor_cluster.store(0, Ordering::Relaxed);
    volume
        .read_fat_cache_index
        .store(u32::MAX, Ordering::Release);
    volume.state.store(2, Ordering::Release);

    let context = volume as *const Fat32Volume as usize;
    if let Err(error) = vfs::mount(mount_path, context, &FAT32_VFS_OPS) {
        volume.state.store(0, Ordering::Release);
        return Err(Fat32Error::Vfs(error));
    }
    Ok(())
}

/// Finds the first FAT32 MBR partition, or accepts a superfloppy BPB at LBA 0.
pub fn mount_auto(
    device_id: usize,
    mount_path: &[u8],
    volume: &'static Fat32Volume,
) -> Result<u64, Fat32Error> {
    let info = block::info(device_id)?;
    if info.sector_size != SECTOR_SIZE as u32 {
        return Err(Fat32Error::UnsupportedGeometry);
    }
    let mut sector = [0_u8; SECTOR_SIZE];
    block::read(device_id, 0, 1, &mut sector)?;
    if looks_like_fat32_bpb(&sector) {
        mount(device_id, 0, mount_path, volume)?;
        return Ok(0);
    }
    if sector[510] != 0x55 || sector[511] != 0xaa {
        return Err(Fat32Error::InvalidBootSector);
    }
    for index in 0..4 {
        let offset = 446 + index * 16;
        let partition_type = sector[offset + 4];
        if FAT32_PARTITION_TYPES.contains(&partition_type) {
            let start = u32::from_le_bytes([
                sector[offset + 8],
                sector[offset + 9],
                sector[offset + 10],
                sector[offset + 11],
            ]);
            if start == 0 {
                continue;
            }
            mount(device_id, u64::from(start), mount_path, volume)?;
            return Ok(u64::from(start));
        }
        if partition_type == 0xee {
            let partition =
                crate::gpt::first_basic_data_partition(device_id)?.ok_or(Fat32Error::NotFat32)?;
            mount(device_id, partition.first_lba, mount_path, volume)?;
            return Ok(partition.first_lba);
        }
    }
    Err(Fat32Error::NotFat32)
}

fn initialize_geometry(
    device_id: usize,
    partition_lba: u64,
) -> Result<(u32, Geometry), Fat32Error> {
    let info: BlockDeviceInfo = block::info(device_id)?;
    if info.sector_size != SECTOR_SIZE as u32 || partition_lba >= info.sector_count {
        return Err(Fat32Error::UnsupportedGeometry);
    }
    let mut boot = [0_u8; SECTOR_SIZE];
    block::read(device_id, partition_lba, 1, &mut boot)?;
    if !looks_like_fat32_bpb(&boot) {
        return Err(Fat32Error::InvalidBootSector);
    }

    let bytes_per_sector = le16(&boot, 11)?;
    let sectors_per_cluster = boot[13];
    let reserved_sectors = u32::from(le16(&boot, 14)?);
    let fat_count = u32::from(boot[16]);
    let root_entries = le16(&boot, 17)?;
    let total16 = u32::from(le16(&boot, 19)?);
    let fat16_size = u32::from(le16(&boot, 22)?);
    let total32 = le32(&boot, 32)?;
    let fat32_size = le32(&boot, 36)?;
    let root_cluster = le32(&boot, 44)? & 0x0fff_ffff;
    let fs_version = le16(&boot, 42)?;

    if bytes_per_sector != SECTOR_SIZE as u16
        || !sectors_per_cluster.is_power_of_two()
        || sectors_per_cluster == 0
        || sectors_per_cluster > MAX_SECTORS_PER_CLUSTER
        || reserved_sectors == 0
        || !(1..=2).contains(&fat_count)
        || root_entries != 0
        || fat16_size != 0
        || total16 != 0
        || total32 == 0
        || fat32_size == 0
        || fs_version != 0
        || root_cluster < 2
    {
        return Err(Fat32Error::UnsupportedGeometry);
    }

    let fat_area = fat_count
        .checked_mul(fat32_size)
        .ok_or(Fat32Error::OutOfRange)?;
    let data_offset = reserved_sectors
        .checked_add(fat_area)
        .ok_or(Fat32Error::OutOfRange)?;
    if data_offset >= total32 {
        return Err(Fat32Error::InvalidBootSector);
    }
    let cluster_count = (total32 - data_offset) / u32::from(sectors_per_cluster);
    // FAT32 reserves the upper cluster-number range for control markers.
    // Reject oversized BPBs before any `cluster_count + 2` arithmetic or FAT lookup.
    if cluster_count < 65_525
        || cluster_count > MAX_FAT32_CLUSTERS
        || root_cluster >= cluster_count + 2
    {
        return Err(Fat32Error::NotFat32);
    }
    let volume_end = partition_lba
        .checked_add(u64::from(total32))
        .ok_or(Fat32Error::OutOfRange)?;
    if volume_end > info.sector_count {
        return Err(Fat32Error::OutOfRange);
    }
    let fat_capacity = (u64::from(fat32_size) * SECTOR_SIZE as u64) / 4;
    if fat_capacity < u64::from(cluster_count) + 2 {
        return Err(Fat32Error::InvalidBootSector);
    }

    Ok((
        device_id as u32,
        Geometry {
            partition_lba,
            total_sectors: total32,
            fat_start: partition_lba + u64::from(reserved_sectors),
            fat_sectors: fat32_size,
            data_start: partition_lba + u64::from(data_offset),
            sectors_per_cluster,
            root_cluster,
            cluster_count,
        },
    ))
}

fn looks_like_fat32_bpb(sector: &[u8; SECTOR_SIZE]) -> bool {
    sector[510] == 0x55
        && sector[511] == 0xaa
        && le16(sector, 11) == Ok(SECTOR_SIZE as u16)
        && sector[13].is_power_of_two()
        && sector[13] != 0
        && le32(sector, 36).is_ok_and(|size| size != 0)
}

fn le16(bytes: &[u8], offset: usize) -> Result<u16, Fat32Error> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or(Fat32Error::InvalidBootSector)?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn le32(bytes: &[u8], offset: usize) -> Result<u32, Fat32Error> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or(Fat32Error::InvalidBootSector)?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_sector(device: u32, lba: u64, buffer: &mut [u8; SECTOR_SIZE]) -> Result<(), Fat32Error> {
    block::read(device as usize, lba, 1, buffer)?;
    Ok(())
}

fn next_cluster(device: u32, geometry: &Geometry, cluster: u32) -> Result<Option<u32>, Fat32Error> {
    if cluster < 2 || cluster >= geometry.cluster_count + 2 {
        return Err(Fat32Error::CorruptFilesystem);
    }
    let fat_offset = u64::from(cluster) * 4;
    let fat_sector_index = fat_offset / SECTOR_SIZE as u64;
    if fat_sector_index >= u64::from(geometry.fat_sectors) {
        return Err(Fat32Error::CorruptFilesystem);
    }
    let lba = geometry
        .fat_start
        .checked_add(fat_sector_index)
        .ok_or(Fat32Error::OutOfRange)?;
    let mut sector = [0_u8; SECTOR_SIZE];
    read_sector(device, lba, &mut sector)?;
    let offset = (fat_offset % SECTOR_SIZE as u64) as usize;
    let value = le32(&sector, offset)? & 0x0fff_ffff;
    if value >= EOC_MIN {
        Ok(None)
    } else if value == 0 || value == 1 || value == BAD_CLUSTER || value >= 0x0fff_fff0 {
        Err(Fat32Error::CorruptFilesystem)
    } else if value >= geometry.cluster_count + 2 {
        Err(Fat32Error::CorruptFilesystem)
    } else {
        Ok(Some(value))
    }
}

fn next_cluster_cached(
    volume: &Fat32Volume,
    device: u32,
    geometry: &Geometry,
    cluster: u32,
) -> Result<Option<u32>, Fat32Error> {
    if cluster < 2 || cluster >= geometry.cluster_count + 2 {
        return Err(Fat32Error::CorruptFilesystem);
    }
    let fat_offset = u64::from(cluster) * 4;
    let sector_index = u32::try_from(fat_offset / SECTOR_SIZE as u64)
        .map_err(|_| Fat32Error::OutOfRange)?;
    if sector_index >= geometry.fat_sectors {
        return Err(Fat32Error::CorruptFilesystem);
    }
    if volume.read_fat_cache_index.load(Ordering::Acquire) != sector_index {
        let lba = geometry
            .fat_start
            .checked_add(u64::from(sector_index))
            .ok_or(Fat32Error::OutOfRange)?;
        let mut sector = [0_u8; SECTOR_SIZE];
        read_sector(device, lba, &mut sector)?;
        for (slot, byte) in volume.read_fat_cache.iter().zip(sector) {
            slot.store(byte, Ordering::Relaxed);
        }
        volume
            .read_fat_cache_index
            .store(sector_index, Ordering::Release);
    }
    let offset = (fat_offset % SECTOR_SIZE as u64) as usize;
    let value = u32::from_le_bytes([
        volume.read_fat_cache[offset].load(Ordering::Relaxed),
        volume.read_fat_cache[offset + 1].load(Ordering::Relaxed),
        volume.read_fat_cache[offset + 2].load(Ordering::Relaxed),
        volume.read_fat_cache[offset + 3].load(Ordering::Relaxed),
    ]) & 0x0fff_ffff;
    if value >= EOC_MIN {
        Ok(None)
    } else if value == 0 || value == 1 || value == BAD_CLUSTER || value >= 0x0fff_fff0 {
        Err(Fat32Error::CorruptFilesystem)
    } else if value >= geometry.cluster_count + 2 {
        Err(Fat32Error::CorruptFilesystem)
    } else {
        Ok(Some(value))
    }
}

fn cluster_lba(geometry: &Geometry, cluster: u32) -> Result<u64, Fat32Error> {
    if cluster < 2 || cluster >= geometry.cluster_count + 2 {
        return Err(Fat32Error::CorruptFilesystem);
    }
    let index = u64::from(cluster - 2);
    geometry
        .data_start
        .checked_add(index * u64::from(geometry.sectors_per_cluster))
        .ok_or(Fat32Error::OutOfRange)
}

fn short_name(component: &[u8]) -> Result<[u8; 11], Fat32Error> {
    if component.is_empty() || component.len() > 12 {
        return Err(Fat32Error::InvalidName);
    }
    let mut result = [b' '; 11];
    let mut dot = None;
    for (index, byte) in component.iter().copied().enumerate() {
        if byte == b'.' {
            if dot.is_some() {
                return Err(Fat32Error::InvalidName);
            }
            dot = Some(index);
        }
    }
    let base_end = dot.unwrap_or(component.len());
    let extension_start = dot.map_or(component.len(), |index| index + 1);
    let extension_len = component.len().saturating_sub(extension_start);
    if base_end == 0 || base_end > 8 || extension_len > 3 {
        return Err(Fat32Error::InvalidName);
    }
    for (index, byte) in component[..base_end].iter().copied().enumerate() {
        result[index] = normalize_name_byte(byte)?;
    }
    for (index, byte) in component[extension_start..].iter().copied().enumerate() {
        result[8 + index] = normalize_name_byte(byte)?;
    }
    Ok(result)
}

fn normalize_name_byte(byte: u8) -> Result<u8, Fat32Error> {
    if byte.is_ascii_alphanumeric() || b"$%'-_@~`!(){}^#&".contains(&byte) {
        Ok(byte.to_ascii_uppercase())
    } else {
        Err(Fat32Error::InvalidName)
    }
}

#[derive(Clone, Copy)]
struct DirectoryEntry {
    attributes: u8,
    first_cluster: u32,
    size: u32,
}

fn lfn_checksum(short_name: &[u8]) -> u8 {
    short_name
        .iter()
        .fold(0_u8, |sum, byte| sum.rotate_right(1).wrapping_add(*byte))
}

fn lfn_matches(units: &[u16; 260], wanted: &[u8]) -> bool {
    if wanted.is_empty() {
        return false;
    }
    let mut index = 0_usize;
    while index < units.len() {
        let unit = units[index];
        if unit == 0 {
            return index == wanted.len();
        }
        if unit == 0xffff {
            return index == wanted.len();
        }
        if unit > 0x7f {
            return false;
        }
        if index >= wanted.len()
            || (unit as u8).to_ascii_lowercase() != wanted[index].to_ascii_lowercase()
        {
            return false;
        }
        index += 1;
    }
    index == wanted.len()
}

fn find_entry(
    device: u32,
    geometry: &Geometry,
    directory_cluster: u32,
    wanted: &[u8],
) -> Result<DirectoryEntry, Fat32Error> {
    let mut cluster = directory_cluster;
    let mut traversed = 0_u32;
    let mut lfn_units = [0xffff_u16; 260];
    let mut lfn_expected = 0_u8;
    let mut lfn_checksum_value = 0_u8;
    let mut lfn_valid = false;

    loop {
        let first_lba = cluster_lba(geometry, cluster)?;
        for sector_index in 0..u64::from(geometry.sectors_per_cluster) {
            let mut sector = [0_u8; SECTOR_SIZE];
            read_sector(device, first_lba + sector_index, &mut sector)?;
            for offset in (0..SECTOR_SIZE).step_by(32) {
                let entry = &sector[offset..offset + 32];
                if entry[0] == 0 {
                    return Err(Fat32Error::NotFound);
                }
                if entry[0] == 0xe5 {
                    lfn_expected = 0;
                    lfn_valid = false;
                    continue;
                }
                if entry[11] == 0x0f {
                    let ordinal = entry[0] & 0x1f;
                    let is_last = entry[0] & 0x40 != 0;
                    if entry[12] != 0 || entry[26] != 0 || ordinal == 0 || ordinal > 20 {
                        lfn_expected = 0;
                        lfn_valid = false;
                        continue;
                    }
                    if is_last {
                        lfn_units.fill(0xffff);
                        lfn_expected = ordinal;
                        lfn_checksum_value = entry[13];
                        lfn_valid = true;
                    }
                    if !lfn_valid || ordinal != lfn_expected || entry[13] != lfn_checksum_value {
                        lfn_expected = 0;
                        lfn_valid = false;
                        continue;
                    }
                    let base = usize::from(ordinal - 1) * 13;
                    let positions = [1_usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
                    for (slot, position) in positions.iter().copied().enumerate() {
                        lfn_units[base + slot] =
                            u16::from_le_bytes([entry[position], entry[position + 1]]);
                    }
                    lfn_expected -= 1;
                    continue;
                }

                if entry[11] & 0x08 != 0 {
                    lfn_expected = 0;
                    lfn_valid = false;
                    continue;
                }

                let short_match =
                    short_name(wanted).is_ok_and(|name| &entry[..11] == name.as_slice());
                let long_match = lfn_valid
                    && lfn_expected == 0
                    && lfn_checksum(&entry[..11]) == lfn_checksum_value
                    && lfn_matches(&lfn_units, wanted);
                lfn_expected = 0;
                lfn_valid = false;

                if short_match || long_match {
                    let high = u32::from(u16::from_le_bytes([entry[20], entry[21]]));
                    let low = u32::from(u16::from_le_bytes([entry[26], entry[27]]));
                    return Ok(DirectoryEntry {
                        attributes: entry[11],
                        first_cluster: ((high << 16) | low) & 0x0fff_ffff,
                        size: u32::from_le_bytes([entry[28], entry[29], entry[30], entry[31]]),
                    });
                }
            }
        }
        traversed += 1;
        if traversed > geometry.cluster_count {
            return Err(Fat32Error::CorruptFilesystem);
        }
        match next_cluster(device, geometry, cluster)? {
            Some(next) => cluster = next,
            None => return Err(Fat32Error::NotFound),
        }
    }
}
fn resolve_path(
    device: u32,
    geometry: &Geometry,
    path: &[u8],
) -> Result<DirectoryEntry, Fat32Error> {
    let mut current_cluster = geometry.root_cluster;
    if path.is_empty() {
        return Ok(DirectoryEntry {
            attributes: 0x10,
            first_cluster: current_cluster,
            size: 0,
        });
    }

    let mut components = path.split(|byte| *byte == b'/').peekable();
    while let Some(component) = components.next() {
        let entry = find_entry(device, geometry, current_cluster, component)?;
        if components.peek().is_some() {
            if entry.attributes & 0x10 == 0 {
                return Err(Fat32Error::NotDirectory);
            }
            if entry.first_cluster < 2 {
                return Err(Fat32Error::CorruptFilesystem);
            }
            current_cluster = entry.first_cluster;
        } else {
            return Ok(entry);
        }
    }
    Err(Fat32Error::NotFound)
}

fn volume_from_context(context: usize) -> Result<&'static Fat32Volume, Fat32Error> {
    if context == 0 {
        return Err(Fat32Error::NotInitialized);
    }
    // SAFETY: mount() stores only a &'static Fat32Volume as the VFS context.
    let volume = unsafe { &*(context as *const Fat32Volume) };
    if volume.state.load(Ordering::Acquire) != 2 {
        return Err(Fat32Error::NotInitialized);
    }
    Ok(volume)
}

struct WriteGuard<'a>(&'a AtomicBool);

impl<'a> WriteGuard<'a> {
    fn acquire(lock: &'a AtomicBool) -> Self {
        while lock
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spin_loop();
        }
        Self(lock)
    }
}

impl Drop for WriteGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn map_error(error: Fat32Error) -> VfsError {
    match error {
        Fat32Error::NotFound => VfsError::NotFound,
        Fat32Error::ReadOnly => VfsError::PermissionDenied,
        Fat32Error::InvalidName => VfsError::InvalidPath,
        _ => VfsError::Io,
    }
}

fn vfs_open(context: usize, path: &[u8], flags: OpenFlags) -> Result<u64, VfsError> {
    if flags.create || flags.truncate || flags.append {
        return Err(VfsError::PermissionDenied);
    }
    let volume = volume_from_context(context).map_err(map_error)?;
    let (device, geometry) = volume.geometry().map_err(map_error)?;
    if flags.write
        && block::info(device as usize)
            .map_err(|_| VfsError::Io)?
            .read_only
    {
        return Err(VfsError::PermissionDenied);
    }
    let entry = resolve_path(device, &geometry, path).map_err(map_error)?;
    if entry.attributes & 0x10 != 0 || (entry.size != 0 && entry.first_cluster < 2) {
        return Err(VfsError::PermissionDenied);
    }
    Ok((u64::from(entry.first_cluster) << 32) | u64::from(entry.size))
}

fn vfs_close(context: usize, _handle: u64) -> Result<(), VfsError> {
    volume_from_context(context).map_err(map_error)?;
    Ok(())
}

fn vfs_read(
    context: usize,
    handle: u64,
    offset: u64,
    buffer: &mut [u8],
) -> Result<usize, VfsError> {
    let volume = volume_from_context(context).map_err(map_error)?;
    let (device, geometry) = volume.geometry().map_err(map_error)?;
    let first_cluster = (handle >> 32) as u32;
    let file_size = handle as u32;
    if offset >= u64::from(file_size) || buffer.is_empty() {
        return Ok(0);
    }
    if first_cluster < 2 {
        return Err(VfsError::Io);
    }

    // Serialize reads with in-place writes and protect the per-volume FAT/read
    // cursors from concurrent access.
    let _guard = WriteGuard::acquire(&volume.write_lock);
    let remaining = (u64::from(file_size) - offset).min(buffer.len() as u64) as usize;
    let cluster_bytes = u64::from(geometry.sectors_per_cluster) * SECTOR_SIZE as u64;
    let target_cluster_index = (offset / cluster_bytes) as u32;
    if target_cluster_index >= geometry.cluster_count {
        return Err(VfsError::Io);
    }

    let cached_first = volume
        .read_cursor_first_cluster
        .load(Ordering::Relaxed);
    let cached_index = volume.read_cursor_index.load(Ordering::Relaxed);
    let cached_cluster = volume.read_cursor_cluster.load(Ordering::Relaxed);
    let mut cluster = first_cluster;
    let mut cluster_index = 0_u32;
    if cached_first == first_cluster
        && cached_index <= target_cluster_index
        && cached_cluster >= 2
        && cached_cluster < geometry.cluster_count + 2
    {
        cluster = cached_cluster;
        cluster_index = cached_index;
    }

    while cluster_index < target_cluster_index {
        cluster = next_cluster_cached(volume, device, &geometry, cluster)
            .map_err(map_error)?
            .ok_or(VfsError::Io)?;
        cluster_index += 1;
        if cluster_index >= geometry.cluster_count {
            return Err(VfsError::Io);
        }
    }
    volume
        .read_cursor_first_cluster
        .store(first_cluster, Ordering::Relaxed);
    volume
        .read_cursor_index
        .store(cluster_index, Ordering::Relaxed);
    volume
        .read_cursor_cluster
        .store(cluster, Ordering::Relaxed);

    let cluster_bytes = cluster_bytes as usize;
    let mut in_cluster_offset = (offset % cluster_bytes as u64) as usize;
    let mut copied = 0_usize;
    while copied < remaining {
        if in_cluster_offset == cluster_bytes {
            cluster = next_cluster_cached(volume, device, &geometry, cluster)
                .map_err(map_error)?
                .ok_or(VfsError::Io)?;
            cluster_index = cluster_index.checked_add(1).ok_or(VfsError::Io)?;
            if cluster_index >= geometry.cluster_count {
                return Err(VfsError::Io);
            }
            in_cluster_offset = 0;
            volume
                .read_cursor_index
                .store(cluster_index, Ordering::Relaxed);
            volume
                .read_cursor_cluster
                .store(cluster, Ordering::Relaxed);
        }

        if in_cluster_offset == 0 && remaining - copied >= SECTOR_SIZE {
            let max_sectors = ((remaining - copied) / SECTOR_SIZE).min(8);
            let sectors_per_cluster = u32::from(geometry.sectors_per_cluster);
            let max_clusters = (max_sectors as u32) / sectors_per_cluster;
            if max_clusters != 0 {
                let mut run_clusters = 1_u32;
                let mut last_cluster = cluster;
                let mut next_after_run = None;
                while run_clusters < max_clusters {
                    let next = next_cluster_cached(volume, device, &geometry, last_cluster)
                        .map_err(map_error)?
                        .ok_or(VfsError::Io)?;
                    if next == last_cluster + 1 {
                        last_cluster = next;
                        run_clusters += 1;
                    } else {
                        next_after_run = Some(next);
                        break;
                    }
                }
                let run_sectors = run_clusters * sectors_per_cluster;
                let run_bytes = run_sectors as usize * SECTOR_SIZE;
                let lba = cluster_lba(&geometry, cluster).map_err(map_error)?;
                block::read(
                    device as usize,
                    lba,
                    run_sectors,
                    &mut buffer[copied..copied + run_bytes],
                )
                .map_err(|_| VfsError::Io)?;
                copied += run_bytes;
                cluster_index = cluster_index
                    .checked_add(run_clusters - 1)
                    .ok_or(VfsError::Io)?;
                cluster = last_cluster;
                in_cluster_offset = cluster_bytes;
                volume
                    .read_cursor_index
                    .store(cluster_index, Ordering::Relaxed);
                volume
                    .read_cursor_cluster
                    .store(cluster, Ordering::Relaxed);

                if copied < remaining {
                    cluster = match next_after_run {
                        Some(next) => next,
                        None => next_cluster_cached(volume, device, &geometry, cluster)
                            .map_err(map_error)?
                            .ok_or(VfsError::Io)?,
                    };
                    cluster_index = cluster_index.checked_add(1).ok_or(VfsError::Io)?;
                    if cluster_index >= geometry.cluster_count {
                        return Err(VfsError::Io);
                    }
                    in_cluster_offset = 0;
                    volume
                        .read_cursor_index
                        .store(cluster_index, Ordering::Relaxed);
                    volume
                        .read_cursor_cluster
                        .store(cluster, Ordering::Relaxed);
                }
                continue;
            }
        }

        let sector_index = in_cluster_offset / SECTOR_SIZE;
        let sector_offset = in_cluster_offset % SECTOR_SIZE;
        let lba = cluster_lba(&geometry, cluster).map_err(map_error)? + sector_index as u64;
        let mut sector = [0_u8; SECTOR_SIZE];
        read_sector(device, lba, &mut sector).map_err(map_error)?;
        let count = (SECTOR_SIZE - sector_offset).min(remaining - copied);
        buffer[copied..copied + count]
            .copy_from_slice(&sector[sector_offset..sector_offset + count]);
        copied += count;
        in_cluster_offset += count;
    }
    Ok(copied)
}

fn vfs_write(context: usize, handle: u64, offset: u64, buffer: &[u8]) -> Result<usize, VfsError> {
    let volume = volume_from_context(context).map_err(map_error)?;
    let (device, geometry) = volume.geometry().map_err(map_error)?;
    let first_cluster = (handle >> 32) as u32;
    let file_size = handle as u32;
    if buffer.is_empty() || offset >= u64::from(file_size) {
        return Ok(0);
    }
    if first_cluster < 2 {
        return Err(VfsError::Io);
    }

    let _guard = WriteGuard::acquire(&volume.write_lock);
    let remaining = (u64::from(file_size) - offset).min(buffer.len() as u64) as usize;
    let cluster_bytes = u64::from(geometry.sectors_per_cluster) * SECTOR_SIZE as u64;
    let mut cluster_index = offset / cluster_bytes;
    let mut cluster = first_cluster;
    let mut traversed = 0_u32;
    while cluster_index != 0 {
        cluster = next_cluster(device, &geometry, cluster)
            .map_err(map_error)?
            .ok_or(VfsError::Io)?;
        cluster_index -= 1;
        traversed += 1;
        if traversed > geometry.cluster_count {
            return Err(VfsError::Io);
        }
    }

    let mut in_cluster_offset = (offset % cluster_bytes) as usize;
    let mut copied = 0_usize;
    while copied < remaining {
        let sector_index = in_cluster_offset / SECTOR_SIZE;
        let sector_offset = in_cluster_offset % SECTOR_SIZE;
        let lba = cluster_lba(&geometry, cluster)
            .map_err(map_error)?
            .checked_add(sector_index as u64)
            .ok_or(VfsError::Io)?;
        let count = (SECTOR_SIZE - sector_offset).min(remaining - copied);
        if sector_offset == 0 && count == SECTOR_SIZE {
            block::write(device as usize, lba, 1, &buffer[copied..copied + count])
                .map_err(|_| VfsError::Io)?;
        } else {
            let mut sector = [0_u8; SECTOR_SIZE];
            read_sector(device, lba, &mut sector).map_err(map_error)?;
            sector[sector_offset..sector_offset + count]
                .copy_from_slice(&buffer[copied..copied + count]);
            block::write(device as usize, lba, 1, &sector).map_err(|_| VfsError::Io)?;
        }
        copied += count;
        in_cluster_offset += count;

        if in_cluster_offset == cluster_bytes as usize && copied < remaining {
            cluster = next_cluster(device, &geometry, cluster)
                .map_err(map_error)?
                .ok_or(VfsError::Io)?;
            in_cluster_offset = 0;
            traversed += 1;
            if traversed > geometry.cluster_count {
                return Err(VfsError::Io);
            }
        }
    }
    Ok(copied)
}

fn short_name_to_bytes(raw: &[u8; 11], output: &mut [u8]) -> Result<usize, VfsError> {
    let base_end = raw[..8]
        .iter()
        .rposition(|byte| *byte != b' ')
        .map_or(0, |i| i + 1);
    let ext_end = raw[8..]
        .iter()
        .rposition(|byte| *byte != b' ')
        .map_or(0, |i| i + 1);
    let needed = base_end + if ext_end > 0 { 1 + ext_end } else { 0 };
    if needed > output.len() {
        return Err(VfsError::PathTooLong);
    }
    output[..base_end].copy_from_slice(&raw[..base_end]);
    if ext_end > 0 {
        output[base_end] = b'.';
        output[base_end + 1..needed].copy_from_slice(&raw[8..8 + ext_end]);
    }
    Ok(needed)
}

fn vfs_readdir(
    context: usize,
    path: &[u8],
    wanted_index: usize,
    name: &mut [u8],
) -> Result<usize, VfsError> {
    let volume = volume_from_context(context).map_err(map_error)?;
    let (device, geometry) = volume.geometry().map_err(map_error)?;
    let directory = resolve_path(device, &geometry, path).map_err(map_error)?;
    if directory.attributes & 0x10 == 0 {
        return Err(VfsError::InvalidHandle);
    }
    if directory.first_cluster < 2 {
        return Err(VfsError::Io);
    }

    let mut cluster = directory.first_cluster;
    let mut traversed = 0_u32;
    let mut found_index = 0_usize;
    let mut lfn_units = [0xffff_u16; 260];
    let mut lfn_expected = 0_u8;
    let mut lfn_checksum_value = 0_u8;
    let mut lfn_valid = false;

    loop {
        let first_lba = cluster_lba(&geometry, cluster).map_err(map_error)?;
        for sector_index in 0..u64::from(geometry.sectors_per_cluster) {
            let mut sector = [0_u8; SECTOR_SIZE];
            read_sector(device, first_lba + sector_index, &mut sector).map_err(map_error)?;
            for offset in (0..SECTOR_SIZE).step_by(32) {
                let entry = &sector[offset..offset + 32];
                if entry[0] == 0 {
                    return Ok(0);
                }
                if entry[0] == 0xe5 {
                    lfn_expected = 0;
                    lfn_valid = false;
                    continue;
                }
                if entry[11] == 0x0f {
                    let ordinal = entry[0] & 0x1f;
                    let is_last = entry[0] & 0x40 != 0;
                    if entry[12] != 0 || entry[26] != 0 || ordinal == 0 || ordinal > 20 {
                        lfn_expected = 0;
                        lfn_valid = false;
                        continue;
                    }
                    if is_last {
                        lfn_units.fill(0xffff);
                        lfn_expected = ordinal;
                        lfn_checksum_value = entry[13];
                        lfn_valid = true;
                    }
                    if !lfn_valid || ordinal != lfn_expected || entry[13] != lfn_checksum_value {
                        lfn_expected = 0;
                        lfn_valid = false;
                        continue;
                    }
                    let base = usize::from(ordinal - 1) * 13;
                    let positions = [1_usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
                    for (slot, position) in positions.iter().copied().enumerate() {
                        lfn_units[base + slot] =
                            u16::from_le_bytes([entry[position], entry[position + 1]]);
                    }
                    lfn_expected -= 1;
                    continue;
                }

                let lfn_match = lfn_valid
                    && lfn_expected == 0
                    && lfn_checksum(&entry[..11]) == lfn_checksum_value;
                lfn_expected = 0;
                lfn_valid = false;
                if entry[11] & 0x08 != 0 || entry[0] == b'.' {
                    continue;
                }
                if found_index != wanted_index {
                    found_index += 1;
                    continue;
                }

                if lfn_match {
                    let mut length = 0_usize;
                    for unit in lfn_units.iter().copied() {
                        if unit == 0 || unit == 0xffff {
                            break;
                        }
                        if unit > 0x7f || length >= name.len() {
                            return Err(VfsError::PathTooLong);
                        }
                        name[length] = unit as u8;
                        length += 1;
                    }
                    return Ok(length);
                }

                let mut short = [0_u8; 11];
                short.copy_from_slice(&entry[..11]);
                return short_name_to_bytes(&short, name);
            }
        }
        traversed += 1;
        if traversed > geometry.cluster_count {
            return Err(VfsError::Io);
        }
        match next_cluster(device, &geometry, cluster).map_err(map_error)? {
            Some(next) => cluster = next,
            None => return Ok(0),
        }
    }
}

fn vfs_stat(context: usize, path: &[u8]) -> Result<Metadata, VfsError> {
    let volume = volume_from_context(context).map_err(map_error)?;
    let (device, geometry) = volume.geometry().map_err(map_error)?;
    let entry = resolve_path(device, &geometry, path).map_err(map_error)?;
    Ok(Metadata {
        node_type: if entry.attributes & 0x10 != 0 {
            NodeType::Directory
        } else {
            NodeType::File
        },
        size: u64::from(entry.size),
        permissions: 0o444,
    })
}
