#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::Mutex;

use serde::Serialize;
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Position, State, WebviewWindow,
};
use yivacy_settings::{CandidateAction, CandidateSnapshot, ScreenRect};

#[derive(Default)]
struct CandidateState {
    snapshot: Mutex<Option<CandidateSnapshot>>,
}

#[derive(Clone, Debug, Serialize)]
struct UiError {
    code: String,
}

#[tauri::command]
fn set_candidate_snapshot(
    app: AppHandle,
    state: State<'_, CandidateState>,
    snapshot: CandidateSnapshot,
) -> Result<(), UiError> {
    snapshot.validate().map_err(|error| UiError {
        code: format!("{error:?}"),
    })?;
    {
        let mut current = state.snapshot.lock().map_err(|_| UiError {
            code: "state_lock".to_owned(),
        })?;
        *current = Some(snapshot.clone());
    }
    let window = app.get_webview_window("candidate").ok_or_else(|| UiError {
        code: "candidate_window_missing".to_owned(),
    })?;
    position_window(&window, snapshot.anchor, snapshot.candidates.len())?;
    window
        .emit("candidate-snapshot", &snapshot)
        .map_err(|_| UiError {
            code: "snapshot_emit_failed".to_owned(),
        })?;
    if snapshot.visible && !snapshot.candidates.is_empty() {
        window.show().map_err(|_| UiError {
            code: "candidate_show_failed".to_owned(),
        })?;
    } else {
        window.hide().map_err(|_| UiError {
            code: "candidate_hide_failed".to_owned(),
        })?;
    }
    Ok(())
}

#[tauri::command]
fn candidate_action(
    app: AppHandle,
    state: State<'_, CandidateState>,
    action: CandidateAction,
) -> Result<(), UiError> {
    action.validate().map_err(|error| UiError {
        code: format!("{error:?}"),
    })?;
    let snapshot = state
        .snapshot
        .lock()
        .map_err(|_| UiError {
            code: "state_lock".to_owned(),
        })?
        .clone();
    let Some(snapshot) = snapshot else {
        return Err(UiError {
            code: "stale_candidate_action".to_owned(),
        });
    };
    if snapshot.context_id != action_context(&action)
        || snapshot.revision != action_revision(&action)
        || !snapshot.visible
    {
        return Err(UiError {
            code: "stale_candidate_action".to_owned(),
        });
    }
    if let CandidateAction::Select { candidate_id, .. } = &action {
        if !snapshot
            .candidates
            .iter()
            .any(|candidate| candidate.id == *candidate_id)
        {
            return Err(UiError {
                code: "candidate_id_not_in_snapshot".to_owned(),
            });
        }
    }
    app.emit("candidate-action", action).map_err(|_| UiError {
        code: "candidate_action_emit_failed".to_owned(),
    })?;
    Ok(())
}

fn action_context(action: &CandidateAction) -> &str {
    match action {
        CandidateAction::Select { context_id, .. }
        | CandidateAction::Page { context_id, .. }
        | CandidateAction::Cancel { context_id, .. } => context_id,
    }
}

fn action_revision(action: &CandidateAction) -> u64 {
    match action {
        CandidateAction::Select { revision, .. }
        | CandidateAction::Page { revision, .. }
        | CandidateAction::Cancel { revision, .. } => *revision,
    }
}

fn position_window(
    window: &WebviewWindow,
    anchor: ScreenRect,
    count: usize,
) -> Result<(), UiError> {
    let width = 320u32;
    let height = (count.clamp(1, 8) as u32 * 40 + 16).clamp(56, 336);
    let x = anchor.left;
    let y = anchor.bottom;
    window
        .set_size(PhysicalSize::new(width, height))
        .map_err(|_| UiError {
            code: "candidate_resize_failed".to_owned(),
        })?;
    window
        .set_position(Position::Physical(PhysicalPosition::new(x, y)))
        .map_err(|_| UiError {
            code: "candidate_position_failed".to_owned(),
        })?;
    Ok(())
}

fn main() {
    tauri::Builder::default()
        .manage(CandidateState::default())
        .invoke_handler(tauri::generate_handler![
            set_candidate_snapshot,
            candidate_action
        ])
        .setup(|app| {
            if let Some(window) = app.get_webview_window("candidate") {
                window.hide()?;
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Yivacy candidate UI");
}
