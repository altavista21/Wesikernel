//! Limine framebuffer and the initial SawitOS graphical desktop.
//!
//! The first desktop is deliberately small: a desktop surface, status bar,
//! taskbar, application tiles, and a text console rendered into the framebuffer.

use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

const FRAMEBUFFER_REQUEST_ID: [u64; 4] = [
    0xc7b1_dd30_df4c_8b88,
    0x0a82_e883_a194_f07b,
    0x9d58_27dc_d881_dd75,
    0xa314_8604_f6fa_b11b,
];
const RGB_MEMORY_MODEL: u8 = 1;
const MAX_FRAMEBUFFER_BYTES: u64 = 64 * 1024 * 1024;
const TOP_PANEL_HEIGHT: u64 = 30;
const TASKBAR_HEIGHT: u64 = 44;
const SAWITOS_WALLPAPER: &[u8] = include_bytes!("../assets/sawitos-wallpaper.bmp");
const MENU_OPEN: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static SETTINGS_SAVE_STATUS: AtomicU64 = AtomicU64::new(0);

#[repr(C)]
struct FramebufferRequest {
    id: [u64; 4],
    revision: u64,
    response: *mut FramebufferResponse,
}

#[repr(C)]
struct FramebufferResponse {
    revision: u64,
    framebuffer_count: u64,
    framebuffers: *mut *mut Framebuffer,
}

#[repr(C)]
struct Framebuffer {
    address: *mut u8,
    width: u64,
    height: u64,
    pitch: u64,
    bpp: u16,
    memory_model: u8,
    red_mask_size: u8,
    red_mask_shift: u8,
    green_mask_size: u8,
    green_mask_shift: u8,
    blue_mask_size: u8,
    blue_mask_shift: u8,
    unused: [u8; 7],
    edid_size: u64,
    edid: *mut u8,
    mode_count: u64,
    modes: *mut *mut core::ffi::c_void,
}

#[used]
#[unsafe(link_section = ".limine_requests")]
static mut FRAMEBUFFER_REQUEST: FramebufferRequest = FramebufferRequest {
    id: FRAMEBUFFER_REQUEST_ID,
    revision: 0,
    response: ptr::null_mut(),
};

static BASE: AtomicU64 = AtomicU64::new(0);
static WIDTH: AtomicU64 = AtomicU64::new(0);
static HEIGHT: AtomicU64 = AtomicU64::new(0);
static PITCH: AtomicU64 = AtomicU64::new(0);
static CURSOR_X: AtomicU64 = AtomicU64::new(16);
static CURSOR_Y: AtomicU64 = AtomicU64::new(52);
static ESCAPE_STATE: AtomicU64 = AtomicU64::new(0);
static WINDOW_X: AtomicU64 = AtomicU64::new(56);
static WINDOW_Y: AtomicU64 = AtomicU64::new(72);
static WINDOW_OPEN: AtomicU64 = AtomicU64::new(0);
static WINDOW_MINIMIZED: AtomicU64 = AtomicU64::new(0);
static WINDOW_DRAGGING: AtomicU64 = AtomicU64::new(0);
static DRAG_SLOT: AtomicU64 = AtomicU64::new(0);
static DRAG_OFFSET_X: AtomicU64 = AtomicU64::new(0);
static DRAG_OFFSET_Y: AtomicU64 = AtomicU64::new(0);
static ACTIVE_APP: AtomicU64 = AtomicU64::new(0);
static FILE_MANAGER_PATH: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];
static FILE_MANAGER_PATH_LEN: AtomicU64 = AtomicU64::new(0);
static FILE_MANAGER_PAGE_OFFSET: AtomicU64 = AtomicU64::new(0);
static FILE_MANAGER_SELECTED: [AtomicU8; 255] = [const { AtomicU8::new(0) }; 255];
static FILE_MANAGER_SELECTED_LEN: AtomicU64 = AtomicU64::new(0);
static FILE_MANAGER_DELETE_ARMED: AtomicU64 = AtomicU64::new(0);
static FILE_MANAGER_EDIT_MODE: AtomicU64 = AtomicU64::new(0);
static FILE_MANAGER_STATUS: AtomicU64 = AtomicU64::new(0);
static FILE_MANAGER_EDIT_LEN: AtomicU64 = AtomicU64::new(0);
static FILE_MANAGER_EDIT_BUFFER: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];
static PDF_PATH: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];
static PDF_PATH_LEN: AtomicU64 = AtomicU64::new(0);
static PDF_TEXT: [AtomicU8; 4096] = [const { AtomicU8::new(0) }; 4096];
static PDF_TEXT_LEN: AtomicU64 = AtomicU64::new(0);
static PDF_STATUS: AtomicU64 = AtomicU64::new(0);
static PDF_PAGE_COUNT: AtomicU64 = AtomicU64::new(0);
static PDF_FLATE_STREAMS: AtomicU64 = AtomicU64::new(0);
static PDF_SCROLL: AtomicU64 = AtomicU64::new(0);
static PDF_INPUT_FOCUSED: AtomicU64 = AtomicU64::new(0);
static PDF_FILE_LOCK: AtomicBool = AtomicBool::new(false);
struct PdfFileBuffer(UnsafeCell<[u8; 1_048_576]>);
unsafe impl Sync for PdfFileBuffer {}
static PDF_FILE_BUFFER: PdfFileBuffer = PdfFileBuffer(UnsafeCell::new([0; 1_048_576]));
static MEDIA_PATH: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];
static MEDIA_PATH_LEN: AtomicU64 = AtomicU64::new(0);
static MEDIA_STATUS: AtomicU64 = AtomicU64::new(0);
static MEDIA_INFO: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static MEDIA_INPUT_FOCUSED: AtomicU64 = AtomicU64::new(0);
static MEDIA_FILE_LOCK: AtomicBool = AtomicBool::new(false);
struct MediaFileBuffer(UnsafeCell<[u8; 1_048_576]>);
unsafe impl Sync for MediaFileBuffer {}
static MEDIA_FILE_BUFFER: MediaFileBuffer = MediaFileBuffer(UnsafeCell::new([0; 1_048_576]));
static INSTALL_SELECTED_DISK: AtomicU64 = AtomicU64::new(u64::MAX);
static INSTALL_CONFIRM: [AtomicU8; 32] = [const { AtomicU8::new(0) }; 32];
static INSTALL_CONFIRM_LEN: AtomicU64 = AtomicU64::new(0);
static INSTALL_INPUT_FOCUSED: AtomicU64 = AtomicU64::new(0);
static INSTALL_STATUS: AtomicU64 = AtomicU64::new(0);
static OFFICE_DOCUMENT: [AtomicU8; 4096] = [const { AtomicU8::new(0) }; 4096];
static OFFICE_DOCUMENT_LEN: AtomicU64 = AtomicU64::new(0);
static OFFICE_DOCUMENT_FOCUS: AtomicU64 = AtomicU64::new(0);
static OFFICE_STATUS: AtomicU64 = AtomicU64::new(0);
static OFFICE_SHEET: [[AtomicU8; 48]; 72] = [const { [const { AtomicU8::new(0) }; 48] }; 72];
static OFFICE_SHEET_ROW: AtomicU64 = AtomicU64::new(0);
static OFFICE_SHEET_COLUMN: AtomicU64 = AtomicU64::new(0);
static OFFICE_SHEET_CELL_LEN: AtomicU64 = AtomicU64::new(0);
static KIDANG_URL: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];
static KIDANG_URL_LEN: AtomicU64 = AtomicU64::new(0);
static KIDANG_PAGE: [AtomicU8; 4096] = [const { AtomicU8::new(0) }; 4096];
static KIDANG_PAGE_LEN: AtomicU64 = AtomicU64::new(0);
static KIDANG_INPUT: [AtomicU8; 240] = [const { AtomicU8::new(0) }; 240];
static KIDANG_INPUT_LEN: AtomicU64 = AtomicU64::new(0);
static KIDANG_INPUT_FOCUSED: AtomicU64 = AtomicU64::new(0);
static POINTER_X: AtomicU64 = AtomicU64::new(20);
static POINTER_Y: AtomicU64 = AtomicU64::new(80);
static POINTER_DRAWN: AtomicU64 = AtomicU64::new(0);
static LAST_BUTTONS: AtomicU64 = AtomicU64::new(0);
static MOUSE_PACKET: [core::sync::atomic::AtomicU8; 3] =
    [const { core::sync::atomic::AtomicU8::new(0) }; 3];
static MOUSE_PACKET_INDEX: AtomicU64 = AtomicU64::new(0);

/// Initializes the framebuffer and paints the SawitOS desktop.
pub fn initialize() -> bool {
    // SAFETY: Limine fills the response pointer before the kernel entry point.
    let response = unsafe { ptr::addr_of!(FRAMEBUFFER_REQUEST.response).read_volatile() };
    if response.is_null() {
        return false;
    }
    // SAFETY: The response is provided by the Limine framebuffer protocol.
    let count = unsafe { ptr::addr_of!((*response).framebuffer_count).read_volatile() };
    // SAFETY: The response is provided by the Limine framebuffer protocol.
    let list = unsafe { ptr::addr_of!((*response).framebuffers).read_volatile() };
    if count == 0 || count > 8 || list.is_null() {
        return false;
    }
    // SAFETY: Limine supplies an array containing framebuffer_count pointers.
    let framebuffer_ptr = unsafe { ptr::read_volatile(list) };
    if framebuffer_ptr.is_null() {
        return false;
    }
    // SAFETY: The framebuffer descriptor is owned by the bootloader response.
    let framebuffer = unsafe { &*framebuffer_ptr };
    if framebuffer.address.is_null()
        || framebuffer.width < 320
        || framebuffer.height < 240
        || framebuffer.width > 4096
        || framebuffer.height > 2160
        || framebuffer.bpp != 32
        || framebuffer.memory_model != RGB_MEMORY_MODEL
        || framebuffer.red_mask_size != 8
        || framebuffer.red_mask_shift != 16
        || framebuffer.green_mask_size != 8
        || framebuffer.green_mask_shift != 8
        || framebuffer.blue_mask_size != 8
        || framebuffer.blue_mask_shift != 0
    {
        return false;
    }
    let minimum_pitch = match framebuffer.width.checked_mul(4) {
        Some(value) => value,
        None => return false,
    };
    if framebuffer.pitch < minimum_pitch {
        return false;
    }
    let bytes = match framebuffer.pitch.checked_mul(framebuffer.height) {
        Some(value) if value <= MAX_FRAMEBUFFER_BYTES => value,
        _ => return false,
    };
    // Limine response pointers already include the HHDM offset.
    let virtual_address = framebuffer.address as u64;
    let hhdm_offset = match crate::hhdm::offset() {
        Some(value) if virtual_address >= value => value,
        _ => return false,
    };
    let physical_address = virtual_address - hhdm_offset;
    if crate::memory::validate_hhdm_range(physical_address, bytes).is_err() {
        return false;
    }
    BASE.store(virtual_address, Ordering::Release);
    WIDTH.store(framebuffer.width, Ordering::Release);
    HEIGHT.store(framebuffer.height, Ordering::Release);
    PITCH.store(framebuffer.pitch, Ordering::Release);
    draw_desktop();
    true
}

/// Mirrors console output into the graphical terminal after framebuffer setup.
pub fn write_str(message: &str) {
    if BASE.load(Ordering::Acquire) == 0 {
        return;
    }
    for byte in message.bytes() {
        if ESCAPE_STATE.load(Ordering::Relaxed) != 0 {
            let state = ESCAPE_STATE.load(Ordering::Relaxed);
            if state == 1 {
                ESCAPE_STATE.store(if byte == b'[' { 2 } else { 0 }, Ordering::Relaxed);
            } else if byte.is_ascii_alphabetic() {
                ESCAPE_STATE.store(0, Ordering::Relaxed);
                if byte == b'J' || byte == b'H' {
                    clear_terminal();
                }
            }
            continue;
        }
        match byte {
            0x1b => ESCAPE_STATE.store(1, Ordering::Relaxed),
            b'\r' => CURSOR_X.store(16, Ordering::Relaxed),
            b'\n' => next_line(),
            b'\t' => {
                for _ in 0..4 {
                    draw_character(b' ');
                }
            }
            8 | 127 => {
                let x = CURSOR_X.load(Ordering::Relaxed).saturating_sub(8);
                CURSOR_X.store(x.max(16), Ordering::Relaxed);
                fill_rect(x, CURSOR_Y.load(Ordering::Relaxed), 8, 9, 0x00f4f6f8);
            }
            0x20..=0x7e => draw_character(byte),
            _ => {}
        }
    }
}

fn wallpaper_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes([
        *bytes.get(offset)?,
        *bytes.get(offset + 1)?,
    ]))
}

fn wallpaper_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes([
        *bytes.get(offset)?,
        *bytes.get(offset + 1)?,
        *bytes.get(offset + 2)?,
        *bytes.get(offset + 3)?,
    ]))
}

