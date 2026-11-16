//! Persisted engine configuration and its defaults.

use crate::{key_mappings::default_key_mappings, DataError};
use garde::Validate;
use serde::{Deserialize, Serialize};
use yivacy_ipc::{
    engine::{validate_key_mappings, KeyMapping},
    validate_identifier,
};
use yivacy_rules::{
    CacheParameters, DecoderParameters, EngineParameters, ExtensionConfig, LearningParameters,
    OctagramParameters, PinyinParameters, RankingParameters,
};

/// The saved log level that enables verbose host diagnostics.
pub(crate) const DEBUG_LOG_LEVEL: &str = "debug";
/// Accepted values for [`RuntimeConfig::log_level`].
const LOG_LEVELS: [&str; 4] = ["error", "warn", "info", DEBUG_LOG_LEVEL];

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RuntimeConfig {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct ServerParameters {
    #[garde(range(min = 1))]
    pub host_reply_timeout_ms: u64,
    #[garde(range(min = 1))]
    pub accept_retry_ms: u64,
    #[garde(range(min = 1))]
    pub frame_timeout_ms: u64,
    #[garde(range(min = 1))]
    pub write_timeout_ms: u64,
    #[garde(range(min = 1))]
    pub shutdown_ack_timeout_ms: u64,
}
impl ServerParameters {
    pub const DEFAULT: Self = Self {
        host_reply_timeout_ms: 10000,
        accept_retry_ms: 100,
        frame_timeout_ms: 30000,
        write_timeout_ms: 1000,
        shutdown_ack_timeout_ms: 2000,
    };
}
impl Default for ServerParameters {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Complete persisted `engine.json` configuration, combining portable engine
/// parameters with host server settings.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct EngineConfig {
    #[garde(dive)]
    pub pinyin: PinyinParameters,
    #[garde(dive)]
    pub decoder: DecoderParameters,
    #[garde(dive)]
    pub ranking: RankingParameters,
    #[garde(dive)]
    pub octagram: OctagramParameters,
    #[garde(dive)]
    pub learning: LearningParameters,
    #[garde(skip)]
    pub cache: CacheParameters,
    #[garde(dive)]
    pub server: ServerParameters,
}
impl EngineConfig {
    pub fn from_json(bytes: &[u8]) -> Result<Self, String> {
        yivacy_rules::parse_validated_json(bytes)
    }

    pub fn into_parts(self) -> (EngineParameters, ServerParameters) {
        (
            EngineParameters {
                pinyin: self.pinyin,
                decoder: self.decoder,
                ranking: self.ranking,
                octagram: self.octagram,
                learning: self.learning,
                cache: self.cache,
            },
            self.server,
        )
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(config);
}
