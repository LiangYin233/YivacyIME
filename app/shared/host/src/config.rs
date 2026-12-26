//! Persisted engine configuration and its defaults.

use crate::Validate;
use crate::key_mappings::{
    PagingShortcut, ToggleShortcutKey, default_paging_shortcuts, default_toggle_input_shortcuts,
    has_unique_items,
};
use serde::{Deserialize, Serialize};
use yivacy_ipc::validate_identifier;
use yivacy_rules::{
    EngineParameters, ExtensionConfig, LearningParameters, OctagramParameters, PinyinParameters,
    RerankerParameters,
};

/// The saved log level that enables verbose host diagnostics.
const DEBUG_LOG_LEVEL: &str = "debug";
/// Accepted values for [`RuntimeConfig::log_level`].
const LOG_LEVELS: [&str; 4] = ["error", "warn", "info", DEBUG_LOG_LEVEL];

/// Reports whether the saved `log_level` enables verbose diagnostics.
pub fn is_debug_log_level(level: &str) -> bool {
    level == DEBUG_LOG_LEVEL
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeConfig {
    /// Installed Octagram `.gram` model, retained while reranking is disabled.
    #[serde(default)]
    pub octagram_model_id: Option<String>,
    #[serde(default = "default_octagram_model_enabled")]
    pub octagram_model_enabled: bool,
    pub log_level: String,
    /// Input-mode toggle shortcuts enabled in settings.
    #[serde(default = "default_toggle_input_shortcuts")]
    pub toggle_input_shortcuts: Vec<ToggleShortcutKey>,
    /// Candidate paging shortcuts enabled in settings.
    #[serde(default = "default_paging_shortcuts")]
    pub paging_shortcuts: Vec<PagingShortcut>,
    /// Candidate output extensions, persisted in config.json.
    #[serde(default)]
    pub extensions: ExtensionConfig,
}

fn default_octagram_model_enabled() -> bool {
    true
}

impl RuntimeConfig {
    pub fn active_octagram_model_id(&self) -> Option<&str> {
        self.octagram_model_id
            .as_deref()
            .filter(|_| self.octagram_model_enabled)
    }
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            octagram_model_id: None,
            octagram_model_enabled: default_octagram_model_enabled(),
            log_level: "warn".to_owned(),
            toggle_input_shortcuts: default_toggle_input_shortcuts(),
            paging_shortcuts: default_paging_shortcuts(),
            extensions: ExtensionConfig::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerParameters {
    pub accept_retry_ms: u64,
    pub frame_timeout_ms: u64,
    pub write_timeout_ms: u64,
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
    pub reranker: RerankerParameters,
    pub learning: LearningParameters,
    pub server: ServerParameters,
}
impl EngineConfig {
    pub fn into_parts(self) -> (EngineParameters, ServerParameters) {
        (
            EngineParameters {
                pinyin: self.pinyin,
                octagram: self.octagram,
                reranker: self.reranker,
                learning: self.learning,
            },
            self.server,
        )
    }
}

impl Validate for EngineConfig {
    fn validate(&self) -> Result<(), String> {
        EngineParameters::validate_parts(
            &self.pinyin,
            &self.octagram,
            &self.reranker,
            &self.learning,
        )?;
        self.server.validate()
    }
}

impl Validate for RuntimeConfig {
    fn validate(&self) -> Result<(), String> {
        if let Some(id) = &self.octagram_model_id {
            check(
                validate_identifier(id),
                "octagram_model_id: invalid identifier",
            )?;
        }
        check(
            LOG_LEVELS.contains(&self.log_level.as_str()),
            "log_level: must be error, warn, info, or debug",
        )?;
        check(
            has_unique_items(&self.toggle_input_shortcuts),
            "toggle_input_shortcuts: duplicate shortcut entries",
        )?;
        check(
            has_unique_items(&self.paging_shortcuts),
            "paging_shortcuts: duplicate shortcut entries",
        )
    }
}

impl Validate for ServerParameters {
    fn validate(&self) -> Result<(), String> {
        for (name, value) in [
            ("accept_retry_ms", self.accept_retry_ms),
            ("frame_timeout_ms", self.frame_timeout_ms),
            ("write_timeout_ms", self.write_timeout_ms),
            ("shutdown_ack_timeout_ms", self.shutdown_ack_timeout_ms),
        ] {
            check(value >= 1, &format!("server.{name}: must be at least 1"))?;
        }
        Ok(())
    }
}

fn check(ok: bool, message: &str) -> Result<(), String> {
    if ok { Ok(()) } else { Err(message.to_owned()) }
}
#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(config);
}