fn draw_wallpaper(screen_width: u64, screen_height: u64) {
    let bytes = SAWITOS_WALLPAPER;
    if bytes.len() < 1078 || bytes.get(0..2) != Some(b"BM") {
        return;
    }
    let pixel_offset = match wallpaper_u32(bytes, 10) {
        Some(value) => value as usize,
        None => return,
    };
    let dib_size = match wallpaper_u32(bytes, 14) {
        Some(value) if value >= 40 => value as usize,
        _ => return,
    };
    let image_width = match wallpaper_u32(bytes, 18) {
        Some(value) if value > 0 => value as usize,
        _ => return,
    };
    let signed_height = match wallpaper_u32(bytes, 22) {
        Some(value) if value != 0 => value as i32,
        _ => return,
    };
    let image_height = signed_height.unsigned_abs() as usize;
    if wallpaper_u16(bytes, 26) != Some(1)
        || wallpaper_u16(bytes, 28) != Some(8)
        || wallpaper_u32(bytes, 30) != Some(0)
        || image_width > 2048
        || image_height > 2048
    {
        return;
    }
    let palette_start = 14 + dib_size;
    let palette_count = wallpaper_u32(bytes, 46).unwrap_or(0);
    let palette_count = if palette_count == 0 {
        256
    } else {
        palette_count as usize
    };
    if palette_count > 256 || palette_start.saturating_add(palette_count * 4) > pixel_offset {
        return;
    }
    let row_stride = match image_width.checked_add(3) {
        Some(value) => value & !3,
        None => return,
    };
    let image_bytes = match row_stride.checked_mul(image_height) {
        Some(value) => value,
        None => return,
    };
    if pixel_offset
        .checked_add(image_bytes)
        .is_none_or(|end| end > bytes.len())
    {
        return;
    }

    let top_down = signed_height < 0;
    for y in 0..screen_height {
        let source_y =
            (y as usize * image_height / screen_height.max(1) as usize).min(image_height - 1);
        let row = if top_down {
            source_y
        } else {
            image_height - 1 - source_y
        };
        let row_offset = pixel_offset + row * row_stride;
        for x in 0..screen_width {
            let source_x =
                (x as usize * image_width / screen_width.max(1) as usize).min(image_width - 1);
            let index = bytes[row_offset + source_x] as usize;
            if index >= palette_count {
                continue;
            }
            let color_offset = palette_start + index * 4;
            let blue = bytes[color_offset] as u32;
            let green = bytes[color_offset + 1] as u32;
            let red = bytes[color_offset + 2] as u32;
            pixel(x, y, (red << 16) | (green << 8) | blue);
        }
    }
}

fn draw_desktop() {
    let width = WIDTH.load(Ordering::Relaxed);
    let height = HEIGHT.load(Ordering::Relaxed);

    // Calm two-tone workspace with restrained highlights.
    let light = crate::settings::get().theme == crate::settings::Theme::Light;
    fill_rect(
        0,
        0,
        width,
        height,
        if light { 0x00c8d5d8 } else { 0x002d5360 },
    );
    fill_rect(
        0,
        TOP_PANEL_HEIGHT,
        width,
        height.saturating_sub(TOP_PANEL_HEIGHT + TASKBAR_HEIGHT),
        if light { 0x00e1e9e9 } else { 0x00365f6b },
    );
    draw_wallpaper(width, height);
    fill_rect(0, 0, width, TOP_PANEL_HEIGHT, 0x001b2b34);
    fill_rect(
        0,
        height.saturating_sub(TASKBAR_HEIGHT),
        width,
        TASKBAR_HEIGHT,
        0x001b2b34,
    );
    fill_rect(0, TOP_PANEL_HEIGHT, width, 1, 0x005b8790);
    fill_rect(
        0,
        height.saturating_sub(TASKBAR_HEIGHT + 1),
        width,
        1,
        0x005b8790,
    );

    // Top panel: system menu, workspace name, and a quiet status indicator.
    fill_rect(8, 5, 82, 20, 0x003b6572);
    draw_text(17, 12, "SAWITOS", 0x00ffffff);
    draw_text(112, 12, "DESKTOP", 0x00dce8e9);
    draw_text(width.saturating_sub(82), 12, "SISTEM", 0x00dce8e9);

    let colors = [
        0x003b82a0, 0x006a8f62, 0x008b735b, 0x006d7390, 0x007b8491, 0x005b8580, 0x006f8b45,
    ];
    let labels = [
        "TERMINAL",
        "SURAT",
        "NOTULEN",
        "DATA CSV",
        "BERKAS",
        "PENGATURAN",
        "KIDANG",
    ];
    for index in 0..7 {
        let (x, tile_y, tile_size) = tile_bounds(index as u64);
        let color = colors[index];
        // Soft tile shadow and simple document-style glyph.
        fill_rect(x + 2, tile_y + 3, tile_size, tile_size, 0x00213f49);
        fill_rect(x, tile_y, tile_size, tile_size, color);
        fill_rect(
            x + 9,
            tile_y + 8,
            tile_size - 18,
            tile_size - 16,
            0x00f4f6f8,
        );
        fill_rect(x + 15, tile_y + 17, tile_size - 30, 3, color);
        fill_rect(x + 15, tile_y + 25, tile_size - 34, 3, color);
        fill_rect(x + 15, tile_y + 33, tile_size - 32, 3, color);
        draw_text(
            x.saturating_sub(3),
            tile_y + tile_size + 8,
            labels[index],
            0x00ffffff,
        );
    }

    // Bottom panel: application menu and one task button per window slot.
    fill_rect(10, height.saturating_sub(36), 92, 27, 0x003b6572);
    draw_text(21, height.saturating_sub(27), "MENU", 0x00ffffff);
    draw_window_tasks(width, height);
    draw_text(
        width.saturating_sub(76),
        height.saturating_sub(27),
        "SIAP",
        0x00b9d7c5,
    );

    CURSOR_X.store(16, Ordering::Release);
    CURSOR_Y.store(52, Ordering::Release);
    draw_managed_windows();
    if MENU_OPEN.load(Ordering::Acquire) != 0 {
        draw_application_menu();
    }
    if POINTER_DRAWN.load(Ordering::Acquire) != 0 {
        toggle_pointer(
            POINTER_X.load(Ordering::Relaxed),
            POINTER_Y.load(Ordering::Relaxed),
        );
    }
}

fn set_file_manager_path(path: &[u8]) {
    if path.is_empty() || path.len() > 256 || path[0] != b'/' {
        return;
    }
    for (index, byte) in path.iter().copied().enumerate() {
        FILE_MANAGER_PATH[index].store(byte, Ordering::Relaxed);
    }
    FILE_MANAGER_PATH_LEN.store(path.len() as u64, Ordering::Release);
}

fn get_file_manager_path(output: &mut [u8; 256]) -> usize {
    let length = (FILE_MANAGER_PATH_LEN.load(Ordering::Acquire) as usize).min(output.len());
    for (index, byte) in output[..length].iter_mut().enumerate() {
        *byte = FILE_MANAGER_PATH[index].load(Ordering::Relaxed);
    }
    length
}

fn draw_file_manager(x: u64, y: u64, window_width: u64, window_height: u64) {
    let mut path = [0_u8; 256];
    let path_length = get_file_manager_path(&mut path);
    let path_text = core::str::from_utf8(&path[..path_length]).unwrap_or("/fat32");
    draw_text(x + 12, y + 42, "LOKASI:", 0x001a303d);
    draw_text(x + 64, y + 42, path_text, 0x001a303d);
    fill_rect(x + 8, y + 54, window_width - 16, 1, 0x00c8d2d5);
    fill_rect(x + 8, y + 58, window_width - 16, 14, 0x00e2e9eb);
    draw_text(
        x + 14,
        y + 62,
        "UP PREV NEXT +DIR +FILE DEL RENAME MOVE",
        0x00223640,
    );
    let edit_mode = FILE_MANAGER_EDIT_MODE.load(Ordering::Acquire);
    if edit_mode != 0 {
        let edit_len = (FILE_MANAGER_EDIT_LEN.load(Ordering::Acquire) as usize).min(256);
        let mut edit = [0_u8; 256];
        for (index, byte) in edit[..edit_len].iter_mut().enumerate() {
            *byte = FILE_MANAGER_EDIT_BUFFER[index].load(Ordering::Relaxed);
        }
        fill_rect(
            x + 12,
            y + window_height - 42,
            window_width - 24,
            24,
            0x00dce5e8,
        );
        draw_text(
            x + 18,
            y + window_height - 33,
            match edit_mode {
                1 => "NAMA BARU:",
                2 => "TUJUAN PINDAH:",
                3 => "NAMA FOLDER:",
                4 => "NAMA FILE:",
                _ => "INPUT:",
            },
            0x001a303d,
        );
        if let Ok(value) = core::str::from_utf8(&edit[..edit_len]) {
            draw_text(x + 100, y + window_height - 33, value, 0x001a303d);
        }
    }

    let mut index = FILE_MANAGER_PAGE_OFFSET.load(Ordering::Acquire) as usize;
    let mut row = 0_usize;
    let mut name = [0_u8; 255];
    let max_rows = ((window_height.saturating_sub(88)) / 14).min(8) as usize;
    while row < max_rows {
        let count = match crate::vfs::read_dir(path_text.as_bytes(), index, &mut name) {
            Ok(value) => value,
            Err(_) => {
                draw_text(x + 14, y + 82, "GAGAL MEMBACA FOLDER", 0x00a33b35);
                return;
            }
        };
        if count == 0 {
            break;
        }
        index += 1;
        let entry_name = match core::str::from_utf8(&name[..count]) {
            Ok(value) => value,
            Err(_) => continue,
        };
        let mut child = [0_u8; 256];
        let separator = if path_text.ends_with('/') { 0 } else { 1 };
        let child_length = path_length + separator + count;
        if child_length > child.len() {
            continue;
        }
        child[..path_length].copy_from_slice(&path[..path_length]);
        let mut cursor = path_length;
        if separator != 0 {
            child[cursor] = b'/';
            cursor += 1;
        }
        child[cursor..cursor + count].copy_from_slice(&name[..count]);
        let metadata = crate::vfs::stat(&child[..child_length]);
        let (kind, color) = match metadata {
            Ok(value) if value.node_type == crate::vfs::NodeType::Directory => ("DIR ", 0x003b6572),
            Ok(_) => ("FILE", 0x00223640),
            Err(_) => ("----", 0x00805050),
        };
        let row_y = y + 78 + row as u64 * 14;
        if file_manager_selection_matches(&name[..count]) {
            fill_rect(x + 8, row_y - 2, window_width - 16, 13, 0x00c8dce2);
        } else if row % 2 == 0 {
            fill_rect(x + 8, row_y - 2, window_width - 16, 13, 0x00edf1f2);
        }
        draw_text(x + 14, row_y, kind, color);
        draw_text(x + 58, row_y, entry_name, 0x001a303d);
        row += 1;
    }
    if row == 0 {
        draw_text(x + 14, y + 82, "FOLDER KOSONG", 0x00556870);
    }
    let status = match FILE_MANAGER_STATUS.load(Ordering::Acquire) {
        1 => ("OPERASI BERHASIL", 0x003b6572),
        2 => ("NAMA ATAU LOKASI TIDAK VALID", 0x00a33b35),
        3 => ("BERKAS TIDAK DITEMUKAN", 0x00a33b35),
        4 => ("AKSES DITOLAK", 0x00a33b35),
        5 => ("MEDIA PENYIMPANAN BERMASALAH", 0x00a33b35),
        6 => ("LOKASI BELUM TERPASANG", 0x00a33b35),
        7 => ("KLIK DEL SEKALI LAGI UNTUK KONFIRMASI", 0x00805a20),
        _ => ("PILIH ITEM; KLIK LAGI UNTUK BUKA", 0x00556870),
    };
    draw_text(x + 12, y + window_height - 18, status.0, status.1);
}

fn file_manager_status_code(result: Result<(), crate::vfs::VfsError>) -> u64 {
    match result {
        Ok(()) => 1,
        Err(crate::vfs::VfsError::InvalidPath | crate::vfs::VfsError::PathTooLong) => 2,
        Err(crate::vfs::VfsError::NotFound) => 3,
        Err(crate::vfs::VfsError::PermissionDenied | crate::vfs::VfsError::InvalidFlags) => 4,
        Err(crate::vfs::VfsError::NotMounted) => 6,
        Err(_) => 5,
    }
}

fn set_file_manager_selection(name: &[u8]) {
    if name.is_empty() || name.len() > 255 {
        return;
    }
    for (index, byte) in name.iter().copied().enumerate() {
        FILE_MANAGER_SELECTED[index].store(byte, Ordering::Relaxed);
    }
    FILE_MANAGER_SELECTED_LEN.store(name.len() as u64, Ordering::Release);
    FILE_MANAGER_DELETE_ARMED.store(0, Ordering::Release);
}

fn file_manager_selection_matches(name: &[u8]) -> bool {
    let length = FILE_MANAGER_SELECTED_LEN.load(Ordering::Acquire) as usize;
    if length != name.len() || length == 0 {
        return false;
    }
    name.iter()
        .enumerate()
        .all(|(index, byte)| FILE_MANAGER_SELECTED[index].load(Ordering::Relaxed) == *byte)
}

fn file_manager_selected_path(output: &mut [u8; 256]) -> Option<usize> {
    let mut parent = [0_u8; 256];
    let parent_len = get_file_manager_path(&mut parent);
    let name_len = FILE_MANAGER_SELECTED_LEN.load(Ordering::Acquire) as usize;
    if parent_len == 0 || name_len == 0 || name_len > 255 {
        return None;
    }
    let separator = usize::from(parent[parent_len - 1] != b'/');
    let length = parent_len + separator + name_len;
    if length > output.len() {
        return None;
    }
    output[..parent_len].copy_from_slice(&parent[..parent_len]);
    let mut cursor = parent_len;
    if separator != 0 {
        output[cursor] = b'/';
        cursor += 1;
    }
    for index in 0..name_len {
        output[cursor + index] = FILE_MANAGER_SELECTED[index].load(Ordering::Relaxed);
    }
    Some(length)
}

