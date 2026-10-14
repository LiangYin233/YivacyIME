//! Shared layout and versioned runtime configuration for product-owned data.
//!
//! Callers select the platform-specific location and pass it to [`DataRoot`].

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
pub use yivacy_types::CandidatePreference;

pub const RUNTIME_CONFIG_VERSION: u16 = 6;
const V1_RUNTIME_CONFIG_VERSION: u16 = 1;
const V2_RUNTIME_CONFIG_VERSION: u16 = 2;
const V3_RUNTIME_CONFIG_VERSION: u16 = 3;
const V4_RUNTIME_CONFIG_VERSION: u16 = 4;
const V5_RUNTIME_CONFIG_VERSION: u16 = 5;
const LEGACY_RUNTIME_CONFIG_VERSIONS: [u16; 5] = [
    V1_RUNTIME_CONFIG_VERSION,
    V2_RUNTIME_CONFIG_VERSION,
    V3_RUNTIME_CONFIG_VERSION,
    V4_RUNTIME_CONFIG_VERSION,
    V5_RUNTIME_CONFIG_VERSION,
];
const DEFAULT_RUNTIME_CONFIG_JSON: &str = include_str!("../default-config.json");
pub const MAX_DICTIONARY_IDS: usize = 64;
pub const MAX_KEY_MAPPINGS: usize = 256;
pub const MAX_KEY_MAPPINGS_JSON_BYTES: usize = 32 * 1024;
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
    /// Optional Octagram `.gram` model selected for candidate reranking.
    #[serde(default)]
    pub octagram_model_id: Option<String>,
    pub learning_enabled: bool,
    pub max_correction_edits: u8,
    /// Sentence/word/character candidate quota preset.
    #[serde(default)]
    pub candidate_preference: CandidatePreference,
    /// User history context contribution, in percent.
    #[serde(default = "default_user_context_weight_percent")]
    pub user_context_weight_percent: u8,
    /// Word segmentation boundary penalty, in model score units.
    #[serde(default = "default_boundary_penalty_units")]
    pub boundary_penalty_units: u8,
    pub log_level: String,
    /// Expert key mappings loaded from the user-edited runtime JSON.
    #[serde(default)]
    pub key_mappings: Vec<KeyMapping>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    Chinese,
    English,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct KeyModifiers(pub u16);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyPattern {
    pub virtual_key: u16,
    #[serde(default)]
    pub scan_code: Option<u16>,
    #[serde(default)]
    pub extended: Option<bool>,
    #[serde(default)]
    pub unicode: Option<char>,
    #[serde(default)]
    pub modifiers: KeyModifiers,
    #[serde(default)]
    pub input_mode: Option<InputMode>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyMapping {
    pub key: KeyPattern,
    pub output: KeyOutput,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KeyOutput {
    InsertCode { text: String },
    CommitText { text: String },
    CommitTextAfterComposition { text: String },
    AlternateTextAfterComposition { first: String, second: String },
    MoveCursor { delta: i32 },
    Backspace,
    Delete,
    Cancel,
    Commit,
    SelectCandidate,
    Navigate { nav: CandidateNav },
    ToggleInputMode,
    PassThrough,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateNav {
    Move { delta: i8 },
    Page { delta: i8 },
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            protocol_version: RUNTIME_CONFIG_VERSION,
            generation: 0,
            profile_id: "pinyin".to_owned(),
            dictionary_ids: Vec::new(),
            octagram_model_id: None,
            learning_enabled: true,
            max_correction_edits: 1,
            candidate_preference: CandidatePreference::Balanced,
            user_context_weight_percent: default_user_context_weight_percent(),
            boundary_penalty_units: default_boundary_penalty_units(),
            log_level: "warn".to_owned(),
            key_mappings: Vec::new(),
        }
    }
}

impl RuntimeConfig {
    pub fn validate(&self) -> Result<(), DataError> {
        if self.protocol_version != RUNTIME_CONFIG_VERSION
            || self.profile_id != "pinyin"
            || self.dictionary_ids.len() > MAX_DICTIONARY_IDS
            || self.max_correction_edits > 2
            || self.user_context_weight_percent > 50
            || self.boundary_penalty_units > 64
            || !matches!(self.log_level.as_str(), "error" | "warn" | "info")
            || self
                .dictionary_ids
                .iter()
                .any(|id| !validate_identifier(id))
            || self
                .octagram_model_id
                .as_deref()
                .is_some_and(|id| !validate_identifier(id))
            || !validate_key_mappings(&self.key_mappings)
        {
            return Err(DataError::InvalidConfig);
        }
        Ok(())
    }
}

const fn default_user_context_weight_percent() -> u8 {
    20
}

const fn default_boundary_penalty_units() -> u8 {
    32
}

/// Parses and validates the canonical runtime configuration template.
pub fn default_runtime_config() -> Result<RuntimeConfig, DataError> {
    let config: RuntimeConfig =
        serde_json::from_str(DEFAULT_RUNTIME_CONFIG_JSON).map_err(|_| DataError::Parse)?;
    config.validate()?;
    Ok(config)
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
            self.profiles_dir(),
            self.dictionaries_dir(),
            self.octagram_models_dir(),
            self.logs_dir(),
            self.tmp_dir(),
        ] {
            std::fs::create_dir_all(directory).map_err(|_| DataError::Io)?;
        }
        Ok(())
    }

    pub fn profiles_dir(&self) -> PathBuf {
        self.path.join("profiles")
    }
    pub fn dictionaries_dir(&self) -> PathBuf {
        self.path.join("dictionaries")
    }
    pub fn octagram_models_dir(&self) -> PathBuf {
        self.path.join("octagram")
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

    pub fn profile_db(&self, profile_id: &str) -> Result<PathBuf, DataError> {
        self.checked_child(&self.profiles_dir(), profile_id)
            .map(|path| path.join("user.db"))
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
        let mut config: RuntimeConfig =
            serde_json::from_slice(&bytes).map_err(|_| DataError::Parse)?;
        if LEGACY_RUNTIME_CONFIG_VERSIONS.contains(&config.protocol_version) {
            config.protocol_version = RUNTIME_CONFIG_VERSION;
            // Validate the migrated value before rewriting the user's file.
            config.validate()?;
            self.write_runtime_config(&config)?;
            return Ok(Some(config));
        }
        config.validate()?;
        Ok(Some(config))
    }

    /// Reads the runtime config, writing the JSON template to `config.json`
    /// exactly once when the user data directory has no config yet.
    pub fn read_or_create_runtime_config(&self) -> Result<RuntimeConfig, DataError> {
        if let Some(config) = self.read_runtime_config()? {
            return Ok(config);
        }
        let config = default_runtime_config()?;
        self.write_runtime_config(&config)?;
        Ok(config)
    }

    fn checked_child(&self, parent: &Path, id: &str) -> Result<PathBuf, DataError> {
        if !validate_identifier(id) {
            return Err(DataError::InvalidIdentifier);
        }
        Ok(parent.join(id))
    }
}

