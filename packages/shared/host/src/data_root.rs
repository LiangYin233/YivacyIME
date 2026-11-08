//! Product data layout and host-selected data directory.

use crate::{config_file, ConfigError, DataError, RuntimeConfig};
use std::{
    io,
    path::{Component, Path, PathBuf},
};
use yivacy_ipc::validate_identifier;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataRoot {
    path: PathBuf,
}

impl DataRoot {
    /// Payload file inside a dictionary resource directory.
    pub const DICTIONARY_PAYLOAD: &str = "pack.yvp";
    /// Payload file inside an octagram model resource directory.
    pub const OCTAGRAM_PAYLOAD: &str = "model.gram";
    /// Metadata sidecar inside any resource directory.
    pub const RESOURCE_METADATA: &str = "metadata.json";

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
    pub fn user_db(&self) -> PathBuf {
        self.path.join("user.db")
    }

    pub fn dictionary_pack(&self, dictionary_id: &str) -> Result<PathBuf, DataError> {
        self.checked_child(&self.dictionaries_dir(), dictionary_id)
            .map(|path| path.join(Self::DICTIONARY_PAYLOAD))
    }

    pub fn octagram_model(&self, model_id: &str) -> Result<PathBuf, DataError> {
        self.checked_child(&self.octagram_models_dir(), model_id)
            .map(|path| path.join(Self::OCTAGRAM_PAYLOAD))
    }

    pub fn octagram_model_metadata(&self, model_id: &str) -> Result<PathBuf, DataError> {
        self.checked_child(&self.octagram_models_dir(), model_id)
            .map(|path| path.join(Self::RESOURCE_METADATA))
    }

    pub fn read_runtime_config(&self) -> Result<Option<RuntimeConfig>, ConfigError> {
        config_file::read(&self.desired_config_path())
    }

    pub fn read_ui_document<T>(&self) -> Result<Option<T>, ConfigError>
    where
        T: serde::de::DeserializeOwned + garde::Validate<Context = ()>,
    {
        config_file::read(&self.ui_preferences_path())
    }

    fn checked_child(&self, parent: &Path, id: &str) -> Result<PathBuf, DataError> {
        if !validate_identifier(id) {
            return Err(DataError::InvalidIdentifier);
        }
        Ok(parent.join(id))
    }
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

pub fn database_identity(path: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component),
        }
    }
    let mut existing = normalized.as_path();
    let mut suffix = Vec::new();
    while !existing.exists() {
        suffix.push(
            existing
                .file_name()
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?
                .to_owned(),
        );
        existing = existing
            .parent()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    }
    let mut canonical = existing.canonicalize()?;
    for part in suffix.iter().rev() {
        canonical.push(part);
    }
    #[cfg(windows)]
    {
        canonical = PathBuf::from(canonical.to_string_lossy().to_lowercase());
    }
    Ok(canonical)
}
