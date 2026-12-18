//! Octagram model import, selection, and removal.

use crate::error::UiError;
#[cfg(not(test))]
use crate::settings::lifecycle::engine_server_path;
use crate::settings::lifecycle::with_engine_paused;
use crate::settings::store;
use crate::settings::{OctagramModelItem, SettingsState};
use std::path::Path;
use yivacy_host::{ConfigError, DataRoot, OctagramMetadata, RuntimeConfig};

const MAX_OCTAGRAM_GRAM_BYTES: u64 = u32::MAX as u64;

pub(crate) fn import_file_name<'a>(
    path: &'a Path,
    extension: &str,
    error: &str,
) -> Result<&'a str, UiError> {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|_| {
            path.extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case(extension))
        })
        .ok_or_else(|| UiError::new(error))
}

pub(crate) fn discover_octagram_model(
    root: &DataRoot,
    config: &RuntimeConfig,
) -> Option<OctagramModelItem> {
    let id = config.octagram_model_id.as_ref()?;
    let model_path = root.octagram_model(id).ok()?;
    let bytes = std::fs::metadata(&model_path)
        .ok()
        .map_or(0, |metadata| metadata.len());
    let name = root
        .octagram_model_metadata(id)
        .ok()
        .and_then(|metadata_path| std::fs::read(metadata_path).ok())
        .and_then(|bytes| serde_json::from_slice::<OctagramMetadata>(&bytes).ok())
        .map(|metadata| metadata.name)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| id.trim_start_matches("import-").to_owned());
    Some(OctagramModelItem {
        enabled: config.octagram_model_enabled,
        id: id.clone(),
        name,
        bytes,
    })
}

#[cfg(not(test))]
pub(crate) fn validate_octagram_file(path: &Path) -> Result<(), UiError> {
    let server_path = engine_server_path()?;
    let output = yivacy_host::process::hidden_command(&server_path)
        .arg("--validate-octagram")
        .arg(path)
        .output()
        .map_err(|_| UiError::new("octagram_validator_unavailable"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(UiError::new("invalid_octagram_model"))
    }
}

#[cfg(test)]
pub(crate) fn validate_octagram_file(path: &Path) -> Result<(), UiError> {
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

pub(crate) fn set_octagram_model_enabled(
    root: &DataRoot,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    let mut transaction = root.transaction();
    let model_id = transaction
        .read_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?
        .and_then(|config| config.octagram_model_id)
        .ok_or_else(|| UiError::new("octagram_model_not_found"))?;
    let model_path = root
        .octagram_model(&model_id)
        .map_err(|_| UiError::new("invalid_octagram_model_id"))?;
    if enabled {
        if !model_path.is_file() {
            return Err(UiError::new("octagram_model_not_found"));
        }
        validate_octagram_file(&model_path)?;
    }

    store::project_runtime_change(&mut transaction, move |transaction| {
        transaction
            .update_runtime_config(|config| {
                config.octagram_model_enabled = enabled;
                Ok::<(), ConfigError>(())
            })
            .map_err(|error| crate::error::config_access_error(error, "runtime_config"))
    })
}

pub(crate) fn import_octagram_model_from_path(
    root: &DataRoot,
    source_path: &Path,
) -> Result<SettingsState, UiError> {
    let source_file_name = import_file_name(source_path, "gram", "invalid_octagram_file")?;
    let source =
        std::fs::File::open(source_path).map_err(|_| UiError::new("octagram_file_unavailable"))?;
    let metadata = source
        .metadata()
        .map_err(|_| UiError::new("octagram_file_unavailable"))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_OCTAGRAM_GRAM_BYTES {
        return Err(UiError::new("octagram_file_too_large"));
    }
    let name = Path::new(source_file_name)
        .file_stem()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or("Octagram")
        .to_owned();
    let staged = root
        .stage_octagram_model(source, &OctagramMetadata { name })
        .map_err(|_| UiError::new("octagram_write_failed"))?;
    validate_octagram_file(&staged.payload_path())?;

    let mut transaction = root.transaction();
    store::project_runtime_change(&mut transaction, move |transaction| {
        let config_path = transaction.desired_config_path();
        transaction.replace_octagram_model(staged).map_err(|error| {
            crate::error::config_or_operation_error(
                error,
                &config_path,
                "octagram_config",
                "octagram_write_failed",
            )
        })
    })
}

pub(crate) fn remove_octagram_model(root: &DataRoot) -> Result<SettingsState, UiError> {
    with_engine_paused(root, true, |transaction| {
        store::project_runtime_change(transaction, move |transaction| {
            let config_path = transaction.desired_config_path();
            let config = transaction
                .remove_octagram_model()
                .map_err(|error| {
                    crate::error::config_or_operation_error(
                        error,
                        &config_path,
                        "octagram_config",
                        "octagram_remove_failed",
                    )
                })?
                .unwrap_or_default();
            Ok(config)
        })
    })
}

#[cfg(test)]
mod tests {
    crate::settings::tests::yivacy_tests!(octagram);
}
