#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod candidate_pipe;
#[path = "../../../shared/host_data.rs"]
mod host_data;
#[path = "../../../shared/host_file.rs"]
mod host_file;

use candidate_pipe::{CandidatePipeEvent, CandidateRouting, RoutingError};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Position, State, WebviewWindow,
    WindowEvent,
};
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
use yivacy_data::RuntimeConfig as StoredRuntimeConfig;
use yivacy_data::{DataRoot, MAX_DICTIONARY_IDS, RUNTIME_CONFIG_VERSION};
use yivacy_ipc::engine::{
    decode_engine_response, encode_engine_request, EngineRequest, EngineResponse, EngineStatus,
    HelloRequest, RuntimeConfig, ENGINE_PIPE_NAME, ENGINE_PROTOCOL_VERSION,
};
use yivacy_ipc::{
    CandidateAction, CandidateMessage, CandidateSnapshot, CandidateViewport, ScreenRect,
    CANDIDATE_SURFACE_MAX_WIDTH_PX,
};
use yivacy_winpipe::{read_frame_timeout, write_frame_timeout, PipeStream, UI_PIPE_NAME};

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
    learning_enabled: bool,
    data_dir: String,
    log_level: String,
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
    let root = default_data_root();
    let _ = root.ensure_layout();
    let config = root
        .read_runtime_config()
        .ok()
        .flatten()
        .unwrap_or_default();
    let dictionaries = discover_imported_dictionaries(&root, &config.dictionary_ids);
    SettingsState {
        profile_id: config.profile_id,
        learning_enabled: config.learning_enabled,
        data_dir: root.path().to_string_lossy().into_owned(),
        log_level: config.log_level,
        dictionaries,
        user_entries: Vec::new(),
    }
}

fn default_data_root() -> DataRoot {
    DataRoot::from_path(host_data::default_data_dir())
        .expect("the host data directory should be absolute")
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

fn engine_exchange(
    stream: &mut PipeStream,
    request: &EngineRequest,
    timeout: Duration,
) -> Result<EngineResponse, UiError> {
    let payload = encode_engine_request(request).map_err(|_| UiError {
        code: "engine_invalid_request".to_owned(),
    })?;
    let deadline = std::time::Instant::now() + timeout;
    write_frame_timeout(stream, &payload, timeout).map_err(|_| UiError {
        code: "engine_write_failed".to_owned(),
    })?;
    let bytes = read_frame_timeout(
        stream,
        deadline.saturating_duration_since(std::time::Instant::now()),
    )
    .map_err(|_| UiError {
        code: "engine_read_failed".to_owned(),
    })?
    .ok_or_else(|| UiError {
        code: "engine_disconnected".to_owned(),
    })?;
    decode_engine_response(&bytes).map_err(|_| UiError {
        code: "engine_invalid_response".to_owned(),
    })
}

fn connect_engine(client_id: &str) -> Result<PipeStream, UiError> {
    let mut stream =
        PipeStream::connect(ENGINE_PIPE_NAME, Duration::from_millis(500)).map_err(|_| UiError {
            code: "engine_unavailable".to_owned(),
        })?;
    let hello = EngineRequest::Hello(HelloRequest {
        protocol_version: ENGINE_PROTOCOL_VERSION,
        client_id: client_id.to_owned(),
        client_build: env!("CARGO_PKG_VERSION").to_owned(),
    });
    match engine_exchange(&mut stream, &hello, Duration::from_secs(2))? {
        EngineResponse::Hello(response) if response.protocol_version == ENGINE_PROTOCOL_VERSION => {
            Ok(stream)
        }
        _ => Err(UiError {
            code: "engine_protocol_mismatch".to_owned(),
        }),
    }
}

fn query_engine_status() -> Result<EngineStatus, UiError> {
    let mut stream = connect_engine("settings-ui-status")?;
    match engine_exchange(&mut stream, &EngineRequest::Status, Duration::from_secs(2))? {
        EngineResponse::Status(response) => Ok(response.status),
        EngineResponse::Error(error) => Err(UiError {
            code: format!("engine_status_{}", error.code),
        }),
        _ => Err(UiError {
            code: "engine_status_invalid_response".to_owned(),
        }),
    }
}

fn request_engine_shutdown() -> Result<(), UiError> {
    let mut stream = connect_engine("settings-ui-restart")?;
    match engine_exchange(
        &mut stream,
        &EngineRequest::Shutdown,
        Duration::from_secs(15),
    )? {
        EngineResponse::Shutdown => Ok(()),
        EngineResponse::Error(error) => Err(UiError {
            code: format!("engine_shutdown_{}", error.code),
        }),
        _ => Err(UiError {
            code: "engine_shutdown_invalid_response".to_owned(),
        }),
    }
}

fn engine_server_path() -> Result<std::path::PathBuf, UiError> {
    let current = std::env::current_exe().map_err(|_| UiError {
        code: "engine_restart_path_unavailable".to_owned(),
    })?;
    let sibling = current
        .parent()
        .map(|directory| directory.join("yivacy-server.exe"));
    let development =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../artifacts/yivacy-server.exe");
    sibling
        .filter(|path| path.is_file())
        .or_else(|| development.is_file().then_some(development))
        .ok_or_else(|| UiError {
            code: "engine_server_missing".to_owned(),
        })
}

fn spawn_engine_server(server_path: &Path, root: &DataRoot) -> Result<Child, UiError> {
    let log_path = root.logs_dir().join("server.log");
    let stdout = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|_| UiError {
            code: "engine_log_unavailable".to_owned(),
        })?;
    let stderr = stdout.try_clone().map_err(|_| UiError {
        code: "engine_log_unavailable".to_owned(),
    })?;
    let mut command = Command::new(server_path);
    command
        .arg("--log")
        .arg(log_path)
        .arg("--data-dir")
        .arg(root.path())
        .current_dir(server_path.parent().unwrap_or_else(|| Path::new(".")))
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command.spawn().map_err(|_| UiError {
        code: "engine_start_failed".to_owned(),
    })
}

