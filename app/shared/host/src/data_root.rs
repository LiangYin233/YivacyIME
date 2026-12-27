//! Product data layout and host-selected data directory.

use crate::{ConfigError, DataError, RuntimeConfig, config_file};
use std::{
    io,
    path::{Component, Path, PathBuf},
};

/// Maximum length of a bounded identifier.
pub(crate) const MAX_IDENTIFIER_BYTES: usize = 64;

/// Returns true when an opaque identifier is bounded and path-safe.
pub(crate) fn validate_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_IDENTIFIER_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataRoot {
    path: PathBuf,
}

impl DataRoot {
    /// Compiled dictionary image the engine maps at startup.
    pub const DICTIONARY_CACHE: &str = "dictionary.bin";
    /// Build summary consumed by the settings UI.
    pub const DICTIONARY_MANIFEST: &str = "manifest.json";
    /// Suffix of a Rime dictionary source scanned from [`Self::dictionary_dir`].
    pub const DICTIONARY_SOURCE_SUFFIX: &str = yivacy_dict::importer::DICTIONARY_SOURCE_SUFFIX;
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
            self.dictionary_dir(),
            self.dictionary_build_dir(),
            self.octagram_models_dir(),
            self.extensions_dir(),
        ] {
            std::fs::create_dir_all(directory).map_err(|_| DataError::Io)?;
        }
        Ok(())
    }

    pub fn dictionary_dir(&self) -> PathBuf {
        self.path.join("dictionary")
    }
    /// Generated build outputs; only the builder writes here.
    pub fn dictionary_build_dir(&self) -> PathBuf {
        self.dictionary_dir().join("build")
    }
    pub fn dictionary_cache(&self) -> PathBuf {
        self.dictionary_build_dir().join(Self::DICTIONARY_CACHE)
    }
    pub fn dictionary_manifest(&self) -> PathBuf {
        self.dictionary_build_dir().join(Self::DICTIONARY_MANIFEST)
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
    pub fn symbol_overrides_path(&self) -> PathBuf {
        self.extensions_dir().join("symbol.json")
    }
    pub fn logs_dir(&self) -> PathBuf {
        self.path.join("logs")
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

    pub fn read_engine_parameters(&self) -> Result<Option<crate::EngineConfig>, ConfigError> {
        config_file::read(&self.engine_parameters_path())
    }
    pub fn user_db(&self) -> PathBuf {
        self.path.join("user.db")
    }

    /// Resolves a flat `*.dict.yaml` file name inside [`Self::dictionary_dir`].
    ///
    /// Only a single normal path component is accepted, so a caller cannot
    /// reach outside the dictionary directory or into `build/`.
    pub fn dictionary_source_path(&self, file: &str) -> Result<PathBuf, DataError> {
        let mut components = Path::new(file).components();
        let single_component =
            matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none();
        let stem = file
            .strip_suffix(Self::DICTIONARY_SOURCE_SUFFIX)
            .unwrap_or_default();
        if !single_component || stem.is_empty() || file.contains('/') || file.contains('\\') {
            return Err(DataError::InvalidPath);
        }
        Ok(self.dictionary_dir().join(file))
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
        T: serde::de::DeserializeOwned + crate::Validate,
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

pub(crate) fn database_identity(path: &Path) -> io::Result<PathBuf> {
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
