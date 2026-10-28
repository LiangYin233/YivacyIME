//! Dictionary import, activation metadata, and removal.

use crate::error::UiError;
use crate::settings::catalog::imported_dictionary_is_valid;
use crate::settings::lifecycle::ENGINE_LIFECYCLE_LOCK;
use crate::settings::persistence::settings_with_resources_from_runtime_config;
use crate::settings::{DictionaryMetadata, SettingsState};
use std::io::Read;
use std::path::Path;
use yivacy_host::{files as host_file, DataRoot, MAX_DICTIONARY_IDS};

pub(crate) const MAX_DICTIONARY_PACK_BYTES: u64 = 64 * 1024 * 1024;

#[tauri::command]
pub(crate) async fn settings_import_dictionary(
    settings: tauri::State<'_, super::SettingsStateStore>,
    path: String,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        import_dictionary_from_path(settings.root(), Path::new(&path))
    })
    .await
    .map_err(|_| UiError::new("dictionary_import_task_failed"))?
}

pub(crate) fn import_dictionary_from_path(
    root: &DataRoot,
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

    yivacy_dict::pack::decode(&contents).map_err(|_| UiError::new("invalid_dictionary_pack"))?;
    // Pack verification is independent; configuration and store mutations
    // share the same lock as settings changes and engine restarts.
    let _operation = ENGINE_LIFECYCLE_LOCK
        .lock()
        .map_err(|_| UiError::new("state_lock"))?;
    root.ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;

    let mut runtime_config = root
        .read_or_create_runtime_config()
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

    let metadata = DictionaryMetadata {
        name: source_path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("导入词库")
            .to_owned(),
        source: source_name,
    };
    let metadata_path = target.with_file_name("metadata.json");
    runtime_config.dictionary_ids.push(id.clone());
    let persist_result = (|| {
        yivacy_host::atomic_write_json(&metadata_path, &metadata)
            .map_err(|_| UiError::new("dictionary_metadata_write_failed"))?;
        let updated = settings_with_resources_from_runtime_config(root, &runtime_config)?;
        root.write_runtime_config(&runtime_config)
            .map_err(|_| UiError::new("dictionary_config_write_failed"))?;
        Ok(updated)
    })();
    match persist_result {
        Ok(updated) => Ok(updated),
        Err(error) => {
            let _ = std::fs::remove_file(&metadata_path);
            let _ = std::fs::remove_file(&target);
            if let Some(parent) = target.parent() {
                let _ = std::fs::remove_dir(parent);
            }
            Err(error)
        }
    }
}

#[tauri::command]
pub(crate) async fn settings_remove_dictionary(
    settings: tauri::State<'_, super::SettingsStateStore>,
    id: String,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    tauri::async_runtime::spawn_blocking(move || remove_dictionary(settings.root(), &id))
        .await
        .map_err(|_| UiError::new("dictionary_remove_task_failed"))?
}

pub(crate) fn remove_dictionary(root: &DataRoot, id: &str) -> Result<SettingsState, UiError> {
    let _operation = ENGINE_LIFECYCLE_LOCK
        .lock()
        .map_err(|_| UiError::new("state_lock"))?;
    if !id.starts_with("import-") {
        return Err(UiError::new("invalid_dictionary_id"));
    }
    let target = root
        .dictionary_pack(id)
        .map_err(|_| UiError::new("invalid_dictionary_id"))?;
    let directory = target
        .parent()
        .ok_or_else(|| UiError::new("invalid_dictionary_id"))?;
    if !directory.is_dir() {
        return Err(UiError::new("dictionary_not_found"));
    }
    let mut runtime_config = root
        .read_or_create_runtime_config()
        .map_err(|_| UiError::new("dictionary_config_read_failed"))?;
    super::persistence::settings_from_runtime_config(root, &runtime_config)?;
    let original_config = runtime_config.clone();
    runtime_config
        .dictionary_ids
        .retain(|dictionary_id| dictionary_id != id);
    if runtime_config != original_config {
        root.write_runtime_config(&runtime_config)
            .map_err(|_| UiError::new("dictionary_config_write_failed"))?;
    }

    if std::fs::remove_dir_all(directory).is_err() {
        if runtime_config != original_config {
            let _ = root.write_runtime_config(&original_config);
        }
        return Err(UiError::new("dictionary_remove_failed"));
    }

    super::persistence::settings_for_root(root)
}

pub(crate) fn set_dictionary_enabled(
    settings: &super::SettingsStateStore,
    id: &str,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    settings.update_runtime_with_resources(|config, _| {
        let pack = settings
            .root()
            .dictionary_pack(id)
            .map_err(|_| UiError::new("invalid_dictionary_id"))?;
        if !pack.parent().is_some_and(|directory| directory.is_dir()) {
            return Err(UiError::new("dictionary_not_found"));
        }
        if enabled && !pack.is_file() {
            return Err(UiError::new("dictionary_not_found"));
        }
        if enabled && !imported_dictionary_is_valid(settings.root(), id) {
            return Err(UiError::new("invalid_dictionary_pack"));
        }
        config.dictionary_ids.retain(|current| current != id);
        if enabled {
            config.dictionary_ids.push(id.to_owned());
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(dictionary_management);
}
