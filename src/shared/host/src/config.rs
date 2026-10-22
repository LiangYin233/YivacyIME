//! Persisted engine configuration and its defaults.

use crate::{key_mappings::default_key_mappings, DataError};
use serde::{Deserialize, Serialize};
use yivacy_ipc::{
    engine::{validate_key_mappings, KeyMapping},
    validate_identifier,
};

pub const RUNTIME_CONFIG_VERSION: u16 = 1;
pub const MAX_DICTIONARY_IDS: usize = 64;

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

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            protocol_version: RUNTIME_CONFIG_VERSION,
            generation: 0,
            dictionary_ids: Vec::new(),
            default_dictionary_enabled: true,
            octagram_model_id: None,
            learning_enabled: true,
            max_correction_edits: 1,
            user_context_weight_percent: default_user_context_weight_percent(),
            boundary_penalty_units: default_boundary_penalty_units(),
            log_level: "warn".to_owned(),
            key_mappings: default_key_mappings(),
        }
    }
}

impl RuntimeConfig {
    pub fn validate(&self) -> Result<(), DataError> {
        if self.protocol_version != RUNTIME_CONFIG_VERSION
            || self.dictionary_ids.len() > MAX_DICTIONARY_IDS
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
    20
}

const fn default_true() -> bool {
    true
}

const fn default_boundary_penalty_units() -> u8 {
    32
}

/// Returns and validates the canonical runtime configuration defaults.
pub fn default_runtime_config() -> Result<RuntimeConfig, DataError> {
    let config = RuntimeConfig::default();
    config.validate()?;
    Ok(config)
}
