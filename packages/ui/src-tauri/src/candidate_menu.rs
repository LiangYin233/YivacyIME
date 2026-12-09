//! Standalone right-click menu for candidate actions.
//!
//! The candidate window is exactly as large as its measured page, so the menu
//! lives in its own non-focusable window that follows the pointer. It never
//! takes focus: an outside click is observed with a low-level mouse hook
//! instead of a focus change, and the click still reaches the host application.

use crate::candidate_geometry::{apply_popup_position, popup_position};
use crate::error::UiError;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

const MENU_WINDOW_LABEL: &str = "candidate-menu";
const MENU_EVENT: &str = "candidate-menu-open";

/// The candidate the open menu acts on.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct CandidateMenuTarget {
    pub(crate) candidate_id: u32,
    pub(crate) text: String,
    pub(crate) snapshot_revision: u64,
    pub(crate) actionable: bool,
}

fn menu_window(app: &AppHandle) -> Result<WebviewWindow, UiError> {
    app.get_webview_window(MENU_WINDOW_LABEL)
        .ok_or_else(|| UiError::new("candidate_menu_window_missing"))
}

/// Opens the menu at the pointer with the candidate it was opened on.
#[tauri::command]
pub(crate) fn candidate_menu_open(
    app: AppHandle,
    target: CandidateMenuTarget,
) -> Result<(), UiError> {
    let window = menu_window(&app)?;
    let cursor = window
        .cursor_position()
        .map_err(|_| UiError::new("candidate_menu_cursor_failed"))?;
    let size = window
        .outer_size()
        .map_err(|_| UiError::new("candidate_menu_size_failed"))?;
    let point = (cursor.x.round() as i32, cursor.y.round() as i32);
    apply_popup_position(&window, popup_position(&window, point, size)?)?;
    app.emit_to(MENU_WINDOW_LABEL, MENU_EVENT, &target)
        .map_err(|_| UiError::new("candidate_menu_emit_failed"))?;
    window
        .show()
        .map_err(|_| UiError::new("candidate_menu_show_failed"))?;
    #[cfg(windows)]
    outside_click::watch(&window);
    Ok(())
}

/// Hides the menu and stops watching for the click that dismisses it.
pub(crate) fn hide(app: &AppHandle) {
    if let Ok(window) = menu_window(app) {
        if window.is_visible().unwrap_or(false) {
            let _ = window.hide();
        }
    }
    #[cfg(windows)]
    outside_click::unwatch();
}

#[cfg(windows)]
mod outside_click {
    use std::sync::atomic::{AtomicIsize, Ordering};
    use tauri::WebviewWindow;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetWindowRect, PostMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK,
        MSLLHOOKSTRUCT, WH_MOUSE_LL, WM_CLOSE, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_RBUTTONDOWN,
        WM_XBUTTONDOWN,
    };

    /// Raw menu window handle while the menu is open.
    static MENU_HWND: AtomicIsize = AtomicIsize::new(0);
    /// Raw hook handle while the hook is installed.
    static HOOK: AtomicIsize = AtomicIsize::new(0);

    /// Watches for the next button press outside the menu window.
    ///
    /// The hook belongs to the thread that installs it, which is the main
    /// thread for every caller.
    pub(super) fn watch(window: &WebviewWindow) {
        let Ok(hwnd) = window.hwnd() else {
            return;
        };
        MENU_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
        if HOOK.load(Ordering::Relaxed) != 0 {
            return;
        }
        // SAFETY: `hook_proc` matches `HOOKPROC` and the calling thread runs the
        // Tauri message loop that dispatches low-level mouse events.
        if let Ok(hook) = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), None, 0) } {
            HOOK.store(hook.0 as isize, Ordering::Relaxed);
        }
    }

    pub(super) fn unwatch() {
        MENU_HWND.store(0, Ordering::Relaxed);
        let raw = HOOK.swap(0, Ordering::Relaxed);
        if raw != 0 {
            // SAFETY: the handle was returned by `SetWindowsHookExW` on this thread.
            let _ = unsafe { UnhookWindowsHookEx(HHOOK(raw as *mut std::ffi::c_void)) };
        }
    }

    fn is_button_down(message: u32) -> bool {
        matches!(
            message,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        )
    }

    fn contains(rect: RECT, point: POINT) -> bool {
        point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
    }

    unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let raw = MENU_HWND.load(Ordering::Relaxed);
        if code >= 0 && raw != 0 && is_button_down(wparam.0 as u32) {
            let hwnd = HWND(raw as *mut std::ffi::c_void);
            let mut rect = RECT::default();
            // SAFETY: `lparam` points at the `MSLLHOOKSTRUCT` the system passes
            // for `WH_MOUSE_LL`, and `hwnd` is the open menu window.
            let outside = unsafe {
                let point = (*(lparam.0 as *const MSLLHOOKSTRUCT)).pt;
                GetWindowRect(hwnd, &mut rect).is_ok() && !contains(rect, point)
            };
            if outside {
                // SAFETY: posting `WM_CLOSE` to a live window handle; the menu
                // window turns it into its own hide.
                let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
        }
        // SAFETY: forwarding the event to the rest of the hook chain.
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }
}
