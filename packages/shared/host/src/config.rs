//! Persisted engine configuration and its defaults.

use crate::key_mappings::{
    default_paging_shortcuts, default_toggle_input_shortcuts, has_unique_items, PagingShortcut,
    ToggleShortcutKey,
};
use garde::Validate;
use serde::{Deserialize, Serialize};
use yivacy_ipc::validate_identifier;
use yivacy_rules::{
    EngineParameters, ExtensionConfig, LearningParameters, OctagramParameters, PinyinParameters,
    RerankerParameters,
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
    /// Installed Octagram `.gram` model, retained while reranking is disabled.
    #[serde(default)]
    #[garde(inner(custom(valid_identifier)))]
    pub octagram_model_id: Option<String>,
    #[serde(default = "default_octagram_model_enabled")]
    #[garde(skip)]
    pub octagram_model_enabled: bool,
    #[garde(custom(valid_log_level))]
    pub log_level: String,
    /// Input-mode toggle shortcuts enabled in settings.
    #[serde(default = "default_toggle_input_shortcuts")]
    #[garde(custom(valid_unique_items))]
    pub toggle_input_shortcuts: Vec<ToggleShortcutKey>,
    /// Candidate paging shortcuts enabled in settings.
    #[serde(default = "default_paging_shortcuts")]
    #[garde(custom(valid_unique_items))]
    pub paging_shortcuts: Vec<PagingShortcut>,
    /// Candidate output extensions, persisted in config.json.
    #[serde(default)]
    #[garde(skip)]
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
    type Context = ();

    fn validate_into(
        &self,
        ctx: &Self::Context,
        parent: &mut dyn FnMut() -> garde::Path,
        report: &mut garde::Report,
    ) {
        if let Err(message) = EngineParameters::validate_parts(
            &self.pinyin,
            &self.octagram,
            &self.reranker,
            &self.learning,
        ) {
            let path = if message.starts_with("pinyin.") {
                parent().join("pinyin")
            } else if message.starts_with("reranker.") {
                parent().join("reranker")
            } else if message.starts_with("learning.") {
                parent().join("learning")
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

fn valid_unique_items<T: Eq>(value: &[T], _: &()) -> garde::Result {
    check(has_unique_items(value), "duplicate shortcut entries")
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(config);
}
