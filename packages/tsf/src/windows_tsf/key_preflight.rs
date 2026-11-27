//! Local key-down preflight pushed by the engine greeting.
//!
//! A TSF host that claimed a key in `OnTestKeyDown` no longer reliably hands
//! it back when `OnKeyDown` later declines it, so the bridge must decide at
//! test time and claim only the keys the engine will consume.

use std::sync::Arc;
use yivacy_ipc::engine::{
    InputMode, KeyPreflightConsume, KeyPreflightRule, KeyStrokeMatch, KeyStrokeView,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum KeyPreflightAction {
    Consume,
    TapToggle,
    PassThrough,
}

/// Key-down preflight built from the rules the backend pushed on `Hello`.
#[derive(Default)]
pub(super) struct KeyPreflight {
    rules: Arc<[KeyPreflightRule]>,
}

impl KeyPreflight {
    pub(super) fn new(rules: Arc<[KeyPreflightRule]>) -> Self {
        Self { rules }
    }

    /// Classifies a key-down against the pushed preflight rules.
    ///
    /// Toggle tap mappings (`TapToggle`) are tracked locally without claiming
    /// the key from the host; other keys stay claimed in extension modes so
    /// unmapped keys can cancel them.
    pub(super) fn classify(
        &self,
        stroke: &KeyStrokeView,
        mode: InputMode,
        composing: bool,
        extension_mode: bool,
    ) -> KeyPreflightAction {
        let stroke = stroke_match(stroke);
        let matched = self
            .rules
            .iter()
            .find(|rule| rule.key.matches(stroke, mode, composing));
        if matched.is_some_and(|rule| rule.consume == KeyPreflightConsume::TapToggle) {
            return KeyPreflightAction::TapToggle;
        }
        if extension_mode {
            return KeyPreflightAction::Consume;
        }
        if matched.is_some_and(|rule| rule.consumes(composing)) {
            KeyPreflightAction::Consume
        } else {
            KeyPreflightAction::PassThrough
        }
    }

    /// True when the engine is expected to consume this key-down.
    #[cfg(test)]
    pub(super) fn eats(
        &self,
        stroke: &KeyStrokeView,
        mode: InputMode,
        composing: bool,
        extension_mode: bool,
    ) -> bool {
        self.classify(stroke, mode, composing, extension_mode) == KeyPreflightAction::Consume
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
