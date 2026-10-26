//! Portable engine/session composition loop.

mod candidate_merge;
mod candidate_query;
mod candidates;
mod engine;
mod input;
mod selection;
mod session;

pub use candidate_query::{CandidateQuery, CandidateQueryResult};
pub use engine::{CandidateStageTimings, Engine, EngineParameters};
pub use session::Session;

#[cfg(test)]
mod tests;