fn file_manager_click(
    pointer_x: u64,
    pointer_y: u64,
    window_x: u64,
    window_y: u64,
    window_width: u64,
    window_height: u64,
) -> bool {
    if pointer_x < window_x + 8
        || pointer_x >= window_x + window_width - 8
        || pointer_y < window_y + 58
        || pointer_y >= window_y + window_height - 22
    {
        return false;
    }
    let mut path = [0_u8; 256];
    let path_length = get_file_manager_path(&mut path);
    let path_text = match core::str::from_utf8(&path[..path_length]) {
        Ok(value) => value,
        Err(_) => return true,
    };

    if pointer_y < window_y + 76 {
        if pointer_x < window_x + 34 {
            if path_text.len() > 6 {
                let mut parent_length = path_text.len();
                while parent_length > 6 && path_text.as_bytes()[parent_length - 1] != b'/' {
                    parent_length -= 1;
                }
                if parent_length > 6 {
                    parent_length -= 1;
                }
                set_file_manager_path(&path[..parent_length]);
                FILE_MANAGER_PAGE_OFFSET.store(0, Ordering::Release);
                FILE_MANAGER_SELECTED_LEN.store(0, Ordering::Release);
                FILE_MANAGER_DELETE_ARMED.store(0, Ordering::Release);
                draw_desktop();
            }
        } else if pointer_x < window_x + 69 {
            let page_size = ((window_height.saturating_sub(88)) / 14).min(8).max(1);
            let current = FILE_MANAGER_PAGE_OFFSET.load(Ordering::Acquire);
            FILE_MANAGER_PAGE_OFFSET.store(current.saturating_sub(page_size), Ordering::Release);
            FILE_MANAGER_SELECTED_LEN.store(0, Ordering::Release);
            FILE_MANAGER_DELETE_ARMED.store(0, Ordering::Release);
            draw_desktop();
        } else if pointer_x < window_x + 110 {
            let page_size = ((window_height.saturating_sub(88)) / 14).min(8).max(1);
            let current = FILE_MANAGER_PAGE_OFFSET.load(Ordering::Acquire);
            let next = current.saturating_add(page_size);
            let mut probe = [0_u8; 255];
            match crate::vfs::read_dir(path_text.as_bytes(), next as usize, &mut probe) {
                Ok(count) if count != 0 => {
                    FILE_MANAGER_PAGE_OFFSET.store(next, Ordering::Release);
                    FILE_MANAGER_SELECTED_LEN.store(0, Ordering::Release);
                    FILE_MANAGER_DELETE_ARMED.store(0, Ordering::Release);
                    FILE_MANAGER_STATUS.store(0, Ordering::Release);
                }
                Ok(_) => FILE_MANAGER_STATUS.store(3, Ordering::Release),
                Err(error) => FILE_MANAGER_STATUS
                    .store(file_manager_status_code(Err(error)), Ordering::Release),
            }
            draw_desktop();
        } else if pointer_x < window_x + 140 {
            FILE_MANAGER_EDIT_BUFFER
                .iter()
                .for_each(|byte| byte.store(0, Ordering::Relaxed));
            FILE_MANAGER_EDIT_LEN.store(0, Ordering::Release);
            FILE_MANAGER_EDIT_MODE.store(3, Ordering::Release);
            draw_desktop();
        } else if pointer_x < window_x + 180 {
            FILE_MANAGER_EDIT_BUFFER
                .iter()
                .for_each(|byte| byte.store(0, Ordering::Relaxed));
            FILE_MANAGER_EDIT_LEN.store(0, Ordering::Release);
            FILE_MANAGER_EDIT_MODE.store(4, Ordering::Release);
            draw_desktop();
        } else if pointer_x < window_x + 250 {
            if FILE_MANAGER_SELECTED_LEN.load(Ordering::Acquire) == 0 {
                FILE_MANAGER_STATUS.store(3, Ordering::Release);
            } else if crate::settings::get().confirm_delete
                && FILE_MANAGER_DELETE_ARMED.swap(1, Ordering::AcqRel) == 0
            {
                FILE_MANAGER_STATUS.store(7, Ordering::Release);
            } else {
                let mut selected = [0_u8; 256];
                if let Some(length) = file_manager_selected_path(&mut selected) {
                    let result = crate::vfs::remove(&selected[..length]);
                    FILE_MANAGER_STATUS.store(file_manager_status_code(result), Ordering::Release);
                } else {
                    FILE_MANAGER_STATUS.store(3, Ordering::Release);
                }
                FILE_MANAGER_SELECTED_LEN.store(0, Ordering::Release);
                FILE_MANAGER_DELETE_ARMED.store(0, Ordering::Release);
            }
            draw_desktop();
        } else if pointer_x < window_x + 310 {
            if FILE_MANAGER_SELECTED_LEN.load(Ordering::Acquire) != 0 {
                FILE_MANAGER_EDIT_BUFFER
                    .iter()
                    .for_each(|byte| byte.store(0, Ordering::Relaxed));
                FILE_MANAGER_EDIT_LEN.store(0, Ordering::Release);
                FILE_MANAGER_EDIT_MODE.store(1, Ordering::Release);
                draw_desktop();
            }
        } else if pointer_x < window_x + 370 {
            if FILE_MANAGER_SELECTED_LEN.load(Ordering::Acquire) != 0 {
                FILE_MANAGER_EDIT_BUFFER
                    .iter()
                    .for_each(|byte| byte.store(0, Ordering::Relaxed));
                FILE_MANAGER_EDIT_LEN.store(0, Ordering::Release);
                FILE_MANAGER_EDIT_MODE.store(2, Ordering::Release);
                draw_desktop();
            }
        }
        return true;
    }

    let page_size = ((window_height.saturating_sub(88)) / 14).min(8).max(1);
    let row = pointer_y.saturating_sub(window_y + 78) / 14;
    if row >= page_size {
        return true;
    }
    let index = FILE_MANAGER_PAGE_OFFSET.load(Ordering::Acquire) as usize + row as usize;
    let mut name = [0_u8; 255];
    let count = match crate::vfs::read_dir(path_text.as_bytes(), index, &mut name) {
        Ok(value) if value != 0 => value,
        Ok(_) => {
            FILE_MANAGER_STATUS.store(3, Ordering::Release);
            draw_desktop();
            return true;
        }
        Err(error) => {
            FILE_MANAGER_STATUS.store(file_manager_status_code(Err(error)), Ordering::Release);
            draw_desktop();
            return true;
        }
    };
    let mut child = [0_u8; 256];
    let separator = if path_text.ends_with('/') { 0 } else { 1 };
    let child_length = path_length + separator + count;
    if child_length > child.len() {
        return true;
    }
    child[..path_length].copy_from_slice(&path[..path_length]);
    let mut cursor = path_length;
    if separator != 0 {
        child[cursor] = b'/';
        cursor += 1;
    }
    child[cursor..cursor + count].copy_from_slice(&name[..count]);
    if !file_manager_selection_matches(&name[..count]) {
        set_file_manager_selection(&name[..count]);
        FILE_MANAGER_STATUS.store(0, Ordering::Release);
        draw_desktop();
        return true;
    }
    match crate::vfs::stat(&child[..child_length]) {
        Ok(metadata) if metadata.node_type == crate::vfs::NodeType::Directory => {
            set_file_manager_path(&child[..child_length]);
            FILE_MANAGER_PAGE_OFFSET.store(0, Ordering::Release);
            FILE_MANAGER_SELECTED_LEN.store(0, Ordering::Release);
            FILE_MANAGER_DELETE_ARMED.store(0, Ordering::Release);
            draw_desktop();
        }
        Ok(_) => {
            let mut command = [0_u8; 270];
            let prefix = b"edit \"";
            let mut length = prefix.len();
            command[..length].copy_from_slice(prefix);
            command[length..length + child_length].copy_from_slice(&child[..child_length]);
            length += child_length;
            command[length] = b'"';
            command[length + 1] = b'\n';
            length += 2;
            let _ = crate::keyboard::queue_text(&command[..length]);
        }
        Err(error) => {
            FILE_MANAGER_STATUS.store(file_manager_status_code(Err(error)), Ordering::Release);
            draw_desktop();
        }
    }
    true
}

fn draw_application_menu() {
    let width = WIDTH.load(Ordering::Acquire);
    let height = HEIGHT.load(Ordering::Acquire);
    let row_height = if height < 320 {
        20
    } else if height < 420 {
        24
    } else {
        36
    };
    let menu_width = width.min(224);
    let menu_height = row_height * 12 + 42;
    let x = 8;
    let y = height.saturating_sub(TASKBAR_HEIGHT + menu_height + 5);
    fill_rect(x + 3, y + 3, menu_width, menu_height, 0x0015232b);
    fill_rect(x, y, menu_width, menu_height, 0x00e9eff0);
    fill_rect(x, y, menu_width, 30, 0x002b4651);
    draw_text(x + 12, y + 11, "APLIKASI", 0x00ffffff);
    let labels = [
        "TERMINAL",
        "SURAT RESMI",
        "NOTULEN RAPAT",
        "DATA CSV",
        "PENGELOLA BERKAS",
        "PENGATURAN TAMPILAN",
        "KIDANG BROWSER",
        "EDITOR DOKUMEN",
        "SPREADSHEET",
        "PDF READER",
        "MULTIMEDIA",
        "INSTALLER SISTEM",
    ];
    for (index, label) in labels.iter().enumerate() {
        let row_y = y + 34 + index as u64 * row_height;
        if index % 2 == 0 {
            fill_rect(x + 4, row_y - 4, menu_width - 8, row_height, 0x00f5f7f7);
        }
        draw_text(x + 14, row_y + 4, label, 0x00223640);
    }
}

fn menu_bounds() -> (u64, u64, u64, u64, u64) {
    let height = HEIGHT.load(Ordering::Acquire);
    let row_height = if height < 320 {
        20
    } else if height < 420 {
        24
    } else {
        36
    };
    let menu_height = row_height * 12 + 42;
    let y = height.saturating_sub(TASKBAR_HEIGHT + menu_height + 5);
    (
        8,
        y,
        WIDTH.load(Ordering::Acquire).min(224),
        menu_height,
        row_height,
    )
}

fn tile_bounds(index: u64) -> (u64, u64, u64) {
    let compact = WIDTH.load(Ordering::Acquire) < 480;
    let tiny = HEIGHT.load(Ordering::Acquire) < 280;
    let size = if tiny {
        40
    } else if compact {
        48
    } else {
        60
    };
    let column_gap = if compact { 78 } else { 112 };
    let row_gap = if tiny {
        72
    } else if compact {
        92
    } else {
        108
    };
    let start_x = if compact { 18 } else { 32 };
    let start_y = if tiny {
        38
    } else if HEIGHT.load(Ordering::Acquire) < 360 {
        54
    } else {
        68
    };
    let column = index % 2;
    let row = index / 2;
    (start_x + column * column_gap, start_y + row * row_gap, size)
}

fn draw_number(x: u64, y: u64, value: u64) {
    let mut digits = [0u8; 20];
    let mut number = value;
    let mut length = 0usize;
    if number == 0 {
        digits[0] = b'0';
        length = 1;
    } else {
        while number != 0 && length < digits.len() {
            digits[length] = b'0' + (number % 10) as u8;
            number /= 10;
            length += 1;
        }
    }
    let mut text = [0u8; 20];
    for index in 0..length {
        text[index] = digits[length - index - 1];
    }
    if let Ok(value) = core::str::from_utf8(&text[..length]) {
        draw_text(x, y, value, 0x001a303d);
    }
}

fn draw_text(x: u64, y: u64, text: &str, color: u32) {
    let scale = if crate::settings::get().display_scale == crate::settings::DisplayScale::Large {
        2
    } else {
        1
    };
    let mut cursor = x;
    for byte in text.bytes() {
        if byte.is_ascii() {
            let rows = glyph(byte.to_ascii_uppercase());
            for (row, bits) in rows.iter().copied().enumerate() {
                for column in 0..5 {
                    if bits & (1 << (4 - column)) != 0 {
                        fill_rect(
                            cursor + column * scale,
                            y + row as u64 * scale,
                            scale,
                            scale,
                            color,
                        );
                    }
                }
            }
        }
        cursor = cursor.saturating_add(7 * scale);
    }
}

/// Publishes a fetched Kidang page into its desktop window.
pub fn show_browser_page(url: &[u8], page: &[u8]) {
    let url_len = url.len().min(256);
    let page_len = page.len().min(4096);
    for (index, byte) in url[..url_len].iter().copied().enumerate() {
        KIDANG_URL[index].store(byte, Ordering::Relaxed);
    }
    for (index, byte) in page[..page_len].iter().copied().enumerate() {
        KIDANG_PAGE[index].store(byte, Ordering::Relaxed);
    }
    for (index, byte) in url[..url_len.min(240)].iter().copied().enumerate() {
        KIDANG_INPUT[index].store(byte, Ordering::Relaxed);
    }
    KIDANG_INPUT_LEN.store(url_len.min(240) as u64, Ordering::Release);
    KIDANG_INPUT_FOCUSED.store(0, Ordering::Release);
    KIDANG_URL_LEN.store(url_len as u64, Ordering::Release);
    KIDANG_PAGE_LEN.store(page_len as u64, Ordering::Release);
    let (window_width, window_height) = window_dimensions();
    let _ = crate::window_manager::open(
        6,
        56.min(
            WIDTH
                .load(Ordering::Acquire)
                .saturating_sub(window_width + 8),
        ),
        72.min(
            HEIGHT
                .load(Ordering::Acquire)
                .saturating_sub(window_height + TASKBAR_HEIGHT + 8),
        ),
    );
    sync_active_window();
    draw_desktop();
}

fn submit_kidang_address() -> bool {
    let length = (KIDANG_INPUT_LEN.load(Ordering::Acquire) as usize).min(240);
    if length == 0 {
        return false;
    }
    let mut command = [0_u8; 249];
    command[..8].copy_from_slice(b"browser ");
    for (index, byte) in command[8..8 + length].iter_mut().enumerate() {
        *byte = KIDANG_INPUT[index].load(Ordering::Relaxed);
    }
    command[8 + length] = b'\n';
    if !crate::keyboard::queue_text(&command[..9 + length]) {
        return false;
    }
    KIDANG_INPUT_FOCUSED.store(0, Ordering::Release);
    draw_desktop();
    true
}

fn load_office_file(path: &[u8], output: &mut [u8]) -> Result<usize, crate::vfs::VfsError> {
    let mut file = crate::vfs::open(path, crate::vfs::OpenFlags::READ_ONLY)?;
    let mut used = 0usize;
    loop {
        if used == output.len() {
            let mut probe = [0u8; 1];
            let count = file.read(used as u64, &mut probe)?;
            if count != 0 {
                let _ = file.close();
                return Err(crate::vfs::VfsError::Io);
            }
            break;
        }
        let count = file.read(used as u64, &mut output[used..])?;
        if count == 0 {
            break;
        }
        used += count;
    }
    file.close()?;
    Ok(used)
}

