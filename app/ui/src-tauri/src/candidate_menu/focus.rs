use super::{CANDIDATE_WINDOW_LABEL, MENU_WINDOW_LABEL};
use crate::error::UiError;
use std::sync::atomic::{AtomicIsize, Ordering};
use tauri::{AppHandle, Manager, WebviewWindow};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SW_SHOWNOACTIVATE, SetForegroundWindow,
    ShowWindow,
};

/// Last foreground window owned by another process, recorded while the user types.
static HOST_WINDOW: AtomicIsize = AtomicIsize::new(0);

fn foreground() -> HWND {
    // SAFETY: reading the system foreground window has no preconditions.
    unsafe { GetForegroundWindow() }
}

fn is_own(window: HWND) -> bool {
    if window.0.is_null() {
        return false;
    }
    let mut process = 0u32;
    // SAFETY: `window` is a window handle returned by the system.
    unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
    // SAFETY: reading the current process id has no preconditions.
    process == unsafe { GetCurrentProcessId() }
}

/// True for the two popups that a menu opening can activate, so the
/// settings window keeps the focus it was given on purpose.
fn is_candidate_surface(app: &AppHandle, window: HWND) -> bool {
    [MENU_WINDOW_LABEL, CANDIDATE_WINDOW_LABEL]
        .into_iter()
        .filter_map(|label| app.get_webview_window(label))
        .filter_map(|surface| surface.hwnd().ok())
        .any(|surface| surface == window)
}

pub(super) fn record_host_window() {
    let current = foreground();
    if !is_own(current) {
        HOST_WINDOW.store(current.0 as isize, Ordering::Relaxed);
    }
}

/// Shows the menu and gives focus back to the host when a popup took it.
pub(super) fn show_without_stealing_focus(
    app: &AppHandle,
    window: &WebviewWindow,
) -> Result<(), UiError> {
    let menu = window
        .hwnd()
        .map_err(|_| UiError::new("candidate_menu_show_failed"))?;
    window
        .show()
        .map_err(|_| UiError::new("candidate_menu_show_failed"))?;
    // SAFETY: `menu` is this process's menu window and the call only changes its visibility.
    unsafe {
        let _ = ShowWindow(menu, SW_SHOWNOACTIVATE);
    }
    restore_host_window(app);
    Ok(())
}

/// Returns focus to the host only when a candidate surface holds it.
pub(super) fn restore_host_window(app: &AppHandle) {
    let current = foreground();
    if !is_candidate_surface(app, current) {
        return;
    }
    let raw = HOST_WINDOW.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    // SAFETY: `raw` is a window handle recorded from the system foreground window.
    unsafe {
        let _ = SetForegroundWindow(HWND(raw as *mut std::ffi::c_void));
    }
}
