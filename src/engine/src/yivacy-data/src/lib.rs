//! Shared layout and versioned runtime configuration for product-owned data.
//!
//! Callers select the platform-specific location and pass it to [`DataRoot`].

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const RUNTIME_CONFIG_VERSION: u16 = 1;
pub const MAX_DICTIONARY_IDS: usize = 64;
pub const MAX_KEY_MAPPINGS: usize = 256;
pub const MAX_KEY_MAPPINGS_JSON_BYTES: usize = 32 * 1024;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataRoot {
    path: PathBuf,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeConfig {
    pub protocol_version: u16,
    pub generation: u64,
    pub dictionary_ids: Vec<String>,
    /// Whether the packaged product dictionary is included at runtime.
    #[serde(default = "default_true")]
    pub default_dictionary_enabled: bool,
    /// Optional Octagram `.gram` model selected for candidate reranking.
    #[serde(default)]
    pub octagram_model_id: Option<String>,
    pub learning_enabled: bool,
    pub max_correction_edits: u8,
    /// User history context contribution, in percent.
    pub user_context_weight_percent: u8,
    /// Word segmentation boundary penalty, in model score units.
    pub boundary_penalty_units: u8,
    pub log_level: String,
    /// Expert key mappings loaded from the user-edited runtime JSON.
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
    /// Limits this mapping to an active or idle preedit; None matches both.
    #[serde(default)]
    pub when_composing: Option<bool>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyMappingTrigger {
    #[default]
    Down,
    Tap,
}

fn is_default_key_mapping_trigger(trigger: &KeyMappingTrigger) -> bool {
    *trigger == KeyMappingTrigger::Down
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyMapping {
    pub key: KeyPattern,
    #[serde(default, skip_serializing_if = "is_default_key_mapping_trigger")]
    pub trigger: KeyMappingTrigger,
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
            dictionary_ids: Vec::new(),
            default_dictionary_enabled: true,
            octagram_model_id: None,
            learning_enabled: true,
            max_correction_edits: yivacy_rules::ENGINE_RULES.pinyin.default_correction_edits,
            user_context_weight_percent: default_user_context_weight_percent(),
            boundary_penalty_units: default_boundary_penalty_units(),
            log_level: "warn".to_owned(),
            key_mappings: default_key_mappings(),
        }
    }
}

fn default_key_mapping(
    virtual_key: u16,
    modifiers: u16,
    input_mode: Option<InputMode>,
    trigger: KeyMappingTrigger,
    output: KeyOutput,
) -> KeyMapping {
    KeyMapping {
        key: KeyPattern {
            virtual_key,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: KeyModifiers(modifiers),
            input_mode,
            when_composing: None,
        },
        trigger,
        output,
    }
}

fn default_key_mappings() -> Vec<KeyMapping> {
    use CandidateNav::Move;
    use KeyMappingTrigger::{Down, Tap};
    use KeyOutput::*;

    let chinese = Some(InputMode::Chinese);
    let mut separator = default_key_mapping(
        222,
        0,
        chinese,
        Down,
        InsertCode {
            text: "'".to_owned(),
        },
    );
    separator.key.unicode = Some('\'');
    separator.key.when_composing = Some(true);
    let mut single_quote = default_key_mapping(
        222,
        0,
        chinese,
        Down,
        AlternateTextAfterComposition {
            first: "‘".to_owned(),
            second: "’".to_owned(),
        },
    );
    single_quote.key.when_composing = Some(false);
    vec![
        default_key_mapping(16, 1, None, Tap, ToggleInputMode),
        default_key_mapping(160, 1, None, Tap, ToggleInputMode),
        default_key_mapping(161, 1, None, Tap, ToggleInputMode),
        default_key_mapping(32, 0, chinese, Down, Commit),
        default_key_mapping(13, 0, chinese, Down, Commit),
        default_key_mapping(13, 1, chinese, Down, Commit),
        default_key_mapping(37, 0, chinese, Down, MoveCursor { delta: -1 }),
        default_key_mapping(39, 0, chinese, Down, MoveCursor { delta: 1 }),
        default_key_mapping(
            38,
            0,
            chinese,
            Down,
            Navigate {
                nav: Move { delta: -1 },
            },
        ),
        default_key_mapping(
            40,
            0,
            chinese,
            Down,
            Navigate {
                nav: Move { delta: 1 },
            },
        ),
        default_key_mapping(
            188,
            0,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "，".to_owned(),
            },
        ),
        default_key_mapping(
            188,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "《".to_owned(),
            },
        ),
        default_key_mapping(
            190,
            0,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "。".to_owned(),
            },
        ),
        default_key_mapping(
            190,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "》".to_owned(),
            },
        ),
        default_key_mapping(
            191,
            0,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "/".to_owned(),
            },
        ),
        default_key_mapping(
            191,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "？".to_owned(),
            },
        ),
        default_key_mapping(
            186,
            0,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "；".to_owned(),
            },
        ),
        default_key_mapping(
            186,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "：".to_owned(),
            },
        ),
        separator,
        single_quote,
        default_key_mapping(
            222,
            1,
            chinese,
            Down,
            AlternateTextAfterComposition {
                first: "“".to_owned(),
                second: "”".to_owned(),
            },
        ),
        default_key_mapping(
            49,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "！".to_owned(),
            },
        ),
        default_key_mapping(
            57,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "（".to_owned(),
            },
        ),
        default_key_mapping(
            48,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "）".to_owned(),
            },
        ),
        default_key_mapping(
            219,
            0,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "【".to_owned(),
            },
        ),
        default_key_mapping(
            219,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "『".to_owned(),
            },
        ),
        default_key_mapping(
            221,
            0,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "】".to_owned(),
            },
        ),
        default_key_mapping(
            221,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "』".to_owned(),
            },
        ),
        default_key_mapping(
            220,
            0,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "、".to_owned(),
            },
        ),
    ]
}

