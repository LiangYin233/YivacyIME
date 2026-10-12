#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
#[cfg(windows)]
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Position, State, WebviewWindow,
    WindowEvent,};
#[cfg(windows)]
fn acquire_single_instance() -> Option<windows::Win32::Foundation::HANDLE> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    let name: Vec<u16> = "Local\\YivacyIME-UI-v1\0".encode_utf16().collect();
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
fn acquire_single_instance() -> Option<()> {
    Some(())
}

fn ui_debug(message: &str) {
    let Some(path) = std::env::var_os("YIVACY_TSF_DEBUG_FILE") else {
        return;
    };
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "Yivacy UI {message}");
    }
}
use yivacy_data::DataRoot;
use yivacy_ipc::{
    decode_ui_message, encode_ui_message, CandidateAction, CandidateMessage, CandidateSnapshot,
    CandidateViewport, ScreenRect, UiMessage, UI_PROTOCOL_VERSION, CANDIDATE_SURFACE_MAX_WIDTH_PX,
};
use yivacy_winpipe::{read_frame, write_frame, PipeStream, UI_PIPE_NAME};

#[derive(Clone, Debug, Deserialize, Serialize)]
struct DictionaryItem {
    id: String,
    name: String,
    entries: u64,
    hash: String,
    license: String,
    enabled: bool,
    source: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct UserEntry {
    id: String,
    text: String,
    code: String,
    frequency: u64,
    updated: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct SettingsState {
    profile_id: String,
    shortcut: String,
    learning_enabled: bool,
    data_dir: String,
    log_level: String,
    active_pack: String,
    engine_status: String,
    tsf_status: String,
    dictionaries: Vec<DictionaryItem>,
    user_entries: Vec<UserEntry>,
}

#[derive(Clone, Default)]
struct SettingsStateStore(Arc<Mutex<Option<SettingsState>>>);

impl SettingsStateStore {
    fn get(&self) -> Result<SettingsState, UiError> {
        let mut state = self.0.lock().map_err(|_| UiError {
            code: "state_lock".to_owned(),
        })?;
        if state.is_none() {
            *state = Some(default_settings());
        }
        Ok(state.clone().expect("settings state initialized"))
    }

    fn update(&self, update: impl FnOnce(&mut SettingsState)) -> Result<SettingsState, UiError> {
        let mut state = self.0.lock().map_err(|_| UiError {
            code: "state_lock".to_owned(),
        })?;
        if state.is_none() {
            *state = Some(default_settings());
        }
        let current = state.as_mut().expect("settings state initialized");
        update(current);
        Ok(current.clone())
    }
}

fn default_settings() -> SettingsState {
    let root = DataRoot::default_for_current_user();
    let _ = root.ensure_layout();
    let enabled_ids = root
        .read_runtime_config()
        .ok()
        .flatten()
        .map(|config| config.dictionary_ids)
        .unwrap_or_default();
    let dictionaries = discover_imported_dictionaries(&root, &enabled_ids);
    SettingsState {
        profile_id: "pinyin".to_owned(),
        shortcut: "Ctrl + Space".to_owned(),
        learning_enabled: true,
        data_dir: root.path().to_string_lossy().into_owned(),
        log_level: "warn".to_owned(),
        active_pack: "暂无启用词库".to_owned(),
        engine_status: "running".to_owned(),
        tsf_status: "registered".to_owned(),
        dictionaries,
        user_entries: Vec::new(),
    }
}

fn discover_imported_dictionaries(root: &DataRoot, enabled_ids: &[String]) -> Vec<DictionaryItem> {
    let Ok(entries) = std::fs::read_dir(root.dictionaries_dir()) else {
        return Vec::new();
    };
    let mut dictionaries = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let Some(id) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !id.starts_with("import-") {
            continue;
        }
        let pack = path.join("pack.yvp");
        let Ok(contents) = std::fs::read(&pack) else {
            continue;
        };
        let Ok(dictionary) = yivacy_pack::decode_for_profile("pinyin", &contents) else {
            continue;
        };
        let hash = Sha256::digest(&contents)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        dictionaries.push(DictionaryItem {
            id: id.to_owned(),
            name: id.trim_start_matches("import-").to_owned(),
            entries: u64::try_from(dictionary.candidate_count()).unwrap_or(u64::MAX),
            hash: format!("sha256: {}…", &hash[..12]),
            license: "待确认".to_owned(),
            enabled: enabled_ids.iter().any(|enabled_id| enabled_id == id),
            source: "本地导入".to_owned(),
        });
    }
    dictionaries.sort_by(|left, right| left.id.cmp(&right.id));
    dictionaries
}

#[derive(Clone, Debug, Serialize)]
struct UiError {
    code: String,
}

#[derive(Clone, Debug, Deserialize)]
struct ApplyRuntimeRequest {
    profile_id: String,
    dictionary_ids: Vec<String>,
    learning_enabled: bool,
    log_level: String,
}

#[derive(Clone, Debug, Serialize)]
struct RuntimeApplyResult {
    accepted: bool,
    generation: u64,
    status: String,
}

fn send_runtime_control(
    request: yivacy_ipc::runtime_control::ControlRequest,
) -> Result<yivacy_ipc::runtime_control::ControlResponse, UiError> {
    let mut stream = PipeStream::connect(UI_PIPE_NAME, Duration::from_millis(500)).map_err(|_| UiError {
        code: "tsf_control_unavailable".to_owned(),
    })?;
    let hello = UiMessage::Hello {
        protocol_version: UI_PROTOCOL_VERSION,
        client_id: "settings-ui".to_owned(),
    };
    let hello = encode_ui_message(&hello).map_err(|_| UiError {
        code: "tsf_control_write_failed".to_owned(),
    })?;
    write_frame(&mut stream, &hello).map_err(|_| UiError {
        code: "tsf_control_write_failed".to_owned(),
    })?;
    let message = encode_ui_message(&UiMessage::Control(request)).map_err(|_| UiError {
        code: "invalid_runtime_config".to_owned(),
    })?;
    write_frame(&mut stream, &message).map_err(|_| UiError {
        code: "tsf_control_write_failed".to_owned(),
    })?;
    let response = read_frame(&mut stream)
        .map_err(|_| UiError { code: "tsf_control_read_failed".to_owned() })?
        .ok_or_else(|| UiError { code: "tsf_control_invalid_response".to_owned() })?;
    match decode_ui_message(&response).map_err(|_| UiError {
        code: "tsf_control_invalid_response".to_owned(),
    })? {
        UiMessage::ControlResult(response) => Ok(response),
        _ => Err(UiError { code: "tsf_control_invalid_response".to_owned() }),
    }
}

#[tauri::command]
async fn settings_apply_runtime(
    settings: State<'_, SettingsStateStore>,
    request: ApplyRuntimeRequest,
) -> Result<RuntimeApplyResult, UiError> {
    let state = settings.update(|state| {
        state.profile_id = request.profile_id.clone();
        state.learning_enabled = request.learning_enabled;
        state.log_level = request.log_level.clone();
        for dictionary in &mut state.dictionaries {
            dictionary.enabled = request.dictionary_ids.iter().any(|id| id == &dictionary.id);
        }
    })?;
    let generation = state.dictionaries.iter().filter(|item| item.enabled).count() as u64
        + state.user_entries.len() as u64
        + 1;
    let command = yivacy_ipc::runtime_control::ControlCommand::Apply {
        request_id: format!("ui-{generation}"),
        config: yivacy_ipc::runtime_control::RuntimeConfig {
            generation,
            profile_id: state.profile_id.clone(),
            dictionary_ids: request.dictionary_ids,
            learning_enabled: state.learning_enabled,
            log_level: state.log_level.clone(),
        },
    };
    let response = tauri::async_runtime::spawn_blocking(move || {
        send_runtime_control(yivacy_ipc::runtime_control::ControlRequest {
            protocol_version: yivacy_ipc::runtime_control::CONTROL_PROTOCOL_VERSION,
            command,
        })
    })
    .await
    .map_err(|_| UiError {
        code: "tsf_control_task_failed".to_owned(),
    })??;
    Ok(RuntimeApplyResult {
        accepted: matches!(
            response.status,
            yivacy_ipc::runtime_control::ControlStatus::Accepted
                | yivacy_ipc::runtime_control::ControlStatus::Starting
                | yivacy_ipc::runtime_control::ControlStatus::Ready
        ),
        generation: response.generation,
        status: format!("{:?}", response.status).to_lowercase(),
    })
}


#[derive(Clone, Default)]
struct CandidateState {
    snapshot: Arc<Mutex<Option<CandidateSnapshot>>>,
    /// Sender for the live candidate connection, or `None` while it is down.
    outbound: Arc<Mutex<Option<mpsc::Sender<UiMessage>>>>,
}

#[derive(Clone, Default)]
struct CandidateWindowMetrics(Arc<Mutex<Option<u32>>>);

#[tauri::command]
fn settings_get_state(settings: State<'_, SettingsStateStore>) -> Result<SettingsState, UiError> {
    settings.get()
}

#[tauri::command]
fn settings_set_shortcut(
    settings: State<'_, SettingsStateStore>,
    shortcut: String,
) -> Result<SettingsState, UiError> {
    if shortcut.trim().is_empty() || shortcut.len() > 64 {
        return Err(UiError {
            code: "invalid_shortcut".to_owned(),
        });
    }
    settings.update(|state| state.shortcut = shortcut)
}

#[tauri::command]
fn settings_set_learning(
    settings: State<'_, SettingsStateStore>,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    settings.update(|state| state.learning_enabled = enabled)
}

#[tauri::command]
fn settings_set_log_level(
    settings: State<'_, SettingsStateStore>,
    level: String,
) -> Result<SettingsState, UiError> {
    if !matches!(level.as_str(), "error" | "warn" | "info") {
        return Err(UiError {
            code: "invalid_log_level".to_owned(),
        });
    }
    settings.update(|state| state.log_level = level)
}

#[tauri::command]
fn settings_set_dictionary_enabled(
    settings: State<'_, SettingsStateStore>,
    id: String,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    settings.update(|state| {
        if let Some(dictionary) = state
            .dictionaries
            .iter_mut()
            .find(|dictionary| dictionary.id == id)
        {
            dictionary.enabled = enabled;
        }
    })
}

#[tauri::command(rename_all = "snake_case")]
fn settings_import_dictionary(
    settings: State<'_, SettingsStateStore>,
    file_name: String,
    contents: Vec<u8>,
) -> Result<SettingsState, UiError> {
    let file_name = file_name.trim();
    let source_name = std::path::Path::new(file_name)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| *name == file_name)
        .filter(|name| {
            matches!(
                std::path::Path::new(name)
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .map(|extension| extension.to_ascii_lowercase())
                    .as_deref(),
                Some("yvp")
            )
        })
        .ok_or_else(|| UiError {
            code: "invalid_dictionary_file".to_owned(),
        })?;
    if contents.is_empty() || contents.len() > 64 * 1024 * 1024 {
        return Err(UiError {
            code: "dictionary_file_too_large".to_owned(),
        });
    }
    let dictionary = yivacy_pack::decode_for_profile("pinyin", &contents).map_err(|_| UiError {
        code: "invalid_dictionary_pack".to_owned(),
    })?;
    let entries = dictionary.candidate_count();
    let hash = Sha256::digest(&contents)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let root = DataRoot::default_for_current_user();
    root.ensure_layout().map_err(|_| UiError {
        code: "data_dir_unavailable".to_owned(),
    })?;
    let mut serial = 1u64;
    let (id, target) = loop {
        let candidate_id = format!("import-{serial}");
        let candidate_target = root
            .dictionary_pack(&candidate_id)
            .map_err(|_| UiError {
                code: "invalid_dictionary_id".to_owned(),
            })?;
        if !candidate_target.is_file() {
            break (candidate_id, candidate_target);
        }
        serial = serial.saturating_add(1);
        if serial > 1_000_000 {
            return Err(UiError {
                code: "dictionary_limit_reached".to_owned(),
            });
        }
    };
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|_| UiError {
            code: "dictionary_write_failed".to_owned(),
        })?;
    }
    yivacy_pack::write_atomic_for_profile("pinyin", &target, &dictionary).map_err(|_| UiError {
        code: "dictionary_write_failed".to_owned(),
    })?;
    settings.update(|state| {
        state.dictionaries.push(DictionaryItem {
            id,
            name: std::path::Path::new(source_name)
                .file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or("导入词库")
                .to_owned(),
            entries: u64::try_from(entries).unwrap_or(u64::MAX),
            hash: format!("sha256: {}…", &hash[..12]),
            license: "待确认".to_owned(),
            enabled: false,
            source: source_name.to_owned(),
        })
    })
}