fn load_document() {
    let mut bytes = [0u8; 4096];
    let result = load_office_file(b"/fat32/DOKUMEN.TXT", &mut bytes);
    match result {
        Ok(length) => {
            for index in 0..4096 {
                OFFICE_DOCUMENT[index].store(
                    if index < length { bytes[index] } else { 0 },
                    Ordering::Relaxed,
                );
            }
            OFFICE_DOCUMENT_LEN.store(length as u64, Ordering::Release);
            OFFICE_STATUS.store(1, Ordering::Release);
        }
        Err(crate::vfs::VfsError::NotFound) => {
            OFFICE_DOCUMENT_LEN.store(0, Ordering::Release);
            OFFICE_STATUS.store(0, Ordering::Release);
        }
        Err(_) => OFFICE_STATUS.store(2, Ordering::Release),
    }
}

fn load_spreadsheet() {
    for cell in &OFFICE_SHEET {
        for byte in cell {
            byte.store(0, Ordering::Relaxed);
        }
    }
    let mut input = [0u8; 4096];
    let result = load_office_file(b"/fat32/DATA.CSV", &mut input);
    let length = match result {
        Ok(length) => length,
        Err(crate::vfs::VfsError::NotFound) => {
            OFFICE_STATUS.store(0, Ordering::Release);
            return;
        }
        Err(_) => {
            OFFICE_STATUS.store(2, Ordering::Release);
            return;
        }
    };
    let mut row = 0usize;
    let mut column = 0usize;
    let mut cell_len = 0usize;
    let mut quoted = false;
    let mut index = 0usize;
    while index < length && row < 6 {
        let byte = input[index];
        if byte == b'"' {
            if quoted && input.get(index + 1) == Some(&b'"') {
                if cell_len < 48 {
                    OFFICE_SHEET[row * 6 + column][cell_len].store(b'"', Ordering::Relaxed);
                    cell_len += 1;
                }
                index += 1;
            } else {
                quoted = !quoted;
            }
        } else if !quoted && (byte == b',' || byte == b'\n' || byte == b'\r') {
            cell_len = 0;
            if byte == b',' {
                column = (column + 1).min(5);
            } else if byte == b'\n' || input.get(index + 1) != Some(&b'\n') {
                row += 1;
                column = 0;
            }
        } else if cell_len < 48 {
            OFFICE_SHEET[row * 6 + column][cell_len].store(byte, Ordering::Relaxed);
            cell_len += 1;
        }
        index += 1;
    }
    OFFICE_STATUS.store(1, Ordering::Release);
}

fn save_office_file(path: &[u8], bytes: &[u8]) -> Result<(), crate::vfs::VfsError> {
    let flags = crate::vfs::OpenFlags {
        read: false,
        write: true,
        create: true,
        truncate: true,
        append: false,
    };
    let mut file = crate::vfs::open(path, flags)?;
    let result = file.write(0, bytes);
    let close_result = file.close();
    match (result, close_result) {
        (Ok(count), Ok(())) if count == bytes.len() => Ok(()),
        (Ok(_), Ok(())) => Err(crate::vfs::VfsError::Io),
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
    }
}

fn draw_document_editor(x: u64, y: u64, width: u64, height: u64) {
    draw_text(
        x + 14,
        y + 42,
        "DOKUMEN TEKS | KETIK UNTUK MENULIS",
        0x001a303d,
    );
    fill_rect(x + 12, y + 56, width - 24, 1, 0x00c8d2d5);
    fill_rect(x + 12, y + 62, 54, 22, 0x003b6572);
    draw_text(x + 23, y + 70, "SIMPAN", 0x00ffffff);
    let length = (OFFICE_DOCUMENT_LEN.load(Ordering::Acquire) as usize).min(4096);
    let mut line_start = 0usize;
    let mut row = 0u64;
    let max_rows = height.saturating_sub(112) / 12;
    for index in 0..=length {
        if index == length || OFFICE_DOCUMENT[index].load(Ordering::Relaxed) == b'\n' {
            let mut line = [0u8; 96];
            let count = (index - line_start).min(line.len());
            for (slot, byte) in line[..count].iter_mut().enumerate() {
                *byte = OFFICE_DOCUMENT[line_start + slot].load(Ordering::Relaxed);
            }
            if row < max_rows {
                if let Ok(text) = core::str::from_utf8(&line[..count]) {
                    draw_text(x + 14, y + 98 + row * 12, text, 0x001a303d);
                }
            }
            line_start = index + 1;
            row += 1;
        }
    }
    let status = if OFFICE_STATUS.load(Ordering::Acquire) == 1 {
        "TERSIMPAN"
    } else if OFFICE_STATUS.load(Ordering::Acquire) == 2 {
        "GAGAL SIMPAN"
    } else {
        "BELUM DISIMPAN"
    };
    draw_text(x + 78, y + 70, status, 0x00556870);
}

fn draw_spreadsheet(x: u64, y: u64, width: u64, height: u64) {
    draw_text(
        x + 14,
        y + 42,
        "SPREADSHEET CSV | KLIK SEL, KETIK, TAB PINDAH",
        0x001a303d,
    );
    fill_rect(x + 12, y + 56, 54, 22, 0x003b6572);
    draw_text(x + 23, y + 64, "SIMPAN", 0x00ffffff);
    let cell_width = ((width - 28) / 6).max(1);
    let cell_height = 17;
    for row in 0..6usize {
        for column in 0..6usize {
            let cx = x + 14 + column as u64 * cell_width;
            let cy = y + 88 + row as u64 * cell_height;
            let selected = OFFICE_SHEET_ROW.load(Ordering::Acquire) as usize == row
                && OFFICE_SHEET_COLUMN.load(Ordering::Acquire) as usize == column;
            fill_rect(
                cx,
                cy,
                cell_width.saturating_sub(2),
                cell_height.saturating_sub(2),
                if selected { 0x00dce9e9 } else { 0x00edf1f2 },
            );
            let mut value = [0u8; 48];
            let mut length = 0usize;
            while length < value.len() {
                let byte = OFFICE_SHEET[row * 6 + column][length].load(Ordering::Relaxed);
                if byte == 0 {
                    break;
                }
                value[length] = byte;
                length += 1;
            }
            if let Ok(text) = core::str::from_utf8(&value[..length]) {
                draw_text(cx + 3, cy + 6, text, 0x001a303d);
            }
        }
    }
    let status = if OFFICE_STATUS.load(Ordering::Acquire) == 1 {
        "TERSIMPAN"
    } else if OFFICE_STATUS.load(Ordering::Acquire) == 2 {
        "GAGAL SIMPAN"
    } else {
        "TAB PINDAH SEL | ENTER SIMPAN"
    };
    draw_text(x + 14, y + height - 16, status, 0x00556870);
}

fn save_document() {
    let length = (OFFICE_DOCUMENT_LEN.load(Ordering::Acquire) as usize).min(4096);
    let mut bytes = [0u8; 4096];
    for (index, byte) in bytes[..length].iter_mut().enumerate() {
        *byte = OFFICE_DOCUMENT[index].load(Ordering::Relaxed);
    }
    OFFICE_STATUS.store(
        if save_office_file(b"/fat32/DOKUMEN.TXT", &bytes[..length]).is_ok() {
            1
        } else {
            2
        },
        Ordering::Release,
    );
}

fn save_spreadsheet() {
    let mut output = [0u8; 4096];
    let mut used = 0usize;
    for row in 0..6usize {
        let mut last = 6usize;
        while last > 0 && OFFICE_SHEET[row * 6 + last - 1][0].load(Ordering::Relaxed) == 0 {
            last -= 1;
        }
        if last == 0 {
            if row == 0 {
                continue;
            }
            break;
        }
        for column in 0..last {
            if column != 0 {
                output[used] = b',';
                used += 1;
            }
            let cell = &OFFICE_SHEET[row * 6 + column];
            let mut length = 0usize;
            while length < 48 && cell[length].load(Ordering::Relaxed) != 0 {
                length += 1;
            }
            let quoted = (0..length).any(|index| {
                matches!(
                    cell[index].load(Ordering::Relaxed),
                    b',' | b'"' | b'\n' | b'\r'
                )
            });
            if quoted {
                output[used] = b'"';
                used += 1;
            }
            for index in 0..length {
                let byte = cell[index].load(Ordering::Relaxed);
                if quoted && byte == b'"' {
                    output[used] = b'"';
                    used += 1;
                }
                output[used] = byte;
                used += 1;
            }
            if quoted {
                output[used] = b'"';
                used += 1;
            }
        }
        output[used] = b'\n';
        used += 1;
    }
    OFFICE_STATUS.store(
        if save_office_file(b"/fat32/DATA.CSV", &output[..used]).is_ok() {
            1
        } else {
            2
        },
        Ordering::Release,
    );
}

pub fn office_key(byte: u8) -> bool {
    match OFFICE_DOCUMENT_FOCUS.load(Ordering::Acquire) {
        1 => {
            let length = (OFFICE_DOCUMENT_LEN.load(Ordering::Acquire) as usize).min(4096);
            if byte == 8 || byte == 127 {
                if length != 0 {
                    OFFICE_DOCUMENT[length - 1].store(0, Ordering::Relaxed);
                    OFFICE_DOCUMENT_LEN.store((length - 1) as u64, Ordering::Release);
                }
            } else if (0x20..=0x7e).contains(&byte) || byte == b'\n' {
                if length < 4096 {
                    OFFICE_DOCUMENT[length].store(byte, Ordering::Relaxed);
                    OFFICE_DOCUMENT_LEN.store((length + 1) as u64, Ordering::Release);
                }
            }
            OFFICE_STATUS.store(0, Ordering::Release);
            draw_desktop();
            true
        }
        2 => {
            let row = (OFFICE_SHEET_ROW.load(Ordering::Acquire) as usize).min(5);
            let column = (OFFICE_SHEET_COLUMN.load(Ordering::Acquire) as usize).min(5);
            let cell = &OFFICE_SHEET[row * 6 + column];
            let mut length = (OFFICE_SHEET_CELL_LEN.load(Ordering::Acquire) as usize).min(48);
            if byte == b'\t' {
                OFFICE_SHEET_COLUMN.store(((column + 1) % 6) as u64, Ordering::Release);
                OFFICE_SHEET_CELL_LEN.store(0, Ordering::Release);
            } else if byte == b'\n' {
                save_spreadsheet();
            } else if byte == 8 || byte == 127 {
                if length != 0 {
                    length -= 1;
                    cell[length].store(0, Ordering::Relaxed);
                    OFFICE_SHEET_CELL_LEN.store(length as u64, Ordering::Release);
                }
            } else if (0x20..=0x7e).contains(&byte) && length < 48 {
                cell[length].store(byte, Ordering::Relaxed);
                OFFICE_SHEET_CELL_LEN.store((length + 1) as u64, Ordering::Release);
            }
            OFFICE_STATUS.store(0, Ordering::Release);
            draw_desktop();
            true
        }
        _ => false,
    }
}

fn office_click(app: u8, x: u64, y: u64, wx: u64, wy: u64, ww: u64) -> bool {
    if app == 7 && y >= wy + 60 && y < wy + 88 && x >= wx + 10 && x < wx + 72 {
        save_document();
        OFFICE_DOCUMENT_FOCUS.store(1, Ordering::Release);
        draw_desktop();
        return true;
    }
    if app == 8 {
        if y >= wy + 56 && y < wy + 82 && x >= wx + 10 && x < wx + 72 {
            save_spreadsheet();
            OFFICE_DOCUMENT_FOCUS.store(2, Ordering::Release);
            draw_desktop();
            return true;
        }
        if y >= wy + 88 && y < wy + 190 && x >= wx + 14 && x < wx + ww - 10 {
            let cell_width = ((ww - 28) / 6).max(1);
            let column = ((x - wx - 14) / cell_width).min(5);
            let row = ((y - wy - 88) / 17).min(5);
            OFFICE_SHEET_ROW.store(row, Ordering::Release);
            OFFICE_SHEET_COLUMN.store(column, Ordering::Release);
            let cell = &OFFICE_SHEET[row as usize * 6 + column as usize];
            let mut length = 0usize;
            while length < 48 && cell[length].load(Ordering::Relaxed) != 0 {
                length += 1;
            }
            OFFICE_SHEET_CELL_LEN.store(length as u64, Ordering::Release);
            OFFICE_STATUS.store(0, Ordering::Release);
            OFFICE_DOCUMENT_FOCUS.store(2, Ordering::Release);
            draw_desktop();
            return true;
        }
    }
    if app == 7 {
        OFFICE_DOCUMENT_FOCUS.store(1, Ordering::Release);
        return false;
    }
    false
}

