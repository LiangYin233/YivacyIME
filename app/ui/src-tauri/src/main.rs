#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod application;
mod candidate_geometry;
mod candidate_menu;
#[cfg(windows)]
mod candidate_native;
mod candidate_pipe;
mod candidate_window;
mod diagnostics;
mod engine_client;
mod error;
#[cfg(windows)]
mod maintenance;
mod settings;
mod ui_preferences;

#[cfg(test)]
mod tests;

use crate::application::{
    acquire_single_instance, configure_settings_backdrop, disable_candidate_dwm_transitions,
};
use crate::candidate_window::{
    CandidateState, set_candidate_snapshot_inner, set_candidate_window_visible,
    start_candidate_client,
};
use crate::settings::{PendingSettingsSection, SettingsStateStore, UiPreferencesCache};
use tauri::{Emitter, Manager, WindowEvent};
use yivacy_ipc::{CandidateSnapshot, ScreenRect};

fn preview_snapshot() -> CandidateSnapshot {
    CandidateSnapshot {
        target: None,
        revision: 0,
        generation: 0,
        selected_id: Some(1),
        visible: true,
        selectable: true,
        anchor: ScreenRect {
            left: 240,
            top: 180,
            right: 280,
            bottom: 210,
        },
        candidates: vec![
            yivacy_ipc::CandidateItem {
                id: 1,
                text: "你好".to_owned(),
                tags: Vec::new(),
                annotation: Some("preview".to_owned()),
                actionable: true,
                pinned: false,
            },
            yivacy_ipc::CandidateItem {
                id: 2,
                text: "中国".to_owned(),
                tags: Vec::new(),
                annotation: Some("preview".to_owned()),
                actionable: true,
                pinned: false,
            },
            yivacy_ipc::CandidateItem {
                id: 3,
                text: "中".to_owned(),
                tags: Vec::new(),
                annotation: Some("preview".to_owned()),
                actionable: true,
                pinned: false,
            },
        ],
    }
}

fn spawn_preview(app: tauri::AppHandle, state: CandidateState) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(750)).await;
        let main_app = app.clone();
        let _ = app.run_on_main_thread(move || {
            let _ = set_candidate_snapshot_inner(&main_app, &state, preview_snapshot());
        });
    });
}

