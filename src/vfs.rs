//! Allocation-free virtual filesystem routing for kernel and user-facing services.
//!
//! Filesystem drivers register a mount point and provide callbacks. The VFS
//! selects the longest matching mount point and passes a validated path
//! relative to that mount. The registry is fixed-size so it works before a
//! kernel heap allocator is available.

use core::cell::UnsafeCell;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, Ordering};

pub const MAX_MOUNTS: usize = 8;
pub const MAX_PATH: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VfsError {
    InvalidPath,
    PathTooLong,
    AlreadyMounted,
    NotMounted,
    NotFound,
    MountTableFull,
    InvalidFlags,
    InvalidHandle,
    PermissionDenied,
    Io,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OpenFlags {
    pub read: bool,
    pub write: bool,
    pub create: bool,
    pub truncate: bool,
    pub append: bool,
}

impl OpenFlags {
    pub const READ_ONLY: Self = Self {
        read: true,
        write: false,
        create: false,
        truncate: false,
        append: false,
    };

    pub const READ_WRITE: Self = Self {
        read: true,
        write: true,
        create: false,
        truncate: false,
        append: false,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NodeType {
    File,
    Directory,
    Symlink,
    Device,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Metadata {
    pub node_type: NodeType,
    pub size: u64,
    pub permissions: u16,
}

/// Backend callbacks for one mounted filesystem.
///
/// The callback table must be static. Callbacks may run concurrently and must
/// provide their own internal synchronization. The context object must remain
/// valid until every file opened through the mount has been closed, including
/// after the mount point is removed.
pub struct FilesystemOps {
    pub open: fn(context: usize, path: &[u8], flags: OpenFlags) -> Result<u64, VfsError>,
    pub close: fn(context: usize, handle: u64) -> Result<(), VfsError>,
    pub read:
        fn(context: usize, handle: u64, offset: u64, buffer: &mut [u8]) -> Result<usize, VfsError>,
    pub write: fn(
        context: usize,
        path: &[u8],
        handle: u64,
        offset: u64,
        buffer: &[u8],
    ) -> Result<usize, VfsError>,
    pub stat: fn(context: usize, path: &[u8]) -> Result<Metadata, VfsError>,
    pub readdir:
        fn(context: usize, path: &[u8], index: usize, name: &mut [u8]) -> Result<usize, VfsError>,
    pub mkdir: fn(context: usize, path: &[u8]) -> Result<(), VfsError>,
    pub remove: fn(context: usize, path: &[u8]) -> Result<(), VfsError>,
    pub rename: fn(context: usize, source: &[u8], destination: &[u8]) -> Result<(), VfsError>,
}

#[derive(Clone, Copy)]
struct Mount {
    path: [u8; MAX_PATH],
    path_len: usize,
    context: usize,
    ops: &'static FilesystemOps,
}

struct MountTable(UnsafeCell<[Option<Mount>; MAX_MOUNTS]>);

// SAFETY: Every access to the table is serialized by MOUNT_LOCK.
unsafe impl Sync for MountTable {}

static MOUNT_LOCK: AtomicBool = AtomicBool::new(false);
static MOUNT_TABLE: MountTable = MountTable(UnsafeCell::new([None; MAX_MOUNTS]));

struct MountGuard;

impl MountGuard {
    fn acquire() -> Self {
        while MOUNT_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spin_loop();
        }
        Self
    }
}

impl Drop for MountGuard {
    fn drop(&mut self) {
        MOUNT_LOCK.store(false, Ordering::Release);
    }
}

/// Registers a filesystem at an absolute, canonical mount path.
pub fn mount(
    mount_path: &[u8],
    context: usize,
    ops: &'static FilesystemOps,
) -> Result<(), VfsError> {
    validate_path(mount_path)?;
    let _guard = MountGuard::acquire();
    // SAFETY: The mount lock grants exclusive access to the registry.
    let entries = unsafe { &mut *MOUNT_TABLE.0.get() };

    if entries.iter().flatten().any(|entry| {
        entry.path_len == mount_path.len() && &entry.path[..entry.path_len] == mount_path
    }) {
        return Err(VfsError::AlreadyMounted);
    }

    let slot = entries
        .iter_mut()
        .find(|entry| entry.is_none())
        .ok_or(VfsError::MountTableFull)?;

    let mut path = [0_u8; MAX_PATH];
    path[..mount_path.len()].copy_from_slice(mount_path);
    *slot = Some(Mount {
        path,
        path_len: mount_path.len(),
        context,
        ops,
    });
    Ok(())
}

/// Removes an exact mount point. The caller must keep the backend context alive
/// until all files opened through this mount have been explicitly closed.
pub fn unmount(mount_path: &[u8]) -> Result<(), VfsError> {
    validate_path(mount_path)?;
    let _guard = MountGuard::acquire();
    // SAFETY: The mount lock grants exclusive access to the registry.
    let entries = unsafe { &mut *MOUNT_TABLE.0.get() };
    let entry = entries
        .iter_mut()
        .find(|entry| {
            entry.as_ref().is_some_and(|mount| {
                mount.path_len == mount_path.len() && &mount.path[..mount.path_len] == mount_path
            })
        })
        .ok_or(VfsError::NotMounted)?;
    *entry = None;
    Ok(())
}

/// Opens a path through the most-specific matching mount point.
pub fn open(path: &[u8], flags: OpenFlags) -> Result<VfsFile, VfsError> {
    validate_path(path)?;
    if !flags.read && !flags.write {
        return Err(VfsError::InvalidFlags);
    }
    if (flags.create || flags.truncate || flags.append) && !flags.write {
        return Err(VfsError::InvalidFlags);
    }

    let (mount, relative_path) = resolve(path)?;
    let handle = (mount.ops.open)(mount.context, relative_path, flags)?;
    let mut stored_path = [0_u8; MAX_PATH];
    stored_path[..relative_path.len()].copy_from_slice(relative_path);
    Ok(VfsFile {
        context: mount.context,
        handle,
        flags,
        ops: mount.ops,
        path: stored_path,
        path_len: relative_path.len(),
        closed: false,
    })
}

/// Retrieves metadata for a path without opening it.
pub fn stat(path: &[u8]) -> Result<Metadata, VfsError> {
    validate_path(path)?;
    let (mount, relative_path) = resolve(path)?;
    (mount.ops.stat)(mount.context, relative_path)
}

/// Reads one directory name by zero-based index. Returns zero at end of directory.
pub fn read_dir(path: &[u8], index: usize, name: &mut [u8]) -> Result<usize, VfsError> {
    validate_path(path)?;
    let (mount, relative_path) = resolve(path)?;
    let count = (mount.ops.readdir)(mount.context, relative_path, index, name)?;
    if count > name.len() {
        return Err(VfsError::Io);
    }
    Ok(count)
}

/// Creates a directory on the mounted filesystem.\npub fn create_dir(path: &[u8]) -> Result<(), VfsError> {\n    validate_path(path)?;\n    let (mount, relative_path) = resolve(path)?;\n    (mount.ops.mkdir)(mount.context, relative_path)\n}\n\n/// Removes an empty directory or a regular file. Non-empty directories are rejected.\npub fn remove(path: &[u8]) -> Result<(), VfsError> {\n    validate_path(path)?;\n    let (mount, relative_path) = resolve(path)?;\n    (mount.ops.remove)(mount.context, relative_path)\n}\n\n/// Renames or moves an entry within the same mounted filesystem.\npub fn rename(source: &[u8], destination: &[u8]) -> Result<(), VfsError> {\n    validate_path(source)?;\n    validate_path(destination)?;\n    let (source_mount, source_relative) = resolve(source)?;\n    let (destination_mount, destination_relative) = resolve(destination)?;\n    if source_mount.context != destination_mount.context || !core::ptr::eq(source_mount.ops, destination_mount.ops) {\n        return Err(VfsError::PermissionDenied);\n    }\n    (source_mount.ops.rename)(source_mount.context, source_relative, destination_relative)\n}\n\n/// An opened file or device node. Handles are explicit and allocation-free.
pub struct VfsFile {
    context: usize,
    handle: u64,
    flags: OpenFlags,
    ops: &'static FilesystemOps,
    path: [u8; MAX_PATH],
    path_len: usize,
    closed: bool,
}

impl VfsFile {
    pub const fn handle(&self) -> u64 {
        self.handle
    }

    pub fn read(&mut self, offset: u64, buffer: &mut [u8]) -> Result<usize, VfsError> {
        if self.closed {
            return Err(VfsError::InvalidHandle);
        }
        if !self.flags.read {
            return Err(VfsError::PermissionDenied);
        }
        let count = (self.ops.read)(self.context, self.handle, offset, buffer)?;
        if count > buffer.len() {
            return Err(VfsError::Io);
        }
        Ok(count)
    }

    pub fn write(&mut self, offset: u64, buffer: &[u8]) -> Result<usize, VfsError> {
        if self.closed {
            return Err(VfsError::InvalidHandle);
        }
        if !self.flags.write {
            return Err(VfsError::PermissionDenied);
        }
        let write_offset = if self.flags.append {
            (self.ops.stat)(self.context, &self.path[..self.path_len])?.size
        } else {
            offset
        };
        let count = (self.ops.write)(
            self.context,
            &self.path[..self.path_len],
            self.handle,
            write_offset,
            buffer,
        )?;
        if count > buffer.len() {
            return Err(VfsError::Io);
        }
        Ok(count)
    }

    pub fn close(&mut self) -> Result<(), VfsError> {
        if self.closed {
            return Err(VfsError::InvalidHandle);
        }
        (self.ops.close)(self.context, self.handle)?;
        self.closed = true;
        Ok(())
    }
}

fn resolve(path: &[u8]) -> Result<(Mount, &[u8]), VfsError> {
    let _guard = MountGuard::acquire();
    // SAFETY: The mount lock prevents registry mutation while the selected
    // mount is copied. The copy owns its path and callback reference.
    let entries = unsafe { &*MOUNT_TABLE.0.get() };
    let mut selected: Option<Mount> = None;

    for mount in entries.iter().flatten().copied() {
        if !path_matches(&mount, path) {
            continue;
        }
        if selected.is_none_or(|current| mount.path_len > current.path_len) {
            selected = Some(mount);
        }
    }

    let mount = selected.ok_or(VfsError::NotMounted)?;
    let relative = if mount.path_len == 1 {
        &path[1..]
    } else if path.len() == mount.path_len {
        &path[path.len()..]
    } else {
        &path[mount.path_len + 1..]
    };
    Ok((mount, relative))
}

fn path_matches(mount: &Mount, path: &[u8]) -> bool {
    if mount.path_len == 1 {
        return path.first() == Some(&b'/');
    }
    path.len() >= mount.path_len
        && &path[..mount.path_len] == &mount.path[..mount.path_len]
        && (path.len() == mount.path_len || path[mount.path_len] == b'/')
}

fn validate_path(path: &[u8]) -> Result<(), VfsError> {
    if path.len() > MAX_PATH {
        return Err(VfsError::PathTooLong);
    }
    if path.is_empty() || path[0] != b'/' || path.contains(&0) {
        return Err(VfsError::InvalidPath);
    }
    if path.len() == 1 {
        return Ok(());
    }
    if path[path.len() - 1] == b'/' {
        return Err(VfsError::InvalidPath);
    }

    let mut component_start = 1;
    for index in 1..=path.len() {
        if index == path.len() || path[index] == b'/' {
            let component = &path[component_start..index];
            if component.is_empty() || component == b"." || component == b".." {
                return Err(VfsError::InvalidPath);
            }
            component_start = index + 1;
        }
    }
    Ok(())
}
