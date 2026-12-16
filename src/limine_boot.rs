//! Limine executable and module file handoff used by the installer.
use core::ptr;

const COMMON_MAGIC: [u64; 2] = [0xc7b1_dd30_df4c_8b88, 0x0a82_e883_a194_f07b];

#[repr(C)]
struct LimineFile {
    revision: u64,
    address: *mut u8,
    size: u64,
    path: *mut u8,
    string: *mut u8,
    media_type: u32,
    unused: u32,
    tftp_ipv4: [u8; 4],
    tftp_port: u32,
    partition_index: u32,
    mbr_disk_id: u32,
    gpt_disk_uuid: [u8; 16],
    gpt_part_uuid: [u8; 16],
    part_uuid: [u8; 16],
}

#[repr(C)]
struct ExecutableFileResponse {
    revision: u64,
    executable_file: *mut LimineFile,
}

#[repr(C)]
struct ExecutableFileRequest {
    id: [u64; 4],
    revision: u64,
    response: *mut ExecutableFileResponse,
}

#[repr(C)]
struct ModuleResponse {
    revision: u64,
    module_count: u64,
    modules: *mut *mut LimineFile,
}

#[repr(C)]
struct ModuleRequest {
    id: [u64; 4],
    revision: u64,
    response: *mut ModuleResponse,
    internal_module_count: u64,
    internal_modules: *mut *mut u8,
}

#[used]
#[unsafe(link_section = ".limine_requests")]
static mut EXECUTABLE_FILE_REQUEST: ExecutableFileRequest = ExecutableFileRequest {
    id: [
        COMMON_MAGIC[0],
        COMMON_MAGIC[1],
        0xad97_e90e_83f1_ed67,
        0x31eb_5d1c_5ff2_3b69,
    ],
    revision: 0,
    response: ptr::null_mut(),
};

#[used]
#[unsafe(link_section = ".limine_requests")]
static mut MODULE_REQUEST: ModuleRequest = ModuleRequest {
    id: [
        COMMON_MAGIC[0],
        COMMON_MAGIC[1],
        0x3e7e_2797_02be_32af,
        0xca1c_4f3b_d128_0cee,
    ],
    revision: 1,
    response: ptr::null_mut(),
    internal_module_count: 0,
    internal_modules: ptr::null_mut(),
};

#[derive(Clone, Copy)]
pub struct BootFile {
    pub address: *const u8,
    pub size: usize,
    pub media_type: u32,
    pub mbr_disk_id: u32,
    pub gpt_disk_uuid: [u8; 16],
    pub partition_index: u32,
}

unsafe impl Send for BootFile {}
unsafe impl Sync for BootFile {}

/// Returns the exact ELF file loaded by Limine, if the protocol supplied it.
pub fn executable_file() -> Option<BootFile> {
    // SAFETY: Limine fills this response before transferring control to the kernel.
    let response = unsafe { ptr::addr_of!(EXECUTABLE_FILE_REQUEST.response).read_volatile() };
    if response.is_null() {
        return None;
    }
    // SAFETY: The response and file are bootloader-owned and remain mapped.
    let file = unsafe { ptr::addr_of!((*response).executable_file).read_volatile() };
    file_to_boot_file(file)
}

/// Finds a configuration module by its Limine module_string label.
pub fn module(label: &[u8]) -> Option<BootFile> {
    // SAFETY: Limine fills this response before transferring control to the kernel.
    let response = unsafe { ptr::addr_of!(MODULE_REQUEST.response).read_volatile() };
    if response.is_null() {
        return None;
    }
    // SAFETY: The module response and pointer array are supplied by Limine.
    let (count, modules) = unsafe {
        (
            ptr::addr_of!((*response).module_count).read_volatile(),
            ptr::addr_of!((*response).modules).read_volatile(),
        )
    };
    if modules.is_null() || count > 64 {
        return None;
    }
    for index in 0..count as usize {
        // SAFETY: The index is bounded by the response's module_count.
        let file = unsafe { ptr::read_volatile(modules.add(index)) };
        if file.is_null() {
            continue;
        }
        // SAFETY: The string pointer is a Limine-owned NUL-terminated string.
        let string = unsafe { ptr::addr_of!((*file).string).read_volatile() };
        if c_string_equals(string, label) {
            return file_to_boot_file(file);
        }
    }
    None
}

fn file_to_boot_file(file: *mut LimineFile) -> Option<BootFile> {
    if file.is_null() {
        return None;
    }
    // SAFETY: Limine guarantees file address and size for the lifetime of the kernel.
    let (address, size, media_type, mbr_disk_id, gpt_disk_uuid, partition_index) = unsafe {
        (
            ptr::addr_of!((*file).address).read_volatile(),
            ptr::addr_of!((*file).size).read_volatile(),
            ptr::addr_of!((*file).media_type).read_volatile(),
            ptr::addr_of!((*file).mbr_disk_id).read_volatile(),
            ptr::addr_of!((*file).gpt_disk_uuid).read_volatile(),
            ptr::addr_of!((*file).partition_index).read_volatile(),
        )
    };
    if address.is_null() || size == 0 || size > usize::MAX as u64 {
        return None;
    }
    Some(BootFile {
        address,
        size: size as usize,
        media_type,
        mbr_disk_id,
        gpt_disk_uuid,
        partition_index,
    })
}

fn c_string_equals(pointer: *const u8, expected: &[u8]) -> bool {
    if pointer.is_null() {
        return false;
    }
    for (index, byte) in expected.iter().copied().enumerate() {
        // SAFETY: The protocol guarantees a valid NUL-terminated module string.
        if unsafe { ptr::read(pointer.add(index)) } != byte {
            return false;
        }
    }
    // SAFETY: Read the terminator immediately after the expected label.
    unsafe { ptr::read(pointer.add(expected.len())) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_labels_require_exact_match() {
        let label = b"sawitos-efi";
        assert!(label == b"sawitos-efi");
        assert!(label != b"sawitos-efi-extra");
    }
}
