#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::{Arc, Mutex};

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

    let name: Vec<u16> = "Local\\YivacyIME-Candidate-v1\0".encode_utf16().collect();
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
use yivacy_ipc::{CandidateAction, CandidateSnapshot, ScreenRect};
use yivacy_data::DataRoot;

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

fn send_runtime_control(request: yivacy_ipc::runtime_control::ControlRequest) -> Result<yivacy_ipc::runtime_control::ControlResponse, UiError> {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    let body = yivacy_ipc::runtime_control::encode_request(&request).map_err(|_| UiError { code: "invalid_runtime_config".to_owned() })?;
    let mut stream = TcpStream::connect_timeout(&yivacy_ipc::runtime_control::CONTROL_HTTP_ADDR.parse().unwrap(), std::time::Duration::from_millis(500)).map_err(|_| UiError { code: "tsf_control_unavailable".to_owned() })?;
    write!(stream, "POST /runtime-control HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).map_err(|_| UiError { code: "tsf_control_write_failed".to_owned() })?;
    stream.write_all(&body).map_err(|_| UiError { code: "tsf_control_write_failed".to_owned() })?;
    stream.shutdown(std::net::Shutdown::Write).map_err(|_| UiError { code: "tsf_control_write_failed".to_owned() })?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).map_err(|_| UiError { code: "tsf_control_read_failed".to_owned() })?;
    let payload = response.split(|byte| *byte == b'\n').last().ok_or_else(|| UiError { code: "tsf_control_invalid_response".to_owned() })?;
    serde_json::from_slice(payload).map_err(|_| UiError { code: "tsf_control_invalid_response".to_owned() })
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
    let width = width.clamp(260, 1600);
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
    post_candidate_action(&action)?;
    app.emit("candidate-action", action).map_err(|_| UiError {
        code: "candidate_action_emit_failed".to_owned(),
    })?;
    Ok(())
}

/// Local HTTP endpoint served by the TSF bridge for candidate state.
const CANDIDATE_HTTP_ADDR: &str = "127.0.0.1:27991";
/// How often the window asks the TSF bridge for its current snapshot.
const SNAPSHOT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(40);
/// Budget for one candidate HTTP exchange.
const CANDIDATE_HTTP_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(400);

/// One keep-alive connection to the TSF candidate endpoint.
struct CandidateHttpClient {
    reader: std::io::BufReader<std::net::TcpStream>,
    writer: std::net::TcpStream,
}

impl CandidateHttpClient {
    fn connect() -> Option<Self> {
        use std::net::TcpStream;
        let address = CANDIDATE_HTTP_ADDR.parse().ok()?;
        let writer = TcpStream::connect_timeout(&address, CANDIDATE_HTTP_TIMEOUT).ok()?;
        writer.set_nodelay(true).ok()?;
        writer.set_read_timeout(Some(CANDIDATE_HTTP_TIMEOUT)).ok()?;
        writer
            .set_write_timeout(Some(CANDIDATE_HTTP_TIMEOUT))
            .ok()?;
        let reader = std::io::BufReader::new(writer.try_clone().ok()?);
        Some(Self { reader, writer })
    }

