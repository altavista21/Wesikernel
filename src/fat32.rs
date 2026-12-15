//! FAT32 filesystem backend for the allocation-free VFS.
//!
//! Supports MBR FAT32 partitions and superfloppy FAT32 volumes, short 8.3
//! aliases with ASCII long filenames, nested directories, directory enumeration,
//! random-access reads, file creation, directory-chain growth, truncation, and writes.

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
    InvalidDevice,
    InvalidBootSector,
    UnsupportedGeometry,
    NotFat32,
    OutOfRange,
    CorruptFilesystem,
    AlreadyInitialized,
    NotInitialized,
    InvalidName,
    NotFound,
    IsDirectory,
    NotDirectory,
    ReadOnly,
    Vfs(VfsError),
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
    fat_count: u8,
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
    fat_count: AtomicU8,
    data_start: AtomicU64,
    sectors_per_cluster: AtomicU8,
    root_cluster: AtomicU32,
    cluster_count: AtomicU32,
    write_lock: AtomicBool,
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
            fat_count: AtomicU8::new(0),
            data_start: AtomicU64::new(0),
            sectors_per_cluster: AtomicU8::new(0),
            root_cluster: AtomicU32::new(0),
            cluster_count: AtomicU32::new(0),
            write_lock: AtomicBool::new(false),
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
            fat_count: self.fat_count.load(Ordering::Relaxed),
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
    mkdir: vfs_mkdir,
    remove: vfs_remove,
    rename: vfs_rename,
};

/// Initializes a volume from a FAT32 boot sector at partition_lba.
/// The volume must have static storage and may only be initialized once.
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
        .fat_count
        .store(geometry.fat_count, Ordering::Relaxed);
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
            fat_count: fat_count as u8,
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
    entry_lba: u64,
    entry_offset: usize,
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
                        entry_lba: first_lba + sector_index,
                        entry_offset: offset,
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
            entry_lba: 0,
            entry_offset: 0,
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
const ZERO_BUFFER: [u8; SECTOR_SIZE] = [0; SECTOR_SIZE];
const MAX_FILE_SIZE: u64 = 64 * 1024 * 1024;

fn fat_entry(device: u32, geometry: &Geometry, cluster: u32) -> Result<u32, Fat32Error> {
    if cluster < 2 || cluster >= geometry.cluster_count + 2 {
        return Err(Fat32Error::CorruptFilesystem);
    }
    let offset = u64::from(cluster) * 4;
    let sector_index = offset / SECTOR_SIZE as u64;
    if sector_index >= u64::from(geometry.fat_sectors) {
        return Err(Fat32Error::CorruptFilesystem);
    }
    let mut sector = [0_u8; SECTOR_SIZE];
    read_sector(device, geometry.fat_start + sector_index, &mut sector)?;
    let position = (offset % SECTOR_SIZE as u64) as usize;
    Ok(le32(&sector, position)? & 0x0fff_ffff)
}

fn set_fat_entry(
    device: u32,
    geometry: &Geometry,
    cluster: u32,
    value: u32,
) -> Result<(), Fat32Error> {
    if cluster < 2 || cluster >= geometry.cluster_count + 2 || value > 0x0fff_ffff {
        return Err(Fat32Error::CorruptFilesystem);
    }
    let offset = u64::from(cluster) * 4;
    let sector_index = offset / SECTOR_SIZE as u64;
    if sector_index >= u64::from(geometry.fat_sectors) {
        return Err(Fat32Error::CorruptFilesystem);
    }
    let position = (offset % SECTOR_SIZE as u64) as usize;
    for copy in 0..u64::from(geometry.fat_count) {
        let lba = geometry
            .fat_start
            .checked_add(copy * u64::from(geometry.fat_sectors))
            .and_then(|base| base.checked_add(sector_index))
            .ok_or(Fat32Error::OutOfRange)?;
        let mut sector = [0_u8; SECTOR_SIZE];
        read_sector(device, lba, &mut sector)?;
        let previous = le32(&sector, position)?;
        sector[position..position + 4]
            .copy_from_slice(&((previous & 0xf000_0000) | value).to_le_bytes());
        block::write(device as usize, lba, 1, &sector)?;
    }
    Ok(())
}

