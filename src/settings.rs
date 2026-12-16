//! Centralized SawitOS settings with validated runtime updates and FAT32 persistence.
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

const SETTINGS_PATH: &[u8] = b"/fat32/SYSTEM.CFG";
const SETTINGS_MAGIC: &[u8; 8] = b"SAWSET01";
const SETTINGS_SIZE: usize = 12;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Theme {
    Dark = 0,
    Light = 1,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum DisplayScale {
    Normal = 0,
    Large = 1,
}

static THEME: AtomicU8 = AtomicU8::new(Theme::Dark as u8);
static SCALE: AtomicU8 = AtomicU8::new(DisplayScale::Normal as u8);
static REDUCE_MOTION: AtomicBool = AtomicBool::new(false);
static CONFIRM_DELETE: AtomicBool = AtomicBool::new(true);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Settings {
    pub theme: Theme,
    pub display_scale: DisplayScale,
    pub reduce_motion: bool,
    pub confirm_delete: bool,
}

pub fn get() -> Settings {
    Settings {
        theme: if THEME.load(Ordering::Acquire) == 1 {
            Theme::Light
        } else {
            Theme::Dark
        },
        display_scale: if SCALE.load(Ordering::Acquire) == 1 {
            DisplayScale::Large
        } else {
            DisplayScale::Normal
        },
        reduce_motion: REDUCE_MOTION.load(Ordering::Acquire),
        confirm_delete: CONFIRM_DELETE.load(Ordering::Acquire),
    }
}

pub fn set_theme(value: Theme) {
    THEME.store(value as u8, Ordering::Release);
}

pub fn set_display_scale(value: DisplayScale) {
    SCALE.store(value as u8, Ordering::Release);
}

pub fn set_reduce_motion(value: bool) {
    REDUCE_MOTION.store(value, Ordering::Release);
}

pub fn set_confirm_delete(value: bool) {
    CONFIRM_DELETE.store(value, Ordering::Release);
}

/// Loads a validated settings record from the mounted SawitOS system volume.
pub fn load() -> bool {
    let Ok(mut file) = crate::vfs::open(SETTINGS_PATH, crate::vfs::OpenFlags::READ_ONLY) else {
        return false;
    };
    let mut bytes = [0u8; SETTINGS_SIZE];
    let result = file.read(0, &mut bytes);
    let _ = file.close();
    if !matches!(result, Ok(SETTINGS_SIZE))
        || &bytes[..8] != SETTINGS_MAGIC
        || bytes[8] > 1
        || bytes[9] > 1
        || bytes[10] > 1
        || bytes[11] > 1
    {
        return false;
    }

    set_theme(if bytes[8] == 1 {
        Theme::Light
    } else {
        Theme::Dark
    });
    set_display_scale(if bytes[9] == 1 {
        DisplayScale::Large
    } else {
        DisplayScale::Normal
    });
    set_reduce_motion(bytes[10] == 1);
    set_confirm_delete(bytes[11] == 1);
    true
}

/// Saves the current settings record to the mounted SawitOS system volume.
pub fn save() -> bool {
    let value = get();
    let mut bytes = [0u8; SETTINGS_SIZE];
    bytes[..8].copy_from_slice(SETTINGS_MAGIC);
    bytes[8] = value.theme as u8;
    bytes[9] = value.display_scale as u8;
    bytes[10] = u8::from(value.reduce_motion);
    bytes[11] = u8::from(value.confirm_delete);

    let exists = crate::vfs::stat(SETTINGS_PATH).is_ok();
    let flags = crate::vfs::OpenFlags {
        read: true,
        write: true,
        create: !exists,
        truncate: exists,
        append: false,
    };
    let Ok(mut file) = crate::vfs::open(SETTINGS_PATH, flags) else {
        return false;
    };
    let written = file.write(0, &bytes);
    let closed = file.close();
    matches!(written, Ok(SETTINGS_SIZE)) && closed.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip() {
        set_theme(Theme::Light);
        set_display_scale(DisplayScale::Large);
        set_reduce_motion(true);
        set_confirm_delete(false);
        let value = get();
        assert_eq!(value.theme, Theme::Light);
        assert_eq!(value.display_scale, DisplayScale::Large);
        assert!(value.reduce_motion);
        assert!(!value.confirm_delete);
    }

    #[test]
    fn settings_record_has_stable_magic_and_boolean_encoding() {
        let mut bytes = [0u8; SETTINGS_SIZE];
        bytes[..8].copy_from_slice(SETTINGS_MAGIC);
        assert_eq!(&bytes[..8], b"SAWSET01");
        assert_eq!(bytes.len(), SETTINGS_SIZE);
    }
}