/// Routes printable keys to the Kidang address bar while it has focus.
/// Routes keyboard input to the file manager rename and move prompt.
pub fn file_manager_key(byte: u8) -> bool {
    let mode = FILE_MANAGER_EDIT_MODE.load(Ordering::Acquire);
    if mode == 0 {
        return false;
    }
    if byte == 27 {
        FILE_MANAGER_EDIT_MODE.store(0, Ordering::Release);
        FILE_MANAGER_EDIT_LEN.store(0, Ordering::Release);
        draw_desktop();
        return true;
    }

    let mut length = (FILE_MANAGER_EDIT_LEN.load(Ordering::Acquire) as usize).min(256);
    if byte == b'\n' {
        if length == 0 {
            FILE_MANAGER_EDIT_MODE.store(0, Ordering::Release);
            draw_desktop();
            return true;
        }

        let mut destination = [0_u8; 256];
        let destination_len;
        if mode == 2 {
            if FILE_MANAGER_EDIT_BUFFER[0].load(Ordering::Relaxed) != b'/' {
                FILE_MANAGER_EDIT_MODE.store(0, Ordering::Release);
                draw_desktop();
                return true;
            }
            destination_len = length;
            for index in 0..length {
                destination[index] = FILE_MANAGER_EDIT_BUFFER[index].load(Ordering::Relaxed);
            }
        } else {
            if FILE_MANAGER_EDIT_BUFFER[..length]
                .iter()
                .any(|byte| matches!(byte.load(Ordering::Relaxed), b'/' | b'\\'))
            {
                FILE_MANAGER_EDIT_MODE.store(0, Ordering::Release);
                draw_desktop();
                return true;
            }
            let parent_len = get_file_manager_path(&mut destination);
            let separator = usize::from(parent_len > 0 && destination[parent_len - 1] != b'/');
            destination_len = parent_len + separator + length;
            if destination_len > destination.len() {
                FILE_MANAGER_EDIT_MODE.store(0, Ordering::Release);
                draw_desktop();
                return true;
            }
            if separator != 0 {
                destination[parent_len] = b'/';
            }
            for index in 0..length {
                destination[parent_len + separator + index] =
                    FILE_MANAGER_EDIT_BUFFER[index].load(Ordering::Relaxed);
            }
        }

        let result = match mode {
            1 | 2 => {
                let mut source = [0_u8; 256];
                match file_manager_selected_path(&mut source) {
                    Some(source_len) => {
                        crate::vfs::rename(&source[..source_len], &destination[..destination_len])
                    }
                    None => Err(crate::vfs::VfsError::NotFound),
                }
            }
            3 => crate::vfs::create_dir(&destination[..destination_len]),
            4 => {
                let flags = crate::vfs::OpenFlags {
                    read: false,
                    write: true,
                    create: true,
                    truncate: false,
                    append: false,
                };
                crate::vfs::open(&destination[..destination_len], flags)
                    .and_then(|mut file| file.close())
            }
            _ => Err(crate::vfs::VfsError::InvalidPath),
        };
        FILE_MANAGER_STATUS.store(file_manager_status_code(result), Ordering::Release);
        if result.is_ok() {
            FILE_MANAGER_SELECTED_LEN.store(0, Ordering::Release);
            FILE_MANAGER_PAGE_OFFSET.store(0, Ordering::Release);
        }
        FILE_MANAGER_EDIT_MODE.store(0, Ordering::Release);
        FILE_MANAGER_EDIT_LEN.store(0, Ordering::Release);
        draw_desktop();
        return true;
    }

    if byte == 8 || byte == 127 {
        length = length.saturating_sub(1);
        FILE_MANAGER_EDIT_LEN.store(length as u64, Ordering::Release);
    } else if (0x20..=0x7e).contains(&byte) && length < 256 {
        FILE_MANAGER_EDIT_BUFFER[length].store(byte, Ordering::Relaxed);
        FILE_MANAGER_EDIT_LEN.store((length + 1) as u64, Ordering::Release);
    }
    draw_desktop();
    true
}

pub fn kidang_key(byte: u8) -> bool {
    if KIDANG_INPUT_FOCUSED.load(Ordering::Acquire) == 0 {
        return false;
    }
    if byte == b'\n' {
        let _ = submit_kidang_address();
        return true;
    }
    let length = (KIDANG_INPUT_LEN.load(Ordering::Acquire) as usize).min(240);
    if byte == 8 || byte == 127 {
        if length != 0 {
            KIDANG_INPUT_LEN.store((length - 1) as u64, Ordering::Release);
        }
    } else if (0x20..=0x7e).contains(&byte) && length < 240 {
        KIDANG_INPUT[length].store(byte, Ordering::Relaxed);
        KIDANG_INPUT_LEN.store((length + 1) as u64, Ordering::Release);
    }
    draw_desktop();
    true
}

fn kidang_click(x: u64, y: u64, window_x: u64, window_y: u64, window_width: u64) -> bool {
    if y < window_y + 60
        || y >= window_y + 88
        || x < window_x + 12
        || x >= window_x + window_width - 12
    {
        return false;
    }
    if x >= window_x + window_width - 82 {
        let _ = submit_kidang_address();
    } else {
        KIDANG_INPUT_FOCUSED.store(1, Ordering::Release);
        draw_desktop();
    }
    true
}

fn draw_window_tasks(width: u64, height: u64) {
    use crate::window_manager::{self, MAX_WINDOWS};
    let available = width.saturating_sub(208);
    let cell_width = (available / MAX_WINDOWS as u64).max(1);
    let y = height.saturating_sub(36);
    for slot in 0..MAX_WINDOWS {
        let Some(window) = window_manager::get(slot) else {
            continue;
        };
        let x = 112 + slot as u64 * cell_width;
        if x + cell_width > width.saturating_sub(84) {
            continue;
        }
        let background = if window.active {
            0x004c7480
        } else if window.minimized {
            0x00263640
        } else {
            0x00304752
        };
        fill_rect(x, y, cell_width.saturating_sub(4), 27, background);
        let label = match window.app {
            1 => "SURAT",
            2 => "NOTULEN",
            3 => "CSV",
            4 => "BERKAS",
            5 => "SETELAN",
            6 => "KIDANG",
            7 => "DOKUMEN",
            8 => "SHEET",
            _ => "TERMINAL",
        };
        let max_chars = cell_width.saturating_sub(12) / 7;
        if max_chars >= 2 {
            let visible = &label[..label.len().min(max_chars as usize)];
            draw_text(x + 5, y + 10, visible, 0x00ffffff);
        }
        if window.minimized {
            fill_rect(x + 5, y + 23, cell_width.saturating_sub(14), 1, 0x008da5aa);
        }
    }
}

fn sync_active_window() {
    if let Some(window) = crate::window_manager::active() {
        ACTIVE_APP.store(u64::from(window.app), Ordering::Release);
        WINDOW_X.store(window.x, Ordering::Release);
        WINDOW_Y.store(window.y, Ordering::Release);
        WINDOW_OPEN.store(1, Ordering::Release);
        WINDOW_MINIMIZED.store(u64::from(window.minimized), Ordering::Release);
    } else {
        WINDOW_OPEN.store(0, Ordering::Release);
        WINDOW_MINIMIZED.store(0, Ordering::Release);
    }
}

fn draw_managed_windows() {
    use crate::window_manager::{self, MAX_WINDOWS, Window};

    let mut ordered: [Option<Window>; MAX_WINDOWS] = [None; MAX_WINDOWS];
    let mut count = 0;
    for slot in 0..MAX_WINDOWS {
        if let Some(window) = window_manager::get(slot) {
            if !window.minimized {
                let mut position = count;
                while position > 0
                    && ordered[position - 1]
                        .is_some_and(|previous| previous.z_order > window.z_order)
                {
                    ordered[position] = ordered[position - 1];
                    position -= 1;
                }
                ordered[position] = Some(window);
                count += 1;
            }
        }
    }

    let saved_app = ACTIVE_APP.load(Ordering::Acquire);
    let saved_x = WINDOW_X.load(Ordering::Acquire);
    let saved_y = WINDOW_Y.load(Ordering::Acquire);
    for entry in ordered[..count].iter().flatten() {
        ACTIVE_APP.store(u64::from(entry.app), Ordering::Release);
        WINDOW_X.store(entry.x, Ordering::Release);
        WINDOW_Y.store(entry.y, Ordering::Release);
        draw_window();
        let x = WINDOW_X.load(Ordering::Acquire);
        let y = WINDOW_Y.load(Ordering::Acquire);
        let _ = window_manager::move_to(entry.slot, x, y);
    }
    ACTIVE_APP.store(saved_app, Ordering::Release);
    WINDOW_X.store(saved_x, Ordering::Release);
    WINDOW_Y.store(saved_y, Ordering::Release);
    sync_active_window();
}

fn window_dimensions() -> (u64, u64) {
    (
        WIDTH
            .load(Ordering::Acquire)
            .saturating_sub(48)
            .min(420)
            .max(260),
        HEIGHT
            .load(Ordering::Acquire)
            .saturating_sub(120)
            .min(220)
            .max(160),
    )
}