fn wait_for_engine_stop(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match query_engine_status() {
            Ok(_) => std::thread::sleep(Duration::from_millis(80)),
            Err(error)
                if matches!(
                    error.code.as_str(),
                    "engine_unavailable" | "engine_disconnected"
                ) =>
            {
                std::thread::sleep(Duration::from_millis(150));
                return true;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(80)),
        }
    }
    false
}

fn wait_for_engine_start(child: &mut Child, timeout: Duration) -> Result<EngineStatus, UiError> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(status) = query_engine_status() {
            return Ok(status);
        }
        if let Some(exit) = child.try_wait().map_err(|_| UiError {
            code: "engine_start_failed".to_owned(),
        })? {
            return Err(UiError {
                code: format!("engine_start_failed_{}", exit.code().unwrap_or_default()),
            });
        }
        if Instant::now() >= deadline {
            return Err(UiError {
                code: "engine_start_timeout".to_owned(),
            });
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn restart_engine(
    settings: &SettingsStateStore,
    request: RuntimeConfig,
) -> Result<EngineStatus, UiError> {
    let _operation = ENGINE_LIFECYCLE_LOCK.lock().map_err(|_| UiError {
        code: "state_lock".to_owned(),
    })?;
    request.validate().map_err(|_| UiError {
        code: "invalid_runtime_config".to_owned(),
    })?;
    let server_path = engine_server_path()?;
    let root = default_data_root();
    root.ensure_layout().map_err(|_| UiError {
        code: "data_dir_unavailable".to_owned(),
    })?;
    let available_dictionaries = discover_imported_dictionaries(&root, &[]);
    if request.dictionary_ids.iter().any(|id| {
        !available_dictionaries
            .iter()
            .any(|dictionary| dictionary.id == id.as_str())
    }) {
        return Err(UiError {
            code: "runtime_dictionary_unavailable".to_owned(),
        });
    }
    let engine_status = match query_engine_status() {
        Ok(status) => Some(status),
        Err(error) if error.code == "engine_unavailable" => None,
        Err(error) => return Err(error),
    };
    let existing = root
        .read_runtime_config()
        .map_err(|_| UiError {
            code: "runtime_config_read_failed".to_owned(),
        })?
        .unwrap_or_default();
    let generation = engine_status
        .as_ref()
        .map(|status| status.config_generation)
        .unwrap_or(existing.generation)
        .max(existing.generation)
        .checked_add(1)
        .ok_or_else(|| UiError {
            code: "runtime_config_generation_exhausted".to_owned(),
        })?;
    let stored = StoredRuntimeConfig {
        protocol_version: RUNTIME_CONFIG_VERSION,
        generation,
        profile_id: request.profile_id.clone(),
        dictionary_ids: request.dictionary_ids.clone(),
        learning_enabled: request.learning_enabled,
        log_level: request.log_level.clone(),
    };
    root.write_runtime_config(&stored).map_err(|_| UiError {
        code: "runtime_config_write_failed".to_owned(),
    })?;
    settings.update(|state| {
        state.profile_id = request.profile_id;
        state.learning_enabled = request.learning_enabled;
        state.log_level = request.log_level;
        for dictionary in &mut state.dictionaries {
            dictionary.enabled = request.dictionary_ids.iter().any(|id| id == &dictionary.id);
        }
    })?;

    if engine_status.is_some() {
        match request_engine_shutdown() {
            Ok(()) => {}
            Err(error) if error.code == "engine_unavailable" => {}
            Err(error) => return Err(error),
        }
        if !wait_for_engine_stop(Duration::from_secs(10)) {
            return Err(UiError {
                code: "engine_shutdown_timeout".to_owned(),
            });
        }
    }

    let mut child = spawn_engine_server(&server_path, &root)?;
    wait_for_engine_start(&mut child, Duration::from_secs(60))
}

static ENGINE_LIFECYCLE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Default)]
struct CandidateState {
    routing: Arc<Mutex<CandidateRouting>>,
}

