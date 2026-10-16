#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod candidate_pipe;
#[path = "../../../shared/debug_log.rs"]
mod debug_log;
#[path = "../../../shared/host_data.rs"]
mod host_data;
#[path = "../../../shared/host_file.rs"]
mod host_file;
#[path = "../../../shared/log_timestamp.rs"]
mod log_timestamp;

use candidate_pipe::{CandidatePipeEvent, CandidateRouting, RoutingError};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;
#[cfg(windows)]
use tauri::window::{Effect, EffectsBuilder};
use tauri::{
    AppHandle, Emitter, Manager, Monitor, PhysicalPosition, PhysicalSize, Position, State,
    WebviewWindow, WindowEvent,
};

#[cfg(windows)]
fn configure_settings_backdrop(window: &WebviewWindow) {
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
fn disable_candidate_dwm_transitions(window: &WebviewWindow) {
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
fn acquire_single_instance() -> Option<windows::Win32::Foundation::HANDLE> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    let name: Vec<u16> = "Local\\YivacyIME-UI\0".encode_utf16().collect();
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
    let root = default_data_root();
    if !debug_log::enabled(&root.desired_config_path()) {
        return;
    }
    let path = std::env::var_os("YIVACY_TSF_DEBUG_FILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.logs_dir().join("ui.log"));
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(
            file,
            "{}",
            log_timestamp::timestamped(&format!("Yivacy UI DEBUG {message}"))
        );
    }
}
use yivacy_data::RuntimeConfig as StoredRuntimeConfig;
use yivacy_data::{
    default_runtime_config, CandidatePreference, DataError, DataRoot, MAX_DICTIONARY_IDS,
    RUNTIME_CONFIG_VERSION,
};
use yivacy_ipc::engine::{
    decode_engine_response, encode_engine_request, EngineRequest, EngineResponse, EngineStatus,
    HelloRequest, RuntimeConfig, UserDictionaryClearRequest, UserDictionaryClearScope,
    UserDictionaryDeleteRequest, UserDictionaryLayer, UserDictionaryPageRequest,
    UserDictionaryPageResponse, ENGINE_PIPE_NAME,
};
use yivacy_ipc::{
    CandidateAction, CandidateMessage, CandidateSnapshot, CandidateViewport, ScreenRect,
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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct OctagramModelItem {
    id: String,
    name: String,
    bytes: u64,
    sha256: String,
    enabled: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct OctagramMetadata {
    name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct UserDictionaryCounts {
    frequency_count: u64,
    permanent_count: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct SettingsState {
    learning_enabled: bool,
    #[serde(default = "default_true")]
    default_dictionary_enabled: bool,
    max_correction_edits: u8,
    #[serde(default)]
    candidate_preference: CandidatePreference,
    #[serde(default = "default_user_context_weight_percent")]
    user_context_weight_percent: u8,
    #[serde(default = "default_boundary_penalty_units")]
    boundary_penalty_units: u8,
    data_dir: String,
    log_level: String,
    dictionaries: Vec<DictionaryItem>,
    octagram_models: Vec<OctagramModelItem>,
    user_dictionary_counts: Option<UserDictionaryCounts>,
    /// Effective key mappings parsed from the expert-edited config.json.
    key_mapping_json: String,
}

#[derive(Clone, Debug, Deserialize)]
struct SettingsRuntimeRequest {
    dictionary_ids: Vec<String>,
    #[serde(default = "default_true")]
    default_dictionary_enabled: bool,
    #[serde(default)]
    octagram_model_id: Option<String>,
    learning_enabled: bool,
    max_correction_edits: u8,
    #[serde(default)]
    candidate_preference: CandidatePreference,
    #[serde(default = "default_user_context_weight_percent")]
    user_context_weight_percent: u8,
    #[serde(default = "default_boundary_penalty_units")]
    boundary_penalty_units: u8,
    log_level: String,
}

impl SettingsRuntimeRequest {
    fn validate(&self) -> Result<(), yivacy_ipc::ProtocolErrorCode> {
        if self.user_context_weight_percent > 50 || self.boundary_penalty_units > 64 {
            return Err(yivacy_ipc::ProtocolErrorCode::InvalidRequest);
        }
        RuntimeConfig {
            dictionary_ids: self.dictionary_ids.clone(),
            default_dictionary_enabled: self.default_dictionary_enabled,
            learning_enabled: self.learning_enabled,
            max_correction_edits: self.max_correction_edits,
            log_level: self.log_level.clone(),
            key_mappings: Vec::new(),
        }
        .validate()
    }
}

const fn default_user_context_weight_percent() -> u8 {
    20
}

const fn default_true() -> bool {
    true
}

const fn default_boundary_penalty_units() -> u8 {
    32
}

#[derive(Clone, Default)]
struct SettingsStateStore(Arc<Mutex<Option<SettingsState>>>);

impl SettingsStateStore {
    fn get(&self) -> Result<SettingsState, UiError> {
        let mut state = self.0.lock().map_err(|_| UiError::new("state_lock"))?;
        Ok(state.get_or_insert_with(default_settings).clone())
    }

    fn update(&self, update: impl FnOnce(&mut SettingsState)) -> Result<SettingsState, UiError> {
        let mut state = self.0.lock().map_err(|_| UiError::new("state_lock"))?;
        let current = state.get_or_insert_with(default_settings);
        update(current);
        Ok(current.clone())
    }

    fn update_runtime(
        &self,
        root: &DataRoot,
        update: impl FnOnce(&mut SettingsState) -> Result<(), UiError>,
    ) -> Result<SettingsState, UiError> {
        let _operation = ENGINE_LIFECYCLE_LOCK
            .lock()
            .map_err(|_| UiError::new("state_lock"))?;
        let mut state = self.0.lock().map_err(|_| UiError::new("state_lock"))?;
        let current = state.get_or_insert_with(default_settings);
        let mut next = current.clone();
        update(&mut next)?;
        persist_runtime_settings_at(root, &next)?;
        next.key_mapping_json = read_key_mapping_json(root)?;
        *current = next;
        Ok(current.clone())
    }

    fn reset_key_mappings(&self, root: &DataRoot) -> Result<SettingsState, UiError> {
        let defaults =
            default_runtime_config().map_err(|_| UiError::new("runtime_config_read_failed"))?;
        let _operation = ENGINE_LIFECYCLE_LOCK
            .lock()
            .map_err(|_| UiError::new("state_lock"))?;
        let mut state = self.0.lock().map_err(|_| UiError::new("state_lock"))?;
        let current = state.get_or_insert_with(default_settings);
        let mut next = current.clone();
        let mut config = read_or_create_runtime_config(root)
            .map_err(|_| UiError::new("runtime_config_read_failed"))?;
        config.generation = config
            .generation
            .checked_add(1)
            .ok_or_else(|| UiError::new("runtime_config_generation_exhausted"))?;
        config.key_mappings = defaults.key_mappings;
        next.key_mapping_json = serde_json::to_string_pretty(&config.key_mappings)
            .map_err(|_| UiError::new("runtime_config_write_failed"))?;
        root.write_runtime_config(&config)
            .map_err(|_| UiError::new("runtime_config_write_failed"))?;
        *current = next.clone();
        Ok(next)
    }

    fn get_with_key_mapping_json(&self, root: &DataRoot) -> Result<SettingsState, UiError> {
        let key_mapping_json = read_key_mapping_json(root)?;
        let mut state = self.0.lock().map_err(|_| UiError::new("state_lock"))?;
        let current = state.get_or_insert_with(default_settings);
        current.key_mapping_json = key_mapping_json;
        Ok(current.clone())
    }
}

fn default_settings() -> SettingsState {
    let root = default_data_root();
    let _ = root.ensure_layout();
    let config = read_or_create_runtime_config(&root)
        .ok()
        .unwrap_or_default();
    let dictionaries = discover_imported_dictionaries(&root, &config.dictionary_ids);
    let octagram_models = discover_octagram_models(&root, config.octagram_model_id.as_deref());
    let key_mapping_json =
        serde_json::to_string_pretty(&config.key_mappings).unwrap_or_else(|_| "[]".to_owned());
    SettingsState {
        learning_enabled: config.learning_enabled,
        default_dictionary_enabled: config.default_dictionary_enabled,
        max_correction_edits: config.max_correction_edits,
        candidate_preference: config.candidate_preference,
        user_context_weight_percent: config.user_context_weight_percent,
        boundary_penalty_units: config.boundary_penalty_units,
        data_dir: root.path().to_string_lossy().into_owned(),
        log_level: config.log_level,
        dictionaries,
        octagram_models,
        user_dictionary_counts: None,
        key_mapping_json,
    }
}

fn default_data_root() -> DataRoot {
    DataRoot::from_path(host_data::default_data_dir())
        .expect("the host data directory should be absolute")
}

fn read_or_create_runtime_config(root: &DataRoot) -> Result<StoredRuntimeConfig, DataError> {
    root.read_or_create_runtime_config()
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
        let Ok(entries) = yivacy_pack::decode(&contents) else {
            continue;
        };
        let hash = Sha256::digest(&contents)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        dictionaries.push(DictionaryItem {
            id: id.to_owned(),
            name: id.trim_start_matches("import-").to_owned(),
            entries: u64::try_from(entries.len()).unwrap_or(u64::MAX),
            hash: format!("sha256: {}…", &hash[..12]),
            license: "待确认".to_owned(),
            enabled: enabled_ids.iter().any(|enabled_id| enabled_id == id),
            source: "本地导入".to_owned(),
        });
    }
    dictionaries.sort_by(|left, right| left.id.cmp(&right.id));
    dictionaries
}

fn discover_octagram_models(root: &DataRoot, active_id: Option<&str>) -> Vec<OctagramModelItem> {
    let Ok(entries) = std::fs::read_dir(root.octagram_models_dir()) else {
        return Vec::new();
    };
    let mut models = Vec::new();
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
        let Ok(model_path) = root.octagram_model(id) else {
            continue;
        };
        if validate_octagram_file(&model_path).is_err() {
            continue;
        }
        let Ok(metadata) = std::fs::metadata(&model_path) else {
            continue;
        };
        let name = root
            .octagram_model_metadata(id)
            .ok()
            .and_then(|metadata_path| std::fs::read(metadata_path).ok())
            .and_then(|bytes| serde_json::from_slice::<OctagramMetadata>(&bytes).ok())
            .map(|metadata| metadata.name)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| id.trim_start_matches("import-").to_owned());
        let Ok(sha256) = sha256_file_hex(&model_path) else {
            continue;
        };
        models.push(OctagramModelItem {
            id: id.to_owned(),
            name,
            bytes: metadata.len(),
            sha256,
            enabled: active_id == Some(id),
        });
    }
    models.sort_by(|left, right| left.id.cmp(&right.id));
    models
}

fn sha256_file_hex(path: &Path) -> Result<String, std::io::Error> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[cfg(not(test))]
fn validate_octagram_file(path: &Path) -> Result<(), UiError> {
    let server_path = engine_server_path()?;
    let mut command = std::process::Command::new(server_path);
    command.arg("--validate-octagram").arg(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command
        .output()
        .map_err(|_| UiError::new("octagram_validator_unavailable"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(UiError::new("invalid_octagram_model"))
    }
}

#[cfg(test)]
fn validate_octagram_file(path: &Path) -> Result<(), UiError> {
    // Settings tests use a small fixture check so the candidate-window test
    // binary does not link the engine. Production validation runs in
    // yivacy-server through the engine facade.
    let bytes = std::fs::read(path).map_err(|_| UiError::new("invalid_octagram_model"))?;
    const FORMAT: &[u8] = b"Rime::Grammar/1.0";
    if bytes.len() == 52
        && bytes.get(..FORMAT.len()) == Some(FORMAT)
        && bytes.get(36..40) == Some(&2u32.to_le_bytes())
        && bytes.get(40..44) == Some(&4i32.to_le_bytes())
        && bytes.get(44..48) == Some(&0u32.to_le_bytes())
        && bytes.get(48..52) == Some(&1u32.to_le_bytes())
    {
        Ok(())
    } else {
        Err(UiError::new("invalid_octagram_model"))
    }
}

#[derive(Clone, Debug, Serialize)]
struct UiError {
    code: String,
}

impl UiError {
    fn new(code: impl Into<String>) -> Self {
        Self { code: code.into() }
    }
}

fn engine_exchange(
    stream: &mut PipeStream,
    request: &EngineRequest,
    timeout: Duration,
) -> Result<EngineResponse, UiError> {
    let payload =
        encode_engine_request(request).map_err(|_| UiError::new("engine_invalid_request"))?;
    let deadline = std::time::Instant::now() + timeout;
    write_frame_timeout(stream, &payload, timeout)
        .map_err(|_| UiError::new("engine_write_failed"))?;
    let bytes = read_frame_timeout(
        stream,
        deadline.saturating_duration_since(std::time::Instant::now()),
    )
    .map_err(|_| UiError::new("engine_read_failed"))?
    .ok_or_else(|| UiError::new("engine_disconnected"))?;
    decode_engine_response(&bytes).map_err(|_| UiError::new("engine_invalid_response"))
}

fn connect_engine(client_id: &str) -> Result<PipeStream, UiError> {
    let mut stream = PipeStream::connect(ENGINE_PIPE_NAME, Duration::from_millis(500))
        .map_err(|_| UiError::new("engine_unavailable"))?;
    let hello = EngineRequest::Hello(HelloRequest {
        client_id: client_id.to_owned(),
    });
    match engine_exchange(&mut stream, &hello, Duration::from_secs(2))? {
        EngineResponse::Hello(_) => Ok(stream),
        _ => Err(UiError::new("engine_handshake_failed")),
    }
}

fn query_engine_status() -> Result<EngineStatus, UiError> {
    let mut stream = connect_engine("settings-ui-status")?;
    match engine_exchange(&mut stream, &EngineRequest::Status, Duration::from_secs(2))? {
        EngineResponse::Status(response) => Ok(response.status),
        EngineResponse::Error(error) => Err(UiError::new(format!("engine_status_{}", error.code))),
        _ => Err(UiError::new("engine_status_invalid_response")),
    }
}

fn exchange_user_dictionary_page(
    stream: &mut PipeStream,
    layer: UserDictionaryLayer,
) -> Result<UserDictionaryPageResponse, UiError> {
    let request = EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
        layer,
        offset: 0,
        page_size: 1,
    });
    match engine_exchange(stream, &request, Duration::from_secs(2))? {
        EngineResponse::UserDictionaryPage(page) => Ok(page),
        EngineResponse::Error(error) => {
            Err(UiError::new(format!("user_dictionary_{}", error.code)))
        }
        _ => Err(UiError::new("user_dictionary_invalid_response")),
    }
}

fn query_user_dictionary_counts() -> Result<UserDictionaryCounts, UiError> {
    let mut stream = connect_engine("settings-ui-user-dictionary-counts")?;
    let frequency = exchange_user_dictionary_page(&mut stream, UserDictionaryLayer::Frequency)?;
    let permanent = exchange_user_dictionary_page(&mut stream, UserDictionaryLayer::Permanent)?;
    Ok(UserDictionaryCounts {
        frequency_count: frequency.total_count,
        permanent_count: permanent.total_count,
    })
}

fn exchange_user_dictionary_request(
    request: &EngineRequest,
    client_id: &str,
) -> Result<(), UiError> {
    let mut stream = connect_engine(client_id)?;
    match engine_exchange(&mut stream, request, Duration::from_secs(2))? {
        EngineResponse::Ack => Ok(()),
        EngineResponse::Error(error) => {
            Err(UiError::new(format!("user_dictionary_{}", error.code)))
        }
        _ => Err(UiError::new("user_dictionary_invalid_response")),
    }
}

fn is_engine_offline(error: &UiError) -> bool {
    matches!(
        error.code.as_str(),
        "engine_unavailable" | "engine_disconnected"
    )
}

fn engine_status_result(
    result: Result<EngineStatus, UiError>,
) -> Result<Option<EngineStatus>, UiError> {
    match result {
        Ok(status) => Ok(Some(status)),
        Err(error) if is_engine_offline(&error) => Ok(None),
        Err(error) => Err(error),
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
        EngineResponse::Error(error) => {
            Err(UiError::new(format!("engine_shutdown_{}", error.code)))
        }
        _ => Err(UiError::new("engine_shutdown_invalid_response")),
    }
}

fn engine_server_path() -> Result<std::path::PathBuf, UiError> {
    let current =
        std::env::current_exe().map_err(|_| UiError::new("engine_restart_path_unavailable"))?;
    let sibling = current
        .parent()
        .map(|directory| directory.join("yivacy-server.exe"));
    let development =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../artifacts/yivacy-server.exe");
    sibling
        .filter(|path| path.is_file())
        .or_else(|| development.is_file().then_some(development))
        .ok_or_else(|| UiError::new("engine_server_missing"))
}

fn spawn_engine_server(server_path: &Path, root: &DataRoot) -> Result<Child, UiError> {
    let log_path = root.logs_dir().join("server.log");
    let stdout = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|_| UiError::new("engine_log_unavailable"))?;
    let stderr = stdout
        .try_clone()
        .map_err(|_| UiError::new("engine_log_unavailable"))?;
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
    command
        .spawn()
        .map_err(|_| UiError::new("engine_start_failed"))
}

fn wait_for_engine_stop(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match query_engine_status() {
            Ok(_) => std::thread::sleep(Duration::from_millis(80)),
            Err(error) if is_engine_offline(&error) => {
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
        if let Some(exit) = child
            .try_wait()
            .map_err(|_| UiError::new("engine_start_failed"))?
        {
            return Err(UiError::new(format!(
                "engine_start_failed_{}",
                exit.code().unwrap_or_default()
            )));
        }
        if Instant::now() >= deadline {
            return Err(UiError::new("engine_start_timeout"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn restart_engine(
    settings: &SettingsStateStore,
    request: SettingsRuntimeRequest,
) -> Result<EngineStatus, UiError> {
    let _operation = ENGINE_LIFECYCLE_LOCK
        .lock()
        .map_err(|_| UiError::new("state_lock"))?;
    request
        .validate()
        .map_err(|_| UiError::new("invalid_runtime_config"))?;
    let server_path = engine_server_path()?;
    let root = default_data_root();
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    let available_dictionaries = discover_imported_dictionaries(&root, &[]);
    if request.dictionary_ids.iter().any(|id| {
        !available_dictionaries
            .iter()
            .any(|dictionary| dictionary.id == id.as_str())
    }) {
        return Err(UiError::new("runtime_dictionary_unavailable"));
    }
    if let Some(id) = request.octagram_model_id.as_deref() {
        let model = root
            .octagram_model(id)
            .map_err(|_| UiError::new("runtime_octagram_unavailable"))?;
        validate_octagram_file(&model).map_err(|_| UiError::new("runtime_octagram_unavailable"))?;
    }
    let engine_status = match query_engine_status() {
        Ok(status) => Some(status),
        Err(error) if error.code == "engine_unavailable" => None,
        Err(error) => return Err(error),
    };
    let existing = read_or_create_runtime_config(&root)
        .map_err(|_| UiError::new("runtime_config_read_failed"))?;
    let generation = engine_status
        .as_ref()
        .map(|status| status.config_generation)
        .unwrap_or(existing.generation)
        .max(existing.generation)
        .checked_add(1)
        .ok_or_else(|| UiError::new("runtime_config_generation_exhausted"))?;
    let stored = StoredRuntimeConfig {
        protocol_version: RUNTIME_CONFIG_VERSION,
        generation,
        dictionary_ids: request.dictionary_ids.clone(),
        default_dictionary_enabled: request.default_dictionary_enabled,
        octagram_model_id: request.octagram_model_id.clone(),
        learning_enabled: request.learning_enabled,
        max_correction_edits: request.max_correction_edits,
        candidate_preference: request.candidate_preference,
        user_context_weight_percent: request.user_context_weight_percent,
        boundary_penalty_units: request.boundary_penalty_units,
        log_level: request.log_level.clone(),
        key_mappings: existing.key_mappings.clone(),
    };
    root.write_runtime_config(&stored)
        .map_err(|_| UiError::new("runtime_config_write_failed"))?;
    settings.update(|state| {
        state.learning_enabled = request.learning_enabled;
        state.default_dictionary_enabled = request.default_dictionary_enabled;
        state.max_correction_edits = request.max_correction_edits;
        state.candidate_preference = request.candidate_preference;
        state.user_context_weight_percent = request.user_context_weight_percent;
        state.boundary_penalty_units = request.boundary_penalty_units;
        state.log_level = request.log_level;
        state.key_mapping_json = serde_json::to_string_pretty(&existing.key_mappings)
            .unwrap_or_else(|_| "[]".to_owned());
        for model in &mut state.octagram_models {
            model.enabled = request.octagram_model_id.as_deref() == Some(model.id.as_str());
        }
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
            return Err(UiError::new("engine_shutdown_timeout"));
        }
    }

    let mut child = spawn_engine_server(&server_path, &root)?;
    wait_for_engine_start(&mut child, Duration::from_secs(60))
}

static ENGINE_LIFECYCLE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Default)]
struct CandidateState {
    routing: Arc<Mutex<CandidateRouting>>,
    visibility_generation: Arc<AtomicU64>,
}

const CANDIDATE_FADE_OUT_MS: u64 = 160;
const CANDIDATE_FADE_OUT_DURATION: Duration = Duration::from_millis(CANDIDATE_FADE_OUT_MS);

// Keep the transparent frame padding in sync with `.candidate-frame` in style.css.
const CANDIDATE_SHADOW_PADDING_X_PX: u32 = 20;
const CANDIDATE_SHADOW_PADDING_TOP_PX: u32 = 18;
const CANDIDATE_SHADOW_PADDING_BOTTOM_PX: u32 = 28;
const CANDIDATE_SURFACE_MIN_WIDTH_PX: u32 = 280;
const CANDIDATE_WINDOW_MIN_WIDTH_PX: u32 =
    CANDIDATE_SURFACE_MIN_WIDTH_PX + CANDIDATE_SHADOW_PADDING_X_PX * 2;
const CANDIDATE_SURFACE_MIN_HEIGHT_PX: u32 = 45;
const CANDIDATE_WINDOW_MIN_HEIGHT_PX: u32 = CANDIDATE_SURFACE_MIN_HEIGHT_PX
    + CANDIDATE_SHADOW_PADDING_TOP_PX
    + CANDIDATE_SHADOW_PADDING_BOTTOM_PX
    + 1;
const CANDIDATE_WINDOW_MAX_HEIGHT_PX: u32 = 360;

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CandidateWindowLimits {
    max_window_width: u32,
    max_window_height: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CandidateWorkArea {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl CandidateWorkArea {
    fn width(self) -> u32 {
        (i64::from(self.right) - i64::from(self.left)).clamp(0, i64::from(u32::MAX)) as u32
    }

    fn height(self) -> u32 {
        (i64::from(self.bottom) - i64::from(self.top)).clamp(0, i64::from(u32::MAX)) as u32
    }
}

#[derive(Clone, Copy, Debug)]
struct CandidateDisplay {
    work_area: CandidateWorkArea,
    scale_factor: f64,
    anchor: ScreenRect,
}

fn candidate_window_width(width: u32, max_width: u32) -> u32 {
    let max_width = max_width.max(1);
    width.clamp(CANDIDATE_WINDOW_MIN_WIDTH_PX.min(max_width), max_width)
}

fn candidate_window_height(height: u32, max_height: u32) -> u32 {
    let max_height = max_height.min(CANDIDATE_WINDOW_MAX_HEIGHT_PX).max(1);
    height.clamp(CANDIDATE_WINDOW_MIN_HEIGHT_PX.min(max_height), max_height)
}

fn candidate_anchor_is_valid(anchor: ScreenRect) -> bool {
    anchor.right > anchor.left || anchor.bottom > anchor.top
}

fn candidate_anchor_center(anchor: ScreenRect) -> (i32, i32) {
    (
        ((i64::from(anchor.left) + i64::from(anchor.right)) / 2) as i32,
        ((i64::from(anchor.top) + i64::from(anchor.bottom)) / 2) as i32,
    )
}

fn candidate_fallback_anchor(
    cursor: Option<(i32, i32)>,
    work_area: CandidateWorkArea,
) -> ScreenRect {
    let (x, y) = cursor.unwrap_or_else(|| {
        (
            work_area
                .left
                .saturating_add((work_area.width() / 2) as i32),
            work_area
                .top
                .saturating_add((work_area.height() / 2) as i32),
        )
    });
    let y = if cursor.is_some() {
        y.saturating_add(20)
    } else {
        y
    };
    ScreenRect {
        left: x,
        top: y,
        right: x,
        bottom: y,
    }
}

fn candidate_monitor_contains_point(monitor: &Monitor, point: (i32, i32)) -> bool {
    let origin = monitor.position();
    let size = monitor.size();
    let right = i64::from(origin.x) + i64::from(size.width);
    let bottom = i64::from(origin.y) + i64::from(size.height);
    i64::from(point.0) >= i64::from(origin.x)
        && i64::from(point.0) < right
        && i64::from(point.1) >= i64::from(origin.y)
        && i64::from(point.1) < bottom
}

fn candidate_work_area(monitor: &Monitor) -> CandidateWorkArea {
    let work_area = monitor.work_area();
    let mut area = CandidateWorkArea {
        left: work_area.position.x,
        top: work_area.position.y,
        right: work_area
            .position
            .x
            .saturating_add(i32::try_from(work_area.size.width).unwrap_or(i32::MAX)),
        bottom: work_area
            .position
            .y
            .saturating_add(i32::try_from(work_area.size.height).unwrap_or(i32::MAX)),
    };
    if area.width() == 0 || area.height() == 0 {
        let position = monitor.position();
        let size = monitor.size();
        area = CandidateWorkArea {
            left: position.x,
            top: position.y,
            right: position
                .x
                .saturating_add(i32::try_from(size.width).unwrap_or(i32::MAX)),
            bottom: position
                .y
                .saturating_add(i32::try_from(size.height).unwrap_or(i32::MAX)),
        };
    }
    area
}

fn candidate_display(
    window: &WebviewWindow,
    anchor: ScreenRect,
) -> Result<CandidateDisplay, UiError> {
    let monitors = window.available_monitors().unwrap_or_default();
    let cursor = window
        .cursor_position()
        .ok()
        .map(|position| (position.x.round() as i32, position.y.round() as i32));
    let anchor_point = candidate_anchor_is_valid(anchor).then(|| candidate_anchor_center(anchor));
    let anchor_monitor = anchor_point.and_then(|point| {
        monitors
            .iter()
            .find(|monitor| candidate_monitor_contains_point(monitor, point))
            .cloned()
    });
    let cursor_monitor = cursor.and_then(|point| {
        monitors
            .iter()
            .find(|monitor| candidate_monitor_contains_point(monitor, point))
            .cloned()
    });
    let anchor_monitor_is_valid = anchor_monitor.is_some();
    let cursor_monitor_is_valid = cursor_monitor.is_some();
    let monitor = anchor_monitor
        .or(cursor_monitor)
        .or_else(|| window.primary_monitor().ok().flatten())
        .or_else(|| monitors.into_iter().next())
        .ok_or_else(|| UiError::new("candidate_monitor_missing"))?;
    let work_area = candidate_work_area(&monitor);
    let effective_anchor = if candidate_anchor_is_valid(anchor) && anchor_monitor_is_valid {
        anchor
    } else {
        candidate_fallback_anchor(cursor.filter(|_| cursor_monitor_is_valid), work_area)
    };
    let scale_factor = monitor.scale_factor();
    Ok(CandidateDisplay {
        work_area,
        scale_factor: if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            window.scale_factor().unwrap_or(1.0)
        },
        anchor: effective_anchor,
    })
}

fn candidate_window_limits_for_display(display: CandidateDisplay) -> CandidateWindowLimits {
    CandidateWindowLimits {
        max_window_width: (f64::from(display.work_area.width()) / display.scale_factor)
            .floor()
            .max(1.0) as u32,
        max_window_height: (f64::from(display.work_area.height()) / display.scale_factor)
            .floor()
            .max(1.0) as u32,
    }
}

fn candidate_window_position(
    anchor: ScreenRect,
    work_area: CandidateWorkArea,
    size: PhysicalSize<u32>,
    scale_factor: f64,
) -> PhysicalPosition<i32> {
    let width = size.width.min(work_area.width()).max(1);
    let height = size.height.min(work_area.height()).max(1);
    let x_padding = (f64::from(CANDIDATE_SHADOW_PADDING_X_PX) * scale_factor).round() as i64;
    let top_padding = (f64::from(CANDIDATE_SHADOW_PADDING_TOP_PX) * scale_factor).round() as i64;
    let bottom_padding =
        (f64::from(CANDIDATE_SHADOW_PADDING_BOTTOM_PX) * scale_factor).round() as i64;
    let area_left = i64::from(work_area.left);
    let area_top = i64::from(work_area.top);
    let area_right = i64::from(work_area.right);
    let area_bottom = i64::from(work_area.bottom);
    let width = i64::from(width);
    let height = i64::from(height);

    let below_x = i64::from(anchor.left) - x_padding;
    let shifted_left_x = i64::from(anchor.right) + x_padding - width;
    let fits_horizontally = |x: i64| x >= area_left && x + width <= area_right;
    let desired_x = if fits_horizontally(below_x) {
        below_x
    } else if fits_horizontally(shifted_left_x) {
        shifted_left_x
    } else {
        below_x
    };
    let x = desired_x.clamp(area_left, (area_right - width).max(area_left));

    let below_y = i64::from(anchor.bottom) - top_padding;
    let above_y = i64::from(anchor.top) + bottom_padding - height;
    let fits_vertically = |y: i64| y >= area_top && y + height <= area_bottom;
    let desired_y = if fits_vertically(below_y) {
        below_y
    } else if fits_vertically(above_y) {
        above_y
    } else {
        let room_below = (area_bottom - below_y).clamp(0, height);
        let room_above = (i64::from(anchor.top) - area_top).clamp(0, height);
        if room_above > room_below {
            above_y
        } else {
            below_y
        }
    };
    let y = desired_y.clamp(area_top, (area_bottom - height).max(area_top));
    PhysicalPosition::new(x as i32, y as i32)
}

fn candidate_physical_size(
    width: u32,
    height: u32,
    display: CandidateDisplay,
) -> PhysicalSize<u32> {
    let limits = candidate_window_limits_for_display(display);
    let width = candidate_window_width(width, limits.max_window_width);
    let height = candidate_window_height(height, limits.max_window_height);
    PhysicalSize::new(
        ((f64::from(width) * display.scale_factor).round() as u32)
            .min(display.work_area.width())
            .max(1),
        ((f64::from(height) * display.scale_factor).round() as u32)
            .min(display.work_area.height())
            .max(1),
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CandidateWindowGeometryPlan {
    target_size: PhysicalSize<u32>,
    safe_initial_size: Option<PhysicalSize<u32>>,
    intermediate_position: PhysicalPosition<i32>,
    final_position: PhysicalPosition<i32>,
    resize: bool,
    move_to_intermediate: bool,
    move_to_final: bool,
}

fn candidate_window_geometry_plan(
    display: CandidateDisplay,
    current_size: PhysicalSize<u32>,
    current_position: Option<PhysicalPosition<i32>>,
    requested_size: PhysicalSize<u32>,
) -> CandidateWindowGeometryPlan {
    let maximum = PhysicalSize::new(
        display.work_area.width().max(1),
        display.work_area.height().max(1),
    );
    let target_size = PhysicalSize::new(
        requested_size.width.min(maximum.width).max(1),
        requested_size.height.min(maximum.height).max(1),
    );
    let safe_current_size = PhysicalSize::new(
        current_size.width.min(maximum.width).max(1),
        current_size.height.min(maximum.height).max(1),
    );
    let safe_initial_size = (current_size != safe_current_size).then_some(safe_current_size);
    let intermediate_size = PhysicalSize::new(
        safe_current_size.width.max(target_size.width),
        safe_current_size.height.max(target_size.height),
    );
    let intermediate_position = candidate_window_position(
        display.anchor,
        display.work_area,
        intermediate_size,
        display.scale_factor,
    );
    let final_position = candidate_window_position(
        display.anchor,
        display.work_area,
        target_size,
        display.scale_factor,
    );

    CandidateWindowGeometryPlan {
        target_size,
        safe_initial_size,
        intermediate_position,
        final_position,
        resize: safe_current_size != target_size,
        move_to_intermediate: current_position != Some(intermediate_position),
        move_to_final: intermediate_position != final_position,
    }
}

fn apply_candidate_window_geometry(
    window: &WebviewWindow,
    display: CandidateDisplay,
    requested_size: PhysicalSize<u32>,
) -> Result<(), UiError> {
    let plan = candidate_window_geometry_plan(
        display,
        window.outer_size().unwrap_or(requested_size),
        window.outer_position().ok(),
        requested_size,
    );
    if let Some(safe_size) = plan.safe_initial_size {
        window
            .set_size(safe_size)
            .map_err(|_| UiError::new("candidate_resize_failed"))?;
    }
    let mut current_position = window.outer_position().ok();
    if plan.move_to_intermediate && current_position != Some(plan.intermediate_position) {
        window
            .set_position(Position::Physical(plan.intermediate_position))
            .map_err(|_| UiError::new("candidate_position_failed"))?;
        current_position = Some(plan.intermediate_position);
    }
    if plan.resize {
        window
            .set_size(plan.target_size)
            .map_err(|_| UiError::new("candidate_resize_failed"))?;
    }
    if plan.move_to_final && current_position != Some(plan.final_position) {
        window
            .set_position(Position::Physical(plan.final_position))
            .map_err(|_| UiError::new("candidate_position_failed"))?;
    }
    Ok(())
}

#[tauri::command]
async fn settings_get_state(
    settings: State<'_, SettingsStateStore>,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let user_dictionary_counts = query_user_dictionary_counts().ok();
        settings.update(|state| state.user_dictionary_counts = user_dictionary_counts)?;
        settings.get_with_key_mapping_json(&default_data_root())
    })
    .await
    .map_err(|_| UiError::new("settings_state_task_failed"))?
}

#[tauri::command]
async fn settings_get_user_dictionary_page(
    layer: UserDictionaryLayer,
    offset: u64,
    page_size: u8,
) -> Result<UserDictionaryPageResponse, UiError> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut stream = connect_engine("settings-ui-user-dictionary-page")?;
        let request = EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
            layer,
            offset,
            page_size,
        });
        match engine_exchange(&mut stream, &request, Duration::from_secs(2))? {
            EngineResponse::UserDictionaryPage(page) => Ok(page),
            EngineResponse::Error(error) => {
                Err(UiError::new(format!("user_dictionary_{}", error.code)))
            }
            _ => Err(UiError::new("user_dictionary_invalid_response")),
        }
    })
    .await
    .map_err(|_| UiError::new("user_dictionary_page_task_failed"))?
}

#[tauri::command]
fn settings_open_data_directory() -> Result<String, UiError> {
    let root = default_data_root();
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;

    #[cfg(windows)]
    {
        Command::new("explorer.exe")
            .arg(root.path())
            .spawn()
            .map_err(|_| UiError::new("open_data_directory_failed"))?;
        Ok(root.path().to_string_lossy().into_owned())
    }

    #[cfg(not(windows))]
    {
        Err(UiError::new("open_data_directory_unsupported"))
    }
}

#[tauri::command]
async fn settings_get_engine_status() -> Result<Option<EngineStatus>, UiError> {
    tauri::async_runtime::spawn_blocking(|| engine_status_result(query_engine_status()))
        .await
        .map_err(|_| UiError::new("engine_status_task_failed"))?
}

#[tauri::command]
async fn settings_reset_key_mappings(
    settings: State<'_, SettingsStateStore>,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    let root = default_data_root();
    tauri::async_runtime::spawn_blocking(move || settings.reset_key_mappings(&root))
        .await
        .map_err(|_| UiError::new("runtime_config_reset_task_failed"))?
}

#[tauri::command]
async fn settings_restart_engine(
    settings: State<'_, SettingsStateStore>,
    request: SettingsRuntimeRequest,
) -> Result<EngineStatus, UiError> {
    let settings = settings.inner().clone();
    tauri::async_runtime::spawn_blocking(move || restart_engine(&settings, request))
        .await
        .map_err(|_| UiError::new("engine_restart_task_failed"))?
}

fn persist_runtime_settings_at(root: &DataRoot, state: &SettingsState) -> Result<(), UiError> {
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    let existing = match root
        .read_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?
    {
        Some(existing) => existing,
        None => read_or_create_runtime_config(root)
            .map_err(|_| UiError::new("runtime_config_write_failed"))?,
    };
    let generation = existing
        .generation
        .checked_add(1)
        .ok_or_else(|| UiError::new("runtime_config_generation_exhausted"))?;
    let enabled_octagram_models = state
        .octagram_models
        .iter()
        .filter(|model| model.enabled)
        .map(|model| model.id.clone())
        .collect::<Vec<_>>();
    if enabled_octagram_models.len() > 1 {
        return Err(UiError::new("multiple_octagram_models_enabled"));
    }
    let stored = StoredRuntimeConfig {
        protocol_version: RUNTIME_CONFIG_VERSION,
        generation,
        dictionary_ids: state
            .dictionaries
            .iter()
            .filter(|dictionary| dictionary.enabled && dictionary.id.starts_with("import-"))
            .map(|dictionary| dictionary.id.clone())
            .collect(),
        default_dictionary_enabled: state.default_dictionary_enabled,
        octagram_model_id: enabled_octagram_models.into_iter().next(),
        learning_enabled: state.learning_enabled,
        max_correction_edits: state.max_correction_edits,
        candidate_preference: state.candidate_preference,
        user_context_weight_percent: state.user_context_weight_percent,
        boundary_penalty_units: state.boundary_penalty_units,
        log_level: state.log_level.clone(),
        key_mappings: existing.key_mappings,
    };
    root.write_runtime_config(&stored)
        .map_err(|_| UiError::new("runtime_config_write_failed"))
}

fn read_key_mapping_json(root: &DataRoot) -> Result<String, UiError> {
    let config = read_or_create_runtime_config(root)
        .map_err(|_| UiError::new("runtime_config_read_failed"))?;
    serde_json::to_string_pretty(&config.key_mappings)
        .map_err(|_| UiError::new("runtime_config_read_failed"))
}

#[tauri::command]
fn settings_set_learning(
    settings: State<'_, SettingsStateStore>,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    settings.update_runtime(&default_data_root(), |state| {
        state.learning_enabled = enabled;
        Ok(())
    })
}

