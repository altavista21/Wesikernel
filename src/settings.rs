//! Centralized SawitOS settings with validated runtime updates.
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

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
}