fn zero_cluster(device: u32, geometry: &Geometry, cluster: u32) -> Result<(), Fat32Error> {
    let first = cluster_lba(geometry, cluster)?;
    let zero = [0_u8; SECTOR_SIZE];
    for sector in 0..u64::from(geometry.sectors_per_cluster) {
        block::write(device as usize, first + sector, 1, &zero)?;
    }
    Ok(())
}

fn allocate_cluster(device: u32, geometry: &Geometry) -> Result<u32, Fat32Error> {
    for cluster in 2..geometry.cluster_count + 2 {
        if fat_entry(device, geometry, cluster)? == 0 {
            set_fat_entry(device, geometry, cluster, 0x0fff_ffff)?;
            if let Err(error) = zero_cluster(device, geometry, cluster) {
                let _ = set_fat_entry(device, geometry, cluster, 0);
                return Err(error);
            }
            return Ok(cluster);
        }
    }
    Err(Fat32Error::OutOfRange)
}

fn ensure_cluster(
    device: u32,
    geometry: &Geometry,
    first_cluster: &mut u32,
    wanted_index: u64,
) -> Result<u32, Fat32Error> {
    if *first_cluster < 2 {
        *first_cluster = allocate_cluster(device, geometry)?;
    }
    let mut cluster = *first_cluster;
    let mut index = 0_u64;
    while index < wanted_index {
        match next_cluster(device, geometry, cluster)? {
            Some(next) => cluster = next,
            None => {
                let next = allocate_cluster(device, geometry)?;
                if let Err(error) = set_fat_entry(device, geometry, cluster, next) {
                    let _ = set_fat_entry(device, geometry, next, 0);
                    return Err(error);
                }
                cluster = next;
            }
        }
        index += 1;
    }
    Ok(cluster)
}

fn write_file_range(
    device: u32,
    geometry: &Geometry,
    first_cluster: &mut u32,
    offset: u64,
    bytes: &[u8],
) -> Result<usize, Fat32Error> {
    if bytes.is_empty() {
        return Ok(0);
    }
    let cluster_bytes = u64::from(geometry.sectors_per_cluster) * SECTOR_SIZE as u64;
    let mut copied = 0_usize;
    while copied < bytes.len() {
        let absolute = offset
            .checked_add(copied as u64)
            .ok_or(Fat32Error::OutOfRange)?;
        let cluster_index = absolute / cluster_bytes;
        let cluster = ensure_cluster(device, geometry, first_cluster, cluster_index)?;
        let in_cluster = (absolute % cluster_bytes) as usize;
        let sector_index = in_cluster / SECTOR_SIZE;
        let sector_offset = in_cluster % SECTOR_SIZE;
        let lba = cluster_lba(geometry, cluster)?
            .checked_add(sector_index as u64)
            .ok_or(Fat32Error::OutOfRange)?;
        let count = (SECTOR_SIZE - sector_offset).min(bytes.len() - copied);
        let mut sector = [0_u8; SECTOR_SIZE];
        if sector_offset != 0 || count != SECTOR_SIZE {
            read_sector(device, lba, &mut sector)?;
        }
        sector[sector_offset..sector_offset + count]
            .copy_from_slice(&bytes[copied..copied + count]);
        block::write(device as usize, lba, 1, &sector)?;
        copied += count;
    }
    Ok(copied)
}

fn update_directory_entry(
    device: u32,
    entry: DirectoryEntry,
    first_cluster: u32,
    size: u32,
) -> Result<(), Fat32Error> {
    if entry.entry_lba == 0 || entry.entry_offset + 32 > SECTOR_SIZE {
        return Err(Fat32Error::CorruptFilesystem);
    }
    let mut sector = [0_u8; SECTOR_SIZE];
    read_sector(device, entry.entry_lba, &mut sector)?;
    let slot = &mut sector[entry.entry_offset..entry.entry_offset + 32];
    slot[20..22].copy_from_slice(&((first_cluster >> 16) as u16).to_le_bytes());
    slot[26..28].copy_from_slice(&(first_cluster as u16).to_le_bytes());
    slot[28..32].copy_from_slice(&size.to_le_bytes());
    block::write(device as usize, entry.entry_lba, 1, &sector)?;
    Ok(())
}

