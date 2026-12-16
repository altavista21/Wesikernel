//! Fixed-capacity desktop window manager for the SawitOS framebuffer shell.
//!
//! The manager owns window identity, geometry, visibility, and z-order without
//! allocation. Rendering and input routing are performed by the display layer.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const MAX_WINDOWS: usize = 8;
const CLOSED: u64 = 0;
const OPEN: u64 = 1;
const MINIMIZED: u64 = 2;

struct WindowSlot {
    app: AtomicU64,
    state: AtomicU64,
    x: AtomicU64,
    y: AtomicU64,
    z: AtomicU64,
}

impl WindowSlot {
    const fn new() -> Self {
        Self {
            app: AtomicU64::new(0),
            state: AtomicU64::new(CLOSED),
            x: AtomicU64::new(0),
            y: AtomicU64::new(0),
            z: AtomicU64::new(0),
        }
    }
}

static WINDOWS: [WindowSlot; MAX_WINDOWS] = [const { WindowSlot::new() }; MAX_WINDOWS];
static ACTIVE: AtomicU64 = AtomicU64::new(u64::MAX);
static NEXT_Z: AtomicU64 = AtomicU64::new(1);
static LOCK: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Window {
    pub slot: usize,
    pub app: u8,
    pub x: u64,
    pub y: u64,
    pub minimized: bool,
    pub active: bool,
    pub z_order: u64,
}

fn lock() {
    while LOCK
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
}

fn unlock() {
    LOCK.store(false, Ordering::Release);
}

