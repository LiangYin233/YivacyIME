//! Octagram model import, selection, and removal.

use crate::error::UiError;
use crate::settings::catalog::validate_octagram_file;
use crate::settings::lifecycle::{with_engine_paused, ENGINE_LIFECYCLE_LOCK};
use crate::settings::persistence::{
    settings_for_root, settings_with_resources_from_runtime_config,
};
use crate::settings::{OctagramMetadata, SettingsState, SettingsStateStore};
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
    tauri::async_runtime::spawn_blocking(move || {
        set_octagram_model_enabled_at(&settings, &id, enabled)
    })
    .await
    .map_err(|_| UiError::new("octagram_enable_task_failed"))?
}

pub(crate) fn set_octagram_model_enabled_at(
    settings: &SettingsStateStore,
    id: &str,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    settings.update_runtime_with_resources(|config, _| {
        let model_path = settings
            .root()
            .octagram_model(id)
            .map_err(|_| UiError::new("invalid_octagram_model_id"))?;
        if !model_path
            .parent()
            .is_some_and(|directory| directory.is_dir())
        {
            return Err(UiError::new("octagram_model_not_found"));
        }
        if enabled {
            if !model_path.is_file() {
                return Err(UiError::new("octagram_model_not_found"));
            }
            validate_octagram_file(&model_path)?;
            config.octagram_model_id = Some(id.to_owned());
        } else if config.octagram_model_id.as_deref() == Some(id) {
            config.octagram_model_id = None;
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
    tauri::async_runtime::spawn_blocking(move || {
        import_octagram_model_from_path(settings.root(), Path::new(&path))
    })
    .await
    .map_err(|_| UiError::new("octagram_import_task_failed"))?
}

pub(crate) fn import_octagram_model_from_path(
    root: &DataRoot,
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

    let mut copied_model = false;
    let install_result = (|| {
        copied_model = host_file::atomic_copy_if_absent(source_path, &target)
            .map_err(|_| UiError::new("octagram_write_failed"))?;
        if !copied_model {
            return Err(UiError::new("octagram_write_failed"));
        }
        validate_octagram_file(&target)?;
        let metadata_path = root
            .octagram_model_metadata(&id)
            .map_err(|_| UiError::new("invalid_octagram_model_id"))?;
        let metadata_bytes = serde_json::to_vec(&OctagramMetadata { name: name.clone() })
            .map_err(|_| UiError::new("octagram_metadata_failed"))?;
        host_file::write_atomic(&metadata_path, &metadata_bytes)
            .map_err(|_| UiError::new("octagram_metadata_failed"))?;

        runtime_config.octagram_model_id = Some(id.clone());
        let updated = settings_with_resources_from_runtime_config(root, &runtime_config)?;
        root.write_runtime_config(&runtime_config)
            .map_err(|_| UiError::new("octagram_config_write_failed"))?;

        Ok(updated)
    })();

    match install_result {
        Ok(updated) => Ok(updated),
        Err(error) => {
            if let Some(directory) = target.parent() {
                if copied_model {
                    let _ = std::fs::remove_dir_all(directory);
                } else {
                    let _ = std::fs::remove_dir(directory);
                }
            }
            Err(error)
        }
    }
}

#[tauri::command]
pub(crate) async fn settings_remove_octagram_model(
    settings: State<'_, SettingsStateStore>,
    id: String,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    tauri::async_runtime::spawn_blocking(move || remove_octagram_model(settings.root(), &id))
        .await
        .map_err(|_| UiError::new("octagram_remove_task_failed"))?
}

pub(crate) fn remove_octagram_model(root: &DataRoot, id: &str) -> Result<SettingsState, UiError> {
    if !id.starts_with("import-") {
        return Err(UiError::new("invalid_octagram_model_id"));
    }
    with_engine_paused(root, |root| remove_octagram_model_paused(root, id))
}

fn remove_octagram_model_paused(root: &DataRoot, id: &str) -> Result<SettingsState, UiError> {
    let target = root
        .octagram_model(id)
        .map_err(|_| UiError::new("invalid_octagram_model_id"))?;
    let directory = target
        .parent()
        .ok_or_else(|| UiError::new("invalid_octagram_model_id"))?;
    if !directory.is_dir() {
        return Err(UiError::new("octagram_model_not_found"));
    }
    let mut runtime_config = root
        .read_or_create_runtime_config()
        .map_err(|_| UiError::new("octagram_config_read_failed"))?;
    let original_config = runtime_config.clone();
    if runtime_config.octagram_model_id.as_deref() == Some(id) {
        runtime_config.octagram_model_id = None;
        root.write_runtime_config(&runtime_config)
            .map_err(|_| UiError::new("octagram_config_write_failed"))?;
    }

    if std::fs::remove_dir_all(directory).is_err() {
        if runtime_config != original_config {
            let _ = root.write_runtime_config(&original_config);
        }
        return Err(UiError::new("octagram_remove_failed"));
    }
    settings_for_root(root)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(octagram_management);
}