#[tauri::command]
fn settings_set_max_correction_edits(
    settings: State<'_, SettingsStateStore>,
    max_correction_edits: u8,
) -> Result<SettingsState, UiError> {
    settings.update_runtime(&default_data_root(), |state| {
        if max_correction_edits > 2 {
            return Err(UiError::new("invalid_max_correction_edits"));
        }
        state.max_correction_edits = max_correction_edits;
        Ok(())
    })
}

#[tauri::command]
fn settings_set_decode_preferences(
    settings: State<'_, SettingsStateStore>,
    candidate_preference: CandidatePreference,
    user_context_weight_percent: u8,
    boundary_penalty_units: u8,
) -> Result<SettingsState, UiError> {
    settings.update_runtime(&default_data_root(), |state| {
        if user_context_weight_percent > 50 || boundary_penalty_units > 64 {
            return Err(UiError::new("invalid_decode_preferences"));
        }
        state.candidate_preference = candidate_preference;
        state.user_context_weight_percent = user_context_weight_percent;
        state.boundary_penalty_units = boundary_penalty_units;
        Ok(())
    })
}

#[tauri::command]
fn settings_set_log_level(
    settings: State<'_, SettingsStateStore>,
    level: String,
) -> Result<SettingsState, UiError> {
    settings.update_runtime(&default_data_root(), |state| {
        if !matches!(level.as_str(), "error" | "warn" | "info" | "debug") {
            return Err(UiError::new("invalid_log_level"));
        }
        state.log_level = level;
        Ok(())
    })
}

