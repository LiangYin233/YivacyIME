#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::{Arc, Mutex};

use serde::Serialize;
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Position, State, WebviewWindow,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use yivacy_settings::{
    decode_candidate_message, CandidateAction, CandidateSnapshot, CandidateWireMessage, ScreenRect,
    CANDIDATE_PIPE_NAME,
};

#[derive(Clone, Default)]
struct CandidateState {
    snapshot: Arc<Mutex<Option<CandidateSnapshot>>>,
    action_tx: Arc<Mutex<Option<mpsc::Sender<CandidateAction>>>>,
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
    set_candidate_snapshot_inner(&app, state.inner(), snapshot)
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
    let sender = state
        .action_tx
        .lock()
        .map_err(|_| UiError {
            code: "state_lock".to_owned(),
        })?
        .clone()
        .ok_or_else(|| UiError {
            code: "transport_unavailable".to_owned(),
        })?;
    sender.try_send(action.clone()).map_err(|_| UiError {
        code: "transport_queue_full".to_owned(),
    })?;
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

#[cfg(windows)]
fn start_pipe_listener(app: AppHandle, state: CandidateState) {
    tauri::async_runtime::spawn(async move {
        loop {
            let server = match tokio::net::windows::named_pipe::ServerOptions::new()
                .pipe_mode(tokio::net::windows::named_pipe::PipeMode::Message)
                .max_instances(1)
                .reject_remote_clients(true)
                .create(CANDIDATE_PIPE_NAME)
            {
                Ok(server) => server,
                Err(_) => {
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    continue;
                }
            };
            if server.connect().await.is_err() {
                continue;
            }
            let (reader, mut writer) = tokio::io::split(server);
            let mut lines = tokio::io::BufReader::new(reader).lines();
            let (action_tx, mut action_rx) = mpsc::channel::<CandidateAction>(16);
            if let Ok(mut slot) = state.action_tx.lock() {
                *slot = Some(action_tx);
            }
            loop {
                tokio::select! {
                    line = lines.next_line() => {
                        let Ok(Some(line)) = line else { break };
                        let Ok(message) = decode_candidate_message(line.as_bytes()) else { continue };
                        if let CandidateWireMessage::Snapshot(snapshot) = message {
                            let _ = set_candidate_snapshot_inner(&app, &state, snapshot);
                        }
                    }
                    action = action_rx.recv() => {
                        let Some(action) = action else { break };
                        let message = CandidateWireMessage::Action(action);
                        let Ok(bytes) = yivacy_settings::encode_candidate_message(&message) else { continue };
                        if writer.write_all(&bytes).await.is_err() || writer.write_all(b"\n").await.is_err() {
                            break;
                        }
                    }
                }
            }
            if let Ok(mut slot) = state.action_tx.lock() {
                *slot = None;
            }
        }
    });
}

#[cfg(not(windows))]
fn start_pipe_listener(_app: AppHandle, _state: CandidateState) {}

fn set_candidate_snapshot_inner(
    app: &AppHandle,
    state: &CandidateState,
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
            start_pipe_listener(
                app.handle().clone(),
                app.state::<CandidateState>().inner().clone(),
            );
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Yivacy candidate UI");
}