fn validate_key_mappings(mappings: &[KeyMapping]) -> bool {
    const SHIFT: u16 = 1;
    const CONTROL: u16 = 2;
    const ALT: u16 = 4;
    const SUPER: u16 = 8;
    if mappings.len() > MAX_KEY_MAPPINGS
        || serde_json::to_vec(mappings)
            .map_or(true, |bytes| bytes.len() > MAX_KEY_MAPPINGS_JSON_BYTES)
    {
        return false;
    }
    for (index, mapping) in mappings.iter().enumerate() {
        let key = mapping.key;
        if key.virtual_key == 0
            || key.virtual_key > 0xff
            || key.scan_code.is_some_and(|scan| scan > 0xff)
            || key.modifiers.0 & !(SHIFT | CONTROL | ALT | SUPER) != 0
            || mappings[..index]
                .iter()
                .any(|prior| key_patterns_overlap(&prior.key, &key))
        {
            return false;
        }
        if let KeyOutput::InsertCode { text }
        | KeyOutput::CommitText { text }
        | KeyOutput::CommitTextAfterComposition { text } = &mapping.output
        {
            if !valid_mapped_text(text) {
                return false;
            }
        }
        if let KeyOutput::AlternateTextAfterComposition { first, second } = &mapping.output {
            if !valid_mapped_text(first) || !valid_mapped_text(second) {
                return false;
            }
        }
        if matches!(mapping.output, KeyOutput::MoveCursor { delta: 0 })
            || matches!(
                mapping.output,
                KeyOutput::Navigate {
                    nav: CandidateNav::Move { delta: 0 } | CandidateNav::Page { delta: 0 }
                }
            )
        {
            return false;
        }
    }
    true
}

fn valid_mapped_text(text: &str) -> bool {
    !text.is_empty() && text.chars().count() <= 256 && !text.chars().any(char::is_control)
}

fn key_patterns_overlap(left: &KeyPattern, right: &KeyPattern) -> bool {
    left.virtual_key == right.virtual_key
        && left.modifiers == right.modifiers
        && left
            .scan_code
            .zip(right.scan_code)
            .is_none_or(|(a, b)| a == b)
        && left
            .extended
            .zip(right.extended)
            .is_none_or(|(a, b)| a == b)
        && left.unicode.zip(right.unicode).is_none_or(|(a, b)| a == b)
        && left
            .input_mode
            .zip(right.input_mode)
            .is_none_or(|(a, b)| a == b)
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
mod tests;