#[derive(Clone, Default)]
struct CandidateWindowMetrics(Arc<Mutex<Option<u32>>>);

// Keep the transparent frame padding in sync with `.candidate-frame` in style.css.
const CANDIDATE_SHADOW_PADDING_X_PX: u32 = 20;
const CANDIDATE_SHADOW_PADDING_TOP_PX: u32 = 18;
const CANDIDATE_SHADOW_PADDING_BOTTOM_PX: u32 = 28;
const CANDIDATE_BACKDROP_MARGIN_PX: u32 = 8;
const CANDIDATE_BACKDROP_CORNER_RADIUS_PX: u32 = 20;
const CANDIDATE_SURFACE_MIN_WIDTH_PX: u32 = 280;
const CANDIDATE_WINDOW_MIN_WIDTH_PX: u32 =
    CANDIDATE_SURFACE_MIN_WIDTH_PX + CANDIDATE_SHADOW_PADDING_X_PX * 2;
const CANDIDATE_SURFACE_MIN_HEIGHT_PX: u32 = 45;
const CANDIDATE_WINDOW_MIN_HEIGHT_PX: u32 = CANDIDATE_SURFACE_MIN_HEIGHT_PX
    + CANDIDATE_SHADOW_PADDING_TOP_PX
    + CANDIDATE_SHADOW_PADDING_BOTTOM_PX
    + 1;
const CANDIDATE_WINDOW_MAX_HEIGHT_PX: u32 = 360;

fn candidate_window_width(width: u32) -> u32 {
    let max_width = u32::from(CANDIDATE_SURFACE_MAX_WIDTH_PX) + CANDIDATE_SHADOW_PADDING_X_PX * 2;
    width.clamp(CANDIDATE_WINDOW_MIN_WIDTH_PX, max_width)
}

fn candidate_window_height(height: u32) -> u32 {
    height.clamp(
        CANDIDATE_WINDOW_MIN_HEIGHT_PX,
        CANDIDATE_WINDOW_MAX_HEIGHT_PX,
    )
}

#[cfg(windows)]
fn apply_candidate_backdrop_region(
    window: &WebviewWindow,
    width: u32,
    height: u32,
    scale: f64,
) -> Result<(), UiError> {
    use windows::Win32::Graphics::Gdi::{CreateRoundRectRgn, DeleteObject, SetWindowRgn, HGDIOBJ};

    let inset_x = (CANDIDATE_SHADOW_PADDING_X_PX - CANDIDATE_BACKDROP_MARGIN_PX) as f64;
    let inset_top = (CANDIDATE_SHADOW_PADDING_TOP_PX - CANDIDATE_BACKDROP_MARGIN_PX) as f64;
    let inset_bottom = (CANDIDATE_SHADOW_PADDING_BOTTOM_PX - CANDIDATE_BACKDROP_MARGIN_PX) as f64;
    let left = (inset_x * scale).round() as i32;
    let top = (inset_top * scale).round() as i32;
    let right = width as i32 - left;
    let bottom = height as i32 - (inset_bottom * scale).round() as i32;
    let corner = (CANDIDATE_BACKDROP_CORNER_RADIUS_PX as f64 * scale).round() as i32 * 2;
    let hwnd = window.hwnd().map_err(|_| UiError {
        code: "candidate_window_handle_unavailable".to_owned(),
    })?;
    let region = unsafe { CreateRoundRectRgn(left, top, right, bottom, corner, corner) };
    if region.0.is_null() {
        return Err(UiError {
            code: "candidate_backdrop_region_create_failed".to_owned(),
        });
    }

    if unsafe { SetWindowRgn(hwnd, Some(region), true) } == 0 {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(region.0));
        }
        return Err(UiError {
            code: "candidate_backdrop_region_apply_failed".to_owned(),
        });
    }
    Ok(())
}

