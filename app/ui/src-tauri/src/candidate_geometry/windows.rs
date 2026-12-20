use crate::error::UiError;
use tauri::{PhysicalPosition, PhysicalSize, WebviewWindow};

/// Moves and resizes a popup without activating it.
pub(crate) fn apply_popup_geometry(
    window: &WebviewWindow,
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
) -> Result<(), UiError> {
    use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};

    let hwnd = window
        .hwnd()
        .map_err(|_| UiError::new("candidate_geometry_failed"))?;
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            position.x,
            position.y,
            size.width as i32,
            size.height as i32,
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
    }
    .map_err(|_| UiError::new("candidate_geometry_failed"))
}
