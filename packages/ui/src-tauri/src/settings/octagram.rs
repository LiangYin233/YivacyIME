//! Octagram model import, selection, and removal.

use crate::error::UiError;
use crate::settings::catalog::{
    import_file_name, select_octagram_model_id, validate_octagram_file,
};
use crate::settings::lifecycle::with_engine_paused;
use crate::settings::store::{self, SettingsResources};
use crate::settings::SettingsState;
use std::path::Path;
use yivacy_host::{ConfigError, DataRoot, OctagramMetadata};

const MAX_OCTAGRAM_GRAM_BYTES: u64 = u32::MAX as u64;

pub(crate) fn set_octagram_model_enabled(
    root: &DataRoot,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    let active_id = root
        .read_runtime_config()
        .map_err(|_| UiError::new("runtime_config_read_failed"))?
        .and_then(|config| config.octagram_model_id);
    let model_id = select_octagram_model_id(root, active_id.as_deref())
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

    let mut transaction = root.transaction();
    store::project_runtime_change(
        &mut transaction,
        SettingsResources::None,
        move |transaction| {
            transaction
                .update_runtime_config(|config| {
                    config.octagram_model_id = enabled.then_some(model_id.clone());
                    Ok::<(), ConfigError>(())
                })
                .map_err(|error| crate::error::config_access_error(error, "runtime_config"))
        },
    )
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
    store::project_runtime_change(
        &mut transaction,
        SettingsResources::None,
        move |transaction| {
            let config_path = transaction.desired_config_path();
            transaction.replace_octagram_model(staged).map_err(|error| {
                crate::error::config_or_operation_error(
                    error,
                    &config_path,
                    "octagram_config",
                    "octagram_write_failed",
                )
            })
        },
    )
}

pub(crate) fn remove_octagram_model(root: &DataRoot) -> Result<SettingsState, UiError> {
    with_engine_paused(root, true, |transaction| {
        store::project_runtime_change(transaction, SettingsResources::None, move |transaction| {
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
