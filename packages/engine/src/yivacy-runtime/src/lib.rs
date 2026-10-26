//! Portable engine/session composition loop.

#[cfg(feature = "benchmark-timings")]
macro_rules! measure_stage {
    ($timings:expr, $field:ident, $value:expr) => {{
        let started = std::time::Instant::now();
        let value = $value;
        $timings.$field = $timings
            .$field
            .saturating_add(started.elapsed().as_nanos().min(u64::MAX as u128) as u64);
        value
    }};
}

#[cfg(not(feature = "benchmark-timings"))]
macro_rules! measure_stage {
    ($timings:expr, $field:ident, $value:expr) => {{
        $value
    }};
}

mod candidate_merge;
mod candidate_query;
mod candidates;
mod engine;
mod input;
mod selection;
mod session;

pub use candidate_query::{CandidateQuery, CandidateQueryResult};
pub use engine::{CandidateStageTimings, Engine, EngineConfig, EngineParameters};
pub use session::Session;

#[cfg(test)]
mod tests;