fn draw_window() {
    let x = WINDOW_X.load(Ordering::Acquire);
    let y = WINDOW_Y.load(Ordering::Acquire);
    let width = WIDTH.load(Ordering::Acquire);
    let height = HEIGHT.load(Ordering::Acquire);
    let window_width = width.saturating_sub(48).min(420).max(260);
    let window_height = height.saturating_sub(120).min(220).max(160);
    let x = x.min(width.saturating_sub(window_width + 8));
    let y = y.min(height.saturating_sub(window_height + TASKBAR_HEIGHT + 8));
    WINDOW_X.store(x, Ordering::Release);
    WINDOW_Y.store(y, Ordering::Release);
    fill_rect(x, y, window_width, window_height, 0x001a303d);
    fill_rect(
        x + 2,
        y + 2,
        window_width - 4,
        window_height - 4,
        0x00f4f6f8,
    );
    fill_rect(x + 2, y + 2, window_width - 4, 26, 0x00374b58);
    let title = match ACTIVE_APP.load(Ordering::Acquire) {
        1 => "SURAT RESMI",
        2 => "NOTULEN RAPAT",
        3 => "DATA CSV",
        4 => "PENGELOLA BERKAS",
        5 => "PENGATURAN TAMPILAN",
        6 => "KIDANG BROWSER",
        9 => "PDF READER",
        10 => "MULTIMEDIA",
        11 => "INSTALLER SAWITOS",
        _ => "TERMINAL",
    };
    draw_text(x + 12, y + 11, title, 0x00ffffff);
    fill_rect(x + window_width - 42, y + 7, 12, 12, 0x006a8f62);
    fill_rect(x + window_width - 22, y + 7, 12, 12, 0x00c45b54);
    if ACTIVE_APP.load(Ordering::Acquire) == 5 {
        let settings = crate::settings::get();
        let light = settings.theme == crate::settings::Theme::Light;
        let large = settings.display_scale == crate::settings::DisplayScale::Large;
        draw_text(x + 14, y + 42, "PENGATURAN SISTEM", 0x001a303d);
        let save_status = SETTINGS_SAVE_STATUS.load(Ordering::Acquire);
        draw_text(
            x + window_width.saturating_sub(104),
            y + 42,
            match save_status {
                1 => "TERSIMPAN",
                2 => "GAGAL SIMPAN",
                _ => "BELUM SIMPAN",
            },
            0x00556870,
        );
        let rows = [
            ("TEMA", if light { "TERANG" } else { "GELAP" }, light),
            (
                "SKALA TAMPILAN",
                if large { "BESAR" } else { "NORMAL" },
                large,
            ),
            (
                "KURANGI ANIMASI",
                if settings.reduce_motion {
                    "AKTIF"
                } else {
                    "NONAKTIF"
                },
                settings.reduce_motion,
            ),
            (
                "KONFIRMASI HAPUS",
                if settings.confirm_delete {
                    "AKTIF"
                } else {
                    "NONAKTIF"
                },
                settings.confirm_delete,
            ),
        ];
        for (index, (label, value, enabled)) in rows.iter().enumerate() {
            let row_y = y + 58 + index as u64 * 30;
            fill_rect(
                x + 12,
                row_y,
                window_width - 24,
                25,
                if *enabled { 0x00dce9e9 } else { 0x00e9edef },
            );
            draw_text(x + 20, row_y + 9, label, 0x001a303d);
            let value_x = x + window_width.saturating_sub(94);
            draw_text(value_x, row_y + 9, value, 0x003b6572);
        }
        draw_text(x + 14, y + 188, "FB", 0x00556870);
        draw_number(x + 35, y + 188, width);
        draw_text(x + 56, y + 188, "X", 0x00556870);
        draw_number(x + 70, y + 188, height);
        draw_text(x + 104, y + 188, "JAM", 0x00556870);
        if let Ok(time) = crate::rtc::read_datetime() {
            draw_number(x + 132, y + 188, u64::from(time.hour));
            draw_text(x + 146, y + 188, ":", 0x00556870);
            draw_number(x + 153, y + 188, u64::from(time.minute));
        } else {
            draw_text(x + 132, y + 188, "RTC N/A", 0x00556870);
        }
        draw_text(x + 14, y + 202, "AUD", 0x00556870);
        draw_text(
            x + 42,
            y + 202,
            if crate::ac97::info().is_some() {
                "OK"
            } else {
                "N/A"
            },
            0x00556870,
        );
        draw_text(x + 72, y + 202, "LAN", 0x00556870);
        draw_text(
            x + 100,
            y + 202,
            if crate::ne2000::mac_address().is_some() {
                "OK"
            } else {
                "N/A"
            },
            0x00556870,
        );
        draw_text(x + 132, y + 202, "DISK", 0x00556870);
        let mut disk_count = 0u64;
        for device_id in 0..crate::block::MAX_BLOCK_DEVICES {
            if crate::block::info(device_id).is_ok() {
                disk_count += 1;
            }
        }
        draw_number(x + 167, y + 202, disk_count);
        return;
    }
    if ACTIVE_APP.load(Ordering::Acquire) == 10 {
        draw_text(x + 14, y + 42, "MULTIMEDIA WAV", 0x001a303d);
        fill_rect(x + 12, y + 58, window_width - 24, 25, 0x00dce5e8);
        let path_len = (MEDIA_PATH_LEN.load(Ordering::Acquire) as usize).min(256);
        let mut path = [0_u8; 256];
        for (index, byte) in path[..path_len].iter_mut().enumerate() {
            *byte = MEDIA_PATH[index].load(Ordering::Relaxed);
        }
        if let Ok(value) = core::str::from_utf8(&path[..path_len]) {
            draw_text(x + 18, y + 67, value, 0x001a303d);
        }
        draw_text(
            x + 14,
            y + 91,
            "KLIK LALU KETIK LOKASI WAV, ENTER UNTUK PERIKSA",
            0x00556870,
        );
        let status = match MEDIA_STATUS.load(Ordering::Acquire) {
            1 => "AUDIO SELESAI DIPUTAR",
            2 => "FILE TIDAK DITEMUKAN / GAGAL DIBUKA",
            3 => "FILE TERLALU BESAR (BATAS 1 MB)",
            4 => "FORMAT WAV TIDAK DIDUKUNG",
            5 => "DRIVER AUDIO / DMA BELUM SIAP",
            6 => "PEMUTARAN AUDIO TIMEOUT",
            _ => "PILIH FILE PCM WAV 48 KHZ",
        };
        draw_text(
            x + 14,
            y + 112,
            status,
            if MEDIA_STATUS.load(Ordering::Acquire) == 1 {
                0x003b6572
            } else {
                0x00805050
            },
        );
        if MEDIA_STATUS.load(Ordering::Acquire) == 1 {
            let channels = MEDIA_INFO[0].load(Ordering::Acquire);
            let rate = MEDIA_INFO[1].load(Ordering::Acquire);
            let bits = MEDIA_INFO[2].load(Ordering::Acquire);
            let duration = MEDIA_INFO[3].load(Ordering::Acquire);
            draw_text(x + 14, y + 134, "CHANNEL:", 0x001a303d);
            draw_number(x + 84, y + 134, channels);
            draw_text(x + 14, y + 150, "SAMPLE RATE:", 0x001a303d);
            draw_number(x + 105, y + 150, rate);
            draw_text(x + 14, y + 166, "BIT DEPTH:", 0x001a303d);
            draw_number(x + 84, y + 166, bits);
            draw_text(x + 14, y + 182, "DURASI MS:", 0x001a303d);
            draw_number(x + 84, y + 182, duration);
        }
        return;
    }
    if ACTIVE_APP.load(Ordering::Acquire) == 11 {
        draw_text(x + 14, y + 42, "INSTALLER PERMANEN BIOS + UEFI", 0x001a303d);
        draw_text(
            x + 14,
            y + 57,
            "DATA DISK TARGET DIHAPUS. JANGAN PILIH DISK BOOT.",
            0x00a33b35,
        );
        let selected = INSTALL_SELECTED_DISK.load(Ordering::Acquire);
        let mut visible_row = 0u64;
        for device_id in 0..crate::block::MAX_BLOCK_DEVICES {
            if let Ok(info) = crate::block::info(device_id) {
                if visible_row >= 4 {
                    break;
                }
                let row_y = y + 72 + visible_row * 16;
                fill_rect(
                    x + 12,
                    row_y,
                    window_width - 24,
                    17,
                    if selected == device_id as u64 {
                        0x00d1e5e8
                    } else {
                        0x00e9edef
                    },
                );
                draw_text(x + 18, row_y + 4, "DISK", 0x001a303d);
                draw_number(x + 52, row_y + 4, device_id as u64);
                let capacity_mb = info
                    .sector_count
                    .saturating_mul(u64::from(info.sector_size))
                    / 1_000_000;
                draw_number(x + 82, row_y + 4, capacity_mb);
                draw_text(
                    x + 135,
                    row_y + 4,
                    if info.read_only {
                        "READ ONLY"
                    } else {
                        "WRITABLE"
                    },
                    0x003b6572,
                );
                visible_row += 1;
            }
        }
        draw_text(
            x + 14,
            y + 138,
            "KONFIRMASI: KETIK INSTALL SAWITOS",
            0x001a303d,
        );
        fill_rect(x + 12, y + 150, window_width - 24, 18, 0x00dce5e8);
        let confirm_len = (INSTALL_CONFIRM_LEN.load(Ordering::Acquire) as usize).min(32);
        let mut confirmation = [0u8; 32];
        for (index, byte) in confirmation[..confirm_len].iter_mut().enumerate() {
            *byte = INSTALL_CONFIRM[index].load(Ordering::Relaxed);
        }
        if let Ok(value) = core::str::from_utf8(&confirmation[..confirm_len]) {
            draw_text(x + 18, y + 155, value, 0x001a303d);
        }
        fill_rect(x + 12, y + 172, window_width - 24, 20, 0x003b6572);
        draw_text(
            x + 20,
            y + 179,
            "PASANG SAWITOS KE DISK TERPILIH",
            0x00ffffff,
        );
        let status = match INSTALL_STATUS.load(Ordering::Acquire) {
            1 => "INSTALASI BIOS/UEFI BERHASIL",
            2 => "KONFIRMASI SALAH",
            3 => "ASET BOOTLOADER TIDAK LENGKAP",
            4 => "GAGAL MENYIAPKAN FILESYSTEM",
            5 => "GAGAL MENULIS DISK / FILE",
            6 => "DISK BOOT AKTIF DILINDUNGI",
            _ => "PILIH DISK, KETIK KONFIRMASI, LALU PASANG",
        };
        draw_text(
            x + 14,
            y + 196,
            status,
            if INSTALL_STATUS.load(Ordering::Acquire) == 1 {
                0x003b6572
            } else {
                0x00805050
            },
        );
        return;
    }
    if ACTIVE_APP.load(Ordering::Acquire) == 9 {
        draw_text(x + 14, y + 42, "PDF TEXT VIEWER", 0x001a303d);
        fill_rect(x + 12, y + 58, window_width - 24, 25, 0x00dce5e8);
        let path_len = (PDF_PATH_LEN.load(Ordering::Acquire) as usize).min(256);
        let mut path = [0_u8; 256];
        for (index, byte) in path[..path_len].iter_mut().enumerate() {
            *byte = PDF_PATH[index].load(Ordering::Relaxed);
        }
        if let Ok(value) = core::str::from_utf8(&path[..path_len]) {
            draw_text(x + 18, y + 67, value, 0x001a303d);
        }
        draw_text(
            x + 14,
            y + 91,
            "KLIK LALU KETIK LOKASI, ENTER UNTUK BUKA",
            0x00556870,
        );
        let status = match PDF_STATUS.load(Ordering::Acquire) {
            1 => "PDF CONTENT TERBACA",
            2 => "FILE TIDAK DITEMUKAN / DI ATAS 1 MB",
            3 => "FILE TIDAK DAPAT DIBUKA",
            4 => "GAGAL MEMBACA FILE",
            5 => "PDF RUSAK / FILTER BELUM DIDUKUNG",
            6 => "PDF READER SEDANG MEMUAT",
            _ => "MASUKKAN LOKASI FILE PDF",
        };
        draw_text(
            x + 14,
            y + 108,
            status,
            if PDF_STATUS.load(Ordering::Acquire) == 1 {
                0x003b6572
            } else {
                0x00805050
            },
        );
        if PDF_STATUS.load(Ordering::Acquire) == 1 {
            draw_text(x + 14, y + 120, "HALAMAN:", 0x001a303d);
            draw_number(x + 72, y + 120, PDF_PAGE_COUNT.load(Ordering::Acquire));
            draw_text(x + 120, y + 120, "FLATE:", 0x001a303d);
            draw_number(x + 164, y + 120, PDF_FLATE_STREAMS.load(Ordering::Acquire));
        }
        fill_rect(
            x + 10,
            y + 134,
            window_width - 20,
            window_height.saturating_sub(144),
            0x00ffffff,
        );
        let text_len = (PDF_TEXT_LEN.load(Ordering::Acquire) as usize).min(4096);
        let mut text = [0_u8; 4096];
        for (index, byte) in text[..text_len].iter_mut().enumerate() {
            *byte = PDF_TEXT[index].load(Ordering::Relaxed);
        }
        let max_columns = ((window_width - 32) / 7).max(1) as usize;
        let max_rows = ((window_height.saturating_sub(132)) / 11).min(7) as usize;
        let mut start = 0usize;
        let mut row = 0usize;
        let mut skipped = 0u64;
        let scroll = PDF_SCROLL.load(Ordering::Acquire);
        while start < text_len && row < max_rows {
            let end = (start + max_columns).min(text_len);
            let line_end = text[start..end]
                .iter()
                .position(|byte| *byte == b'\n')
                .map(|offset| start + offset)
                .unwrap_or(end);
            if skipped >= scroll {
                if let Ok(line) = core::str::from_utf8(&text[start..line_end]) {
                    draw_text(x + 14, y + 140 + row as u64 * 11, line, 0x001a303d);
                }
                row += 1;
            }
            start = if line_end < text_len && text[line_end] == b'\n' {
                line_end + 1
            } else {
                end
            };
            skipped += 1;
        }
        draw_text(
            x + 14,
            y + window_height.saturating_sub(16),
            "J = LANJUT, K = KEMBALI",
            0x00556870,
        );
        return;
    }
    if ACTIVE_APP.load(Ordering::Acquire) == 6 {
        draw_text(x + 14, y + 42, "KIDANG BROWSER", 0x001a303d);
        fill_rect(x + 12, y + 60, window_width - 24, 27, 0x00dce5e8);
        let input_len = (KIDANG_INPUT_LEN.load(Ordering::Acquire) as usize).min(240);
        let mut input = [0_u8; 240];
        for (index, byte) in input[..input_len].iter_mut().enumerate() {
            *byte = KIDANG_INPUT[index].load(Ordering::Relaxed);
        }
        if input_len == 0 {
            draw_text(x + 20, y + 70, "http://alamat-situs", 0x00556870);
        } else if let Ok(address) = core::str::from_utf8(&input[..input_len]) {
            let visible = address
                .get(..address.len().min(((window_width - 112) / 7) as usize))
                .unwrap_or(address);
            draw_text(x + 20, y + 70, visible, 0x001a303d);
        }
        fill_rect(x + window_width - 78, y + 62, 64, 23, 0x003b6572);
        draw_text(x + window_width - 67, y + 70, "BUKA", 0x00ffffff);
        fill_rect(x + 12, y + 96, window_width - 24, 1, 0x00c8d2d5);
        let page_len = (KIDANG_PAGE_LEN.load(Ordering::Acquire) as usize).min(4096);
        let mut page = [0_u8; 4096];
        for (index, byte) in page[..page_len].iter_mut().enumerate() {
            *byte = KIDANG_PAGE[index].load(Ordering::Relaxed);
        }
        let max_columns = ((window_width - 28) / 8).max(1) as usize;
        let max_rows = ((window_height - 116) / 12).max(1).min(8) as usize;
        let mut start = 0_usize;
        let mut row = 0_usize;
        while start < page_len && row < max_rows {
            let mut end = start;
            while end < page_len && end - start < max_columns && page[end] != b'\n' {
                end += 1;
            }
            if let Ok(line) = core::str::from_utf8(&page[start..end]) {
                draw_text(x + 14, y + 108 + row as u64 * 12, line, 0x001a303d);
            }
            start = if end < page_len && page[end] == b'\n' {
                end + 1
            } else {
                end
            };
            row += 1;
        }
        if page_len == 0 {
            draw_text(
                x + 14,
                y + 116,
                "Ketik browser http://alamat di terminal.",
                0x00556870,
            );
            draw_text(
                x + 14,
                y + 134,
                "HTTPS menunggu TLS tervalidasi.",
                0x00834b32,
            );
        }
        return;
    }
    if ACTIVE_APP.load(Ordering::Acquire) == 4 {
        draw_file_manager(x, y, window_width, window_height);
        CURSOR_X.store(x + 14, Ordering::Release);
        CURSOR_Y.store(y + 108, Ordering::Release);
        return;
    }
    if ACTIVE_APP.load(Ordering::Acquire) == 7 {
        draw_document_editor(x, y, window_width, window_height);
        return;
    }
    if ACTIVE_APP.load(Ordering::Acquire) == 8 {
        draw_spreadsheet(x, y, window_width, window_height);
        return;
    }
    draw_text(x + 14, y + 42, "SAWITOS DESKTOP", 0x001a303d);
    match ACTIVE_APP.load(Ordering::Acquire) {
        1 => draw_text(
            x + 14,
            y + 62,
            "Template surat resmi tersimpan di FAT32.",
            0x001a303d,
        ),
        2 => draw_text(
            x + 14,
            y + 62,
            "Template notulen tersimpan di FAT32.",
            0x001a303d,
        ),
        3 => draw_text(
            x + 14,
            y + 62,
            "Tabel CSV dibuka melalui terminal.",
            0x001a303d,
        ),
        4 => draw_text(
            x + 14,
            y + 62,
            "Jelajahi file dan folder FAT32.",
            0x001a303d,
        ),
        _ => draw_text(x + 14, y + 62, "Terminal administrasi SawitOS.", 0x001a303d),
    }
    draw_text(
        x + 14,
        y + 82,
        "Gunakan keyboard untuk mengisi dan mengedit.",
        0x001a303d,
    );
    CURSOR_X.store(x + 14, Ordering::Release);
    CURSOR_Y.store(y + 108, Ordering::Release);
}

fn toggle_pointer(x: u64, y: u64) {
    for row in 0..9 {
        for column in 0..7 {
            if column == 0 || row == 0 || column == row / 2 {
                let px = x + column;
                let py = y + row;
                if px < WIDTH.load(Ordering::Acquire) && py < HEIGHT.load(Ordering::Acquire) {
                    let base = BASE.load(Ordering::Acquire);
                    let offset = py * PITCH.load(Ordering::Acquire) + px * 4;
                    // SAFETY: Coordinates are checked against the validated framebuffer.
                    unsafe {
                        let target = (base + offset) as *mut u32;
                        let previous = ptr::read_volatile(target);
                        ptr::write_volatile(target, previous ^ 0x00ffffff);
                    }
                }
            }
        }
    }
}

/// Focuses the next visible application window (Alt+Tab).
pub fn cycle_window_focus() {
    let _ = crate::window_manager::cycle_focus();
    sync_active_window();
    draw_desktop();
}

/// Closes the active application window (Alt+F4).
pub fn close_active_window() {
    if let Some(window) = crate::window_manager::active() {
        let _ = crate::window_manager::close(window.slot);
        sync_active_window();
        draw_desktop();
    }
}

/// Consumes one byte from a standard three-byte PS/2 mouse packet.
pub fn mouse_byte(byte: u8) {
    let index = MOUSE_PACKET_INDEX.load(Ordering::Relaxed);
    if index == 0 && byte & 0x08 == 0 {
        return;
    }
    MOUSE_PACKET[index as usize].store(byte, Ordering::Relaxed);
    let next = (index + 1) % 3;
    MOUSE_PACKET_INDEX.store(next, Ordering::Release);
    if next == 0 {
        let flags = MOUSE_PACKET[0].load(Ordering::Relaxed);
        if flags & 0xc0 != 0 {
            return;
        }
        let dx = MOUSE_PACKET[1].load(Ordering::Relaxed) as i8;
        let dy = (MOUSE_PACKET[2].load(Ordering::Relaxed) as i8).wrapping_neg();
        mouse_event(dx, dy, flags & 0x07);
    }
}

