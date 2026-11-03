//! Dictionary import, activation metadata, and removal.

use crate::error::UiError;
use crate::settings::catalog::{import_file_name, imported_dictionary_is_valid};
use crate::settings::lifecycle::ENGINE_LIFECYCLE_LOCK;
use crate::settings::persistence::{
    remove_resource_directory, settings_from_runtime_config, SettingsResources,
};
use crate::settings::{DictionaryMetadata, SettingsState};
use std::io::Read;
use std::path::Path;
use yivacy_host::{files as host_file, DataRoot, MAX_DICTIONARY_IDS};

pub(crate) const MAX_DICTIONARY_PACK_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) fn import_dictionary_from_path(
    root: &DataRoot,
    source_path: &Path,
) -> Result<SettingsState, UiError> {
    let source_name = import_file_name(source_path, "yvp", "invalid_dictionary_file")?;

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

    yivacy_dict::pack::validate(&contents).map_err(|_| UiError::new("invalid_dictionary_pack"))?;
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
    settings_from_runtime_config(root, &runtime_config, SettingsResources::None)?;

    let id = host_file::next_import_id(
        &root.dictionaries_dir(),
        &runtime_config.dictionary_ids,
        1_000_000,
    )
    .map_err(|_| UiError::new("dictionary_limit_reached"))?;
    let target = root
        .dictionary_pack(&id)
        .map_err(|_| UiError::new("invalid_dictionary_id"))?;

    host_file::write_atomic(&target, &contents)
        .map_err(|_| UiError::new("dictionary_write_failed"))?;

    let metadata = DictionaryMetadata {
        name: source_path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("导入词库")
            .to_owned(),
        source: source_name.to_owned(),
    };
    let metadata_path = target.with_file_name("metadata.json");
    runtime_config.dictionary_ids.push(id);
    let persist_result = (|| {
        yivacy_host::atomic_write_json(&metadata_path, &metadata)
            .map_err(|_| UiError::new("dictionary_metadata_write_failed"))?;
        let updated =
            settings_from_runtime_config(root, &runtime_config, SettingsResources::Dictionaries)?;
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

pub(crate) fn remove_dictionary(root: &DataRoot, id: &str) -> Result<SettingsState, UiError> {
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
    remove_resource_directory(
        root,
        directory,
        SettingsResources::Dictionaries,
        "dictionary",
        |config| {
            settings_from_runtime_config(root, config, SettingsResources::None)?;
            config.dictionary_ids.retain(|current| current != id);
            Ok(())
        },
    )
}

pub(crate) fn set_dictionary_enabled(
    settings: &super::SettingsStateStore,
    id: &str,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    settings.update_runtime_with_resources(SettingsResources::Dictionaries, |config, _| {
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
