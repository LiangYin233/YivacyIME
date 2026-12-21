//! Native application windows and single-instance startup.

use crate::diagnostics::ui_debug;
use crate::error::UiError;
use tauri::window::{Effect, EffectsBuilder};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

#[cfg(windows)]
pub(crate) fn configure_settings_backdrop(window: &WebviewWindow) {
    let effects = EffectsBuilder::new().effect(Effect::Acrylic).build();
    if let Err(error) = window.set_effects(effects) {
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
pub(crate) fn acquire_single_instance(settings: bool) -> Option<yivacy_winpipe::ProcessMutex> {
    yivacy_winpipe::ProcessMutex::acquire(if settings {
        yivacy_winpipe::SETTINGS_MUTEX_NAME
    } else {
        yivacy_winpipe::UI_MUTEX_NAME
    })
    .ok()
    .flatten()
}

#[cfg(not(windows))]
pub(crate) fn acquire_single_instance(_: bool) -> Option<()> {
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
    notify_settings_visibility(&window);
    #[cfg(windows)]
    bring_window_to_foreground(&window);
    let _ = window.set_focus();
    Ok(())
}

pub(crate) fn settings_window_visible(window: &WebviewWindow) -> bool {
    window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(true)
}

pub(crate) fn notify_settings_visibility(window: &WebviewWindow) {
    use std::sync::atomic::{AtomicBool, Ordering};

    // A singleton, initially hidden window. Only minimize/restore changes visibility on resize.
    static VISIBLE: AtomicBool = AtomicBool::new(false);
    let visible = settings_window_visible(window);
    if VISIBLE.swap(visible, Ordering::Relaxed) != visible {
        let _ = window.emit_to("settings", "settings-visibility", visible);
    }
}

#[cfg(windows)]
fn bring_window_to_foreground(window: &WebviewWindow) {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, BringWindowToTop, GetForegroundWindow, SetForegroundWindow,
        SetWindowPos, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    };

    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    // SAFETY: `hwnd` is a valid top-level window handle returned by Tauri for the settings window.
    unsafe {
        let _ = AllowSetForegroundWindow(GetCurrentProcessId());
        let _ = BringWindowToTop(hwnd);
        if SetForegroundWindow(hwnd).as_bool() {
            return;
        }
        if GetForegroundWindow() != hwnd {
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
            let _ = BringWindowToTop(hwnd);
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
        SetWindowLongPtrW, GWLP_USERDATA, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
        WM_CLOSE, WM_NCDESTROY, WNDCLASSW,
    };

    const CLASS_NAME: &str = "YivacyUiWakeV1";
    const WM_UI_SIGNAL: u32 = WM_APP + 1;
    const CANDIDATE_CLASS: &str = "YivacyCandidateWake";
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

    #[derive(Debug, PartialEq)]
    pub(super) enum Signal {
        Open(SettingsWakeTarget),
        Reload,
        Stop,
    }

    pub(super) const RELOAD: usize = 2;
    pub(super) const STOP: usize = 3;

    fn decode_signal(raw: usize) -> Option<Signal> {
        match raw {
            WAKE_TARGET_SETTINGS => Some(Signal::Open(SettingsWakeTarget::Settings)),
            WAKE_TARGET_GUIDE => Some(Signal::Open(SettingsWakeTarget::Guide)),
            RELOAD => Some(Signal::Reload),
            STOP => Some(Signal::Stop),
            _ => None,
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    struct WakeupState(Box<dyn Fn(Signal)>);

    /// Message-only window owned by the Tauri main thread.
    pub(crate) struct MessageWindow {
        window_raw: isize,
    }

    impl MessageWindow {
        pub(super) fn create_with_class(
            class_name: &str,
            callback: impl Fn(Signal) + 'static,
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

    impl Drop for MessageWindow {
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
            if message == WM_UI_SIGNAL {
                let Some(signal) = decode_signal(wparam.0) else {
                    return LRESULT(0);
                };
                // SAFETY: reading the `WakeupState` pointer installed on this thread before `WM_NCDESTROY`.
                let state =
                    unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const WakeupState;
                if let Some(state) = unsafe { state.as_ref() } {
                    (state.0)(signal);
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

    pub(super) fn install(app: AppHandle) -> Option<MessageWindow> {
        MessageWindow::create_with_class(CLASS_NAME, move |signal| match signal {
            Signal::Open(target) => {
                if let Err(error) = show_settings_target(&app, target) {
                    ui_debug(&format!("settings wakeup show failed {}", error.code));
                }
            }
            Signal::Stop => app.exit(0),
            Signal::Reload => {}
        })
    }

    pub(super) fn candidate(callback: impl Fn() + 'static) -> Option<MessageWindow> {
        MessageWindow::create_with_class(CANDIDATE_CLASS, move |signal| {
            if signal == Signal::Reload {
                callback();
            }
        })
    }

    pub(super) fn find(class_name: &str) -> Option<(HWND, u32)> {
        let class = wide(class_name);
        // SAFETY: class is NUL-terminated and lives through the lookup.
        let hwnd = unsafe {
            FindWindowExW(
                Some(HWND_MESSAGE),
                None,
                PCWSTR(class.as_ptr()),
                PCWSTR::null(),
            )
        }
        .ok()?;
        let mut pid = 0;
        // SAFETY: pid points to writable storage.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        Some((hwnd, pid))
    }

    pub(super) fn post(hwnd: HWND, value: usize) -> bool {
        // SAFETY: the message contains an integer only, with no borrowed data.
        unsafe { PostMessageW(Some(hwnd), WM_UI_SIGNAL, WPARAM(value), LPARAM(0)) }.is_ok()
    }

    pub(super) fn reload() {
        if let Some((hwnd, _)) = find(CANDIDATE_CLASS) {
            if !post(hwnd, RELOAD) {
                ui_debug("candidate preferences notification failed");
            }
        }
    }

    pub(crate) fn stop_settings(pid: u32) {
        if let Some((hwnd, owner)) = find(CLASS_NAME) {
            if owner == pid {
                post(hwnd, STOP);
            }
        }
    }

    pub(super) fn notify_window(
        class_name: &str,
        target: SettingsWakeTarget,
        timeout: Duration,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some((hwnd, pid)) = find(class_name) {
                // SAFETY: pid identifies the owner of the settings window.
                let _ = unsafe { AllowSetForegroundWindow(pid) };
                if post(hwnd, encode_target(target)) {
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
pub(crate) use wakeup::{stop_settings, MessageWindow};

#[cfg(not(windows))]
pub(crate) struct MessageWindow;

pub(crate) fn install_settings_wakeup(app: AppHandle) -> Option<MessageWindow> {
    #[cfg(windows)]
    {
        wakeup::install(app)
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Some(MessageWindow)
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

pub(crate) fn launch_settings(argument: &str) {
    if let Err(error) = std::env::current_exe()
        .and_then(|exe| std::process::Command::new(exe).arg(argument).spawn())
    {
        ui_debug(&format!("settings launch failed: {error}"));
    }
}

pub(crate) fn notify_preferences_changed() {
    #[cfg(windows)]
    wakeup::reload();
}

#[cfg(windows)]
pub(crate) fn install_candidate_wakeup(app: &AppHandle) -> Result<(), &'static str> {
    let handle = app.clone();
    let window = wakeup::candidate(move || reload_preferences(&handle))
        .ok_or("failed to create candidate message window")?;
    app.manage(window);
    // Read after registration so a save during startup cannot be missed.
    reload_preferences(app);
    Ok(())
}

#[cfg(windows)]
fn reload_preferences(app: &AppHandle) {
    let store = app.state::<crate::settings::SettingsStateStore>();
    let Some((previous, next)) = store.reload_ui_preferences() else {
        return;
    };
    if previous.candidate_ui != next.candidate_ui {
        let _ = app.emit("candidate-ui-changed", &next.candidate_ui);
    }
    if previous.candidate_tags != next.candidate_tags {
        let _ = app.emit("candidate-tags-changed", &next.candidate_tags);
    }
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(application);
}