impl RuntimeConfig {
    pub fn validate(&self) -> Result<(), DataError> {
        if self.protocol_version != RUNTIME_CONFIG_VERSION
            || self.dictionary_ids.len() > MAX_DICTIONARY_IDS
            || self.max_correction_edits > yivacy_rules::ENGINE_RULES.pinyin.max_correction_edits
            || self.user_context_weight_percent
                > yivacy_rules::ENGINE_RULES
                    .decoder
                    .max_user_context_weight_percent
            || self.boundary_penalty_units
                > yivacy_rules::ENGINE_RULES
                    .decoder
                    .max_segment_boundary_penalty_units
            || !matches!(self.log_level.as_str(), "error" | "warn" | "info" | "debug")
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
    yivacy_rules::ENGINE_RULES
        .decoder
        .default_user_context_weight_percent
}

const fn default_true() -> bool {
    true
}

const fn default_boundary_penalty_units() -> u8 {
    yivacy_rules::ENGINE_RULES
        .decoder
        .default_segment_boundary_penalty_units
}

/// Returns and validates the canonical runtime configuration defaults.
pub fn default_runtime_config() -> Result<RuntimeConfig, DataError> {
    let config = RuntimeConfig::default();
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
            self.dictionaries_dir(),
            self.octagram_models_dir(),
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
        for entry in std::fs::read_dir(&self.path).map_err(|_| DataError::Io)? {
            let entry = entry.map_err(|_| DataError::Io)?;
            let path = entry.path();
            if entry.file_type().map_err(|_| DataError::Io)?.is_dir() {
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

    /// Reads the runtime config, writing the default config to `config.json`
    /// exactly once when the user data directory has no config yet.
    pub fn read_or_create_runtime_config(&self) -> Result<RuntimeConfig, DataError> {
        if let Some(config) = self.read_runtime_config()? {
            return Ok(config);
        }
        let config = default_runtime_config()?;
        self.write_runtime_config(&config)?;
        Ok(config)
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
            .when_composing
            .zip(right.when_composing)
            .is_none_or(|(a, b)| a == b)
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

/// Atomically writes pretty JSON, for any file in the data directory.
pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), DataError> {
    let parent = path.parent().ok_or(DataError::InvalidPath)?;
    std::fs::create_dir_all(parent).map_err(|_| DataError::Io)?;
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| DataError::Parse)?;
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id(),
        sequence
    ));
    write_json_to_temporary(path, &temporary, &bytes)
}

fn atomic_copy_if_absent(source: &Path, target: &Path) -> Result<bool, DataError> {
    let parent = target.parent().ok_or(DataError::InvalidPath)?;
    std::fs::create_dir_all(parent).map_err(|_| DataError::Io)?;
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(
        ".{}.{}.{}.tmp",
        target.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id(),
        sequence
    ));
    let mut source_file = std::fs::File::open(source).map_err(|_| DataError::Io)?;
    let mut temporary_file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
    {
        Ok(file) => file,
        Err(_) => return Err(DataError::Io),
    };
    let copy_result = (|| -> Result<(), DataError> {
        std::io::copy(&mut source_file, &mut temporary_file).map_err(|_| DataError::Io)?;
        temporary_file.sync_all().map_err(|_| DataError::Io)?;
        Ok(())
    })();
    drop(temporary_file);
    if let Err(error) = copy_result {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    match std::fs::rename(&temporary, target) {
        Ok(()) => Ok(true),
        Err(_) if target.is_file() => {
            let _ = std::fs::remove_file(&temporary);
            Ok(false)
        }
        Err(_) => {
            let _ = std::fs::remove_file(&temporary);
            Err(DataError::Io)
        }
    }
}

fn write_json_to_temporary(path: &Path, temporary: &Path, bytes: &[u8]) -> Result<(), DataError> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temporary)
        .map_err(|_| DataError::Io)?;
    let write_result = (|| -> Result<(), DataError> {
        use std::io::Write;
        file.write_all(bytes).map_err(|_| DataError::Io)?;
        file.sync_all().map_err(|_| DataError::Io)?;
        Ok(())
    })();
    drop(file);
    let result =
        write_result.and_then(|()| std::fs::rename(temporary, path).map_err(|_| DataError::Io));
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

#[cfg(test)]
mod tests;