#[tauri::command]
fn settings_delete_user_entry(
    settings: State<'_, SettingsStateStore>,
    id: String,
) -> Result<SettingsState, UiError> {
    settings.update(|state| state.user_entries.retain(|entry| entry.id != id))
}

#[tauri::command(rename_all = "snake_case")]
fn settings_reset_user_data(
    settings: State<'_, SettingsStateStore>,
    profile_id: String,
) -> Result<SettingsState, UiError> {
    settings.update(|state| {
        if state.profile_id == profile_id {
            state.user_entries.clear();
        }
    })
}

#[derive(Clone, Debug, Serialize)]
struct ExportOperation {
    operation_id: String,
}

#[tauri::command(rename_all = "snake_case")]
fn settings_export_user_data(
    settings: State<'_, SettingsStateStore>,
    profile_id: String,
    format: String,
) -> Result<ExportOperation, UiError> {
    if profile_id.is_empty() || format != "json" {
        return Err(UiError {
            code: "invalid_export_request".to_owned(),
        });
    }
    let _ = settings.get()?;
    Ok(ExportOperation {
        operation_id: format!("export-{}", std::process::id()),
    })
}

fn show_settings_window(app: &AppHandle) -> Result<(), UiError> {
    let window = app.get_webview_window("settings").ok_or_else(|| UiError {
        code: "settings_window_missing".to_owned(),
    })?;
    window.show().map_err(|_| UiError {
        code: "settings_show_failed".to_owned(),
    })?;
    window.set_focus().map_err(|_| UiError {
        code: "settings_focus_failed".to_owned(),
    })
}