/// Opens an application window or raises its existing window.
/// Returns the stable slot index, or None when all slots are occupied.
pub fn open(app: u8, x: u64, y: u64) -> Option<usize> {
    if app > 6 {
        return None;
    }
    lock();
    let existing = WINDOWS.iter().position(|window| {
        window.state.load(Ordering::Relaxed) != CLOSED
            && window.app.load(Ordering::Relaxed) == u64::from(app)
    });
    let slot = existing.or_else(|| {
        WINDOWS
            .iter()
            .position(|window| window.state.load(Ordering::Relaxed) == CLOSED)
    });
    if let Some(index) = slot {
        let window = &WINDOWS[index];
        if window.state.load(Ordering::Relaxed) == CLOSED {
            window.app.store(u64::from(app), Ordering::Relaxed);
            window.x.store(x, Ordering::Relaxed);
            window.y.store(y, Ordering::Relaxed);
        }
        window.state.store(OPEN, Ordering::Relaxed);
        window
            .z
            .store(NEXT_Z.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
        ACTIVE.store(index as u64, Ordering::Release);
    }
    unlock();
    slot
}

/// Closes one window and activates the highest remaining visible window.
pub fn close(slot: usize) -> bool {
    if slot >= MAX_WINDOWS {
        return false;
    }
    lock();
    WINDOWS[slot].state.store(CLOSED, Ordering::Relaxed);
    let next = highest_visible();
    ACTIVE.store(
        next.map_or(u64::MAX, |index| index as u64),
        Ordering::Release,
    );
    unlock();
    true
}

/// Minimizes one window and activates the highest remaining visible window.
pub fn minimize(slot: usize) -> bool {
    if slot >= MAX_WINDOWS || WINDOWS[slot].state.load(Ordering::Acquire) == CLOSED {
        return false;
    }
    lock();
    WINDOWS[slot].state.store(MINIMIZED, Ordering::Relaxed);
    let next = highest_visible();
    ACTIVE.store(
        next.map_or(u64::MAX, |index| index as u64),
        Ordering::Release,
    );
    unlock();
    true
}

/// Restores and raises a minimized window.
pub fn restore(slot: usize) -> bool {
    if slot >= MAX_WINDOWS || WINDOWS[slot].state.load(Ordering::Acquire) == CLOSED {
        return false;
    }
    lock();
    let window = &WINDOWS[slot];
    window.state.store(OPEN, Ordering::Relaxed);
    window
        .z
        .store(NEXT_Z.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
    ACTIVE.store(slot as u64, Ordering::Release);
    unlock();
    true
}

/// Raises an open window without changing its geometry.
pub fn focus(slot: usize) -> bool {
    if slot >= MAX_WINDOWS || WINDOWS[slot].state.load(Ordering::Acquire) != OPEN {
        return false;
    }
    lock();
    WINDOWS[slot]
        .z
        .store(NEXT_Z.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
    ACTIVE.store(slot as u64, Ordering::Release);
    unlock();
    true
}

/// Updates a window's top-left position.
pub fn move_to(slot: usize, x: u64, y: u64) -> bool {
    if slot >= MAX_WINDOWS || WINDOWS[slot].state.load(Ordering::Acquire) == CLOSED {
        return false;
    }
    WINDOWS[slot].x.store(x, Ordering::Release);
    WINDOWS[slot].y.store(y, Ordering::Release);
    true
}

/// Cycles focus to the next visible window in z-order, wrapping at the top.
pub fn cycle_focus() -> Option<usize> {
    lock();
    let current = ACTIVE.load(Ordering::Relaxed);
    let current_z = if current < MAX_WINDOWS as u64
        && WINDOWS[current as usize].state.load(Ordering::Relaxed) == OPEN
    {
        WINDOWS[current as usize].z.load(Ordering::Relaxed)
    } else {
        0
    };

    let next = WINDOWS
        .iter()
        .enumerate()
        .filter(|(_, window)| window.state.load(Ordering::Relaxed) == OPEN)
        .filter(|(_, window)| window.z.load(Ordering::Relaxed) > current_z)
        .min_by_key(|(_, window)| window.z.load(Ordering::Relaxed))
        .map(|(index, _)| index)
        .or_else(|| {
            WINDOWS
                .iter()
                .enumerate()
                .filter(|(index, window)| {
                    *index as u64 != current
                        && window.state.load(Ordering::Relaxed) == OPEN
                })
                .min_by_key(|(_, window)| window.z.load(Ordering::Relaxed))
                .map(|(index, _)| index)
        });

    if let Some(slot) = next {
        WINDOWS[slot]
            .z
            .store(NEXT_Z.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
        ACTIVE.store(slot as u64, Ordering::Release);
    }
    unlock();
    next
}

/// Returns a consistent snapshot of one occupied slot.
pub fn get(slot: usize) -> Option<Window> {
    if slot >= MAX_WINDOWS {
        return None;
    }
    let window = &WINDOWS[slot];
    let state = window.state.load(Ordering::Acquire);
    if state == CLOSED {
        return None;
    }
    Some(Window {
        slot,
        app: window.app.load(Ordering::Acquire) as u8,
        x: window.x.load(Ordering::Acquire),
        y: window.y.load(Ordering::Acquire),
        minimized: state == MINIMIZED,
        active: ACTIVE.load(Ordering::Acquire) == slot as u64,
        z_order: window.z.load(Ordering::Acquire),
    })
}

/// Returns the active visible window, if one exists.
pub fn active() -> Option<Window> {
    let slot = ACTIVE.load(Ordering::Acquire);
    if slot >= MAX_WINDOWS as u64 {
        return None;
    }
    get(slot as usize)
}

/// Returns the number of occupied windows, including minimized windows.
pub fn count() -> usize {
    WINDOWS
        .iter()
        .filter(|window| window.state.load(Ordering::Acquire) != CLOSED)
        .count()
}

fn highest_visible() -> Option<usize> {
    WINDOWS
        .iter()
        .enumerate()
        .filter(|(_, window)| window.state.load(Ordering::Relaxed) == OPEN)
        .max_by_key(|(_, window)| window.z.load(Ordering::Relaxed))
        .map(|(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_have_independent_slots_and_focus() {
        let first = open(1, 20, 30).unwrap();
        let second = open(2, 60, 70).unwrap();
        assert_ne!(first, second);
        assert_eq!(count(), 2);
        assert_eq!(active().unwrap().slot, second);
        assert!(focus(first));
        assert_eq!(active().unwrap().slot, first);
        assert_eq!(get(second).unwrap().x, 60);
    }

    #[test]
    fn minimize_restore_and_close_select_visible_window() {
        let first = open(3, 10, 10).unwrap();
        let second = open(4, 40, 40).unwrap();
        assert!(minimize(second));
        assert_eq!(active().unwrap().slot, first);
        assert!(restore(second));
        assert_eq!(active().unwrap().slot, second);
        assert!(close(second));
        assert_eq!(active().unwrap().slot, first);
    }

    #[test]
    fn capacity_is_bounded_and_closed_slots_are_reused() {
        let mut slots = [0_usize; MAX_WINDOWS];
        for (index, app) in (0..MAX_WINDOWS).map(|value| (value, value as u8)) {
            slots[index] = open(app, index as u64, index as u64).unwrap();
        }
        assert_eq!(count(), MAX_WINDOWS);
        assert!(open(5, 0, 0).is_none());
        assert!(close(slots[3]));
        assert!(open(5, 90, 90).is_some());
        assert_eq!(count(), MAX_WINDOWS);
    }
}