#[tauri::command]
fn settings_set_dictionary_enabled(
    settings: State<'_, SettingsStateStore>,
    id: String,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    settings.update_runtime(&default_data_root(), |state| {
        let dictionary = state
            .dictionaries
            .iter_mut()
            .find(|dictionary| dictionary.id == id)
            .ok_or_else(|| UiError::new("dictionary_not_found"))?;
        dictionary.enabled = enabled;
        Ok(())
    })
}

#[tauri::command]
fn settings_set_default_dictionary_enabled(
    settings: State<'_, SettingsStateStore>,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    settings.update_runtime(&default_data_root(), |state| {
        state.default_dictionary_enabled = enabled;
        Ok(())
    })
}

#[tauri::command]
async fn settings_set_octagram_model_enabled(
    settings: State<'_, SettingsStateStore>,
    id: String,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    let root = default_data_root();
    tauri::async_runtime::spawn_blocking(move || {
        set_octagram_model_enabled_at(&root, &settings, &id, enabled)
    })
    .await
    .map_err(|_| UiError::new("octagram_enable_task_failed"))?
}

fn set_octagram_model_enabled_at(
    root: &DataRoot,
    settings: &SettingsStateStore,
    id: &str,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    settings.update_runtime(root, |state| {
        if !state.octagram_models.iter().any(|model| model.id == id) {
            return Err(UiError::new("octagram_model_not_found"));
        }
        if enabled {
            let model_path = root
                .octagram_model(id)
                .map_err(|_| UiError::new("invalid_octagram_model_id"))?;
            validate_octagram_file(&model_path)?;
            for model in &mut state.octagram_models {
                model.enabled = model.id == id;
            }
        } else if let Some(model) = state
            .octagram_models
            .iter_mut()
            .find(|model| model.id == id)
        {
            model.enabled = false;
        }
        Ok(())
    })
}

