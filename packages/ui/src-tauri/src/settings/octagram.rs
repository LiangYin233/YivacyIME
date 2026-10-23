//! Octagram model import, selection, and removal.

use crate::error::UiError;
use crate::settings::catalog::{sha256_file_hex, validate_octagram_file};
use crate::settings::lifecycle::{with_engine_paused, ENGINE_LIFECYCLE_LOCK};
use crate::settings::persistence::{default_data_root, default_settings};
use crate::settings::{OctagramMetadata, OctagramModelItem, SettingsState, SettingsStateStore};
use std::path::Path;
use tauri::State;
use yivacy_host::{default_runtime_config, files as host_file, DataRoot};

#[tauri::command]
pub(crate) async fn settings_set_octagram_model_enabled(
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

pub(crate) fn set_octagram_model_enabled_at(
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
pub(crate) async fn settings_import_octagram_model(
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

pub(crate) fn import_octagram_model_from_path(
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
    let mut runtime_config = match root
        .read_runtime_config()
        .map_err(|_| UiError::new("octagram_config_read_failed"))?
    {
        Some(config) => config,
        None => {
            default_runtime_config().map_err(|_| UiError::new("octagram_config_read_failed"))?
        }
    };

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
pub(crate) async fn settings_remove_octagram_model(
    settings: State<'_, SettingsStateStore>,
    id: String,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    let root = default_data_root();
    tauri::async_runtime::spawn_blocking(move || remove_octagram_model(&root, &settings, &id))
        .await
        .map_err(|_| UiError::new("octagram_remove_task_failed"))?
}

pub(crate) fn remove_octagram_model(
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
    let mut runtime_config = root
        .read_or_create_runtime_config()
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(octagram_management);
}
