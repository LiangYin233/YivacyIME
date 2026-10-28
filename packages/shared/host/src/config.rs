//! Persisted engine configuration and its defaults.

use crate::{key_mappings::default_key_mappings, DataError};
use garde::Validate;
use serde::{Deserialize, Serialize};
use yivacy_ipc::{
    engine::{validate_key_mappings, KeyMapping},
    validate_identifier,
};
use yivacy_rules::ExtensionConfig;

pub const RUNTIME_CONFIG_VERSION: u16 = 1;
pub const MAX_DICTIONARY_IDS: usize = 64;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RuntimeConfig {
    #[garde(range(equal = RUNTIME_CONFIG_VERSION))]
    pub protocol_version: u16,
    #[garde(skip)]
    pub generation: u64,
    #[garde(length(max = MAX_DICTIONARY_IDS), inner(custom(valid_identifier)))]
    pub dictionary_ids: Vec<String>,
    /// Whether the packaged product dictionary is included at runtime.
    #[serde(default = "default_true")]
    #[garde(skip)]
    pub default_dictionary_enabled: bool,
    /// Optional Octagram `.gram` model selected for candidate reranking.
    #[serde(default)]
    #[garde(inner(custom(valid_identifier)))]
    pub octagram_model_id: Option<String>,
    #[garde(custom(valid_log_level))]
    pub log_level: String,
    /// Expert key mappings loaded from the user-edited runtime JSON.
    #[garde(custom(valid_key_mappings))]
    pub key_mappings: Vec<KeyMapping>,
    /// Candidate output extensions, persisted in config.json.
    #[serde(default)]
    #[garde(skip)]
    pub extensions: ExtensionConfig,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            protocol_version: RUNTIME_CONFIG_VERSION,
            generation: 0,
            dictionary_ids: Vec::new(),
            default_dictionary_enabled: true,
            octagram_model_id: None,
            log_level: "warn".to_owned(),
            key_mappings: default_key_mappings(),
            extensions: ExtensionConfig::default(),
        }
    }
}

impl RuntimeConfig {
    pub fn validate(&self) -> Result<(), DataError> {
        Validate::validate(self).map_err(|_| DataError::InvalidConfig)
    }
}

const fn default_true() -> bool {
    true
}

/// Returns and validates the canonical runtime configuration defaults.
pub fn default_runtime_config() -> Result<RuntimeConfig, DataError> {
    let config = RuntimeConfig::default();
    config.validate()?;
    Ok(config)
}

fn valid_identifier(value: &str, _: &()) -> garde::Result {
    if validate_identifier(value) {
        Ok(())
    } else {
        Err(garde::Error::new("invalid identifier"))
    }
}

fn valid_log_level(value: &str, _: &()) -> garde::Result {
    if matches!(value, "error" | "warn" | "info" | "debug") {
        Ok(())
    } else {
        Err(garde::Error::new("must be error, warn, info, or debug"))
    }
}

fn valid_key_mappings(value: &[KeyMapping], _: &()) -> garde::Result {
    if validate_key_mappings(value) {
        Ok(())
    } else {
        Err(garde::Error::new("invalid or overlapping key mappings"))
    }
}
