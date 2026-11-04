//! Product data layout and host-selected data directory.

use crate::{
    config_file,
    files::{atomic_copy_if_absent, atomic_write_json},
    ConfigError, DataError, EngineParameters, RuntimeConfig,
};
use serde::Serialize;
use std::path::{Path, PathBuf};
use yivacy_ipc::validate_identifier;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataRoot {
    path: PathBuf,
}

impl DataRoot {
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, DataError> {
        let path = path.as_ref();
        if path.as_os_str().is_empty() || !path.is_absolute() {
            return Err(DataError::InvalidPath);
        }
        Ok(Self {
            path: path.to_path_buf(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn ensure_layout(&self) -> Result<(), DataError> {
        for directory in [
            self.dictionaries_dir(),
            self.octagram_models_dir(),
            self.extensions_dir(),
            self.logs_dir(),
            self.tmp_dir(),
        ] {
            std::fs::create_dir_all(directory).map_err(|_| DataError::Io)?;
        }
        Ok(())
    }

    /// Removes every entry below this data root while keeping the root itself.
    pub fn clear_contents(&self) -> Result<(), DataError> {
        std::fs::create_dir_all(&self.path).map_err(|_| DataError::Io)?;
        if !std::fs::symlink_metadata(&self.path)
            .map_err(|_| DataError::Io)?
            .is_dir()
        {
            return Err(DataError::InvalidPath);
        }
        for entry in std::fs::read_dir(&self.path).map_err(|_| DataError::Io)? {
            let entry = entry.map_err(|_| DataError::Io)?;
            let path = entry.path();
            let file_type = entry.file_type().map_err(|_| DataError::Io)?;
            #[cfg(windows)]
            {
                use std::os::windows::fs::FileTypeExt;
                if file_type.is_symlink_dir() {
                    std::fs::remove_dir(path).map_err(|_| DataError::Io)?;
                    continue;
                }
            }
            if file_type.is_dir() {
                std::fs::remove_dir_all(path).map_err(|_| DataError::Io)?;
            } else {
                std::fs::remove_file(path).map_err(|_| DataError::Io)?;
            }
        }
        Ok(())
    }

    pub fn dictionaries_dir(&self) -> PathBuf {
        self.path.join("dictionaries")
    }
    pub fn octagram_models_dir(&self) -> PathBuf {
        self.path.join("octagram")
    }
    pub fn extensions_dir(&self) -> PathBuf {
        self.path.join("extensions")
    }
    pub fn emoji_overrides_path(&self) -> PathBuf {
        self.extensions_dir().join("emoji.json")
    }
    pub fn logs_dir(&self) -> PathBuf {
        self.path.join("logs")
    }
    pub fn tmp_dir(&self) -> PathBuf {
        self.path.join("tmp")
    }
    pub fn desired_config_path(&self) -> PathBuf {
        self.path.join("config.json")
    }

    /// Presentation settings owned by the UI process. The engine never reads
    /// this file; it is listed here because the data directory layout lives in
    /// one place.
    pub fn ui_preferences_path(&self) -> PathBuf {
        self.path.join("ui.json")
    }

    pub fn engine_parameters_path(&self) -> PathBuf {
        self.path.join("engine.json")
    }

    pub fn read_engine_parameters(&self) -> Result<Option<crate::EngineParameters>, ConfigError> {
        config_file::read(&self.engine_parameters_path())
    }
    pub fn write_engine_parameters(
        &self,
        parameters: &crate::EngineParameters,
    ) -> Result<(), ConfigError> {
        config_file::write(&self.engine_parameters_path(), parameters)
    }
    pub fn read_or_create_engine_parameters(&self) -> Result<crate::EngineParameters, ConfigError> {
        config_file::read_or_create(&self.engine_parameters_path())
    }

    pub fn user_db(&self) -> PathBuf {
        self.path.join("user.db")
    }

    pub fn dictionary_pack(&self, dictionary_id: &str) -> Result<PathBuf, DataError> {
        self.checked_child(&self.dictionaries_dir(), dictionary_id)
            .map(|path| path.join("pack.yvp"))
    }

    pub fn octagram_model(&self, model_id: &str) -> Result<PathBuf, DataError> {
        self.checked_child(&self.octagram_models_dir(), model_id)
            .map(|path| path.join("model.gram"))
    }

    pub fn octagram_model_metadata(&self, model_id: &str) -> Result<PathBuf, DataError> {
        self.checked_child(&self.octagram_models_dir(), model_id)
            .map(|path| path.join("metadata.json"))
    }

    pub fn write_runtime_config(&self, config: &RuntimeConfig) -> Result<(), ConfigError> {
        config_file::write(&self.desired_config_path(), config)
    }

    /// Saves both settings documents, restoring engine parameters if the runtime write fails.
    pub fn write_runtime_settings(
        &self,
        config: &RuntimeConfig,
        parameters: &EngineParameters,
    ) -> Result<(), ConfigError> {
        let engine_path = self.engine_parameters_path();
        config_file::validate(&self.desired_config_path(), config)?;
        config_file::validate(&engine_path, parameters)?;
        let previous = self.read_engine_parameters()?;
        if previous.as_ref() == Some(parameters) {
            return self.write_runtime_config(config);
        }
        let backup = previous
            .map(|_| std::fs::read(&engine_path))
            .transpose()
            .map_err(|error| ConfigError::new(&engine_path, DataError::Io, error))?;
        self.write_engine_parameters(parameters)?;
        if let Err(error) = self.write_runtime_config(config) {
            match backup {
                Some(bytes) => crate::files::write_atomic(&engine_path, &bytes),
                None => std::fs::remove_file(&engine_path),
            }
            .map_err(|rollback| {
                ConfigError::new(
                    &engine_path,
                    DataError::Io,
                    format!("engine_config_rollback_failed: {rollback}"),
                )
            })?;
            return Err(error);
        }
        Ok(())
    }

    pub fn read_runtime_config(&self) -> Result<Option<RuntimeConfig>, ConfigError> {
        config_file::read(&self.desired_config_path())
    }

    /// Reads the runtime config, creating validated defaults only when absent.
    pub fn read_or_create_runtime_config(&self) -> Result<RuntimeConfig, ConfigError> {
        config_file::read_or_create(&self.desired_config_path())
    }

    /// Stages an Octagram model and its discovery metadata under an `import-*`
    /// id. Existing model files are reused and never overwritten.
    pub fn stage_octagram_model(
        &self,
        source: &Path,
        model_id: &str,
        name: &str,
    ) -> Result<(), DataError> {
        if !model_id.starts_with("import-") || !validate_identifier(model_id) {
            return Err(DataError::InvalidIdentifier);
        }
        if name.trim().is_empty() || name.chars().count() > 256 {
            return Err(DataError::InvalidConfig);
        }
        if !source.is_file() {
            return Err(DataError::Io);
        }

        std::fs::create_dir_all(self.octagram_models_dir()).map_err(|_| DataError::Io)?;
        let model_path = self.octagram_model(model_id)?;
        let copied_model = if model_path.exists() {
            if !model_path.is_file() {
                return Err(DataError::Io);
            }
            false
        } else {
            atomic_copy_if_absent(source, &model_path)?
        };

        let metadata_path = self.octagram_model_metadata(model_id)?;
        if metadata_path.exists() {
            if !metadata_path.is_file() {
                if copied_model {
                    let _ = std::fs::remove_file(model_path);
                }
                return Err(DataError::Io);
            }
        } else if let Err(error) =
            atomic_write_json(&metadata_path, &OctagramModelMetadata { name })
        {
            if copied_model {
                let _ = std::fs::remove_file(model_path);
            }
            return Err(error);
        }
        Ok(())
    }

    fn checked_child(&self, parent: &Path, id: &str) -> Result<PathBuf, DataError> {
        if !validate_identifier(id) {
            return Err(DataError::InvalidIdentifier);
        }
        Ok(parent.join(id))
    }
}

#[derive(Serialize)]
struct OctagramModelMetadata<'a> {
    name: &'a str,
}

/// Selects the product data directory for host processes.
///
/// Engine libraries receive the resulting path explicitly and never inspect
/// process environment variables to choose a user-specific location.
pub fn default_data_dir() -> PathBuf {
    let path = std::env::var_os("YIVACY_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join("YivacyIME"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("YivacyIME"));

    if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| std::env::temp_dir())
            .join(path)
    }
}