#[tauri::command]
fn open_settings(app: AppHandle) -> Result<(), UiError> {
    show_settings_window(&app)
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
fn get_candidate_snapshot(
    state: State<'_, CandidateState>,
) -> Result<Option<CandidateSnapshot>, UiError> {
    state
        .snapshot
        .lock()
        .map(|snapshot| snapshot.clone())
        .map_err(|_| UiError {
            code: "state_lock".to_owned(),
        })
}

#[tauri::command]
fn candidate_content_size(
    app: AppHandle,
    metrics: State<'_, CandidateWindowMetrics>,
    width: u32,
    height: u32,
) -> Result<(), UiError> {
    let window = app.get_webview_window("candidate").ok_or_else(|| UiError {
        code: "candidate_window_missing".to_owned(),
    })?;
    let width = width.clamp(260, u32::from(CANDIDATE_SURFACE_MAX_WIDTH_PX) + 2);
    let requested_height = height.clamp(42, 360);
    let height = *metrics.0.lock().map_err(|_| UiError {
        code: "candidate_metrics_lock".to_owned(),
    })?.get_or_insert(requested_height);
    let scale = window.scale_factor().unwrap_or(1.0);
    let physical_width = (f64::from(width) * scale).round() as u32;
    let physical_height = (f64::from(height) * scale).round() as u32;
    window
        .set_size(PhysicalSize::new(physical_width, physical_height))
        .map_err(|_| UiError {
            code: "candidate_resize_failed".to_owned(),
        })
}


#[tauri::command]
fn candidate_action(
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
    send_candidate_message(&state, CandidateMessage::Action { action })
}

/// Reports the page and highlight the window currently shows.
///
/// The window owns pagination, so the bridge caches this to resolve numbered and
/// Enter commits without a round trip.
#[tauri::command]
fn candidate_viewport(
    state: State<'_, CandidateState>,
    viewport: CandidateViewport,
) -> Result<(), UiError> {
    viewport.validate().map_err(|error| UiError {
        code: format!("{error:?}"),
    })?;
    send_candidate_message(&state, CandidateMessage::Viewport { viewport })
}

/// Sends one frame to the bridge, reporting whether the channel is up.
fn send_candidate_message(
    state: &CandidateState,
    message: CandidateMessage,
) -> Result<(), UiError> {
    let sender = state
        .outbound
        .lock()
        .map_err(|_| UiError {
            code: "state_lock".to_owned(),
        })?
        .clone();
    match sender {
        Some(sender) => sender
            .send(UiMessage::Candidate(message))
            .map_err(|_| UiError {
            code: "candidate_channel_closed".to_owned(),
        }),
        None => Err(UiError {
            code: "candidate_channel_unavailable".to_owned(),
        }),
    }
}

/// Budget for the initial UI pipe connect.
#[cfg(windows)]
const CANDIDATE_CONNECT_TIMEOUT: Duration = Duration::from_millis(400);
#[cfg(windows)]
const CANDIDATE_RECONNECT_INTERVAL: Duration = Duration::from_millis(250);

#[cfg(windows)]
fn start_candidate_client(app: AppHandle, state: CandidateState) {
    std::thread::Builder::new()
        .name("yivacy-ui-pipe".to_owned())
        .spawn(move || loop {
            let Some(mut stream) = connect_ui_pipe() else {
                std::thread::sleep(CANDIDATE_RECONNECT_INTERVAL);
                continue;
            };
            let hello = UiMessage::Hello {
                protocol_version: UI_PROTOCOL_VERSION,
                client_id: "candidate-ui".to_owned(),
            };
            let Ok(payload) = encode_ui_message(&hello) else { continue };
            if write_frame(&mut stream, &payload).is_err() {
                std::thread::sleep(CANDIDATE_RECONNECT_INTERVAL);
                continue;
            }
            let (sender, receiver) = mpsc::channel::<UiMessage>();
            if let Ok(mut slot) = state.outbound.lock() {
                *slot = Some(sender);
            }
            let writer_stream = match stream.duplicate() {
                Ok(stream) => stream,
                Err(_) => {
                    if let Ok(mut slot) = state.outbound.lock() {
                        *slot = None;
                    }
                    continue;
                }
            };
            let writer = std::thread::spawn(move || {
                let mut writer_stream = writer_stream;
                while let Ok(message) = receiver.recv() {
                    let Ok(payload) = encode_ui_message(&message) else { break };
                    if write_frame(&mut writer_stream, &payload).is_err() {
                        break;
                    }
                }
            });

            loop {
                let message = match read_frame(&mut stream)
                    .ok()
                    .flatten()
                    .and_then(|frame| decode_ui_message(&frame).ok())
                {
                    Some(message) => message,
                    None => break,
                };
                match message {
                    UiMessage::Candidate(message) => apply_candidate_message(&app, &state, message),
                    UiMessage::ControlResult(_) | UiMessage::Hello { .. } | UiMessage::Control(_) => {}
                }
            }
            if let Ok(mut slot) = state.outbound.lock() {
                *slot = None;
            }
            drop(stream);
            let _ = writer.join();
            std::thread::sleep(CANDIDATE_RECONNECT_INTERVAL);
        })
        .ok();
}

#[cfg(not(windows))]
fn start_candidate_client(_app: AppHandle, _state: CandidateState) {}

#[cfg(windows)]
fn connect_ui_pipe() -> Option<PipeStream> {
    PipeStream::connect(UI_PIPE_NAME, CANDIDATE_CONNECT_TIMEOUT).ok()
}

/// Applies one pushed frame to the window.
#[cfg(windows)]
fn apply_candidate_message(app: &AppHandle, state: &CandidateState, message: CandidateMessage) {
    match message {
        CandidateMessage::Snapshot { snapshot } => {
            let target = app.clone();
            let current = state.clone();
            let _ = app.run_on_main_thread(move || {
                if let Err(error) = set_candidate_snapshot_inner(&target, &current, snapshot) {
                    ui_debug(&format!("snapshot apply failed {}", error.code));
                }
            });
        }
        CandidateMessage::Intent { intent } => {
            let _ = app.emit("candidate-intent", intent);
        }
        CandidateMessage::SettingsOpen => {
            let target = app.clone();
            let _ = app.run_on_main_thread(move || {
                if let Err(error) = show_settings_window(&target) {
                    ui_debug(&format!("settings signal failed {}", error.code));
                }
            });
        }
        // The bridge only pushes snapshots, intents, and the settings signal.
        CandidateMessage::Action { .. } | CandidateMessage::Viewport { .. } => {}
    }
}

fn action_context(action: &CandidateAction) -> &str {
    match action {
        CandidateAction::Select { context_id, .. }
        | CandidateAction::Cancel { context_id, .. } => context_id,
    }
}

fn action_revision(action: &CandidateAction) -> u64 {
    match action {
        CandidateAction::Select { revision, .. }
        | CandidateAction::Cancel { revision, .. } => *revision,
    }
}

fn position_window(
    window: &WebviewWindow,
    anchor: ScreenRect,
    _count: usize,
) -> Result<(), UiError> {
    let (x, y) = if anchor.right > anchor.left || anchor.bottom > anchor.top {
        (anchor.left, anchor.bottom)
    } else {
        window
            .cursor_position()
            .map(|position| (position.x.round() as i32, position.y.round() as i32 + 20))
            .unwrap_or((anchor.left, anchor.bottom))
    };
    window
        .set_position(Position::Physical(PhysicalPosition::new(x, y)))
        .map_err(|_| UiError {
            code: "candidate_position_failed".to_owned(),
        })?;
    Ok(())
}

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
    // The window layer hides only when the session says the surface is over.
    // An empty candidate page still shows the window: the surface belongs to
    // the composition, not to the page that happens to be in it.
    if snapshot.visible {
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
    let preview_mode = std::env::args().any(|arg| arg == "--preview");
    let settings_mode = std::env::args().any(|arg| arg == "--settings");
    let Some(_single_instance) = acquire_single_instance() else {
        ui_debug("duplicate instance exited");
        return;
    };

    tauri::Builder::default()
        .manage(CandidateState::default())
        .manage(CandidateWindowMetrics::default())
        .manage(SettingsStateStore::default())
        .invoke_handler(tauri::generate_handler![
            set_candidate_snapshot,
            get_candidate_snapshot,
            candidate_content_size,
            candidate_action,
            candidate_viewport,
            settings_get_state,
            settings_set_shortcut,
            settings_set_learning,
            settings_set_log_level,
            settings_set_dictionary_enabled,
            settings_import_dictionary,
            settings_delete_user_entry,
            settings_reset_user_data,
            settings_export_user_data,
            settings_apply_runtime,
            open_settings
        ])
        .setup(move |app| {
            if let Some(window) = app.get_webview_window("candidate") {
                window.set_decorations(false)?;
                window.set_always_on_top(true)?;
                let candidate_window = window.clone();
                window.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = candidate_window.hide();
                    }
                });
            }
            if let Some(window) = app.get_webview_window("settings") {
                let settings_window = window.clone();
                window.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = settings_window.hide();
                    }
                });
            }
            let state = app.state::<CandidateState>().inner().clone();
            if settings_mode {
                if let Some(window) = app.get_webview_window("settings") {
                    window.show()?;
                    window.set_focus()?;
                }
            }
            if preview_mode {
                if let Some(window) = app.get_webview_window("candidate") {
                    window.set_decorations(false)?;
                    window.set_always_on_top(true)?;
                    window.show()?;
                    window.set_focus()?;
                }
                let preview_app = app.handle().clone();
                let preview_state = state.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(750)).await;
                    let main_app = preview_app.clone();
                    let _ = preview_app.run_on_main_thread(move || {
                        let preview = CandidateSnapshot {
                            protocol_version: yivacy_ipc::CANDIDATE_PROTOCOL_VERSION,
                            context_id: "preview".to_owned(),
                            revision: 1,
                            visible: true,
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
                                    text: "书".to_owned(),
                                    annotation: Some("preview".to_owned()),
                                },
                                yivacy_ipc::CandidateItem {
                                    id: 2,
                                    ordinal: 2,
                                    text: "数".to_owned(),
                                    annotation: Some("preview".to_owned()),
                                },
                                yivacy_ipc::CandidateItem {
                                    id: 3,
                                    ordinal: 3,
                                    text: "树".to_owned(),
                                    annotation: Some("preview".to_owned()),
                                },
                            ],
                        };
                        let _ = set_candidate_snapshot_inner(&main_app, &preview_state, preview);
                        if let Some(window) = main_app.get_webview_window("candidate") {
                            let _ = window
                                .set_position(Position::Physical(PhysicalPosition::new(100, 100)));
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    });
                });
            } else if let Some(window) = app.get_webview_window("candidate") {
                window.hide()?;
            }
            if !preview_mode && !settings_mode {
                start_candidate_client(app.handle().clone(), state);
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Yivacy candidate UI");
}
