//! Dictionary import, activation metadata, and removal.

use crate::error::UiError;
use crate::settings::lifecycle::ENGINE_LIFECYCLE_LOCK;
use crate::settings::persistence::default_data_root;
use crate::settings::{DictionaryItem, DictionaryMetadata, SettingsState, SettingsStateStore};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;
use tauri::State;
use yivacy_host::{files as host_file, DataRoot, MAX_DICTIONARY_IDS};

pub(crate) const MAX_DICTIONARY_PACK_BYTES: u64 = 64 * 1024 * 1024;

#[tauri::command]
pub(crate) async fn settings_import_dictionary(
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

pub(crate) fn import_dictionary_from_path(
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
        .candidate_count();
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
    let persist_result = yivacy_host::atomic_write_json(&metadata_path, &metadata)
        .map_err(|_| UiError::new("dictionary_metadata_write_failed"))
        .and_then(|()| {
            root.write_runtime_config(&runtime_config)
                .map_err(|_| UiError::new("dictionary_config_write_failed"))
        });
    if let Err(error) = persist_result {
        let _ = std::fs::remove_file(&metadata_path);
        let _ = std::fs::remove_file(&target);
        if let Some(parent) = target.parent() {
            let _ = std::fs::remove_dir(parent);
        }
        return Err(error);
    }

    settings.update(|state| {
        let item = DictionaryItem {
            id: id.clone(),
            name: metadata.name,
            entries: u64::try_from(entry_count).unwrap_or(u64::MAX),
            hash: format!("sha256: {}…", &hash[..12]),
            license: "待确认".to_owned(),
            enabled: true,
            source: metadata.source,
        };
        if let Some(existing) = state.dictionaries.iter_mut().find(|entry| entry.id == id) {
            *existing = item;
        } else {
            state.dictionaries.push(item);
        }
    })
}

#[tauri::command]
pub(crate) async fn settings_remove_dictionary(
    settings: State<'_, SettingsStateStore>,
    id: String,
) -> Result<SettingsState, UiError> {
    let settings = settings.inner().clone();
    let root = default_data_root();
    tauri::async_runtime::spawn_blocking(move || remove_dictionary(&root, &settings, &id))
        .await
        .map_err(|_| UiError::new("dictionary_remove_task_failed"))?
}

pub(crate) fn remove_dictionary(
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
    let mut runtime_config = root
        .read_or_create_runtime_config()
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(dictionary_management);
}