fn main() {
    #[cfg(windows)]
    if let Some(code) = maintenance::run(&std::env::args_os().skip(1).collect::<Vec<_>>()) {
        std::process::exit(code);
    }
    diagnostics::install();
    let preview_mode = std::env::args().any(|arg| arg == "--preview");
    let settings_mode = std::env::args().any(|arg| arg == "--settings");
    let guide_mode = std::env::args().any(|arg| arg == "--guide");
    let open_target = if guide_mode {
        Some(application::SettingsWakeTarget::Guide)
    } else if settings_mode {
        Some(application::SettingsWakeTarget::Settings)
    } else {
        None
    };
    let Some(_single_instance) = acquire_single_instance(open_target.is_some()) else {
        if let Some(target) = open_target {
            let woken = application::notify_running_instance_open(target);
            log::debug!(
                "duplicate settings instance exiting window_notified={woken} target={target:?}"
            );
        } else {
            log::debug!("duplicate UI instance exiting");
        }
        return;
    };

    let mut context = tauri::generate_context!();
    context
        .config_mut()
        .app
        .windows
        .retain(|window| owns_window(open_target.is_some(), &window.label));
    let builder = tauri::Builder::default();
    let builder = if let Some(target) = open_target {
        builder
            .plugin(tauri_plugin_dialog::init())
            .manage(SettingsStateStore::default())
            .manage(PendingSettingsSection::default())
            .invoke_handler(tauri::generate_handler![
                settings::commands::settings_get_state,
                settings::commands::settings_get_recovery_state,
                settings::commands::settings_restore_config,
                settings::commands::settings_open_data_directory,
                settings::commands::settings_open_guide_link,
                settings::commands::settings_take_pending_section,
                settings::commands::settings_window_visible,
                settings::commands::settings_get_engine_status,
                settings::commands::settings_restart_engine,
                settings::commands::settings_update,
                settings::commands::settings_get_user_dictionary_page,
                settings::commands::settings_delete_user_entry,
                settings::commands::settings_clear_user_dictionary,
                settings::commands::settings_get_candidate_override_page,
                settings::commands::settings_clear_candidate_override,
                settings::commands::settings_clear_all_candidate_overrides,
                settings::commands::settings_export_user_data,
                settings::commands::settings_import_user_data,
                settings::commands::settings_get_user_context_bigram_page,
                settings::commands::settings_delete_user_context_bigram,
            ])
            .setup(move |app| {
                let window = app.get_webview_window("settings").expect("settings window");
                #[cfg(windows)]
                configure_settings_backdrop(&window);
                let settings_window = window.clone();
                window.on_window_event(move |event| {
                    if matches!(event, WindowEvent::Resized(_)) {
                        application::notify_settings_visibility(&settings_window);
                    }
                });
                let wakeup = application::install_settings_wakeup(app.handle().clone())
                    .ok_or("failed to create settings message window")?;
                app.manage(wakeup);
                application::show_settings_target(app.handle(), target).map_err(|e| e.code)?;
                Ok(())
            })
    } else {
        builder
            .manage(UiPreferencesCache::default())
            .manage(CandidateState::default())
            .invoke_handler(tauri::generate_handler![
                candidate_window::get_candidate_snapshot,
                candidate_window::candidate_content_size,
                candidate_window::candidate_timing_enabled,
                candidate_window::candidate_timing_mark,
                candidate_window::candidate_select,
                candidate_window::candidate_viewport,
                candidate_window::candidate_action,
                candidate_menu::candidate_menu_open,
                candidate_menu::candidate_menu_ready,
                candidate_menu::candidate_menu_size,
                candidate_window::candidate_finish_exit,
                settings::commands::candidate_get_ui_config,
                settings::commands::candidate_get_tags,
            ])
            .setup(move |app| {
                #[cfg(windows)]
                application::install_candidate_wakeup(app.handle())?;
                let state = app.state::<CandidateState>().inner().clone();
                if let Some(window) = app.get_webview_window("candidate") {
                    #[cfg(windows)]
                    disable_candidate_dwm_transitions(&window);

                    window.set_focusable(preview_mode)?;
                    window.set_decorations(false)?;
                    window.set_always_on_top(preview_mode)?;
                    #[cfg(windows)]
                    if !preview_mode {
                        candidate_native::observe(
                            window.hwnd()?,
                            candidate_native::Popup::Candidate,
                        )?;
                    }
                    let candidate_app = app.handle().clone();
                    let candidate_state = state.clone();
                    let candidate_win = window.clone();
                    window.on_window_event(move |event| {
                        if matches!(event, WindowEvent::ScaleFactorChanged { .. }) {
                            let limits = candidate_window::current_display_limits(
                                &candidate_win,
                                &candidate_state,
                            );
                            let _ = candidate_win.emit("candidate-display-changed", limits);
                        }
                        if let WindowEvent::CloseRequested { api, .. } = event {
                            api.prevent_close();
                            log::debug!("candidate window hidden reason=close_requested");
                            if let Some(revision) = candidate_state
                                .routing
                                .lock()
                                .ok()
                                .and_then(|mut routing| routing.hide_active_snapshot())
                            {
                                candidate_window::emit_candidate_hide(
                                    &candidate_app,
                                    &candidate_state,
                                    revision,
                                );
                            }
                        }
                    });
                }
                if let Some(window) = app.get_webview_window("candidate-menu") {
                    window.set_focusable(false)?;
                    window.set_always_on_top(preview_mode)?;
                    #[cfg(windows)]
                    if !preview_mode {
                        let candidate = app
                            .get_webview_window("candidate")
                            .ok_or("candidate window missing")?;
                        disable_candidate_dwm_transitions(&window);
                        candidate_native::set_owner(window.hwnd()?, candidate.hwnd()?)?;
                        candidate_native::observe(window.hwnd()?, candidate_native::Popup::Menu)?;
                    }
                    let menu_app = app.handle().clone();
                    window.on_window_event(move |event| {
                        if let WindowEvent::CloseRequested { api, .. } = event {
                            api.prevent_close();
                            candidate_menu::hide(&menu_app);
                        }
                    });
                }
                if preview_mode {
                    spawn_preview(app.handle().clone(), state.clone());
                } else if let Some(window) = app.get_webview_window("candidate") {
                    set_candidate_window_visible(&window, false)?;
                }
                if !preview_mode {
                    start_candidate_client(app.handle().clone(), state);
                }
                Ok(())
            })
    };
    builder.run(context).expect("error while running Yivacy UI");
}

fn owns_window(settings: bool, label: &str) -> bool {
    if settings {
        label == "settings"
    } else {
        matches!(label, "candidate" | "candidate-menu")
    }
}
