//! Lightweight pointer polling to dismiss the open candidate menu without hooks.

use crate::candidate_native::{self, Popup};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tauri::WebviewWindow;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VIRTUAL_KEY, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, IsWindowVisible, PostMessageW, WM_CLOSE,
};

/// Polling cadence while the candidate menu is visible.
const POLL_INTERVAL: Duration = Duration::from_millis(10);
/// How long the pointer may rest outside both popups before the menu closes.
const OUTSIDE_GRACE: Duration = Duration::from_millis(500);

const MOUSE_BUTTONS: [VIRTUAL_KEY; 5] =
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2];

/// Bumped on every open or close to cancel any prior watcher task.
static GENERATION: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug)]
struct DismissWatcher {
    previous_buttons: u8,
    outside_since: Option<Instant>,
}

impl DismissWatcher {
    fn new(initial_buttons: u8) -> Self {
        Self {
            previous_buttons: initial_buttons,
            outside_since: None,
        }
    }

    fn poll(&mut self, buttons: u8, inside: bool, now: Instant) -> bool {
        let fresh_press = (buttons & !self.previous_buttons) != 0;
        self.previous_buttons = buttons;
        if fresh_press && !inside {
            return true;
        }
        if inside {
            self.outside_since = None;
            return false;
        }
        let since = *self.outside_since.get_or_insert(now);
        now.saturating_duration_since(since) >= OUTSIDE_GRACE
    }
}

/// Watches for an outside click or pointer rest that dismisses the open menu.
///
/// Polls `GetAsyncKeyState` and `GetCursorPos` while open so outside clicks work
/// across elevated hosts (UIPI) without installing a global input hook.
pub(super) fn watch(menu: &WebviewWindow, candidate: &WebviewWindow) {
    let (Ok(menu_hwnd), Ok(candidate_hwnd)) = (menu.hwnd(), candidate.hwnd()) else {
        return;
    };
    let menu_raw = menu_hwnd.0 as isize;
    let candidate_raw = candidate_hwnd.0 as isize;
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    let mut watcher = DismissWatcher::new(pressed_buttons());
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(POLL_INTERVAL).await;
            if GENERATION.load(Ordering::Relaxed) != generation {
                return;
            }
            let menu_hwnd = HWND(menu_raw as *mut std::ffi::c_void);
            // SAFETY: both popup HWNDs are created once at UI startup and live until exit.
            if !unsafe { IsWindowVisible(menu_hwnd).as_bool() } {
                return;
            }
            let buttons = pressed_buttons();
            let Some(point) = cursor_position() else {
                watcher.previous_buttons = buttons;
                continue;
            };
            let candidate_hwnd = HWND(candidate_raw as *mut std::ffi::c_void);
            let inside = over_popups(menu_hwnd, candidate_hwnd, point);
            if watcher.poll(buttons, inside, Instant::now()) {
                close_menu(menu_hwnd);
                return;
            }
        }
    });
}

pub(super) fn unwatch() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

fn pressed_buttons() -> u8 {
    let mut mask = 0u8;
    for (bit, vk) in MOUSE_BUTTONS.into_iter().enumerate() {
        // SAFETY: querying instantaneous physical mouse button state has no side effects.
        if unsafe { GetAsyncKeyState(i32::from(vk.0)) } < 0 {
            mask |= 1 << bit;
        }
    }
    mask
}

fn cursor_position() -> Option<POINT> {
    let mut point = POINT::default();
    // SAFETY: writes screen coordinates into a valid stack `POINT`.
    unsafe { GetCursorPos(&mut point) }.ok().map(|()| point)
}

fn over_popups(menu: HWND, candidate: HWND, point: POINT) -> bool {
    candidate_native::hit_visible_surface(menu, Popup::Menu, point)
        || candidate_native::hit_visible_surface(candidate, Popup::Candidate, point)
}

fn close_menu(menu: HWND) {
    // SAFETY: posting `WM_CLOSE` to our own menu window turns into a clean hide.
    let _ = unsafe { PostMessageW(Some(menu), WM_CLOSE, WPARAM(0), LPARAM(0)) };
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(outside_click);
}
