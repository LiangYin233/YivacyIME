//! Configuration recovery does not depend on loading the settings projection.

use super::SettingsStateStore;
use crate::{error::UiError, ui_preferences};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use yivacy_host::{config_file, DataRoot, EngineParameters, RuntimeConfig};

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
}

#[derive(Debug, Serialize)]
pub(crate) struct ConfigIssue {
    file: ConfigFile,
    name: String,
    kind: String,
    location: String,
}

pub(crate) fn issues(root: &DataRoot) -> Vec<ConfigIssue> {
    [ConfigFile::Runtime, ConfigFile::Engine, ConfigFile::Ui]
        .into_iter()
        .filter_map(|file| {
            let path = file.path(root);
            let result = match file {
                ConfigFile::Runtime => config_file::read::<RuntimeConfig>(&path).map(|_| ()),
                ConfigFile::Engine => config_file::read::<EngineParameters>(&path).map(|_| ()),
                ConfigFile::Ui => ui_preferences::read(root).map(|_| ()),
            };
            result.err().map(|error| {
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
        .collect()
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
    let _operation = super::lifecycle::ENGINE_LIFECYCLE_LOCK
        .lock()
        .map_err(|_| UiError::new("state_lock"))?;
    let root = store.root();
    let path = file.path(root);
    let resources = if matches!(file, ConfigFile::Runtime) {
        let server = super::lifecycle::engine_server_path()?;
        let resources = yivacy_host::InstalledResources::prepare(
            server
                .parent()
                .ok_or_else(|| UiError::new("engine_restart_path_unavailable"))?,
        )
        .map_err(|_| UiError::new("config_restore_resources_failed"))?;
        yivacy_dict::pack::decode(resources.dictionary_bytes())
            .map_err(|_| UiError::new("config_restore_resources_failed"))?;
        Some(resources)
    } else {
        None
    };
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
    match file {
        ConfigFile::Runtime => {
            resources
                .unwrap()
                .install(root)
                .map_err(|_| UiError::new("config_restore_resources_failed"))?;
            config_file::write(&path, &yivacy_host::installed_runtime_config())
        }
        ConfigFile::Engine => config_file::write(&path, &EngineParameters::default()),
        ConfigFile::Ui => ui_preferences::write(root, &Default::default()),
    }
    .map_err(|_| UiError::new("config_restore_write_failed"))?;
    if matches!(file, ConfigFile::Ui) {
        store.publish_candidate_ui(Default::default());
    }
    Ok(RestoreResult {
        backup_path,
        engine_applied: false,
    })
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(config_recovery);
}