#[tauri::command]
fn settings_get_state(settings: State<'_, SettingsStateStore>) -> Result<SettingsState, UiError> {
    settings.get()
}

#[tauri::command]
async fn settings_get_engine_status() -> Result<Option<EngineStatus>, UiError> {
    tauri::async_runtime::spawn_blocking(|| query_engine_status().ok())
        .await
        .map_err(|_| UiError {
            code: "engine_status_task_failed".to_owned(),
        })
}

#[tauri::command]
async fn settings_restart_engine(
    settings: State<'_, SettingsStateStore>,
    request: RuntimeConfig,
) -> Result<EngineStatus, UiError> {
    let settings = settings.inner().clone();
    tauri::async_runtime::spawn_blocking(move || restart_engine(&settings, request))
        .await
        .map_err(|_| UiError {
            code: "engine_restart_task_failed".to_owned(),
        })?
}

fn persist_runtime_settings_at(root: &DataRoot, state: &SettingsState) -> Result<(), UiError> {
    root.ensure_layout().map_err(|_| UiError {
        code: "data_dir_unavailable".to_owned(),
    })?;
    let existing = root
        .read_runtime_config()
        .map_err(|_| UiError {
            code: "runtime_config_read_failed".to_owned(),
        })?
        .unwrap_or_default();
    let generation = existing.generation.checked_add(1).ok_or_else(|| UiError {
        code: "runtime_config_generation_exhausted".to_owned(),
    })?;
    let stored = StoredRuntimeConfig {
        protocol_version: RUNTIME_CONFIG_VERSION,
        generation,
        profile_id: state.profile_id.clone(),
        dictionary_ids: state
            .dictionaries
            .iter()
            .filter(|dictionary| dictionary.enabled && dictionary.id.starts_with("import-"))
            .map(|dictionary| dictionary.id.clone())
            .collect(),
        learning_enabled: state.learning_enabled,
        log_level: state.log_level.clone(),
    };
    root.write_runtime_config(&stored).map_err(|_| UiError {
        code: "runtime_config_write_failed".to_owned(),
    })
}

fn persist_runtime_settings(state: &SettingsState) -> Result<(), UiError> {
    let root = default_data_root();
    persist_runtime_settings_at(&root, state)
}

fn remove_profile_database_files(root: &DataRoot, profile_id: &str) -> Result<(), UiError> {
    let database = root.profile_db(profile_id).map_err(|_| UiError {
        code: "learning_data_path_invalid".to_owned(),
    })?;
    let mut paths = vec![database.clone()];
    let mut wal = database.clone();
    wal.set_extension("db-wal");
    paths.push(wal);
    let mut shared_memory = database.clone();
    shared_memory.set_extension("db-shm");
    paths.push(shared_memory);
    for path in paths {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                return Err(UiError {
                    code: "learning_data_reset_failed".to_owned(),
                });
            }
        }
    }
    Ok(())
}

#[tauri::command]
fn settings_set_learning(
    settings: State<'_, SettingsStateStore>,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    let _operation = ENGINE_LIFECYCLE_LOCK.lock().map_err(|_| UiError {
        code: "state_lock".to_owned(),
    })?;
    let mut next = settings.get()?;
    next.learning_enabled = enabled;
    persist_runtime_settings(&next)?;
    settings.update(|state| state.learning_enabled = enabled)
}

#[tauri::command]
fn settings_set_log_level(
    settings: State<'_, SettingsStateStore>,
    level: String,
) -> Result<SettingsState, UiError> {
    let _operation = ENGINE_LIFECYCLE_LOCK.lock().map_err(|_| UiError {
        code: "state_lock".to_owned(),
    })?;
    if !matches!(level.as_str(), "error" | "warn" | "info") {
        return Err(UiError {
            code: "invalid_log_level".to_owned(),
        });
    }
    let mut next = settings.get()?;
    next.log_level = level.clone();
    persist_runtime_settings(&next)?;
    settings.update(|state| state.log_level = level)
}

