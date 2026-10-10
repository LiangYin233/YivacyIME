//! Shared layout and versioned runtime configuration for product-owned data.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const RUNTIME_CONFIG_VERSION: u16 = 1;
pub const MAX_DICTIONARY_IDS: usize = 64;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataRoot {
    path: PathBuf,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeConfig {
    pub protocol_version: u16,
    pub generation: u64,
    pub profile_id: String,
    pub dictionary_ids: Vec<String>,
    pub learning_enabled: bool,
    pub log_level: String,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            protocol_version: RUNTIME_CONFIG_VERSION,
            generation: 0,
            profile_id: "pinyin".to_owned(),
            dictionary_ids: Vec::new(),
            learning_enabled: true,
            log_level: "warn".to_owned(),
        }
    }
}

impl RuntimeConfig {
    pub fn validate(&self) -> Result<(), DataError> {
        if self.protocol_version != RUNTIME_CONFIG_VERSION
            || self.profile_id != "pinyin"
            || self.dictionary_ids.len() > MAX_DICTIONARY_IDS
            || !matches!(self.log_level.as_str(), "error" | "warn" | "info")
            || self
                .dictionary_ids
                .iter()
                .any(|id| !validate_identifier(id))
        {
            return Err(DataError::InvalidConfig);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DataError {
    InvalidPath,
    InvalidIdentifier,
    InvalidConfig,
    Io,
    Parse,
}

impl DataRoot {
    pub fn default_for_current_user() -> Self {
        let path = std::env::var_os("YIVACY_DATA_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join("YivacyIME"))
            })
            .unwrap_or_else(|| std::env::temp_dir().join("YivacyIME"));
        Self { path }
    }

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
            self.config_dir(),
            self.runtime_dir(),
            self.profiles_dir(),
            self.dictionaries_dir(),
            self.logs_dir(),
            self.tmp_dir(),
        ] {
            std::fs::create_dir_all(directory).map_err(|_| DataError::Io)?;
        }
        Ok(())
    }

    pub fn config_dir(&self) -> PathBuf {
        self.path.join("config")
    }
    pub fn runtime_dir(&self) -> PathBuf {
        self.path.join("runtime")
    }
    pub fn profiles_dir(&self) -> PathBuf {
        self.path.join("profiles")
    }
    pub fn dictionaries_dir(&self) -> PathBuf {
        self.path.join("dictionaries")
    }
    pub fn logs_dir(&self) -> PathBuf {
        self.path.join("logs")
    }
    pub fn tmp_dir(&self) -> PathBuf {
        self.path.join("tmp")
    }
    pub fn settings_path(&self) -> PathBuf {
        self.config_dir().join("settings.json")
    }
    pub fn desired_config_path(&self) -> PathBuf {
        self.runtime_dir().join("desired.json")
    }
    pub fn active_config_path(&self) -> PathBuf {
        self.runtime_dir().join("active.json")
    }

    pub fn profile_db(&self, profile_id: &str) -> Result<PathBuf, DataError> {
        self.checked_child(&self.profiles_dir(), profile_id)
            .map(|path| path.join("user.db"))
    }

    pub fn dictionary_pack(&self, dictionary_id: &str) -> Result<PathBuf, DataError> {
        self.checked_child(&self.dictionaries_dir(), dictionary_id)
            .map(|path| path.join("pack.yvp"))
    }

    pub fn dictionary_manifest(&self, dictionary_id: &str) -> Result<PathBuf, DataError> {
        self.checked_child(&self.dictionaries_dir(), dictionary_id)
            .map(|path| path.join("manifest.json"))
    }

    pub fn write_runtime_config(&self, config: &RuntimeConfig) -> Result<(), DataError> {
        config.validate()?;
        atomic_write_json(&self.desired_config_path(), config)
    }

    pub fn read_runtime_config(&self) -> Result<Option<RuntimeConfig>, DataError> {
        let path = self.desired_config_path();
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = std::fs::read(path).map_err(|_| DataError::Io)?;
        let config: RuntimeConfig = serde_json::from_slice(&bytes).map_err(|_| DataError::Parse)?;
        config.validate()?;
        Ok(Some(config))
    }

    fn checked_child(&self, parent: &Path, id: &str) -> Result<PathBuf, DataError> {
        if !validate_identifier(id) {
            return Err(DataError::InvalidIdentifier);
        }
        Ok(parent.join(id))
    }
}

pub fn validate_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte))
}

fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), DataError> {
    let parent = path.parent().ok_or(DataError::InvalidPath)?;
    std::fs::create_dir_all(parent).map_err(|_| DataError::Io)?;
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| DataError::Parse)?;
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        sequence
    ));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|_| DataError::Io)?;
        use std::io::Write;
        file.write_all(&bytes).map_err(|_| DataError::Io)?;
        file.sync_all().map_err(|_| DataError::Io)?;
        drop(file);
        std::fs::rename(&temporary, path).map_err(|_| DataError::Io)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_and_config_are_idempotent() {
        let path = std::env::temp_dir().join(format!("yivacy-data-test-{}", std::process::id()));
        let root = DataRoot::from_path(&path).unwrap();
        root.ensure_layout().unwrap();
        root.write_runtime_config(&RuntimeConfig::default())
            .unwrap();
        assert_eq!(
            root.read_runtime_config().unwrap(),
            Some(RuntimeConfig::default())
        );
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn identifiers_cannot_escape_layout() {
        let root = DataRoot::from_path(std::env::temp_dir()).unwrap();
        assert!(root.dictionary_pack("../outside").is_err());
        assert!(root.dictionary_pack("UPPER").is_err());
        assert!(root.dictionary_pack("custom-1").is_ok());
    }
}
