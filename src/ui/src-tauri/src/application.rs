//! Native application windows and single-instance startup.

use crate::diagnostics::ui_debug;
use crate::error::UiError;
use tauri::window::{Effect, EffectsBuilder};
use tauri::{AppHandle, Manager, WebviewWindow};

#[cfg(windows)]
pub(crate) fn configure_settings_backdrop(window: &WebviewWindow) {
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    let status = unsafe { RtlGetVersion(&mut version) };
    let effect = if status.0 == 0 && version.dwBuildNumber >= 22_000 {
        Effect::Mica
    } else {
        Effect::Acrylic
    };

    if let Err(error) = window.set_effects(EffectsBuilder::new().effect(effect).build()) {
        ui_debug(&format!("settings backdrop could not be applied: {error}"));
    }
}

#[cfg(windows)]
pub(crate) fn disable_candidate_dwm_transitions(window: &WebviewWindow) {
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED};

    let hwnd = match window.hwnd() {
        Ok(hwnd) => hwnd,
        Err(error) => {
            ui_debug(&format!(
                "candidate DWM transitions could not be disabled: {error}"
            ));
            return;
        }
    };
    let disabled = 1i32;
    let result = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&disabled as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        )
    };
    if let Err(error) = result {
        ui_debug(&format!(
            "candidate DWM transitions could not be disabled: {error}"
        ));
    } else {
        ui_debug("candidate DWM transitions disabled");
    }
}

#[cfg(windows)]
pub(crate) fn acquire_single_instance() -> Option<windows::Win32::Foundation::HANDLE> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    let name: Vec<u16> = "Local\\YivacyIME-UI\0".encode_utf16().collect();
    let handle = unsafe { CreateMutexW(None, true, PCWSTR(name.as_ptr())) }.ok()?;
    if unsafe { windows::Win32::Foundation::GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return None;
    }
    Some(handle)
}

#[cfg(not(windows))]
pub(crate) fn acquire_single_instance() -> Option<()> {
    Some(())
}

pub(crate) fn show_settings_window(app: &AppHandle) -> Result<(), UiError> {
    let window = app
        .get_webview_window("settings")
        .ok_or_else(|| UiError::new("settings_window_missing"))?;
    window
        .show()
        .map_err(|_| UiError::new("settings_show_failed"))?;
    window
        .set_focus()
        .map_err(|_| UiError::new("settings_focus_failed"))
}

#[tauri::command]
pub(crate) fn open_settings(app: AppHandle) -> Result<(), UiError> {
    show_settings_window(&app)
}
