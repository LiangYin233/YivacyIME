//! Dictionary import, activation metadata, and removal.

use crate::error::UiError;
use crate::settings::catalog::import_file_name;
use crate::settings::persistence::{self, SettingsResources};
use crate::settings::{DictionaryMetadata, SettingsState, SettingsStateStore};
use std::io::Read;
use std::path::Path;
use yivacy_host::{DataRoot, ResourceKind};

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

    let entries = yivacy_dict::pack::validate(&contents)
        .map_err(|_| UiError::new("invalid_dictionary_pack"))?;
    let metadata = DictionaryMetadata {
        name: source_path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("导入词库")
            .to_owned(),
        source: source_name.to_owned(),
    };
    let staged = root
        .stage_resource(ResourceKind::Dictionary, contents.as_slice(), &metadata)
        .map_err(|_| UiError::new("dictionary_write_failed"))?;
    let mut transaction = root.transaction().map_err(UiError::new)?;
    transaction
        .ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    let (engine, candidate_ui) = persistence::read_projection_inputs(&transaction)?;
    let config_path = transaction.desired_config_path();
    let published = transaction
        .publish_resource(staged, true)
        .map_err(|error| {
            if matches!(
                error.kind,
                yivacy_host::DataError::DictionaryLimit | yivacy_host::DataError::InvalidIdentifier
            ) {
                UiError::new("dictionary_limit_reached")
            } else {
                crate::error::config_or_operation_error(
                    error,
                    &config_path,
                    "dictionary_config",
                    "dictionary_write_failed",
                )
            }
        })?;
    let config = published
        .config
        .expect("enabled dictionary publication updates runtime config");
    Ok(persistence::settings_from_parts(
        root,
        &config,
        &engine,
        candidate_ui,
        SettingsResources::Dictionaries,
        Some((&published.id, entries)),
    ))
}

pub(crate) fn remove_dictionary(
    transaction: &mut yivacy_host::DataTransaction<'_>,
    id: &str,
) -> Result<SettingsState, UiError> {
    if !id.starts_with("import-") {
        return Err(UiError::new("invalid_dictionary_id"));
    }
    let (engine, candidate_ui) = persistence::read_projection_inputs(transaction)?;
    let config_path = transaction.desired_config_path();
    let config = transaction
        .remove_resource(ResourceKind::Dictionary, id)
        .map_err(|error| {
            if error.kind == yivacy_host::DataError::InvalidIdentifier {
                UiError::new("invalid_dictionary_id")
            } else {
                crate::error::config_or_operation_error(
                    error,
                    &config_path,
                    "dictionary_config",
                    "dictionary_remove_failed",
                )
            }
        })?
        .unwrap_or_default();
    Ok(persistence::settings_from_parts(
        transaction,
        &config,
        &engine,
        candidate_ui,
        SettingsResources::Dictionaries,
        None,
    ))
}

pub(crate) fn set_dictionary_enabled(
    settings: &SettingsStateStore,
    id: &str,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    let root = settings.root();
    let mut transaction = root.transaction().map_err(UiError::new)?;
    let pack = root
        .dictionary_pack(id)
        .map_err(|_| UiError::new("invalid_dictionary_id"))?;
    if !pack.parent().is_some_and(|directory| directory.is_dir()) {
        return Err(UiError::new("dictionary_not_found"));
    }
    let (engine, candidate_ui) = persistence::read_projection_inputs(&transaction)?;
    let entries = if enabled {
        if !pack.is_file() {
            return Err(UiError::new("dictionary_not_found"));
        }
        let bytes = std::fs::read(&pack).map_err(|_| UiError::new("invalid_dictionary_pack"))?;
        Some(
            yivacy_dict::pack::validate(&bytes)
                .map_err(|_| UiError::new("invalid_dictionary_pack"))?,
        )
    } else {
        None
    };
    let config = transaction
        .update_runtime_config(|config| {
            config.dictionary_ids.retain(|current| current != id);
            if enabled {
                config.dictionary_ids.push(id.to_owned());
            }
            Ok::<(), yivacy_host::ConfigError>(())
        })
        .map_err(|error| crate::error::config_access_error(error, "runtime_config"))?;
    Ok(persistence::settings_from_parts(
        root,
        &config,
        &engine,
        candidate_ui,
        SettingsResources::Dictionaries,
        entries.map(|count| (id, count)),
    ))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(dictionary_management);
}
