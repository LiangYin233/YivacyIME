//! Native application windows and single-instance startup.

use crate::error::UiError;
use tauri::window::{Effect, EffectsBuilder};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

#[cfg(windows)]
pub(crate) fn configure_settings_backdrop(window: &WebviewWindow) {
    let effects = EffectsBuilder::new().effect(Effect::Acrylic).build();
    if let Err(error) = window.set_effects(effects) {
        log::debug!("settings backdrop could not be applied: {error}");
    }
}

pub(crate) fn apply_settings_window_theme(
    window: &WebviewWindow,
    theme: crate::ui_preferences::SettingsTheme,
) {
    use tauri::Theme;

    let native = match theme {
        crate::ui_preferences::SettingsTheme::System => None,
        crate::ui_preferences::SettingsTheme::Light => Some(Theme::Light),
        crate::ui_preferences::SettingsTheme::Dark => Some(Theme::Dark),
    };
    if let Err(error) = window.set_theme(native) {
        log::debug!("settings window theme could not be applied: {error}");
    }
}

#[cfg(windows)]
pub(crate) fn disable_candidate_dwm_transitions(window: &WebviewWindow) {
    use windows::Win32::Graphics::Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute};

    let hwnd = match window.hwnd() {
        Ok(hwnd) => hwnd,
        Err(error) => {
            log::debug!("candidate DWM transitions could not be disabled: {error}");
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
        log::debug!("candidate DWM transitions could not be disabled: {error}");
    } else {
        log::debug!("candidate DWM transitions disabled");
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
    #[cfg(windows)]
    bring_window_to_foreground(&window);
    let _ = window.set_focus();
    Ok(())
}

#[cfg(windows)]
fn bring_window_to_foreground(window: &WebviewWindow) {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, BringWindowToTop, GetForegroundWindow, HWND_NOTOPMOST,
        HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowPos,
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
    use super::{SettingsWakeTarget, show_settings_target};
    use std::time::{Duration, Instant};
    use tauri::AppHandle;
    use yivacy_winpipe::message_window::MessageWindow;
    pub(super) use yivacy_winpipe::message_window::find_message_window;

    const CLASS_NAME: &str = "YivacyUiWakeV1";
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
        Stop,
    }

    pub(super) const STOP: usize = 2;

    fn decode_signal(raw: usize) -> Option<Signal> {
        match raw {
            WAKE_TARGET_SETTINGS => Some(Signal::Open(SettingsWakeTarget::Settings)),
            WAKE_TARGET_GUIDE => Some(Signal::Open(SettingsWakeTarget::Guide)),
            STOP => Some(Signal::Stop),
            _ => None,
        }
    }

    pub(super) fn create_signal_window(
        class_name: &str,
        callback: impl Fn(Signal) + 'static,
    ) -> Option<MessageWindow> {
        MessageWindow::create(class_name, move |raw| {
            if let Some(signal) = decode_signal(raw) {
                callback(signal);
            }
        })
    }

    pub(super) fn install(app: AppHandle) -> Option<MessageWindow> {
        create_signal_window(CLASS_NAME, move |signal| match signal {
            Signal::Open(target) => {
                if let Err(error) = show_settings_target(&app, target) {
                    log::debug!(
                        "failed to show existing settings window code={}",
                        error.code
                    );
                }
            }
            Signal::Stop => app.exit(0),
        })
    }

    pub(crate) fn stop_settings(pid: u32) {
        if let Some(poster) = find_message_window(CLASS_NAME)
            && poster.process_id() == pid
        {
            poster.post(STOP);
        }
    }

    pub(super) fn notify_window(
        class_name: &str,
        target: SettingsWakeTarget,
        timeout: Duration,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(poster) = find_message_window(class_name) {
                poster.allow_set_foreground();
                if poster.post(encode_target(target)) {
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
pub(crate) use wakeup::stop_settings;
#[cfg(windows)]
pub(crate) use yivacy_winpipe::message_window::MessageWindow;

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
        log::error!("failed to start settings: {error}");
    }
}

pub(crate) fn notify_preferences_changed() {
    #[cfg(windows)]
    {
        let result = crate::engine_client::exchange_ack(
            &yivacy_ipc::engine::EngineRequest::ReloadUiPreferences,
            crate::engine_client::DEFAULT_EXCHANGE_TIMEOUT,
            "reload_ui_preferences",
        );
        if let Err(error) = result
            && !crate::engine_client::is_engine_offline(&error)
        {
            log::warn!(
                "failed to relay preference reload over engine pipe code={}",
                error.code
            );
        }
    }
}

#[cfg(windows)]
pub(crate) fn reload_preferences(app: &AppHandle) {
    let cache = app.state::<crate::settings::UiPreferencesCache>();
    let Some(next) = cache.reload() else {
        return;
    };
    let _ = app.emit("candidate-preferences-changed", &next);
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(application);
}