fn free_cluster_chain(
    device: u32,
    geometry: &Geometry,
    first_cluster: u32,
) -> Result<(), Fat32Error> {
    if first_cluster < 2 {
        return Ok(());
    }
    let mut cluster = first_cluster;
    let mut traversed = 0_u32;
    loop {
        let next = next_cluster(device, geometry, cluster)?;
        set_fat_entry(device, geometry, cluster, 0)?;
        traversed += 1;
        if traversed > geometry.cluster_count {
            return Err(Fat32Error::CorruptFilesystem);
        }
        match next {
            Some(value) => cluster = value,
            None => return Ok(()),
        }
    }
}

fn parent_directory<'a>(
    device: u32,
    geometry: &Geometry,
    path: &'a [u8],
) -> Result<(DirectoryEntry, &'a [u8]), Fat32Error> {
    let split = path.iter().rposition(|byte| *byte == b'/');
    let (parent, name) = match split {
        Some(index) => (&path[..index], &path[index + 1..]),
        None => (&[][..], path),
    };
    if name.is_empty() {
        return Err(Fat32Error::InvalidName);
    }
    let directory = resolve_path(device, geometry, parent)?;
    if directory.attributes & 0x10 == 0 || directory.first_cluster < 2 {
        return Err(Fat32Error::NotDirectory);
    }
    Ok((directory, name))
}

#[derive(Clone, Copy)]
struct DirectorySlot {
    lba: u64,
    offset: usize,
}

const MAX_LFN_ENTRIES: usize = 20;
const MAX_DIRECTORY_SLOTS: usize = MAX_LFN_ENTRIES + 1;

fn valid_long_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != b"."
        && name != b".."
        && name
            .last()
            .is_some_and(|byte| *byte != b'.' && *byte != b' ')
        && name
            .iter()
            .all(|byte| (0x20..=0x7e).contains(byte) && !b"\"*/:<>?\\|".contains(byte))
}

fn short_alias(
    device: u32,
    geometry: &Geometry,
    directory_cluster: u32,
    name: &[u8],
) -> Result<[u8; 11], Fat32Error> {
    if let Ok(short) = short_name(name) {
        return Ok(short);
    }
    if !valid_long_name(name) {
        return Err(Fat32Error::InvalidName);
    }
    let dot = name.iter().rposition(|byte| *byte == b'.');
    let base_end = dot.unwrap_or(name.len());
    let extension_start = dot.map_or(name.len(), |index| index + 1);
    let mut base = [0_u8; 255];
    let mut base_len = 0_usize;
    for byte in name[..base_end].iter().copied() {
        if let Ok(normalized) = normalize_name_byte(byte) {
            base[base_len] = normalized;
            base_len += 1;
        }
    }
    if base_len == 0 {
        base[..4].copy_from_slice(b"FILE");
        base_len = 4;
    }
    let mut extension = [0_u8; 3];
    let mut extension_len = 0_usize;
    for byte in name[extension_start..].iter().copied() {
        if extension_len == extension.len() {
            break;
        }
        if let Ok(normalized) = normalize_name_byte(byte) {
            extension[extension_len] = normalized;
            extension_len += 1;
        }
    }

    for suffix in 1_u32..=99_999 {
        let mut digits = [0_u8; 5];
        let mut value = suffix;
        let mut digit_count = 0_usize;
        while value != 0 {
            digits[digit_count] = b'0' + (value % 10) as u8;
            value /= 10;
            digit_count += 1;
        }
        digits[..digit_count].reverse();
        let prefix_len = base_len.min(7_usize.saturating_sub(digit_count));
        let mut alias = [b' '; 11];
        alias[..prefix_len].copy_from_slice(&base[..prefix_len]);
        alias[prefix_len] = b'~';
        alias[prefix_len + 1..prefix_len + 1 + digit_count].copy_from_slice(&digits[..digit_count]);
        alias[8..8 + extension_len].copy_from_slice(&extension[..extension_len]);

        let mut alias_text = [0_u8; 12];
        alias_text[..prefix_len + 1 + digit_count]
            .copy_from_slice(&alias[..prefix_len + 1 + digit_count]);
        let mut alias_len = prefix_len + 1 + digit_count;
        if extension_len != 0 {
            alias_text[alias_len] = b'.';
            alias_len += 1;
            alias_text[alias_len..alias_len + extension_len]
                .copy_from_slice(&extension[..extension_len]);
            alias_len += extension_len;
        }
        match find_entry(
            device,
            geometry,
            directory_cluster,
            &alias_text[..alias_len],
        ) {
            Err(Fat32Error::NotFound) => return Ok(alias),
            Ok(_) => {}
            Err(error) => return Err(error),
        }
    }
    Err(Fat32Error::InvalidName)
}

