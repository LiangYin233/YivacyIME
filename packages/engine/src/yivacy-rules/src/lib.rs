//! Shared, explainable algorithm rules for the portable engine.
//!
//! Keep tunable defaults in [`parameters`] and language invariants in [`pinyin`].

mod extensions;
pub use extensions::{ExtensionConfig, OpenCcProfile, TeardownPolicy};
pub mod key_codes;
mod key_mapping;
pub use key_mapping::*;
mod parameters;
pub mod pinyin;
pub use parameters::*;

pub use pinyin::PINYIN_RULES;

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
