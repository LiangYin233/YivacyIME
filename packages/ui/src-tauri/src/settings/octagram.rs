//! Octagram model import, selection, and removal.

use crate::error::UiError;
use crate::settings::catalog::{import_file_name, validate_octagram_file};
use crate::settings::lifecycle::with_engine_paused;
use crate::settings::persistence::{self, SettingsResources};
use crate::settings::{OctagramMetadata, SettingsState, SettingsStateStore};
use std::path::Path;
use yivacy_host::{DataRoot, ResourceKind};

pub(crate) fn set_octagram_model_enabled_at(
    settings: &SettingsStateStore,
    id: &str,
    enabled: bool,
) -> Result<SettingsState, UiError> {
    let root = settings.root();
    let mut transaction = root.transaction().map_err(UiError::new)?;
    let model_path = root
        .octagram_model(id)
        .map_err(|_| UiError::new("invalid_octagram_model_id"))?;
    if !model_path
        .parent()
        .is_some_and(|directory| directory.is_dir())
    {
        return Err(UiError::new("octagram_model_not_found"));
    }
    let (engine, candidate_ui) = persistence::read_projection_inputs(&transaction)?;
    if enabled {
        if !model_path.is_file() {
            return Err(UiError::new("octagram_model_not_found"));
        }
        validate_octagram_file(&model_path)?;
    }
    let config = transaction
        .update_runtime_config(|config| {
            if enabled {
                config.octagram_model_id = Some(id.to_owned());
            } else if config.octagram_model_id.as_deref() == Some(id) {
                config.octagram_model_id = None;
            }
            Ok::<(), yivacy_host::ConfigError>(())
        })
        .map_err(|error| crate::error::config_access_error(error, "runtime_config"))?;
    Ok(persistence::settings_from_parts(
        root,
        &config,
        &engine,
        candidate_ui,
        SettingsResources::Octagram,
        None,
    ))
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

    let mut transaction = root.transaction().map_err(UiError::new)?;
    transaction
        .ensure_layout()
        .map_err(|_| UiError::new("data_dir_unavailable"))?;
    let (engine, candidate_ui) = persistence::read_projection_inputs(&transaction)?;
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
    let config = published
        .config
        .expect("enabled Octagram publication updates runtime config");
    Ok(persistence::settings_from_parts(
        root,
        &config,
        &engine,
        candidate_ui,
        SettingsResources::Octagram,
        None,
    ))
}

pub(crate) fn remove_octagram_model(root: &DataRoot, id: &str) -> Result<SettingsState, UiError> {
    if !id.starts_with("import-") {
        return Err(UiError::new("invalid_octagram_model_id"));
    }
    with_engine_paused(root, true, |transaction| {
        remove_octagram_model_paused(transaction, id)
    })
}

fn remove_octagram_model_paused(
    transaction: &mut yivacy_host::DataTransaction<'_>,
    id: &str,
) -> Result<SettingsState, UiError> {
    let (engine, candidate_ui) = persistence::read_projection_inputs(transaction)?;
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
    Ok(persistence::settings_from_parts(
        transaction,
        &config,
        &engine,
        candidate_ui,
        SettingsResources::Octagram,
        None,
    ))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(octagram_management);
}