fn find_free_directory_slots(
    device: u32,
    geometry: &Geometry,
    directory_cluster: u32,
    needed: usize,
) -> Result<[DirectorySlot; MAX_DIRECTORY_SLOTS], Fat32Error> {
    if needed == 0 || needed > MAX_DIRECTORY_SLOTS {
        return Err(Fat32Error::InvalidName);
    }
    let empty = DirectorySlot { lba: 0, offset: 0 };
    let mut slots = [empty; MAX_DIRECTORY_SLOTS];
    let mut found = 0_usize;
    let mut cluster = directory_cluster;

    let mut traversed = 0_u32;
    let mut end_seen = false;

    loop {
        let first_lba = cluster_lba(geometry, cluster)?;
        for sector_index in 0..u64::from(geometry.sectors_per_cluster) {
            let lba = first_lba + sector_index;
            let mut sector = [0_u8; SECTOR_SIZE];
            read_sector(device, lba, &mut sector)?;
            for offset in (0..SECTOR_SIZE).step_by(32) {
                let first = sector[offset];
                if first == 0 {
                    end_seen = true;
                }
                if end_seen || first == 0xe5 {
                    slots[found] = DirectorySlot { lba, offset };
                    found += 1;
                    if found == needed {
                        return Ok(slots);
                    }
                } else {
                    found = 0;
                }
            }
        }

        let last_cluster = cluster;
        traversed += 1;
        if traversed > geometry.cluster_count {
            return Err(Fat32Error::CorruptFilesystem);
        }
        match next_cluster(device, geometry, cluster)? {
            Some(next) => cluster = next,
            None => {
                let new_cluster = allocate_cluster(device, geometry)?;
                if let Err(error) = set_fat_entry(device, geometry, last_cluster, new_cluster) {
                    let _ = set_fat_entry(device, geometry, new_cluster, 0);
                    return Err(error);
                }
                cluster = new_cluster;
            }
        }
    }
}

fn write_directory_slot(
    device: u32,
    slot: DirectorySlot,
    entry: &[u8; 32],
) -> Result<(), Fat32Error> {
    if slot.offset + 32 > SECTOR_SIZE {
        return Err(Fat32Error::CorruptFilesystem);
    }
    let mut sector = [0_u8; SECTOR_SIZE];
    read_sector(device, slot.lba, &mut sector)?;
    sector[slot.offset..slot.offset + 32].copy_from_slice(entry);
    block::write(device as usize, slot.lba, 1, &sector)?;
    Ok(())
}

fn create_file(
    volume: &Fat32Volume,
    device: u32,
    geometry: &Geometry,
    path: &[u8],
) -> Result<(), VfsError> {
    let _guard = WriteGuard::acquire(&volume.write_lock);
    match resolve_path(device, geometry, path) {
        Ok(_) => return Ok(()),
        Err(Fat32Error::NotFound) => {}
        Err(error) => return Err(map_error(error)),
    }
    let (directory, name) = parent_directory(device, geometry, path).map_err(map_error)?;
    if !valid_long_name(name) {
        return Err(VfsError::InvalidPath);
    }
    let short = short_alias(device, geometry, directory.first_cluster, name).map_err(map_error)?;
    let lfn_count = if short_name(name).is_ok() {
        0
    } else {
        (name.len() + 12) / 13
    };
    if lfn_count > MAX_LFN_ENTRIES {
        return Err(VfsError::InvalidPath);
    }
    let slots = find_free_directory_slots(device, geometry, directory.first_cluster, lfn_count + 1)
        .map_err(map_error)?;
    let checksum = lfn_checksum(&short);
    let positions = [1_usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];

    for ordinal in (1..=lfn_count).rev() {
        let mut entry = [0xff_u8; 32];
        entry[0] = ordinal as u8 | if ordinal == lfn_count { 0x40 } else { 0 };
        entry[11] = 0x0f;
        entry[12] = 0;
        entry[13] = checksum;
        entry[26] = 0;
        entry[27] = 0;
        let base = (ordinal - 1) * 13;
        for (index, position) in positions.iter().copied().enumerate() {
            let source = base + index;
            let unit = if source < name.len() {
                u16::from(name[source])
            } else if source == name.len() {
                0
            } else {
                0xffff
            };
            entry[position..position + 2].copy_from_slice(&unit.to_le_bytes());
        }
        write_directory_slot(device, slots[lfn_count - ordinal], &entry).map_err(map_error)?;
    }

    let mut short_entry = [0_u8; 32];
    short_entry[..11].copy_from_slice(&short);
    short_entry[11] = 0x20;
    write_directory_slot(device, slots[lfn_count], &short_entry).map_err(map_error)?;
    Ok(())
}