const MAX_OCTAGRAM_GRAM_BYTES: u64 = u32::MAX as u64;

#[tauri::command]
async fn settings_import_octagram_model(
    settings: State<'_, SettingsStateStore>,
    path: String,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    let root = default_data_root();
    tauri::async_runtime::spawn_blocking(move || {
        import_octagram_model_from_path(&root, &settings, Path::new(&path))
    })
    .await
    .map_err(|_| UiError::new("octagram_import_task_failed"))?
}

fn import_octagram_model_from_path(
    root: &DataRoot,
    settings: &SettingsStateStore,
    source_path: &Path,
) -> Result<SettingsState, UiError> {
    let source_file_name = source_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|_| {
            source_path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("gram"))
        })
        .ok_or_else(|| UiError::new("invalid_octagram_file"))?
        .to_owned();
    let metadata =
        std::fs::metadata(source_path).map_err(|_| UiError::new("octagram_file_unavailable"))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_OCTAGRAM_GRAM_BYTES {
        return Err(UiError::new("octagram_file_too_large"));
    }
    validate_octagram_file(source_path)?;
    let name = Path::new(&source_file_name)
        .file_stem()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or("Octagram")
        .to_owned();

    let _operation = ENGINE_LIFECYCLE_LOCK
        .lock()
        .map_err(|_| UiError::new("state_lock"))?;
    let mut settings_state = settings.0.lock().map_err(|_| UiError::new("state_lock"))?;
    let original_state = settings_state.get_or_insert_with(default_settings).clone();
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    let mut runtime_config = read_or_create_runtime_config(root)
        .map_err(|_| UiError::new("octagram_config_read_failed"))?;

    let mut serial = 1u64;
    let (id, target) = loop {
        let candidate_id = format!("import-{serial}");
        let candidate_target = root
            .octagram_model(&candidate_id)
            .map_err(|_| UiError::new("invalid_octagram_model_id"))?;
        if !candidate_target
            .parent()
            .is_some_and(|directory| directory.exists())
            && runtime_config.octagram_model_id.as_deref() != Some(candidate_id.as_str())
        {
            break (candidate_id, candidate_target);
        }
        serial = serial.saturating_add(1);
        if serial > 1_000_000 {
            return Err(UiError::new("octagram_model_limit_reached"));
        }
    };

    let install_result = (|| {
        copy_file_atomic(source_path, &target)
            .map_err(|_| UiError::new("octagram_write_failed"))?;
        validate_octagram_file(&target)?;
        let installed_metadata =
            std::fs::metadata(&target).map_err(|_| UiError::new("octagram_write_failed"))?;
        let sha256 = sha256_file_hex(&target).map_err(|_| UiError::new("octagram_hash_failed"))?;
        let metadata_path = root
            .octagram_model_metadata(&id)
            .map_err(|_| UiError::new("invalid_octagram_model_id"))?;
        let metadata_bytes = serde_json::to_vec(&OctagramMetadata { name: name.clone() })
            .map_err(|_| UiError::new("octagram_metadata_failed"))?;
        host_file::write_atomic(&metadata_path, &metadata_bytes)
            .map_err(|_| UiError::new("octagram_metadata_failed"))?;

        runtime_config.octagram_model_id = Some(id.clone());
        root.write_runtime_config(&runtime_config)
            .map_err(|_| UiError::new("octagram_config_write_failed"))?;

        let mut next_state = original_state.clone();
        for model in &mut next_state.octagram_models {
            model.enabled = false;
        }
        let item = OctagramModelItem {
            id: id.clone(),
            name: name.clone(),
            bytes: installed_metadata.len(),
            sha256,
            enabled: true,
        };
        if let Some(existing) = next_state
            .octagram_models
            .iter_mut()
            .find(|model| model.id == id)
        {
            *existing = item;
        } else {
            next_state.octagram_models.push(item);
        }
        *settings_state = Some(next_state.clone());
        Ok(next_state)
    })();

    match install_result {
        Ok(updated) => Ok(updated),
        Err(error) => {
            if let Some(directory) = target.parent() {
                let _ = std::fs::remove_dir_all(directory);
            }
            Err(error)
        }
    }
}