/// Updates the pointer and dispatches desktop clicks, window dragging, and controls.
pub fn mouse_event(dx: i8, dy: i8, buttons: u8) {
    let width = WIDTH.load(Ordering::Acquire);
    let height = HEIGHT.load(Ordering::Acquire);
    if width == 0 || height == 0 {
        return;
    }
    let old_x = POINTER_X.load(Ordering::Relaxed);
    let old_y = POINTER_Y.load(Ordering::Relaxed);
    if POINTER_DRAWN.swap(0, Ordering::AcqRel) != 0 {
        toggle_pointer(old_x, old_y);
    }
    let x = (old_x as i64 + i64::from(dx)).clamp(0, width.saturating_sub(8) as i64) as u64;
    let y = (old_y as i64 + i64::from(dy)).clamp(0, height.saturating_sub(10) as i64) as u64;
    POINTER_X.store(x, Ordering::Release);
    POINTER_Y.store(y, Ordering::Release);
    toggle_pointer(x, y);
    POINTER_DRAWN.store(1, Ordering::Release);

    let previous = LAST_BUTTONS.swap(u64::from(buttons), Ordering::AcqRel) as u8;
    if WINDOW_DRAGGING.load(Ordering::Acquire) != 0 && buttons & 1 != 0 {
        let window_x = x.saturating_sub(DRAG_OFFSET_X.load(Ordering::Relaxed));
        let window_y = y.saturating_sub(DRAG_OFFSET_Y.load(Ordering::Relaxed));
        let slot = DRAG_SLOT.load(Ordering::Acquire) as usize;
        let (ww, wh) = window_dimensions();
        let max_x = width.saturating_sub(ww + 8);
        let max_y = height.saturating_sub(wh + TASKBAR_HEIGHT + 8);
        let window_x = window_x.min(max_x);
        let window_y = window_y.min(max_y);
        let _ = crate::window_manager::move_to(slot, window_x, window_y);
        sync_active_window();
        draw_desktop();
        return;
    }
    if buttons & 1 == 0 {
        WINDOW_DRAGGING.store(0, Ordering::Release);
    }
    if buttons & 1 == 0 || previous & 1 != 0 {
        return;
    }

    if MENU_OPEN.load(Ordering::Acquire) != 0 {
        let (mx, my, mw, mh, row_height) = menu_bounds();
        if x >= mx && x < mx + mw && y >= my && y < my + mh {
            MENU_OPEN.store(0, Ordering::Release);
            if y >= my + 34 {
                let row = y.saturating_sub(my + 34) / row_height;
                if row < 12 {
                    launch_app(row as u8);
                    return;
                }
            }
            draw_desktop();
            return;
        }
        MENU_OPEN.store(0, Ordering::Release);
        draw_desktop();
    }

    if let Some(window) = topmost_window_at(x, y) {
        OFFICE_DOCUMENT_FOCUS.store(0, Ordering::Release);
        let _ = crate::window_manager::focus(window.slot);
        sync_active_window();
        let (ww, wh) = window_dimensions();
        let wx = window.x;
        let wy = window.y;
        if x >= wx && x < wx + ww && y >= wy && y < wy + 30 {
            if x >= wx + ww - 26 {
                let _ = crate::window_manager::close(window.slot);
                WINDOW_DRAGGING.store(0, Ordering::Release);
                sync_active_window();
                draw_desktop();
                return;
            }
            if x >= wx + ww - 48 {
                let _ = crate::window_manager::minimize(window.slot);
                WINDOW_DRAGGING.store(0, Ordering::Release);
                sync_active_window();
                draw_desktop();
                return;
            }
            DRAG_SLOT.store(window.slot as u64, Ordering::Release);
            DRAG_OFFSET_X.store(x - wx, Ordering::Release);
            DRAG_OFFSET_Y.store(y - wy, Ordering::Release);
            WINDOW_DRAGGING.store(1, Ordering::Release);
            return;
        }
        if window.app == 5 && x >= wx + 8 && x < wx + ww - 8 && y >= wy + 54 && y < wy + 178 {
            let row = y.saturating_sub(wy + 58) / 30;
            match row {
                0 => {
                    let next_theme =
                        if crate::settings::get().theme == crate::settings::Theme::Light {
                            crate::settings::Theme::Dark
                        } else {
                            crate::settings::Theme::Light
                        };
                    crate::settings::set_theme(next_theme);
                }
                1 => {
                    let next_scale = if crate::settings::get().display_scale
                        == crate::settings::DisplayScale::Large
                    {
                        crate::settings::DisplayScale::Normal
                    } else {
                        crate::settings::DisplayScale::Large
                    };
                    crate::settings::set_display_scale(next_scale);
                }
                2 => {
                    let value = crate::settings::get().reduce_motion;
                    crate::settings::set_reduce_motion(!value);
                }
                3 => {
                    let value = crate::settings::get().confirm_delete;
                    crate::settings::set_confirm_delete(!value);
                }
                _ => {}
            }
            SETTINGS_SAVE_STATUS.store(
                if crate::settings::save() { 1 } else { 2 },
                Ordering::Release,
            );
            draw_desktop();
            return;
        }
        if window.app == 4 && file_manager_click(x, y, wx, wy, ww, wh) {
            return;
        }
        if (window.app == 7 || window.app == 8) && office_click(window.app, x, y, wx, wy, ww) {
            return;
        }
        if window.app == 11 {
            if y >= wy + 70 && y < wy + 138 {
                let row = y.saturating_sub(wy + 72) / 16;
                let mut visible_row = 0u64;
                for device_id in 0..crate::block::MAX_BLOCK_DEVICES {
                    if crate::block::info(device_id).is_ok() {
                        if visible_row == row {
                            INSTALL_SELECTED_DISK.store(device_id as u64, Ordering::Release);
                            INSTALL_STATUS.store(0, Ordering::Release);
                            draw_desktop();
                            return;
                        }
                        visible_row += 1;
                    }
                }
            }
            if y >= wy + 148 && y < wy + 170 {
                INSTALL_INPUT_FOCUSED.store(1, Ordering::Release);
                draw_desktop();
                return;
            }
            if y >= wy + 170 && y < wy + 194 {
                let selected = INSTALL_SELECTED_DISK.load(Ordering::Acquire);
                let length = (INSTALL_CONFIRM_LEN.load(Ordering::Acquire) as usize).min(32);
                let mut phrase = [0u8; 32];
                for (index, byte) in phrase[..length].iter_mut().enumerate() {
                    *byte = INSTALL_CONFIRM[index].load(Ordering::Relaxed);
                }
                let result = if selected == u64::MAX {
                    Err(crate::installer::InstallError::InvalidDevice)
                } else {
                    crate::installer::install_disk(selected as usize, &phrase[..length])
                };
                INSTALL_STATUS.store(
                    match result {
                        Ok(_) => 1,
                        Err(crate::installer::InstallError::InvalidConfirmation) => 2,
                        Err(crate::installer::InstallError::MissingBootAsset) => 3,
                        Err(crate::installer::InstallError::BootDeviceTarget) => 6,
                        Err(crate::installer::InstallError::FileSystem) => 4,
                        Err(_) => 5,
                    },
                    Ordering::Release,
                );
                INSTALL_INPUT_FOCUSED.store(0, Ordering::Release);
                draw_desktop();
                return;
            }
        }
        if window.app == 10 && x >= wx + 8 && x < wx + ww - 8 && y >= wy + 54 && y < wy + 88 {
            MEDIA_INPUT_FOCUSED.store(1, Ordering::Release);
            draw_desktop();
            return;
        }
        if window.app == 9 && x >= wx + 8 && x < wx + ww - 8 && y >= wy + 54 && y < wy + 88 {
            PDF_INPUT_FOCUSED.store(1, Ordering::Release);
            draw_desktop();
            return;
        }
        if window.app == 6 && kidang_click(x, y, wx, wy, ww) {
            return;
        }
        if window.app == 6 {
            KIDANG_INPUT_FOCUSED.store(0, Ordering::Release);
        }
        if window.app == 7 {
            OFFICE_DOCUMENT_FOCUS.store(1, Ordering::Release);
        } else if window.app == 8 {
            OFFICE_DOCUMENT_FOCUS.store(2, Ordering::Release);
        } else {
            OFFICE_DOCUMENT_FOCUS.store(0, Ordering::Release);
        }
        draw_desktop();
        return;
    }

    for index in 0..7 {
        let (tile_x, tile_y, tile_size) = tile_bounds(index);
        if x >= tile_x && x < tile_x + tile_size && y >= tile_y && y < tile_y + tile_size + 22 {
            launch_app(index as u8);
            return;
        }
    }
    if y >= height.saturating_sub(TASKBAR_HEIGHT) && x < 108 {
        MENU_OPEN.store(1, Ordering::Release);
        draw_desktop();
        return;
    }
    if y >= height.saturating_sub(TASKBAR_HEIGHT) && x >= 112 {
        let available = width.saturating_sub(208);
        let cell_width = (available / crate::window_manager::MAX_WINDOWS as u64).max(1);
        let slot = ((x - 112) / cell_width) as usize;
        if slot < crate::window_manager::MAX_WINDOWS {
            if let Some(window) = crate::window_manager::get(slot) {
                if window.minimized {
                    let _ = crate::window_manager::restore(slot);
                } else if window.active {
                    let _ = crate::window_manager::minimize(slot);
                } else {
                    let _ = crate::window_manager::focus(slot);
                }
                sync_active_window();
                draw_desktop();
            }
        }
    }
}

fn topmost_window_at(x: u64, y: u64) -> Option<crate::window_manager::Window> {
    use crate::window_manager::{self, MAX_WINDOWS};
    let mut selected = None;
    for slot in 0..MAX_WINDOWS {
        if let Some(window) = window_manager::get(slot) {
            if window.minimized {
                continue;
            }
            let (ww, wh) = window_dimensions();
            if x >= window.x && x < window.x + ww && y >= window.y && y < window.y + wh {
                if selected.is_none_or(|current: crate::window_manager::Window| {
                    window.z_order > current.z_order
                }) {
                    selected = Some(window);
                }
            }
        }
    }
    selected
}

fn load_pdf_document() {
    if PDF_FILE_LOCK
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        PDF_STATUS.store(6, Ordering::Release);
        return;
    }
    let path_len = (PDF_PATH_LEN.load(Ordering::Acquire) as usize).min(256);
    let mut path = [0u8; 256];
    for (index, byte) in path[..path_len].iter_mut().enumerate() {
        *byte = PDF_PATH[index].load(Ordering::Relaxed);
    }
    let result = (|| {
        let metadata = crate::vfs::stat(&path[..path_len]).map_err(|_| 2_u64)?;
        if metadata.node_type != crate::vfs::NodeType::File || metadata.size > 1_048_576 {
            return Err(2);
        }
        let input = unsafe { &mut *PDF_FILE_BUFFER.0.get() };
        let mut file = crate::vfs::open(&path[..path_len], crate::vfs::OpenFlags::READ_ONLY)
            .map_err(|_| 3_u64)?;
        let read = file
            .read(0, &mut input[..metadata.size as usize])
            .map_err(|_| 4_u64)?;
        let _ = file.close();
        if read != metadata.size as usize {
            return Err(4);
        }
        let mut extracted = [0_u8; 4096];
        let info = crate::pdf::inspect(&input[..read], &mut extracted).map_err(|_| 5_u64)?;
        for (index, byte) in extracted[..info.extracted_bytes]
            .iter()
            .copied()
            .enumerate()
        {
            PDF_TEXT[index].store(byte, Ordering::Relaxed);
        }
        PDF_TEXT_LEN.store(info.extracted_bytes as u64, Ordering::Release);
        PDF_PAGE_COUNT.store(info.page_count as u64, Ordering::Release);
        PDF_FLATE_STREAMS.store(info.flate_streams as u64, Ordering::Release);
        PDF_SCROLL.store(0, Ordering::Release);
        Ok(info.page_count)
    })();
    PDF_STATUS.store(
        match result {
            Ok(_) => 1,
            Err(code) => code,
        },
        Ordering::Release,
    );
    PDF_FILE_LOCK.store(false, Ordering::Release);
}

pub fn installer_key(byte: u8) -> bool {
    if ACTIVE_APP.load(Ordering::Acquire) != 11
        || INSTALL_INPUT_FOCUSED.load(Ordering::Acquire) == 0
    {
        return false;
    }
    if byte == 27 || byte == b'\n' {
        INSTALL_INPUT_FOCUSED.store(0, Ordering::Release);
    } else if byte == 8 || byte == 127 {
        let length = (INSTALL_CONFIRM_LEN.load(Ordering::Acquire) as usize).min(32);
        if length > 0 {
            INSTALL_CONFIRM[length - 1].store(0, Ordering::Relaxed);
            INSTALL_CONFIRM_LEN.store((length - 1) as u64, Ordering::Release);
        }
    } else if (0x20..=0x7e).contains(&byte) {
        let length = (INSTALL_CONFIRM_LEN.load(Ordering::Acquire) as usize).min(32);
        if length < 32 {
            INSTALL_CONFIRM[length].store(byte, Ordering::Relaxed);
            INSTALL_CONFIRM_LEN.store((length + 1) as u64, Ordering::Release);
        }
    }
    draw_desktop();
    true
}

fn inspect_wave_file() {
    if MEDIA_FILE_LOCK
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        MEDIA_STATUS.store(5, Ordering::Release);
        return;
    }
    let path_len = (MEDIA_PATH_LEN.load(Ordering::Acquire) as usize).min(256);
    let mut path = [0u8; 256];
    for (index, byte) in path[..path_len].iter_mut().enumerate() {
        *byte = MEDIA_PATH[index].load(Ordering::Relaxed);
    }
    let result = (|| {
        let metadata = crate::vfs::stat(&path[..path_len]).map_err(|_| 2u64)?;
        if metadata.size > 1_048_576 {
            return Err(3);
        }
        let input = unsafe { &mut *MEDIA_FILE_BUFFER.0.get() };
        let mut file = crate::vfs::open(&path[..path_len], crate::vfs::OpenFlags::READ_ONLY)
            .map_err(|_| 2u64)?;
        let read = file
            .read(0, &mut input[..metadata.size as usize])
            .map_err(|_| 2u64)?;
        let _ = file.close();
        if read != metadata.size as usize {
            return Err(2);
        }
        let info = crate::media::inspect(&input[..read]).map_err(|_| 4u64)?;
        MEDIA_INFO[0].store(u64::from(info.channels), Ordering::Release);
        MEDIA_INFO[1].store(u64::from(info.sample_rate), Ordering::Release);
        MEDIA_INFO[2].store(u64::from(info.bits_per_sample), Ordering::Release);
        MEDIA_INFO[3].store(info.duration_millis, Ordering::Release);
        crate::ac97::play_wav(&input[..read]).map_err(|error| match error {
            crate::ac97::Ac97Error::PlaybackTimeout => 6u64,
            crate::ac97::Ac97Error::DeviceNotReady
            | crate::ac97::Ac97Error::DmaUnavailable
            | crate::ac97::Ac97Error::DmaMapping
            | crate::ac97::Ac97Error::Pci
            | crate::ac97::Ac97Error::CodecNotReady => 5u64,
            _ => 4u64,
        })?;
        Ok(())
    })();
    MEDIA_STATUS.store(
        match result {
            Ok(()) => 1,
            Err(code) => code,
        },
        Ordering::Release,
    );
    MEDIA_FILE_LOCK.store(false, Ordering::Release);
}

