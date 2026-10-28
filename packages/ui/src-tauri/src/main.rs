#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod application;
mod candidate_geometry;
mod candidate_pipe;
mod candidate_window;
mod diagnostics;
mod engine_client;
mod error;
mod settings;
mod ui_preferences;

use crate::application::{
    acquire_single_instance, configure_settings_backdrop, disable_candidate_dwm_transitions,
};
use crate::candidate_window::{
    schedule_candidate_window_hide, set_candidate_snapshot_inner, set_candidate_window_visible,
    start_candidate_server, CandidateState,
};
use crate::diagnostics::ui_debug;
use crate::settings::SettingsStateStore;
use tauri::{Emitter, Manager, WindowEvent};
use yivacy_ipc::{CandidateSnapshot, ScreenRect};

fn main() {
    let preview_mode = std::env::args().any(|arg| arg == "--preview");
    let settings_mode = std::env::args().any(|arg| arg == "--settings");
    let Some(_single_instance) = acquire_single_instance() else {
        ui_debug("duplicate instance exited");
        return;
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(CandidateState::default())
        .manage(SettingsStateStore::default())
        .invoke_handler(tauri::generate_handler![
            candidate_window::get_candidate_snapshot,
            candidate_window::candidate_window_limits,
            candidate_window::candidate_content_size,
            candidate_window::candidate_timing_enabled,
            candidate_window::candidate_timing_mark,
            candidate_window::candidate_action,
            candidate_window::candidate_viewport,
            settings::commands::settings_get_state,
            settings::commands::settings_open_data_directory,
            settings::commands::settings_get_engine_status,
            settings::commands::settings_restart_engine,
            settings::commands::settings_reset_key_mappings,
            settings::commands::settings_set_toggle_shortcuts,
            settings::commands::settings_set_paging_shortcut,
            settings::commands::settings_set_abbreviation,
            candidate_window::candidate_finish_exit,
            settings::commands::candidate_get_ui_config,
            settings::commands::settings_set_candidate_ui,
            settings::commands::settings_set_learning,
            settings::commands::settings_set_extensions,
            settings::commands::settings_set_max_correction_edits,
            settings::commands::settings_set_log_level,
            settings::commands::settings_set_dictionary_enabled,
            settings::commands::settings_set_default_dictionary_enabled,
            settings::octagram::settings_set_octagram_model_enabled,
            settings::dictionaries::settings_import_dictionary,
            settings::octagram::settings_import_octagram_model,
            settings::dictionaries::settings_remove_dictionary,
            settings::octagram::settings_remove_octagram_model,
            settings::commands::settings_get_user_dictionary_page,
            settings::commands::settings_delete_user_entry,
            settings::commands::settings_clear_user_dictionary,
            settings::commands::settings_reset_application_data,
            settings::commands::settings_export_user_data,
        ])
        .setup(move |app| {
            let state = app.state::<CandidateState>().inner().clone();
            if let Some(window) = app.get_webview_window("candidate") {
                #[cfg(windows)]
                disable_candidate_dwm_transitions(&window);

                window.set_focusable(preview_mode)?;
                window.set_decorations(false)?;
                window.set_always_on_top(true)?;
                let candidate_app = app.handle().clone();
                let candidate_state = state.clone();
                window.on_window_event(move |event| {
                    if matches!(event, WindowEvent::ScaleFactorChanged { .. }) {
                        let _ = candidate_app.emit("candidate-display-changed", ());
                    }
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        ui_debug("candidate window hidden reason=close_requested");
                        if let Ok(mut routing) = candidate_state.routing.lock() {
                            if let Some(mut snapshot) = routing.snapshot().cloned() {
                                snapshot.visible = false;
                                snapshot.selectable = false;
                                let _ = routing.set_local_snapshot(snapshot);
                            }
                        }
                        schedule_candidate_window_hide(&candidate_app, &candidate_state);
                    }
                });
            }
            if let Some(window) = app.get_webview_window("settings") {
                #[cfg(windows)]
                configure_settings_backdrop(&window);

                let settings_window = window.clone();
                window.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = settings_window.hide();
                    }
                });
            }
            if settings_mode {
                if let Some(window) = app.get_webview_window("settings") {
                    window.show()?;
                    window.set_focus()?;
                }
            }
            if preview_mode {
                let preview_app = app.handle().clone();
                let preview_state = state.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(750)).await;
                    let main_app = preview_app.clone();
                    let _ = preview_app.run_on_main_thread(move || {
                        let preview = CandidateSnapshot {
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
                                    ordinal: 1,
                                    text: "你好".to_owned(),
                                    annotation: Some("preview".to_owned()),
                                },
                                yivacy_ipc::CandidateItem {
                                    id: 2,
                                    ordinal: 2,
                                    text: "中国".to_owned(),
                                    annotation: Some("preview".to_owned()),
                                },
                                yivacy_ipc::CandidateItem {
                                    id: 3,
                                    ordinal: 3,
                                    text: "中".to_owned(),
                                    annotation: Some("preview".to_owned()),
                                },
                            ],
                        };
                        let _ = set_candidate_snapshot_inner(&main_app, &preview_state, preview);
                    });
                });
            } else if let Some(window) = app.get_webview_window("candidate") {
                set_candidate_window_visible(&window, false)?;
            }
            if !preview_mode {
                start_candidate_server(app.handle().clone(), state);
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Yivacy candidate UI");
}
