//! Local key-down preflight pushed by the engine greeting.
//!
//! A TSF host that claimed a key in `OnTestKeyDown` no longer reliably hands
//! it back when `OnKeyDown` later declines it, so the bridge must decide at
//! test time and claim only the keys the engine will consume.

use yivacy_ipc::engine::key_codes::{VK_BACK, VK_DECIMAL, VK_NUMPAD0, VK_NUMPAD9, VK_SUBTRACT};
use yivacy_ipc::engine::{InputMode, KeyPreflightConsume, KeyPreflightRule, KeyStroke};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum KeyPreflightAction {
    Consume,
    PairedSymbol(char),
    ProbeEmptyPair,
    TapToggle,
    PassThrough,
}

/// Classifies a key-down against the pushed preflight rules.
///
/// Toggle tap mappings (`TapToggle`) are tracked locally without claiming
/// the key from the host. The built-in `uusz` extension mode also claims
/// unmodified numpad numeric keys.
pub(super) fn classify_preflight(
    rules: &[KeyPreflightRule],
    stroke: &KeyStroke,
    mode: InputMode,
    composing: bool,
    num_extension_mode: bool,
) -> KeyPreflightAction {
    let stroke = *stroke;
    if num_extension_mode
        && stroke.modifiers.0 == 0
        && matches!(
            stroke.virtual_key,
            VK_NUMPAD0..=VK_NUMPAD9 | VK_DECIMAL | VK_SUBTRACT
        )
    {
        return KeyPreflightAction::Consume;
    }
    if !composing
        && mode == InputMode::Chinese
        && stroke.virtual_key == VK_BACK
        && stroke.modifiers.0 == 0
        && rules
            .iter()
            .any(|rule| matches!(rule.consume, KeyPreflightConsume::PairedSymbol(_)))
    {
        return KeyPreflightAction::ProbeEmptyPair;
    }
    match rules
        .iter()
        .find(|rule| rule.key.matches(stroke, mode, composing))
        .map(|rule| rule.consume)
    {
        Some(KeyPreflightConsume::PairedSymbol(symbol)) => KeyPreflightAction::PairedSymbol(symbol),
        Some(KeyPreflightConsume::TapToggle) => KeyPreflightAction::TapToggle,
        Some(rule) if rule.consumes(composing) => KeyPreflightAction::Consume,
        _ => KeyPreflightAction::PassThrough,
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(key_preflight);
}
