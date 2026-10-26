//! Shared, explainable algorithm rules for the portable engine.
//!
//! Keep tunable values and spelling tables here; algorithm crates consume these
//! rules while keeping parsing, decoding, and runtime behavior in their own code.

pub mod decoder;
mod parameters;
pub mod pinyin;
pub mod runtime;
pub use parameters::*;

#[derive(Clone, Copy)]
pub struct EngineRules {
    pub pinyin: pinyin::PinyinRuleSet,
    pub decoder: decoder::DecoderRules,
    pub runtime: runtime::RuntimeRules,
}

/// One discoverable snapshot of the engine's built-in algorithm rules.
pub const ENGINE_RULES: EngineRules = EngineRules {
    pinyin: pinyin::PINYIN_RULES,
    decoder: decoder::DECODER_RULES,
    runtime: runtime::RUNTIME_RULES,
};