#[tauri::command]
fn settings_set_dictionary_enabled(
    settings: State<'_, SettingsStateStore>,
    id: String,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    let _operation = ENGINE_LIFECYCLE_LOCK.lock().map_err(|_| UiError {
        code: "state_lock".to_owned(),
    })?;
    let mut next = settings.get()?;
    let Some(dictionary) = next
        .dictionaries
        .iter_mut()
        .find(|dictionary| dictionary.id == id)
    else {
        return Err(UiError {
            code: "dictionary_not_found".to_owned(),
        });
    };
    dictionary.enabled = enabled;
    persist_runtime_settings(&next)?;
    settings.update(|state| {
        state.dictionaries = next.dictionaries;
    })
}

const MAX_DICTIONARY_PACK_BYTES: u64 = 64 * 1024 * 1024;
static DICTIONARY_OPERATION_LOCK: Mutex<()> = Mutex::new(());

#[tauri::command]
async fn settings_import_dictionary(
    settings: State<'_, SettingsStateStore>,
    path: String,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    let root = default_data_root();
    tauri::async_runtime::spawn_blocking(move || {
        import_dictionary_from_path(&root, &settings, Path::new(&path))
    })
    .await
    .map_err(|_| UiError {
        code: "dictionary_import_task_failed".to_owned(),
    })?
}

