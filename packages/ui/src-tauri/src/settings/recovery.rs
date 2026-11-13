//! Configuration recovery does not depend on loading the settings projection.

use super::SettingsStateStore;
use crate::error::UiError;
use crate::settings::lifecycle::with_engine_paused;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use yivacy_host::{ConfigError, DataRoot, DataTransaction};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConfigFile {
    Runtime,
    Engine,
    Ui,
}

impl ConfigFile {
    fn path(self, root: &DataRoot) -> PathBuf {
        match self {
            Self::Runtime => root.desired_config_path(),
            Self::Engine => root.engine_parameters_path(),
            Self::Ui => root.ui_preferences_path(),
        }
    }

    fn check(self, transaction: &DataTransaction<'_>) -> Result<(), ConfigError> {
        match self {
            Self::Runtime => transaction.read_runtime_config().map(|_| ()),
            Self::Engine => transaction.read_engine_parameters().map(|_| ()),
            Self::Ui => transaction
                .read_ui_document::<crate::ui_preferences::UiPreferences>()
                .map(|_| ()),
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct ConfigIssue {
    file: ConfigFile,
    name: String,
    kind: String,
    location: String,
}

pub(crate) fn issues(root: &DataRoot) -> Result<Vec<ConfigIssue>, UiError> {
    let transaction = root.transaction();
    Ok([ConfigFile::Runtime, ConfigFile::Engine, ConfigFile::Ui]
        .into_iter()
        .filter_map(|file| {
            let path = file.path(root);
            file.check(&transaction).err().map(|error| {
                let location = std::fs::read(&path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).err())
                    .map(|error| format!("行 {}，列 {}", error.line(), error.column()))
                    .unwrap_or_else(|| {
                        let field = error.message.split(':').next().unwrap_or("");
                        if !field.is_empty()
                            && field.len() <= 128
                            && field
                                .chars()
                                .all(|ch| ch.is_ascii_alphanumeric() || "_.[]".contains(ch))
                        {
                            field.to_owned()
                        } else {
                            "配置字段校验".into()
                        }
                    });
                ConfigIssue {
                    file,
                    name: path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    kind: format!("{:?}", error.kind),
                    location,
                }
            })
        })
        .collect())
}

#[derive(Serialize)]
pub(crate) struct RestoreResult {
    pub backup_path: Option<String>,
    pub engine_applied: bool,
}

pub(crate) fn restore(
    store: &SettingsStateStore,
    file: ConfigFile,
) -> Result<RestoreResult, UiError> {
    let root = store.root();
    let backup_path = match file {
        ConfigFile::Runtime => {
            let server = super::lifecycle::engine_server_path()?;
            let program_dir = server
                .parent()
                .ok_or_else(|| UiError::new("engine_restart_path_unavailable"))?;
            let resources = bundled_resources(program_dir)?;
            restore_runtime(root, file, &resources)?
        }
        ConfigFile::Engine => {
            let mut transaction = root.transaction();
            let backup_path = backup_config(&transaction, file)?;
            transaction
                .reset_engine_parameters()
                .map_err(|_| UiError::new("config_restore_write_failed"))?;
            backup_path
        }
        ConfigFile::Ui => {
            let mut transaction = root.transaction();
            let backup_path = backup_config(&transaction, file)?;
            let defaults = crate::ui_preferences::UiPreferences::default();
            transaction
                .write_ui_document(&defaults)
                .map_err(|_| UiError::new("config_restore_write_failed"))?;
            store.publish_candidate_ui(defaults.candidate_ui);
            backup_path
        }
    };
    Ok(RestoreResult {
        backup_path,
        engine_applied: false,
    })
}

/// Reads the bundled dictionary source and emoji defaults.
pub(crate) fn bundled_resources(
    program_dir: &std::path::Path,
) -> Result<yivacy_host::InstalledResources, UiError> {
    let source_path = program_dir.join(yivacy_host::package::DEFAULT_DICTIONARY_SOURCE_PATH);
    let source =
        std::fs::read(&source_path).map_err(|_| UiError::new("config_restore_resources_failed"))?;
    let source_name = source_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| UiError::new("config_restore_resources_failed"))?
        .to_owned();
    let emoji = std::fs::read(program_dir.join(yivacy_host::package::DEFAULT_EMOJI_PATH))
        .map_err(|_| UiError::new("config_restore_resources_failed"))?;
    Ok(yivacy_host::InstalledResources::new(
        yivacy_host::DictionaryBundle {
            source_name,
            source,
        },
        emoji,
    ))
}

/// Replaces the bundled resources and resets the runtime configuration.
pub(crate) fn restore_runtime(
    root: &DataRoot,
    file: ConfigFile,
    resources: &yivacy_host::InstalledResources,
) -> Result<Option<String>, UiError> {
    with_engine_paused(root, false, |transaction| {
        let backup_path = backup_config(transaction, file)?;
        resources
            .restore(transaction)
            .map_err(|_| UiError::new("config_restore_resources_failed"))?;
        let built = super::dictionaries::build_from_directory(&root.dictionary_dir())?;
        transaction
            .write_dictionary_build(&built.image, &built.manifest)
            .map_err(|_| UiError::new("config_restore_resources_failed"))?;
        Ok(backup_path)
    })
}

fn backup_config(
    transaction: &DataTransaction<'_>,
    file: ConfigFile,
) -> Result<Option<String>, UiError> {
    let path = file.path(transaction);
    let backup_path = match std::fs::read(&path) {
        Ok(bytes) => {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| UiError::new("config_restore_backup_failed"))?
                .as_nanos();
            let backup = path.with_file_name(format!(
                "{}.bak-{stamp}",
                path.file_name().unwrap_or_default().to_string_lossy()
            ));
            yivacy_host::files::write_atomic(&backup, &bytes)
                .map_err(|_| UiError::new("config_restore_backup_failed"))?;
            Some(backup.to_string_lossy().into_owned())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err(UiError::new("config_restore_backup_failed")),
    };
    Ok(backup_path)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(config_recovery);
}