fn copy_file_atomic(source: &Path, target: &Path) -> Result<(), std::io::Error> {
    static NEXT_TEMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    use std::io::Write;
    use std::sync::atomic::Ordering;

    let parent = target.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing target parent")
    })?;
    std::fs::create_dir_all(parent)?;
    let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(
        ".model.gram.{}.{}.tmp",
        std::process::id(),
        sequence
    ));
    let result = (|| {
        let mut input = std::fs::File::open(source)?;
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        std::io::copy(&mut input, &mut output)?;
        output.flush()?;
        output.sync_all()?;
        drop(output);
        std::fs::rename(&temporary, target)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[tauri::command]
async fn settings_remove_octagram_model(
    settings: State<'_, SettingsStateStore>,
    id: String,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    let root = default_data_root();
    tauri::async_runtime::spawn_blocking(move || remove_octagram_model(&root, &settings, &id))
        .await
        .map_err(|_| UiError::new("octagram_remove_task_failed"))?
}

fn remove_octagram_model(
    root: &DataRoot,
    settings: &SettingsStateStore,
    id: &str,
) -> Result<SettingsState, UiError> {
    if !id.starts_with("import-") {
        return Err(UiError::new("invalid_octagram_model_id"));
    }
    with_engine_paused(root, |root| {
        remove_octagram_model_paused(root, settings, id)
    })
}

fn remove_octagram_model_paused(
    root: &DataRoot,
    settings: &SettingsStateStore,
    id: &str,
) -> Result<SettingsState, UiError> {
    let mut settings_state = settings.0.lock().map_err(|_| UiError::new("state_lock"))?;
    let current_state = settings_state.get_or_insert_with(default_settings);
    if !current_state
        .octagram_models
        .iter()
        .any(|model| model.id == id)
    {
        return Err(UiError::new("octagram_model_not_found"));
    }
    let mut next_state = current_state.clone();
    next_state.octagram_models.retain(|model| model.id != id);
    let target = root
        .octagram_model(id)
        .map_err(|_| UiError::new("invalid_octagram_model_id"))?;
    let mut runtime_config = read_or_create_runtime_config(root)
        .map_err(|_| UiError::new("octagram_config_read_failed"))?;
    let original_config = runtime_config.clone();
    if runtime_config.octagram_model_id.as_deref() == Some(id) {
        runtime_config.octagram_model_id = None;
        root.write_runtime_config(&runtime_config)
            .map_err(|_| UiError::new("octagram_config_write_failed"))?;
    }

    if let Some(directory) = target.parent().filter(|directory| directory.exists()) {
        if std::fs::remove_dir_all(directory).is_err() {
            if runtime_config != original_config {
                let _ = root.write_runtime_config(&original_config);
            }
            return Err(UiError::new("octagram_remove_failed"));
        }
    }
    *settings_state = Some(next_state.clone());
    Ok(next_state)
}

const MAX_DICTIONARY_PACK_BYTES: u64 = 64 * 1024 * 1024;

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
    .map_err(|_| UiError::new("dictionary_import_task_failed"))?
}

fn import_dictionary_from_path(
    root: &DataRoot,
    settings: &SettingsStateStore,
    source_path: &Path,
) -> Result<SettingsState, UiError> {
    let source_name = source_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|_| {
            source_path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("yvp"))
        })
        .ok_or_else(|| UiError::new("invalid_dictionary_file"))?
        .to_owned();

    let metadata =
        std::fs::metadata(source_path).map_err(|_| UiError::new("dictionary_file_unavailable"))?;
    if metadata.len() == 0 || metadata.len() > MAX_DICTIONARY_PACK_BYTES {
        return Err(UiError::new("dictionary_file_too_large"));
    }
    let file = std::fs::File::open(source_path)
        .map_err(|_| UiError::new("dictionary_file_unavailable"))?;
    let mut contents = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_DICTIONARY_PACK_BYTES + 1)
        .read_to_end(&mut contents)
        .map_err(|_| UiError::new("dictionary_file_read_failed"))?;
    if contents.is_empty() || contents.len() as u64 > MAX_DICTIONARY_PACK_BYTES {
        return Err(UiError::new("dictionary_file_too_large"));
    }

    let entry_count = yivacy_pack::decode(&contents)
        .map_err(|_| UiError::new("invalid_dictionary_pack"))?
        .len();
    let hash = Sha256::digest(&contents)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    // Pack verification is independent; configuration and store mutations
    // share the same lock as settings changes and engine restarts.
    let _operation = ENGINE_LIFECYCLE_LOCK
        .lock()
        .map_err(|_| UiError::new("state_lock"))?;
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;

    let mut runtime_config = read_or_create_runtime_config(root)
        .map_err(|_| UiError::new("dictionary_config_read_failed"))?;
    if runtime_config.dictionary_ids.len() >= MAX_DICTIONARY_IDS {
        return Err(UiError::new("dictionary_limit_reached"));
    }

    let mut serial = 1u64;
    let (id, target) = loop {
        let candidate_id = format!("import-{serial}");
        let candidate_target = root
            .dictionary_pack(&candidate_id)
            .map_err(|_| UiError::new("invalid_dictionary_id"))?;
        let directory_exists = candidate_target
            .parent()
            .is_some_and(|directory| directory.exists());
        if !directory_exists && !runtime_config.dictionary_ids.contains(&candidate_id) {
            break (candidate_id, candidate_target);
        }
        serial = serial.saturating_add(1);
        if serial > 1_000_000 {
            return Err(UiError::new("dictionary_limit_reached"));
        }
    };

    host_file::write_atomic(&target, &contents)
        .map_err(|_| UiError::new("dictionary_write_failed"))?;

    runtime_config.dictionary_ids.push(id.clone());
    if root.write_runtime_config(&runtime_config).is_err() {
        let _ = std::fs::remove_file(&target);
        if let Some(parent) = target.parent() {
            let _ = std::fs::remove_dir(parent);
        }
        return Err(UiError::new("dictionary_config_write_failed"));
    }

    settings.update(|state| {
        let item = DictionaryItem {
            id: id.clone(),
            name: source_path
                .file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or("导入词库")
                .to_owned(),
            entries: u64::try_from(entry_count).unwrap_or(u64::MAX),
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
        .map_err(|_| UiError::new("dictionary_remove_task_failed"))?
}

fn remove_dictionary(
    root: &DataRoot,
    settings: &SettingsStateStore,
    id: &str,
) -> Result<SettingsState, UiError> {
    let _operation = ENGINE_LIFECYCLE_LOCK
        .lock()
        .map_err(|_| UiError::new("state_lock"))?;
    if !id.starts_with("import-") {
        return Err(UiError::new("invalid_dictionary_id"));
    }
    if !settings
        .get()?
        .dictionaries
        .iter()
        .any(|dictionary| dictionary.id == id)
    {
        return Err(UiError::new("dictionary_not_found"));
    }
    let target = root
        .dictionary_pack(id)
        .map_err(|_| UiError::new("invalid_dictionary_id"))?;
    let mut runtime_config = read_or_create_runtime_config(root)
        .map_err(|_| UiError::new("dictionary_config_read_failed"))?;
    let original_config = runtime_config.clone();
    runtime_config
        .dictionary_ids
        .retain(|dictionary_id| dictionary_id != id);
    if runtime_config != original_config {
        root.write_runtime_config(&runtime_config)
            .map_err(|_| UiError::new("dictionary_config_write_failed"))?;
    }

    if let Some(directory) = target.parent().filter(|directory| directory.exists()) {
        if std::fs::remove_dir_all(directory).is_err() {
            if runtime_config != original_config {
                let _ = root.write_runtime_config(&original_config);
            }
            return Err(UiError::new("dictionary_remove_failed"));
        }
    }

    settings.update(|state| state.dictionaries.retain(|dictionary| dictionary.id != id))
}

fn with_engine_paused<T>(
    root: &DataRoot,
    operation: impl FnOnce(&DataRoot) -> Result<T, UiError>,
) -> Result<T, UiError> {
    let _operation = ENGINE_LIFECYCLE_LOCK
        .lock()
        .map_err(|_| UiError::new("state_lock"))?;
    let was_running = match query_engine_status() {
        Ok(_) => true,
        Err(error) if is_engine_offline(&error) => {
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
            return Err(UiError::new("engine_shutdown_timeout"));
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
async fn settings_delete_user_entry(
    layer: UserDictionaryLayer,
    code: String,
    text: String,
) -> Result<(), UiError> {
    tauri::async_runtime::spawn_blocking(move || {
        exchange_user_dictionary_request(
            &EngineRequest::UserDictionaryDelete(UserDictionaryDeleteRequest { layer, code, text }),
            "settings-ui-user-dictionary-delete",
        )
    })
    .await
    .map_err(|_| UiError::new("user_dictionary_delete_task_failed"))?
}

#[tauri::command(rename_all = "snake_case")]
async fn settings_reset_user_data(scope: UserDictionaryClearScope) -> Result<(), UiError> {
    tauri::async_runtime::spawn_blocking(move || {
        exchange_user_dictionary_request(
            &EngineRequest::UserDictionaryClear(UserDictionaryClearRequest { scope }),
            "settings-ui-user-dictionary-clear",
        )
    })
    .await
    .map_err(|_| UiError::new("user_dictionary_clear_task_failed"))?
}

fn show_settings_window(app: &AppHandle) -> Result<(), UiError> {
    let window = app
        .get_webview_window("settings")
        .ok_or_else(|| UiError::new("settings_window_missing"))?;
    window
        .show()
        .map_err(|_| UiError::new("settings_show_failed"))?;
    window
        .set_focus()
        .map_err(|_| UiError::new("settings_focus_failed"))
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
        .map_err(|_| UiError::new("state_lock"))
}

fn current_candidate_snapshot(
    state: &CandidateState,
) -> Result<Option<CandidateSnapshot>, UiError> {
    let routing = state
        .routing
        .lock()
        .map_err(|_| UiError::new("state_lock"))?;
    Ok(routing.snapshot().cloned())
}

#[tauri::command]
fn candidate_window_limits(
    app: AppHandle,
    anchor: ScreenRect,
) -> Result<CandidateWindowLimits, UiError> {
    let window = app
        .get_webview_window("candidate")
        .ok_or_else(|| UiError::new("candidate_window_missing"))?;
    let display = candidate_display(&window, anchor)?;
    Ok(candidate_window_limits_for_display(display))
}

#[tauri::command]
fn candidate_content_size(
    app: AppHandle,
    state: State<'_, CandidateState>,
    snapshot: CandidateSnapshot,
    width: u32,
    height: u32,
) -> Result<bool, UiError> {
    let window = app
        .get_webview_window("candidate")
        .ok_or_else(|| UiError::new("candidate_window_missing"))?;
    let current = current_candidate_snapshot(&state)?;
    if !candidate_content_size_is_current(current.as_ref(), &snapshot) {
        return Ok(false);
    }
    let display = candidate_display(&window, snapshot.anchor)?;
    let size = candidate_physical_size(width, height, display);
    apply_candidate_window_geometry(&window, display, size)?;
    show_candidate_window(&state, &window).map_err(|_| UiError::new("candidate_show_failed"))?;
    Ok(true)
}

fn candidate_content_size_is_current(
    current: Option<&CandidateSnapshot>,
    measured: &CandidateSnapshot,
) -> bool {
    measured.visible && !measured.candidates.is_empty() && current == Some(measured)
}

#[tauri::command]
fn candidate_action(
    state: State<'_, CandidateState>,
    action: CandidateAction,
) -> Result<(), UiError> {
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
    viewport
        .validate()
        .map_err(|error| UiError::new(format!("{error:?}")))?;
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
        .map_err(|_| UiError::new("state_lock"))?
        .send_candidate_message(message)
        .map_err(|error| {
            UiError::new(match error {
                RoutingError::Invalid => "candidate_message_invalid",
                RoutingError::Unavailable => "candidate_channel_unavailable",
                RoutingError::Stale => "stale_candidate_action",
                RoutingError::Full => "candidate_channel_full",
                RoutingError::Disconnected => "candidate_channel_closed",
            })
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
                    ui_debug(&format!(
                        "candidate window hidden reason=candidate_owner_connected connection={}",
                        peer.connection
                    ));
                    schedule_candidate_window_hide(&target, &current);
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
                        .map_err(|_| RoutingError::Disconnected)
                        .and_then(|mut routing| {
                            if routing.apply_snapshot(&peer, snapshot)? {
                                Ok(routing.snapshot().cloned())
                            } else {
                                Ok(None)
                            }
                        });
                    match result {
                        Ok(Some(snapshot)) => {
                            if let Err(error) =
                                render_candidate_snapshot(&target, &current, &snapshot)
                            {
                                ui_debug(&format!("snapshot apply failed {}", error.code));
                            }
                        }
                        Ok(None) | Err(RoutingError::Stale) => {}
                        Err(error) => ui_debug(&format!("snapshot rejected {error:?}")),
                    }
                });
            }
            CandidateMessage::Intent { intent } => {
                let target = app.clone();
                let current = state.clone();
                let _ = app.run_on_main_thread(move || {
                    let intent = current
                        .routing
                        .lock()
                        .ok()
                        .and_then(|routing| routing.route_intent(&peer, &intent));
                    if let Some(intent) = intent {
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
                    ui_debug(&format!(
                        "candidate window hidden reason=candidate_owner_disconnected connection={connection}"
                    ));
                    schedule_candidate_window_hide(&target, &current);
                }
            });
        }
    }
}
fn set_candidate_snapshot_inner(
    app: &AppHandle,
    state: &CandidateState,
    snapshot: CandidateSnapshot,
) -> Result<(), UiError> {
    let snapshot = state
        .routing
        .lock()
        .map_err(|_| UiError::new("state_lock"))?
        .set_local_snapshot(snapshot)
        .map_err(|error| UiError::new(format!("{error:?}")))?;
    render_candidate_snapshot(app, state, &snapshot)
}

fn show_candidate_window(state: &CandidateState, window: &WebviewWindow) -> tauri::Result<()> {
    state.visibility_generation.fetch_add(1, Ordering::SeqCst);
    set_candidate_window_visible(window, true)
}

fn schedule_candidate_window_hide(app: &AppHandle, state: &CandidateState) {
    let generation = state.visibility_generation.fetch_add(1, Ordering::SeqCst) + 1;
    if let Some(window) = app.get_webview_window("candidate") {
        if let Err(error) = window.emit("candidate-hide-request", ()) {
            ui_debug(&format!("candidate hide animation event failed: {error}"));
        }
    }

    let target = app.clone();
    let current = state.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(CANDIDATE_FADE_OUT_DURATION).await;
        let main_app = target.clone();
        let _ = target.run_on_main_thread(move || {
            if current.visibility_generation.load(Ordering::SeqCst) != generation {
                return;
            }
            if let Some(window) = main_app.get_webview_window("candidate") {
                if let Err(error) = set_candidate_window_visible(&window, false) {
                    ui_debug(&format!(
                        "candidate window hide failed after fade-out: {error}"
                    ));
                }
            }
        });
    });
}

/// Controls the candidate surface while keeping keyboard focus in the host.
fn set_candidate_window_visible(window: &WebviewWindow, visible: bool) -> tauri::Result<()> {
    // Keep Tao's visibility state synchronized with the native window. Calling
    // ShowWindow directly leaves Tao's cached state hidden, allowing a later
    // window update to hide the candidate surface again.
    let current = window.is_visible().ok();
    if current == Some(visible) {
        return Ok(());
    }
    ui_debug(&format!(
        "candidate window visibility transition current={current:?} requested={visible}"
    ));
    let result = if visible {
        window.show()
    } else {
        window.hide()
    };
    if let Err(error) = &result {
        ui_debug(&format!(
            "candidate window visibility transition failed requested={visible}: {error}"
        ));
    }
    result
}

fn render_candidate_snapshot(
    app: &AppHandle,
    state: &CandidateState,
    snapshot: &CandidateSnapshot,
) -> Result<(), UiError> {
    let window = app
        .get_webview_window("candidate")
        .ok_or_else(|| UiError::new("candidate_window_missing"))?;
    let was_visible = window.is_visible().ok();
    let emit_result = window.emit("candidate-snapshot", snapshot);
    // A visible snapshot permits display, but only a measured nonempty page
    // may open the window through candidate_content_size. Empty snapshots and
    // ended compositions still close any previously presented page.
    if !snapshot.visible || snapshot.candidates.is_empty() {
        schedule_candidate_window_hide(app, state);
    }
    if let Err(error) = &emit_result {
        ui_debug(&format!(
            "candidate snapshot event failed visible={} selectable={} candidates={}: {error}",
            snapshot.visible,
            snapshot.selectable,
            snapshot.candidates.len()
        ));
    }
    if emit_result.is_ok() {
        ui_debug(&format!(
            "candidate snapshot queued previous_visible={was_visible:?} visible={} selectable={} candidates={}",
            snapshot.visible,
            snapshot.selectable,
            snapshot.candidates.len()
        ));
    }
    emit_result.map_err(|_| UiError::new("snapshot_emit_failed"))?;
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
        .manage(SettingsStateStore::default())
        .invoke_handler(tauri::generate_handler![
            get_candidate_snapshot,
            candidate_window_limits,
            candidate_content_size,
            candidate_action,
            candidate_viewport,
            settings_get_state,
            settings_open_data_directory,
            settings_get_engine_status,
            settings_restart_engine,
            settings_reset_key_mappings,
            settings_set_learning,
            settings_set_max_correction_edits,
            settings_set_decode_preferences,
            settings_set_log_level,
            settings_set_dictionary_enabled,
            settings_set_default_dictionary_enabled,
            settings_set_octagram_model_enabled,
            settings_import_dictionary,
            settings_import_octagram_model,
            settings_remove_dictionary,
            settings_remove_octagram_model,
            settings_get_user_dictionary_page,
            settings_delete_user_entry,
            settings_reset_user_data,
            open_settings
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
                                    kind: yivacy_ipc::CandidateKind::Sentence,
                                    text: "你好".to_owned(),
                                    annotation: Some("preview".to_owned()),
                                },
                                yivacy_ipc::CandidateItem {
                                    id: 2,
                                    ordinal: 2,
                                    kind: yivacy_ipc::CandidateKind::Word,
                                    text: "中国".to_owned(),
                                    annotation: Some("preview".to_owned()),
                                },
                                yivacy_ipc::CandidateItem {
                                    id: 3,
                                    ordinal: 3,
                                    kind: yivacy_ipc::CandidateKind::Character,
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(candidate_window);
    yivacy_tests!(dictionary_management);
    yivacy_tests!(octagram_management);
    yivacy_tests!(system_settings);
}
