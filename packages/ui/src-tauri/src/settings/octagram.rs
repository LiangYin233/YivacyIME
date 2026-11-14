//! Octagram model import, selection, and removal.

use crate::error::UiError;
use crate::settings::catalog::{import_file_name, validate_octagram_file};
use crate::settings::lifecycle::with_engine_paused;
use crate::settings::store::{self, SettingsResources};
use crate::settings::{OctagramMetadata, SettingsState};
use std::path::Path;
use yivacy_host::{ConfigError, DataRoot, ResourceKind};

pub(crate) fn set_octagram_model_enabled(
    root: &DataRoot,
    id: &str,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    let mut transaction = root.transaction();
    let model_path = root
        .octagram_model(id)
        .map_err(|_| UiError::new("invalid_octagram_model_id"))?;
    if !model_path
        .parent()
        .is_some_and(|directory| directory.is_dir())
    {
        return Err(UiError::new("octagram_model_not_found"));
    }
    store::project_runtime_change(
        &mut transaction,
        SettingsResources::Octagram,
        |transaction| {
            if enabled {
                if !model_path.is_file() {
                    return Err(UiError::new("octagram_model_not_found"));
                }
                validate_octagram_file(&model_path)?;
            }
            transaction
                .update_runtime_config(|config| {
                    if enabled {
                        config.octagram_model_id = Some(id.to_owned());
                    } else if config.octagram_model_id.as_deref() == Some(id) {
                        config.octagram_model_id = None;
                    }
                    Ok::<(), ConfigError>(())
                })
                .map_err(|error| crate::error::config_access_error(error, "runtime_config"))
        },
    )
}

const MAX_OCTAGRAM_GRAM_BYTES: u64 = u32::MAX as u64;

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
        .stage_resource(ResourceKind::Octagram, source, &OctagramMetadata { name })
        .map_err(|_| UiError::new("octagram_write_failed"))?;
    validate_octagram_file(&staged.payload_path())?;

    let mut transaction = root.transaction();
    store::ensure_layout(&transaction)?;
    store::project_runtime_change(
        &mut transaction,
        SettingsResources::Octagram,
        move |transaction| {
            let config_path = transaction.desired_config_path();
            let published = transaction
                .publish_resource(staged, true)
                .map_err(|error| {
                    if error.kind == yivacy_host::DataError::InvalidIdentifier {
                        UiError::new("octagram_model_limit_reached")
                    } else {
                        crate::error::config_or_operation_error(
                            error,
                            &config_path,
                            "octagram_config",
                            "octagram_write_failed",
                        )
                    }
                })?;
            Ok(published
                .config
                .expect("enabled resource publication updates runtime config"))
        },
    )
}

pub(crate) fn remove_octagram_model(root: &DataRoot, id: &str) -> Result<SettingsState, UiError> {
    if !id.starts_with("import-") {
        return Err(UiError::new("invalid_octagram_model_id"));
    }
    with_engine_paused(root, true, |transaction| {
        store::project_runtime_change(
            transaction,
            SettingsResources::Octagram,
            move |transaction| {
                let config_path = transaction.desired_config_path();
                let config = transaction
                    .remove_resource(ResourceKind::Octagram, id)
                    .map_err(|error| {
                        if error.kind == yivacy_host::DataError::InvalidIdentifier {
                            UiError::new("invalid_octagram_model_id")
                        } else {
                            crate::error::config_or_operation_error(
                                error,
                                &config_path,
                                "octagram_config",
                                "octagram_remove_failed",
                            )
                        }
                    })?
                    .unwrap_or_default();
                Ok(config)
            },
        )
    })
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(octagram_management);
}