    fn send(&mut self, method: &str, path: &str, body: &[u8]) -> Option<Vec<u8>> {
        use std::io::{Read, Write};
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        self.writer
            .write_all(head.as_bytes())
            .and_then(|()| self.writer.write_all(body))
            .and_then(|()| self.writer.flush())
            .ok()?;
        let mut headers = Vec::new();
        loop {
            let mut byte = [0u8; 1];
            match self.reader.read(&mut byte) {
                Ok(1) => headers.push(byte[0]),
                _ => return None,
            }
            if headers.len() > 16 * 1024 {
                return None;
            }
            if headers.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        let text = String::from_utf8_lossy(&headers).into_owned();
        if !text.starts_with("HTTP/1.1 2") {
            return None;
        }
        let length = text.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("Content-Length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })?;
        let mut body = vec![0u8; length];
        let mut filled = 0;
        while filled < length {
            match self.reader.read(&mut body[filled..]) {
                Ok(0) | Err(_) => return None,
                Ok(read) => filled += read,
            }
        }
        Some(body)
    }
}

/// Polls the TSF bridge for the current snapshot and applies it to the window.
///
/// The window is shown, positioned, and hidden here rather than in the page, so
/// the candidate surface never depends on a WebView timer that may be throttled
/// while the window is hidden.
#[cfg(windows)]
fn start_snapshot_poller(app: AppHandle, state: CandidateState) {
    std::thread::Builder::new()
        .name("yivacy-candidate-poll".to_owned())
        .spawn(move || {
            let mut client: Option<CandidateHttpClient> = None;
            // `Ok(None)` is a healthy bridge with nothing to show; only a
            // transport failure drops the connection.
            let mut last: Option<Option<CandidateSnapshot>> = None;
            loop {
                if client.is_none() {
                    client = CandidateHttpClient::connect();
                }
                let polled = client
                    .as_mut()
                    .and_then(|client| client.send("GET", "/candidate", b""))
                    .and_then(|body| {
                        serde_json::from_slice::<Option<CandidateSnapshot>>(&body).ok()
                    });
                let settings_open = client
                    .as_mut()
                    .and_then(|client| client.send("GET", "/settings", b""))
                    .and_then(|body| serde_json::from_slice::<serde_json::Value>(&body).ok())
                    .and_then(|value| value.get("open").and_then(serde_json::Value::as_bool))
                    .unwrap_or(false);
                if settings_open {
                    let target = app.clone();
                    let window_target = target.clone();
                    let _ = target.run_on_main_thread(move || {
                        if let Err(error) = show_settings_window(&window_target) {
                            ui_debug(&format!("settings HTTP signal failed {}", error.code));
                        }
                    });
                }
                match polled {
                    Some(Some(snapshot)) => {
                        let changed = last.as_ref() != Some(&Some(snapshot.clone()));
                        let window_visible = app
                            .get_webview_window("candidate")
                            .and_then(|window| window.is_visible().ok())
                            .unwrap_or(false);
                        let needs_reapply = snapshot.visible && !window_visible;
                        last = Some(Some(snapshot.clone()));
                        if changed || needs_reapply {
                            let target = app.clone();
                            let current = state.clone();
                            let _ = app.run_on_main_thread(move || {
                                if let Err(error) =
                                    set_candidate_snapshot_inner(&target, &current, snapshot)
                                {
                                    ui_debug(&format!("snapshot apply failed {}", error.code));
                                }
                            });
                        }
                    }
                    Some(None) => {
                        if last.as_ref().is_some_and(Option::is_some) {
                            last = Some(None);
                            if let Some(window) = app.get_webview_window("candidate") {
                                let _ = window.hide();
                            }
                        }
                    }
                    None => client = None,
                }
                std::thread::sleep(SNAPSHOT_POLL_INTERVAL);
            }
        })
        .ok();
}

#[cfg(not(windows))]
fn start_snapshot_poller(_app: AppHandle, _state: CandidateState) {}

fn post_candidate_action(action: &CandidateAction) -> Result<(), UiError> {
    let body = serde_json::to_vec(action).map_err(|_| UiError {
        code: "candidate_encode_failed".to_owned(),
    })?;
    let mut client = CandidateHttpClient::connect().ok_or_else(|| UiError {
        code: "transport_unavailable".to_owned(),
    })?;
    client
        .send("POST", "/candidate/action", &body)
        .map(|_| ())
        .ok_or_else(|| UiError {
            code: "candidate_send_failed".to_owned(),
        })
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
        .setup(|app| {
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
            let preview_mode = std::env::args().any(|arg| arg == "--preview");
            let settings_mode = std::env::args().any(|arg| arg == "--settings");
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
                            page_index: 0,
                            page_count: 1,
                            selected_candidate_id: Some(1),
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
            if !preview_mode {
                start_snapshot_poller(app.handle().clone(), state);
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Yivacy candidate UI");
}
