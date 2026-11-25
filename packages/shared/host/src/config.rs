//! Persisted engine configuration and its defaults.

use crate::key_mappings::{default_key_mappings, validate_key_mappings};
use garde::Validate;
use serde::{Deserialize, Serialize};
use yivacy_ipc::validate_identifier;
use yivacy_rules::{
    EngineParameters, ExtensionConfig, KeyMapping, LearningParameters, OctagramParameters,
    PinyinParameters,
};

/// The saved log level that enables verbose host diagnostics.
pub(crate) const DEBUG_LOG_LEVEL: &str = "debug";
/// Accepted values for [`RuntimeConfig::log_level`].
const LOG_LEVELS: [&str; 4] = ["error", "warn", "info", DEBUG_LOG_LEVEL];

/// Reports whether the saved `log_level` enables verbose diagnostics.
pub fn is_debug_log_level(level: &str) -> bool {
    level == DEBUG_LOG_LEVEL
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct ServerParameters {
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
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EngineConfig {
    pub pinyin: PinyinParameters,
    pub octagram: OctagramParameters,
    pub learning: LearningParameters,
    pub server: ServerParameters,
}
impl EngineConfig {
    pub fn into_parts(self) -> (EngineParameters, ServerParameters) {
        (
            EngineParameters {
                pinyin: self.pinyin,
                octagram: self.octagram,
                learning: self.learning,
            },
            self.server,
        )
    }
}

impl Validate for EngineConfig {
    type Context = ();

    fn validate_into(
        &self,
        ctx: &Self::Context,
        parent: &mut dyn FnMut() -> garde::Path,
        report: &mut garde::Report,
    ) {
        if let Err(message) =
            EngineParameters::validate_parts(&self.pinyin, &self.octagram, &self.learning)
        {
            let path = if message.starts_with("pinyin.") {
                parent().join("pinyin")
            } else {
                parent()
            };
            report.append(path, garde::Error::new(message));
        }
        self.server
            .validate_into(ctx, &mut || parent().join("server"), report);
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
