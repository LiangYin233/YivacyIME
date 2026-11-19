//! Local key-down preflight shared with the engine's routing rules.
//!
//! A TSF host that claimed a key in `OnTestKeyDown` no longer reliably hands
//! it back when `OnKeyDown` later declines it, so the bridge must decide at
//! test time and claim only the keys the engine will consume.

use super::super::bridge::InputMode;
use super::tsf_debug;
use yivacy_host::{default_data_dir, DataRoot, RuntimeConfig};
use yivacy_ipc::engine::{KeyMapping, KeyMappingTrigger, KeyOutput, KeyStrokeMatch, KeyStrokeView};

/// Key-down preflight built from the mappings the backend started with.
pub(super) struct KeyPreflight {
    mappings: Vec<KeyMapping>,
}

impl Default for KeyPreflight {
    fn default() -> Self {
        Self::new(RuntimeConfig::default().key_mappings)
    }
}

impl KeyPreflight {
    pub(super) fn new(mappings: Vec<KeyMapping>) -> Self {
        Self { mappings }
    }

    /// Reads the effective expert mappings; sandboxed or unreadable hosts fall
    /// back to the built-in defaults.
    pub(super) fn load() -> Self {
        if crate::is_app_container() {
            return Self::default();
        }
        let Ok(root) = DataRoot::from_path(default_data_dir()) else {
            return Self::default();
        };
        match root.read_runtime_config() {
            Ok(Some(config)) => Self::new(config.key_mappings),
            Ok(None) => Self::default(),
            Err(_) => {
                tsf_debug("key preflight fell back to the default mappings");
                Self::default()
            }
        }
    }

    /// True when the engine is expected to consume this key-down.
    ///
    /// Extension modes cancel on an unmapped key, so every key stays claimed
    /// there; a tap mapping only arms its gesture on key-down, but the engine
    /// must still see the press and its release to finish the tap.
    pub(super) fn eats(
        &self,
        stroke: &KeyStrokeView,
        mode: InputMode,
        composing: bool,
        extension_mode: bool,
    ) -> bool {
        if extension_mode {
            return true;
        }
        let stroke = stroke_match(stroke);
        self.mappings
            .iter()
            .find(|mapping| mapping.key.matches(stroke, mode, composing))
            .is_some_and(|mapping| match mapping.trigger {
                KeyMappingTrigger::Tap => true,
                KeyMappingTrigger::Down => consumes_key_down(&mapping.output, composing),
            })
    }
}

fn stroke_match(stroke: &KeyStrokeView) -> KeyStrokeMatch {
    KeyStrokeMatch {
        virtual_key: stroke.virtual_key,
        scan_code: stroke.scan_code,
        extended: stroke.extended,
        unicode: stroke.unicode,
        modifiers: stroke.modifiers,
    }
}

/// Key-down half of the engine's `plan_output`; keep both in sync.
///
/// Candidate and editing outputs only consume while a composition is live:
/// otherwise the engine hands the key back to the host. A pass-through key is
/// still claimed while composing because the engine commits the raw input
/// before releasing it.
fn consumes_key_down(output: &KeyOutput, composing: bool) -> bool {
    match output {
        KeyOutput::InsertCode { .. }
        | KeyOutput::CommitText { .. }
        | KeyOutput::CommitTextAfterComposition { .. }
        | KeyOutput::EnterExtensionOrCommitText { .. }
        | KeyOutput::AlternateTextAfterComposition { .. }
        | KeyOutput::Consume
        | KeyOutput::ToggleInputMode => true,
        KeyOutput::Commit
        | KeyOutput::SelectCandidate
        | KeyOutput::SelectCandidateAt { .. }
        | KeyOutput::Backspace
        | KeyOutput::Delete
        | KeyOutput::Cancel
        | KeyOutput::MoveCursor { .. }
        | KeyOutput::Navigate { .. }
        | KeyOutput::PassThrough => composing,
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(key_preflight);
}