fn truncate_file(
    volume: &Fat32Volume,
    device: u32,
    geometry: &Geometry,
    path: &[u8],
) -> Result<(), VfsError> {
    let _guard = WriteGuard::acquire(&volume.write_lock);
    let entry = resolve_path(device, geometry, path).map_err(map_error)?;
    if entry.attributes & 0x10 != 0 {
        return Err(VfsError::PermissionDenied);
    }
    free_cluster_chain(device, geometry, entry.first_cluster).map_err(map_error)?;
    update_directory_entry(device, entry, 0, 0).map_err(map_error)
}

/// Writes one byte in a directory entry without disturbing its containing sector.
fn update_entry_attributes(
    device: u32,
    entry: DirectoryEntry,
    attributes: u8,
) -> Result<(), VfsError> {
    if entry.entry_lba == 0 || entry.entry_offset + 32 > SECTOR_SIZE {
        return Err(VfsError::Io);
    }
    let mut sector = [0_u8; SECTOR_SIZE];
    read_sector(device, entry.entry_lba, &mut sector).map_err(map_error)?;
    sector[entry.entry_offset + 11] = attributes;
    block::write(device as usize, entry.entry_lba, 1, &sector).map_err(|_| VfsError::Io)
}

fn mark_entry_deleted(device: u32, entry: DirectoryEntry) -> Result<(), VfsError> {
    if entry.entry_lba == 0 || entry.entry_offset + 32 > SECTOR_SIZE {
        return Err(VfsError::Io);
    }
    let mut sector = [0_u8; SECTOR_SIZE];
    read_sector(device, entry.entry_lba, &mut sector).map_err(map_error)?;
    sector[entry.entry_offset] = 0xe5;
    block::write(device as usize, entry.entry_lba, 1, &sector).map_err(|_| VfsError::Io)
}

fn directory_is_empty(
    device: u32,
    geometry: &Geometry,
    first_cluster: u32,
) -> Result<bool, VfsError> {
    let mut cluster = first_cluster;
    let mut traversed = 0_u32;
    loop {
        let first_lba = cluster_lba(geometry, cluster).map_err(map_error)?;
        for sector_index in 0..u64::from(geometry.sectors_per_cluster) {
            let mut sector = [0_u8; SECTOR_SIZE];
            read_sector(device, first_lba + sector_index, &mut sector).map_err(map_error)?;
            for offset in (0..SECTOR_SIZE).step_by(32) {
                let entry = &sector[offset..offset + 32];
                if entry[0] == 0 {
                    return Ok(true);
                }
                if entry[0] == 0xe5 || entry[11] == 0x0f || entry[11] & 0x08 != 0 {
                    continue;
                }
                if entry[0] == b'.' {
                    continue;
                }
                return Ok(false);
            }
        }
        traversed += 1;
        if traversed > geometry.cluster_count {
            return Err(VfsError::Io);
        }
        match next_cluster(device, geometry, cluster).map_err(map_error)? {
            Some(next) => cluster = next,
            None => return Ok(true),
        }
    }
}

