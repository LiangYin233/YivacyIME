//! Local key-down preflight pushed by the engine greeting.
//!
//! A TSF host that claimed a key in `OnTestKeyDown` no longer reliably hands
//! it back when `OnKeyDown` later declines it, so the bridge must decide at
//! test time and claim only the keys the engine will consume.

use std::sync::Arc;
use yivacy_ipc::engine::{InputMode, KeyPreflightRule, KeyStrokeMatch, KeyStrokeView};

/// Key-down preflight built from the rules the backend pushed on `Hello`.
#[derive(Default)]
pub(super) struct KeyPreflight {
    rules: Arc<[KeyPreflightRule]>,
}

impl KeyPreflight {
    pub(super) fn new(rules: Arc<[KeyPreflightRule]>) -> Self {
        Self { rules }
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
        self.rules
            .iter()
            .find(|rule| rule.key.matches(stroke, mode, composing))
            .is_some_and(|rule| rule.consumes(composing))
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(key_preflight);
}