fn import_dictionary_from_path(
    root: &DataRoot,
    settings: &SettingsStateStore,
    source_path: &Path,
) -> Result<SettingsState, UiError> {
    let _operation = DICTIONARY_OPERATION_LOCK.lock().map_err(|_| UiError {
        code: "state_lock".to_owned(),
    })?;
    let source_name = source_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|_| {
            source_path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("yvp"))
        })
        .ok_or_else(|| UiError {
            code: "invalid_dictionary_file".to_owned(),
        })?
        .to_owned();

    let metadata = std::fs::metadata(source_path).map_err(|_| UiError {
        code: "dictionary_file_unavailable".to_owned(),
    })?;
    if metadata.len() == 0 || metadata.len() > MAX_DICTIONARY_PACK_BYTES {
        return Err(UiError {
            code: "dictionary_file_too_large".to_owned(),
        });
    }
    let file = std::fs::File::open(source_path).map_err(|_| UiError {
        code: "dictionary_file_unavailable".to_owned(),
    })?;
    let mut contents = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_DICTIONARY_PACK_BYTES + 1)
        .read_to_end(&mut contents)
        .map_err(|_| UiError {
            code: "dictionary_file_read_failed".to_owned(),
        })?;
    if contents.is_empty() || contents.len() as u64 > MAX_DICTIONARY_PACK_BYTES {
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
    root.ensure_layout().map_err(|_| UiError {
        code: "data_dir_unavailable".to_owned(),
    })?;

    let mut runtime_config = root
        .read_runtime_config()
        .map_err(|_| UiError {
            code: "dictionary_config_read_failed".to_owned(),
        })?
        .unwrap_or_default();
    if runtime_config.dictionary_ids.len() >= MAX_DICTIONARY_IDS {
        return Err(UiError {
            code: "dictionary_limit_reached".to_owned(),
        });
    }

    let mut serial = 1u64;
    let (id, target) = loop {
        let candidate_id = format!("import-{serial}");
        let candidate_target = root.dictionary_pack(&candidate_id).map_err(|_| UiError {
            code: "invalid_dictionary_id".to_owned(),
        })?;
        let directory_exists = candidate_target
            .parent()
            .is_some_and(|directory| directory.exists());
        if !directory_exists && !runtime_config.dictionary_ids.contains(&candidate_id) {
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
    let pack = yivacy_pack::encode_for_profile("pinyin", &dictionary);
    yivacy_pack::decode_for_profile("pinyin", &pack).map_err(|_| UiError {
        code: "dictionary_write_failed".to_owned(),
    })?;
    host_file::write_atomic(&target, &pack).map_err(|_| UiError {
        code: "dictionary_write_failed".to_owned(),
    })?;

    runtime_config.dictionary_ids.push(id.clone());
    if root.write_runtime_config(&runtime_config).is_err() {
        let _ = std::fs::remove_file(&target);
        if let Some(parent) = target.parent() {
            let _ = std::fs::remove_dir(parent);
        }
        return Err(UiError {
            code: "dictionary_config_write_failed".to_owned(),
        });
    }

    settings.update(|state| {
        let item = DictionaryItem {
            id: id.clone(),
            name: source_path
                .file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or("导入词库")
                .to_owned(),
            entries: u64::try_from(entries).unwrap_or(u64::MAX),
            hash: format!("sha256: {}…", &hash[..12]),
            license: "待确认".to_owned(),
            enabled: true,
            source: source_name,
        };
        if let Some(existing) = state.dictionaries.iter_mut().find(|entry| entry.id == id) {
            *existing = item;
        } else {
            state.dictionaries.push(item);
        }
    })
}

#[tauri::command]
async fn settings_remove_dictionary(
    settings: State<'_, SettingsStateStore>,
    id: String,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    let root = default_data_root();
    tauri::async_runtime::spawn_blocking(move || remove_dictionary(&root, &settings, &id))
        .await
        .map_err(|_| UiError {
            code: "dictionary_remove_task_failed".to_owned(),
        })?
}

fn remove_dictionary(
    root: &DataRoot,
    settings: &SettingsStateStore,
    id: &str,
) -> Result<SettingsState, UiError> {
    let _operation = DICTIONARY_OPERATION_LOCK.lock().map_err(|_| UiError {
        code: "state_lock".to_owned(),
    })?;
    if !id.starts_with("import-") {
        return Err(UiError {
            code: "invalid_dictionary_id".to_owned(),
        });
    }
    if !settings
        .get()?
        .dictionaries
        .iter()
        .any(|dictionary| dictionary.id == id)
    {
        return Err(UiError {
            code: "dictionary_not_found".to_owned(),
        });
    }
    let target = root.dictionary_pack(id).map_err(|_| UiError {
        code: "invalid_dictionary_id".to_owned(),
    })?;
    let mut runtime_config = root
        .read_runtime_config()
        .map_err(|_| UiError {
            code: "dictionary_config_read_failed".to_owned(),
        })?
        .unwrap_or_default();
    let original_config = runtime_config.clone();
    runtime_config
        .dictionary_ids
        .retain(|dictionary_id| dictionary_id != id);
    if runtime_config != original_config {
        root.write_runtime_config(&runtime_config)
            .map_err(|_| UiError {
                code: "dictionary_config_write_failed".to_owned(),
            })?;
    }

    if let Some(directory) = target.parent().filter(|directory| directory.exists()) {
        if std::fs::remove_dir_all(directory).is_err() {
            if runtime_config != original_config {
                let _ = root.write_runtime_config(&original_config);
            }
            return Err(UiError {
                code: "dictionary_remove_failed".to_owned(),
            });
        }
    }

    settings.update(|state| state.dictionaries.retain(|dictionary| dictionary.id != id))
}

fn with_engine_paused<T>(
    root: &DataRoot,
    operation: impl FnOnce(&DataRoot) -> Result<T, UiError>,
) -> Result<T, UiError> {
    let _operation = ENGINE_LIFECYCLE_LOCK.lock().map_err(|_| UiError {
        code: "state_lock".to_owned(),
    })?;
    let was_running = match query_engine_status() {
        Ok(_) => true,
        Err(error)
            if matches!(
                error.code.as_str(),
                "engine_unavailable" | "engine_disconnected"
            ) =>
        {
            false
        }
        Err(error) => return Err(error),
    };
    if was_running {
        match request_engine_shutdown() {
            Ok(()) => {}
            Err(error) if error.code == "engine_unavailable" => {}
            Err(error) => return Err(error),
        }
        if !wait_for_engine_stop(Duration::from_secs(10)) {
            return Err(UiError {
                code: "engine_shutdown_timeout".to_owned(),
            });
        }
    }

    let result = operation(root);
    let restart_result = if was_running {
        let server_path = engine_server_path()?;
        let mut child = spawn_engine_server(&server_path, root)?;
        wait_for_engine_start(&mut child, Duration::from_secs(60)).map(|_| ())
    } else {
        Ok(())
    };
    restart_result?;
    result
}

#[tauri::command]
fn settings_delete_user_entry(
    settings: State<'_, SettingsStateStore>,
    id: String,
) -> Result<SettingsState, UiError> {
    settings.update(|state| state.user_entries.retain(|entry| entry.id != id))
}

#[tauri::command(rename_all = "snake_case")]
async fn settings_reset_user_data(
    settings: State<'_, SettingsStateStore>,
    profile_id: String,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let state = settings.get()?;
        if state.profile_id != profile_id {
            return Err(UiError {
                code: "profile_not_found".to_owned(),
            });
        }
        let root = default_data_root();
        root.ensure_layout().map_err(|_| UiError {
            code: "data_dir_unavailable".to_owned(),
        })?;
        with_engine_paused(&root, |root| {
            remove_profile_database_files(root, &profile_id)
        })?;
        settings.update(|current| current.user_entries.clear())
    })
    .await
    .map_err(|_| UiError {
        code: "learning_data_reset_task_failed".to_owned(),
    })?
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
fn get_candidate_snapshot(
    state: State<'_, CandidateState>,
) -> Result<Option<CandidateSnapshot>, UiError> {
    state
        .routing
        .lock()
        .map(|routing| routing.snapshot().cloned())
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
    let width = candidate_window_width(width);
    let requested_height = candidate_window_height(height);
    let height = *metrics
        .0
        .lock()
        .map_err(|_| UiError {
            code: "candidate_metrics_lock".to_owned(),
        })?
        .get_or_insert(requested_height);
    let scale = window.scale_factor().unwrap_or(1.0);
    let physical_width = (f64::from(width) * scale).round() as u32;
    let physical_height = (f64::from(height) * scale).round() as u32;
    window
        .set_size(PhysicalSize::new(physical_width, physical_height))
        .map_err(|_| UiError {
            code: "candidate_resize_failed".to_owned(),
        })?;
    #[cfg(windows)]
    if let Err(error) =
        apply_candidate_backdrop_region(&window, physical_width, physical_height, scale)
    {
        ui_debug(&error.code);
    }
    Ok(())
}

#[tauri::command]
fn candidate_action(
    state: State<'_, CandidateState>,
    action: CandidateAction,
) -> Result<(), UiError> {
    action.validate().map_err(|error| UiError {
        code: format!("{error:?}"),
    })?;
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
    state
        .routing
        .lock()
        .map_err(|_| UiError {
            code: "state_lock".to_owned(),
        })?
        .send_candidate_message(message)
        .map_err(|error| UiError {
            code: match error {
                RoutingError::Invalid => "candidate_message_invalid",
                RoutingError::Unavailable => "candidate_channel_unavailable",
                RoutingError::Stale => "stale_candidate_action",
                RoutingError::Full => "candidate_channel_full",
                RoutingError::Disconnected => "candidate_channel_closed",
            }
            .to_owned(),
        })
}

#[cfg(windows)]
fn start_candidate_server(app: AppHandle, state: CandidateState) {
    let target = app.clone();
    let current = state.clone();
    if let Err(error) = candidate_pipe::start_listener(UI_PIPE_NAME, move |event| {
        route_candidate_event(&target, &current, event);
    }) {
        ui_debug(&format!("candidate listener failed: {error}"));
    }
}

#[cfg(not(windows))]
fn start_candidate_server(_app: AppHandle, _state: CandidateState) {}

#[cfg(windows)]
fn route_candidate_event(app: &AppHandle, state: &CandidateState, event: CandidatePipeEvent) {
    match event {
        CandidatePipeEvent::Connected { peer } => {
            let target = app.clone();
            let current = state.clone();
            let _ = app.run_on_main_thread(move || {
                let cleared = current
                    .routing
                    .lock()
                    .map(|mut routing| routing.connected(&peer))
                    .unwrap_or(false);
                if cleared {
                    if let Some(window) = target.get_webview_window("candidate") {
                        let _ = window.hide();
                    }
                }
            });
        }
        CandidatePipeEvent::Message { peer, message } => match message {
            CandidateMessage::Snapshot { snapshot } => {
                let target = app.clone();
                let current = state.clone();
                let _ = app.run_on_main_thread(move || {
                    let result = current
                        .routing
                        .lock()
                        .map(|mut routing| routing.apply_snapshot(&peer, snapshot.clone()))
                        .unwrap_or(Err(RoutingError::Disconnected));
                    match result {
                        Ok(true) => {
                            if let Err(error) = render_candidate_snapshot(&target, &snapshot) {
                                ui_debug(&format!("snapshot apply failed {}", error.code));
                            }
                        }
                        Ok(false) | Err(RoutingError::Stale) => {}
                        Err(error) => ui_debug(&format!("snapshot rejected {error:?}")),
                    }
                });
            }
            CandidateMessage::Intent { intent } => {
                let target = app.clone();
                let current = state.clone();
                let _ = app.run_on_main_thread(move || {
                    let accepted = current
                        .routing
                        .lock()
                        .map(|routing| routing.accepts_intent(&peer, &intent))
                        .unwrap_or(false);
                    if accepted {
                        let _ = target.emit("candidate-intent", intent);
                    }
                });
            }
            CandidateMessage::SettingsOpen => {
                let target = app.clone();
                let _ = app.run_on_main_thread(move || {
                    if let Err(error) = show_settings_window(&target) {
                        ui_debug(&format!("settings signal failed {}", error.code));
                    }
                });
            }
            CandidateMessage::Action { .. } | CandidateMessage::Viewport { .. } => {}
        },
        CandidatePipeEvent::Disconnected {
            connection,
            client_id,
        } => {
            let target = app.clone();
            let current = state.clone();
            let _ = app.run_on_main_thread(move || {
                let cleared = current
                    .routing
                    .lock()
                    .map(|mut routing| routing.disconnected(connection, &client_id))
                    .unwrap_or(false);
                if cleared {
                    if let Some(window) = target.get_webview_window("candidate") {
                        let _ = window.hide();
                    }
                }
            });
        }
    }
}
fn position_window(window: &WebviewWindow, anchor: ScreenRect) -> Result<(), UiError> {
    let (x, y) = if anchor.right > anchor.left || anchor.bottom > anchor.top {
        (anchor.left, anchor.bottom)
    } else {
        window
            .cursor_position()
            .map(|position| (position.x.round() as i32, position.y.round() as i32 + 20))
            .unwrap_or((anchor.left, anchor.bottom))
    };
    let scale = window.scale_factor().unwrap_or(1.0);
    let x_padding = (f64::from(CANDIDATE_SHADOW_PADDING_X_PX) * scale).round() as i32;
    let y_padding = (f64::from(CANDIDATE_SHADOW_PADDING_TOP_PX) * scale).round() as i32;
    window
        .set_position(Position::Physical(PhysicalPosition::new(
            x - x_padding,
            y - y_padding,
        )))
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
    state
        .routing
        .lock()
        .map_err(|_| UiError {
            code: "state_lock".to_owned(),
        })?
        .set_local_snapshot(snapshot.clone())
        .map_err(|error| UiError {
            code: format!("{error:?}"),
        })?;
    render_candidate_snapshot(app, &snapshot)
}

fn render_candidate_snapshot(app: &AppHandle, snapshot: &CandidateSnapshot) -> Result<(), UiError> {
    let window = app.get_webview_window("candidate").ok_or_else(|| UiError {
        code: "candidate_window_missing".to_owned(),
    })?;
    position_window(&window, snapshot.anchor)?;
    window
        .emit("candidate-snapshot", snapshot)
        .map_err(|_| UiError {
            code: "snapshot_emit_failed".to_owned(),
        })?;
    // Visibility is an explicit surface instruction. Content updates follow
    // composition state; leaving its document ends the composition and hides
    // the window. An empty candidate page does not by itself hide the surface.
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
        .plugin(tauri_plugin_dialog::init())
        .manage(CandidateState::default())
        .manage(CandidateWindowMetrics::default())
        .manage(SettingsStateStore::default())
        .invoke_handler(tauri::generate_handler![
            get_candidate_snapshot,
            candidate_content_size,
            candidate_action,
            candidate_viewport,
            settings_get_state,
            settings_get_engine_status,
            settings_restart_engine,
            settings_set_learning,
            settings_set_log_level,
            settings_set_dictionary_enabled,
            settings_import_dictionary,
            settings_remove_dictionary,
            settings_delete_user_entry,
            settings_reset_user_data,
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
                            let scale = window.scale_factor().unwrap_or(1.0);
                            let x_padding =
                                (f64::from(CANDIDATE_SHADOW_PADDING_X_PX) * scale).round() as i32;
                            let y_padding =
                                (f64::from(CANDIDATE_SHADOW_PADDING_TOP_PX) * scale).round() as i32;
                            let _ = window.set_position(Position::Physical(PhysicalPosition::new(
                                100 - x_padding,
                                100 - y_padding,
                            )));
                            let _ = window.show();
                            let _ = window.set_focus();
                        }
                    });
                });
            } else if let Some(window) = app.get_webview_window("candidate") {
                window.hide()?;
            }
            if !preview_mode {
                start_candidate_server(app.handle().clone(), state);
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Yivacy candidate UI");
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(candidate_window);
    yivacy_tests!(dictionary_management);
    yivacy_tests!(system_settings);
}