fn create_directory(
    volume: &Fat32Volume,
    device: u32,
    geometry: &Geometry,
    path: &[u8],
) -> Result<(), VfsError> {
    if path.is_empty() || resolve_path(device, geometry, path).is_ok() {
        return Err(VfsError::PermissionDenied);
    }
    create_file(volume, device, geometry, path)?;
    let _guard = WriteGuard::acquire(&volume.write_lock);
    let (parent, _) = parent_directory(device, geometry, path).map_err(map_error)?;
    let entry = resolve_path(device, geometry, path).map_err(map_error)?;
    let cluster = allocate_cluster(device, geometry).map_err(map_error)?;
    let first_lba = cluster_lba(geometry, cluster).map_err(map_error)?;
    let zero = [0_u8; SECTOR_SIZE];
    for index in 0..u64::from(geometry.sectors_per_cluster) {
        block::write(device as usize, first_lba + index, 1, &zero).map_err(|_| VfsError::Io)?;
    }
    let mut dot = [0_u8; 32];
    dot[..11].copy_from_slice(b".          ");
    dot[11] = 0x10;
    dot[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
    dot[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
    let mut dotdot = [0_u8; 32];
    dotdot[..11].copy_from_slice(b"..         ");
    dotdot[11] = 0x10;
    dotdot[20..22].copy_from_slice(&((parent.first_cluster >> 16) as u16).to_le_bytes());
    dotdot[26..28].copy_from_slice(&(parent.first_cluster as u16).to_le_bytes());
    let mut sector = [0_u8; SECTOR_SIZE];
    sector[..32].copy_from_slice(&dot);
    sector[32..64].copy_from_slice(&dotdot);
    block::write(device as usize, first_lba, 1, &sector).map_err(|_| VfsError::Io)?;
    update_directory_entry(device, entry, cluster, 0).map_err(map_error)?;
    update_entry_attributes(device, entry, 0x10)
}

fn vfs_mkdir(context: usize, path: &[u8]) -> Result<(), VfsError> {
    let volume = volume_from_context(context).map_err(map_error)?;
    let (device, geometry) = volume.geometry().map_err(map_error)?;
    if block::info(device as usize)
        .map_err(|_| VfsError::Io)?
        .read_only
    {
        return Err(VfsError::PermissionDenied);
    }
    create_directory(volume, device, &geometry, path)
}

fn vfs_remove(context: usize, path: &[u8]) -> Result<(), VfsError> {
    let volume = volume_from_context(context).map_err(map_error)?;
    let (device, geometry) = volume.geometry().map_err(map_error)?;
    if path.is_empty() {
        return Err(VfsError::PermissionDenied);
    }
    if block::info(device as usize)
        .map_err(|_| VfsError::Io)?
        .read_only
    {
        return Err(VfsError::PermissionDenied);
    }
    let _guard = WriteGuard::acquire(&volume.write_lock);
    let entry = resolve_path(device, &geometry, path).map_err(map_error)?;
    if entry.attributes & 0x10 != 0 && !directory_is_empty(device, &geometry, entry.first_cluster)?
    {
        return Err(VfsError::PermissionDenied);
    }
    free_cluster_chain(device, &geometry, entry.first_cluster).map_err(map_error)?;
    mark_entry_deleted(device, entry)
}

fn vfs_rename(context: usize, source: &[u8], destination: &[u8]) -> Result<(), VfsError> {
    let volume = volume_from_context(context).map_err(map_error)?;
    let (device, geometry) = volume.geometry().map_err(map_error)?;
    if block::info(device as usize)
        .map_err(|_| VfsError::Io)?
        .read_only
    {
        return Err(VfsError::PermissionDenied);
    }
    if source.is_empty()
        || destination.is_empty()
        || source == destination
        || destination.starts_with(source) && destination.get(source.len()) == Some(&b'/')
    {
        return Err(VfsError::InvalidPath);
    }
    let source_entry = resolve_path(device, &geometry, source).map_err(map_error)?;
    let (destination_parent, _) =
        parent_directory(device, &geometry, destination).map_err(map_error)?;
    let (source_parent, _) = parent_directory(device, &geometry, source).map_err(map_error)?;
    if resolve_path(device, &geometry, destination).is_ok() {
        return Err(VfsError::PermissionDenied);
    }
    create_file(volume, device, &geometry, destination)?;
    let _guard = WriteGuard::acquire(&volume.write_lock);
    let source_entry = resolve_path(device, &geometry, source).map_err(map_error)?;
    let destination_entry = resolve_path(device, &geometry, destination).map_err(map_error)?;
    update_directory_entry(
        device,
        destination_entry,
        source_entry.first_cluster,
        source_entry.size,
    )
    .map_err(map_error)?;
    update_entry_attributes(device, destination_entry, source_entry.attributes)?;
    if source_entry.attributes & 0x10 != 0 {
        let first_lba = cluster_lba(&geometry, source_entry.first_cluster).map_err(map_error)?;
        let mut sector = [0_u8; SECTOR_SIZE];
        read_sector(device, first_lba, &mut sector).map_err(map_error)?;
        sector[32 + 20..32 + 22]
            .copy_from_slice(&((destination_parent.first_cluster >> 16) as u16).to_le_bytes());
        sector[32 + 26..32 + 28]
            .copy_from_slice(&(destination_parent.first_cluster as u16).to_le_bytes());
        block::write(device as usize, first_lba, 1, &sector).map_err(|_| VfsError::Io)?;
    }
    let _ = source_parent;
    mark_entry_deleted(device, source_entry)
}

fn vfs_open(context: usize, path: &[u8], flags: OpenFlags) -> Result<u64, VfsError> {
    let volume = volume_from_context(context).map_err(map_error)?;
    let (device, geometry) = volume.geometry().map_err(map_error)?;
    if flags.create {
        create_file(volume, device, &geometry, path)?;
    }
    if flags.truncate {
        truncate_file(volume, device, &geometry, path)?;
    }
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
    if first_cluster == 0 {
        return Err(VfsError::Io);
    }

    // Serialize reads with in-place writes so callers never observe a sector
    // while it is being modified by the FAT32 backend.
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
        let lba = cluster_lba(&geometry, cluster).map_err(map_error)? + sector_index as u64;
        let mut sector = [0_u8; SECTOR_SIZE];
        read_sector(device, lba, &mut sector).map_err(map_error)?;
        let count = (SECTOR_SIZE - sector_offset).min(remaining - copied);
        buffer[copied..copied + count]
            .copy_from_slice(&sector[sector_offset..sector_offset + count]);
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

fn vfs_write(
    context: usize,
    path: &[u8],
    _handle: u64,
    offset: u64,
    buffer: &[u8],
) -> Result<usize, VfsError> {
    if buffer.is_empty() {
        return Ok(0);
    }
    let volume = volume_from_context(context).map_err(map_error)?;
    let (device, geometry) = volume.geometry().map_err(map_error)?;
    let _guard = WriteGuard::acquire(&volume.write_lock);
    let mut entry = resolve_path(device, &geometry, path).map_err(map_error)?;
    if entry.attributes & 0x10 != 0 || entry.entry_lba == 0 {
        return Err(VfsError::PermissionDenied);
    }
    let end = offset
        .checked_add(buffer.len() as u64)
        .ok_or(VfsError::Io)?;
    if end > MAX_FILE_SIZE || end > u64::from(u32::MAX) {
        return Err(VfsError::Io);
    }
    if offset > u64::from(entry.size) {
        let gap = (offset - u64::from(entry.size)) as usize;
        write_file_range(
            device,
            &geometry,
            &mut entry.first_cluster,
            u64::from(entry.size),
            &ZERO_BUFFER[..gap.min(ZERO_BUFFER.len())],
        )
        .map_err(map_error)?;
        let mut zeroed = gap.min(ZERO_BUFFER.len());
        while zeroed < gap {
            let count = (gap - zeroed).min(ZERO_BUFFER.len());
            write_file_range(
                device,
                &geometry,
                &mut entry.first_cluster,
                u64::from(entry.size) + zeroed as u64,
                &ZERO_BUFFER[..count],
            )
            .map_err(map_error)?;
            zeroed += count;
        }
    }
    let written = write_file_range(device, &geometry, &mut entry.first_cluster, offset, buffer)
        .map_err(map_error)?;
    let new_size = entry
        .size
        .max(u32::try_from(end).map_err(|_| VfsError::Io)?);
    update_directory_entry(device, entry, entry.first_cluster, new_size).map_err(map_error)?;
    Ok(written)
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
