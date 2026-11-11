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
pub const MAX_DICTIONARY_IDS: usize = 65;
pub const PRESET_DICTIONARY_ID: &str = "import-yivacyime";
/// The saved log level that enables verbose host diagnostics.
pub(crate) const DEBUG_LOG_LEVEL: &str = "debug";
/// Accepted values for [`RuntimeConfig::log_level`].
const LOG_LEVELS: [&str; 4] = ["error", "warn", "info", DEBUG_LOG_LEVEL];

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RuntimeConfig {
    #[garde(range(equal = RUNTIME_CONFIG_VERSION))]
    pub protocol_version: u16,
    #[garde(length(max = MAX_DICTIONARY_IDS), inner(custom(valid_identifier)))]
    pub dictionary_ids: Vec<String>,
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
            dictionary_ids: Vec::new(),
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

/// Defaults for an installed product with the bundled Chinese dictionary.
pub fn installed_runtime_config() -> RuntimeConfig {
    RuntimeConfig {
        dictionary_ids: vec![PRESET_DICTIONARY_ID.to_owned()],
        ..Default::default()
    }
}

/// Converts one validation predicate into a garde result with a fixed message.
fn check(ok: bool, message: &'static str) -> garde::Result {
    if ok {
        Ok(())
    } else {
        Err(garde::Error::new(message))
    }
}

fn valid_identifier(value: &str, _: &()) -> garde::Result {
    check(validate_identifier(value), "invalid identifier")
}

fn valid_log_level(value: &str, _: &()) -> garde::Result {
    check(
        LOG_LEVELS.contains(&value),
        "must be error, warn, info, or debug",
    )
}

fn valid_key_mappings(value: &[KeyMapping], _: &()) -> garde::Result {
    check(
        validate_key_mappings(value),
        "invalid or overlapping key mappings",
    )
}
