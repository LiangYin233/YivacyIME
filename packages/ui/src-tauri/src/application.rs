//! Native application windows and single-instance startup.

use crate::diagnostics::ui_debug;
use crate::error::UiError;
use tauri::window::{Effect, EffectsBuilder};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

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
pub(crate) fn acquire_single_instance() -> Option<yivacy_winpipe::ProcessMutex> {
    yivacy_winpipe::ProcessMutex::acquire(yivacy_winpipe::UI_MUTEX_NAME)
        .ok()
        .flatten()
}

#[cfg(not(windows))]
pub(crate) fn acquire_single_instance() -> Option<()> {
    Some(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SettingsWakeTarget {
    Settings,
    Guide,
}

impl SettingsWakeTarget {
    pub(crate) fn initial_section(self) -> Option<&'static str> {
        match self {
            Self::Settings => None,
            Self::Guide => Some("guide"),
        }
    }
}

pub(crate) fn show_settings_target(
    app: &AppHandle,
    target: SettingsWakeTarget,
) -> Result<(), UiError> {
    if let Some(section) = target.initial_section() {
        app.state::<crate::settings::PendingSettingsSection>()
            .set(section);
        let _ = app.emit_to("settings", "settings-navigate", section);
    }
    show_settings_window(app)
}

pub(crate) fn show_settings_window(app: &AppHandle) -> Result<(), UiError> {
    let window = app
        .get_webview_window("settings")
        .ok_or_else(|| UiError::new("settings_window_missing"))?;
    let _ = window.unminimize();
    window
        .show()
        .map_err(|_| UiError::new("settings_show_failed"))?;
    #[cfg(windows)]
    bring_window_to_foreground(&window);
    let _ = window.set_focus();
    Ok(())
}

#[cfg(windows)]
fn bring_window_to_foreground(window: &WebviewWindow) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
        SetWindowPos, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    };

    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    // SAFETY: `hwnd` is a valid top-level window handle returned by Tauri for the settings window.
    unsafe {
        let _ = BringWindowToTop(hwnd);
        if SetForegroundWindow(hwnd).as_bool() {
            return;
        }
        let foreground = GetForegroundWindow();
        let fg_thread = if !foreground.is_invalid() && foreground != hwnd {
            GetWindowThreadProcessId(foreground, None)
        } else {
            0
        };
        let cur_thread = GetCurrentThreadId();
        if fg_thread != 0
            && fg_thread != cur_thread
            && AttachThreadInput(cur_thread, fg_thread, true).as_bool()
        {
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            let _ = AttachThreadInput(cur_thread, fg_thread, false);
        }
        if GetForegroundWindow() != hwnd {
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

#[cfg(windows)]
mod wakeup {
    use super::{show_settings_target, ui_debug, SettingsWakeTarget};
    use std::time::{Duration, Instant};
    use tauri::AppHandle;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowExW,
        GetWindowLongPtrW, GetWindowThreadProcessId, PostMessageW, RegisterClassW,
        SetWindowLongPtrW, ASFW_ANY, GWLP_USERDATA, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        WM_APP, WM_CLOSE, WM_NCDESTROY, WNDCLASSW,
    };

    const CLASS_NAME: &str = "YivacyUiWakeV1";
    const WM_WAKE_SETTINGS: u32 = WM_APP + 1;
    const WAKE_TARGET_SETTINGS: usize = 0;
    const WAKE_TARGET_GUIDE: usize = 1;
    const POLL_TIMEOUT: Duration = Duration::from_millis(2_000);
    const POLL_INTERVAL: Duration = Duration::from_millis(20);

    fn encode_target(target: SettingsWakeTarget) -> usize {
        match target {
            SettingsWakeTarget::Settings => WAKE_TARGET_SETTINGS,
            SettingsWakeTarget::Guide => WAKE_TARGET_GUIDE,
        }
    }

    fn decode_target(raw: usize) -> SettingsWakeTarget {
        if raw == WAKE_TARGET_GUIDE {
            SettingsWakeTarget::Guide
        } else {
            SettingsWakeTarget::Settings
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    struct WakeupState(Box<dyn Fn(SettingsWakeTarget)>);

    /// Message-only window owned by the Tauri main thread to wake settings from a secondary launch.
    pub(crate) struct SettingsWakeup {
        window_raw: isize,
    }

    impl SettingsWakeup {
        pub(super) fn create_with_class(
            class_name: &str,
            callback: impl Fn(SettingsWakeTarget) + 'static,
        ) -> Option<Self> {
            let class_wide = wide(class_name);
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                lpszClassName: PCWSTR(class_wide.as_ptr()),
                ..Default::default()
            };
            // SAFETY: `class_wide` is NUL-terminated for `RegisterClassW`.
            let registered = unsafe { RegisterClassW(&class) };
            if registered == 0 && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
                return None;
            }
            let state = Box::into_raw(Box::new(WakeupState(Box::new(callback))));
            // SAFETY: creating a message-only window on the current thread with no external pointers.
            let Ok(window) = (unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR(class_wide.as_ptr()),
                    PCWSTR::null(),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                )
            }) else {
                // SAFETY: `state` was just allocated and ownership did not transfer.
                unsafe { drop(Box::from_raw(state)) };
                return None;
            };
            // SAFETY: `window` was just created on this thread and `state` stays valid until `WM_NCDESTROY`.
            unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, state as isize) };
            if unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } != state as isize {
                // SAFETY: rollback after failed user-data write; `WM_NCDESTROY` will see 0 in `GWLP_USERDATA`.
                unsafe {
                    let _ = DestroyWindow(window);
                    drop(Box::from_raw(state));
                }
                return None;
            }
            Some(Self {
                window_raw: window.0 as isize,
            })
        }

        #[cfg(test)]
        pub(super) fn hwnd_raw(&self) -> isize {
            self.window_raw
        }
    }

    impl Drop for SettingsWakeup {
        fn drop(&mut self) {
            if self.window_raw == 0 {
                return;
            }
            let hwnd = HWND(self.window_raw as *mut std::ffi::c_void);
            // SAFETY: `PostMessageW(WM_CLOSE)` is thread-safe and lets the creating thread destroy the window.
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }

    unsafe extern "system" fn window_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if message == WM_WAKE_SETTINGS {
                let target = decode_target(wparam.0);
                // SAFETY: reading the `WakeupState` pointer installed on this thread before `WM_NCDESTROY`.
                let state =
                    unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const WakeupState;
                if let Some(state) = unsafe { state.as_ref() } {
                    (state.0)(target);
                }
                return LRESULT(0);
            }
            if message == WM_NCDESTROY {
                // SAFETY: clear user-data slot first and reclaim the `Box<WakeupState>` once on teardown.
                let state = unsafe {
                    let ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut WakeupState;
                    SetWindowLongPtrW(window, GWLP_USERDATA, 0);
                    ptr
                };
                if !state.is_null() {
                    // SAFETY: `state` was created with `Box::into_raw` when creating this window.
                    unsafe { drop(Box::from_raw(state)) };
                }
            }
            // SAFETY: forwarding unhandled messages to `DefWindowProcW` for this window.
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }));
        match result {
            Ok(value) => value,
            Err(_) => {
                ui_debug("panic in settings wakeup window proc");
                // SAFETY: default fallback return after catching an unwind.
                unsafe { DefWindowProcW(window, message, wparam, lparam) }
            }
        }
    }

    pub(super) fn install(app: AppHandle) -> Option<SettingsWakeup> {
        SettingsWakeup::create_with_class(CLASS_NAME, move |target| {
            if let Err(error) = show_settings_target(&app, target) {
                ui_debug(&format!("settings wakeup show failed {}", error.code));
            }
        })
    }

    pub(super) fn notify_window(
        class_name: &str,
        target: SettingsWakeTarget,
        timeout: Duration,
    ) -> bool {
        let class_wide = wide(class_name);
        let deadline = Instant::now() + timeout;
        let encoded = WPARAM(encode_target(target));
        loop {
            // SAFETY: `class_wide` is NUL-terminated for `FindWindowExW`.
            if let Ok(hwnd) = unsafe {
                FindWindowExW(
                    Some(HWND_MESSAGE),
                    None,
                    PCWSTR(class_wide.as_ptr()),
                    PCWSTR::null(),
                )
            } {
                let mut pid = 0u32;
                // SAFETY: `hwnd` was returned by `FindWindowExW`.
                unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
                // SAFETY: granting foreground rights to the owning UI process (or any process if pid is 0).
                let _ = unsafe { AllowSetForegroundWindow(if pid != 0 { pid } else { ASFW_ANY }) };
                // SAFETY: posting a target-tagged wake notification to the owning message-only window.
                if unsafe { PostMessageW(Some(hwnd), WM_WAKE_SETTINGS, encoded, LPARAM(0)) }.is_ok()
                {
                    return true;
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    pub(super) fn notify_running_instance(target: SettingsWakeTarget) -> bool {
        notify_window(CLASS_NAME, target, POLL_TIMEOUT)
    }
}

#[cfg(windows)]
pub(crate) use wakeup::SettingsWakeup;

#[cfg(not(windows))]
pub(crate) struct SettingsWakeup;

pub(crate) fn install_settings_wakeup(app: AppHandle) -> Option<SettingsWakeup> {
    #[cfg(windows)]
    {
        wakeup::install(app)
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Some(SettingsWakeup)
    }
}

pub(crate) fn notify_running_instance_open(target: SettingsWakeTarget) -> bool {
    #[cfg(windows)]
    {
        wakeup::notify_running_instance(target)
    }
    #[cfg(not(windows))]
    {
        let _ = target;
        false
    }
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(application);
}