pub fn media_key(byte: u8) -> bool {
    if ACTIVE_APP.load(Ordering::Acquire) != 10 || MEDIA_INPUT_FOCUSED.load(Ordering::Acquire) == 0
    {
        return false;
    }
    if byte == 27 {
        MEDIA_INPUT_FOCUSED.store(0, Ordering::Release);
    } else if byte == b'\n' {
        MEDIA_INPUT_FOCUSED.store(0, Ordering::Release);
        inspect_wave_file();
    } else if byte == 8 || byte == 127 {
        let length = (MEDIA_PATH_LEN.load(Ordering::Acquire) as usize).min(256);
        if length > 0 {
            MEDIA_PATH[length - 1].store(0, Ordering::Relaxed);
            MEDIA_PATH_LEN.store((length - 1) as u64, Ordering::Release);
        }
    } else if (0x20..=0x7e).contains(&byte) {
        let length = (MEDIA_PATH_LEN.load(Ordering::Acquire) as usize).min(256);
        if length < 256 {
            MEDIA_PATH[length].store(byte, Ordering::Relaxed);
            MEDIA_PATH_LEN.store((length + 1) as u64, Ordering::Release);
        }
    }
    draw_desktop();
    true
}

pub fn pdf_key(byte: u8) -> bool {
    if ACTIVE_APP.load(Ordering::Acquire) != 9 {
        return false;
    }
    if PDF_INPUT_FOCUSED.load(Ordering::Acquire) == 0 {
        if byte == b'j' || byte == b'J' {
            PDF_SCROLL.fetch_add(5, Ordering::AcqRel);
        } else if byte == b'k' || byte == b'K' {
            let _ = PDF_SCROLL.try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                Some(value.saturating_sub(5))
            });
        } else {
            return false;
        }
        draw_desktop();
        return true;
    }
    if byte == 27 {
        PDF_INPUT_FOCUSED.store(0, Ordering::Release);
    } else if byte == b'\n' {
        PDF_INPUT_FOCUSED.store(0, Ordering::Release);
        load_pdf_document();
    } else if byte == 8 || byte == 127 {
        let length = (PDF_PATH_LEN.load(Ordering::Acquire) as usize).min(256);
        if length > 0 {
            PDF_PATH[length - 1].store(0, Ordering::Relaxed);
            PDF_PATH_LEN.store((length - 1) as u64, Ordering::Release);
        }
    } else if (0x20..=0x7e).contains(&byte) {
        let length = (PDF_PATH_LEN.load(Ordering::Acquire) as usize).min(256);
        if length < 256 {
            PDF_PATH[length].store(byte, Ordering::Relaxed);
            PDF_PATH_LEN.store((length + 1) as u64, Ordering::Release);
        }
    }
    draw_desktop();
    true
}

fn launch_app(app: u8) {
    match app {
        7 => load_document(),
        8 => load_spreadsheet(),
        9 => {
            let path = b"/fat32/SAWIT.PDF";
            for (index, byte) in path.iter().copied().enumerate() {
                PDF_PATH[index].store(byte, Ordering::Relaxed);
            }
            PDF_PATH_LEN.store(path.len() as u64, Ordering::Release);
            PDF_TEXT_LEN.store(0, Ordering::Release);
            PDF_STATUS.store(0, Ordering::Release);
        }
        10 => {
            let path = b"/fat32/SAWIT.WAV";
            for (index, byte) in path.iter().copied().enumerate() {
                MEDIA_PATH[index].store(byte, Ordering::Relaxed);
            }
            MEDIA_PATH_LEN.store(path.len() as u64, Ordering::Release);
            MEDIA_STATUS.store(0, Ordering::Release);
        }
        11 => {
            INSTALL_SELECTED_DISK.store(u64::MAX, Ordering::Release);
            INSTALL_CONFIRM_LEN.store(0, Ordering::Release);
            INSTALL_STATUS.store(0, Ordering::Release);
            INSTALL_INPUT_FOCUSED.store(0, Ordering::Release);
        }
        _ => {}
    }
    if app == 4 {
        set_file_manager_path(b"/fat32");
        FILE_MANAGER_PAGE_OFFSET.store(0, Ordering::Release);
    }
    MENU_OPEN.store(0, Ordering::Release);
    let (ww, wh) = window_dimensions();
    let offset = (crate::window_manager::count() as u64 * 24) % 120;
    let x = 56 + offset;
    let y = 72 + offset;
    if crate::window_manager::open(
        app,
        x.min(WIDTH.load(Ordering::Acquire).saturating_sub(ww + 8)),
        y.min(
            HEIGHT
                .load(Ordering::Acquire)
                .saturating_sub(wh + TASKBAR_HEIGHT + 8),
        ),
    )
    .is_none()
    {
        return;
    }
    sync_active_window();
    WINDOW_DRAGGING.store(0, Ordering::Release);
    draw_desktop();
    let command: &[u8] = match app {
        1 => b"surat /fat32/Surat.txt\n",
        2 => b"agenda /fat32/Notulen.txt\n",
        3 => b"csv /fat32/Data.csv\n",
        4 | 5 | 6 | 7 | 8 | 9 | 10 | 11 => b"",
        _ => b"clear\n",
    };
    if !command.is_empty() {
        let _ = crate::keyboard::queue_text(command);
    }
}

fn terminal_bounds() -> (u64, u64, u64, u64) {
    let width = WIDTH.load(Ordering::Acquire);
    let height = HEIGHT.load(Ordering::Acquire);
    if WINDOW_OPEN.load(Ordering::Acquire) != 0 && WINDOW_MINIMIZED.load(Ordering::Acquire) == 0 {
        let x = WINDOW_X.load(Ordering::Acquire);
        let y = WINDOW_Y.load(Ordering::Acquire);
        let window_width = width.saturating_sub(48).min(420).max(260);
        let window_height = height.saturating_sub(120).min(220).max(160);
        (
            x + 14,
            y + 108,
            x + window_width - 12,
            y + window_height - 10,
        )
    } else {
        (
            16,
            52,
            width.saturating_sub(12),
            height.saturating_sub(TASKBAR_HEIGHT + 4),
        )
    }
}

fn clear_terminal() {
    let (left, top, right, bottom) = terminal_bounds();
    fill_rect(
        left,
        top,
        right.saturating_sub(left),
        bottom.saturating_sub(top),
        0x00f4f6f8,
    );
    CURSOR_X.store(left, Ordering::Release);
    CURSOR_Y.store(top, Ordering::Release);
}

fn scroll_terminal() {
    let (left, top, right, bottom) = terminal_bounds();
    if bottom <= top + 10 || right <= left {
        clear_terminal();
        return;
    }
    let base = BASE.load(Ordering::Acquire);
    let pitch = PITCH.load(Ordering::Acquire);
    let mut y = top;
    while y + 10 < bottom {
        let mut x = left;
        while x < right {
            let source = base + (y + 10) * pitch + x * 4;
            let target = base + y * pitch + x * 4;
            // SAFETY: Both addresses are within the validated framebuffer rectangle.
            unsafe {
                let value = ptr::read_volatile(source as *const u32);
                ptr::write_volatile(target as *mut u32, value);
            }
            x += 1;
        }
        y += 1;
    }
    fill_rect(left, bottom - 10, right - left, 10, 0x00f4f6f8);
}

fn next_line() {
    let (left, _top, _right, bottom) = terminal_bounds();
    CURSOR_X.store(left, Ordering::Relaxed);
    let y = CURSOR_Y.load(Ordering::Relaxed) + 10;
    if y + 8 >= bottom {
        scroll_terminal();
        CURSOR_Y.store(bottom.saturating_sub(18), Ordering::Relaxed);
    } else {
        CURSOR_Y.store(y, Ordering::Relaxed);
    }
}

fn draw_character(byte: u8) {
    let (_left, _top, right, _bottom) = terminal_bounds();
    let x = CURSOR_X.load(Ordering::Relaxed);
    if x + 8 >= right {
        next_line();
    }
    let x = CURSOR_X.load(Ordering::Relaxed);
    let y = CURSOR_Y.load(Ordering::Relaxed);
    let rows = glyph(byte.to_ascii_uppercase());
    for (row, bits) in rows.iter().copied().enumerate() {
        for column in 0..5 {
            if bits & (1 << (4 - column)) != 0 {
                pixel(x + column, y + row as u64, 0x001b2b34);
            }
        }
    }
    CURSOR_X.store(x + 8, Ordering::Relaxed);
}

fn fill_rect(x: u64, y: u64, width: u64, height: u64, color: u32) {
    let max_width = WIDTH.load(Ordering::Acquire);
    let max_height = HEIGHT.load(Ordering::Acquire);
    let end_x = x.saturating_add(width).min(max_width);
    let end_y = y.saturating_add(height).min(max_height);
    let mut row = y.min(max_height);
    while row < end_y {
        let mut column = x.min(max_width);
        while column < end_x {
            pixel(column, row, color);
            column += 1;
        }
        row += 1;
    }
}

fn pixel(x: u64, y: u64, color: u32) {
    let base = BASE.load(Ordering::Relaxed);
    let width = WIDTH.load(Ordering::Relaxed);
    let height = HEIGHT.load(Ordering::Relaxed);
    if base == 0 || x >= width || y >= height {
        return;
    }
    let offset = y * PITCH.load(Ordering::Relaxed) + x * 4;
    // SAFETY: The framebuffer range was validated and every pixel is bounds-checked.
    unsafe {
        ptr::write_volatile((base + offset) as *mut u32, color);
    }
}

fn glyph(byte: u8) -> [u8; 7] {
    match byte {
        b'A' => [14, 17, 17, 31, 17, 17, 17],
        b'B' => [30, 17, 17, 30, 17, 17, 30],
        b'C' => [14, 17, 16, 16, 16, 17, 14],
        b'D' => [30, 17, 17, 17, 17, 17, 30],
        b'E' => [31, 16, 16, 30, 16, 16, 31],
        b'F' => [31, 16, 16, 30, 16, 16, 16],
        b'G' => [14, 17, 16, 23, 17, 17, 15],
        b'H' => [17, 17, 17, 31, 17, 17, 17],
        b'I' => [14, 4, 4, 4, 4, 4, 14],
        b'J' => [7, 2, 2, 2, 18, 18, 12],
        b'K' => [17, 18, 20, 24, 20, 18, 17],
        b'L' => [16, 16, 16, 16, 16, 16, 31],
        b'M' => [17, 27, 21, 21, 17, 17, 17],
        b'N' => [17, 25, 21, 19, 17, 17, 17],
        b'O' => [14, 17, 17, 17, 17, 17, 14],
        b'P' => [30, 17, 17, 30, 16, 16, 16],
        b'Q' => [14, 17, 17, 17, 21, 18, 13],
        b'R' => [30, 17, 17, 30, 20, 18, 17],
        b'S' => [15, 16, 16, 14, 1, 1, 30],
        b'T' => [31, 4, 4, 4, 4, 4, 4],
        b'U' => [17, 17, 17, 17, 17, 17, 14],
        b'V' => [17, 17, 17, 17, 17, 10, 4],
        b'W' => [17, 17, 17, 21, 21, 21, 10],
        b'X' => [17, 17, 10, 4, 10, 17, 17],
        b'Y' => [17, 17, 10, 4, 4, 4, 4],
        b'Z' => [31, 1, 2, 4, 8, 16, 31],
        b'0' => [14, 17, 19, 21, 25, 17, 14],
        b'1' => [4, 12, 4, 4, 4, 4, 14],
        b'2' => [14, 17, 1, 2, 4, 8, 31],
        b'3' => [30, 1, 1, 14, 1, 1, 30],
        b'4' => [2, 6, 10, 18, 31, 2, 2],
        b'5' => [31, 16, 16, 30, 1, 1, 30],
        b'6' => [14, 16, 16, 30, 17, 17, 14],
        b'7' => [31, 1, 2, 4, 8, 8, 8],
        b'8' => [14, 17, 17, 14, 17, 17, 14],
        b'9' => [14, 17, 17, 15, 1, 1, 14],
        b'.' => [0, 0, 0, 0, 0, 12, 12],
        b',' => [0, 0, 0, 0, 4, 4, 8],
        b':' => [0, 12, 12, 0, 12, 12, 0],
        b';' => [0, 12, 12, 0, 4, 4, 8],
        b'-' => [0, 0, 0, 31, 0, 0, 0],
        b'_' => [0, 0, 0, 0, 0, 0, 31],
        b'/' => [1, 2, 2, 4, 8, 8, 16],
        b'\\' => [16, 8, 8, 4, 2, 2, 1],
        b'!' => [4, 4, 4, 4, 4, 0, 4],
        b'?' => [14, 17, 1, 2, 4, 0, 4],
        b'(' => [2, 4, 8, 8, 8, 4, 2],
        b')' => [8, 4, 2, 2, 2, 4, 8],
        b'[' => [14, 8, 8, 8, 8, 8, 14],
        b']' => [14, 2, 2, 2, 2, 2, 14],
        b'=' => [0, 31, 0, 31, 0, 0, 0],
        b'+' => [0, 4, 4, 31, 4, 4, 0],
        b' ' => [0; 7],
        _ => [31, 17, 1, 2, 4, 0, 4],
    }
}
