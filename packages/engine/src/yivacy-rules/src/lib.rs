//! Shared, explainable algorithm rules for the portable engine.
//!
//! Keep tunable values and spelling tables here; algorithm crates consume these
//! rules while keeping parsing, decoding, and runtime behavior in their own code.

pub mod decoder;
mod extensions;
pub use extensions::{ExtensionConfig, OpenCcProfile, TeardownPolicy};
pub mod key_codes;
mod key_mapping;
pub use key_mapping::*;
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

#[macro_export]
macro_rules! measure_stage {
    ($timings:expr, $field:ident, $value:expr) => {{
        #[cfg(feature = "benchmark-timings")]
        let started = std::time::Instant::now();
        let value = $value;
        #[cfg(feature = "benchmark-timings")]
        {
            $timings.$field = $timings
                .$field
                .saturating_add(started.elapsed().as_nanos().min(u64::MAX as u128) as u64);
        }
        value
    }};
}
