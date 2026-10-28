//! Portable engine/session composition loop.

mod candidate_merge;
mod candidate_query;
mod candidates;
mod engine;
mod extensions;
mod input;
mod selection;
mod session;

pub use candidate_query::{CandidateQuery, CandidateQueryResult};
pub use engine::{CandidateStageTimings, Engine, EngineParameters};
pub use extensions::{
    EmojiTable, EmojiValue, ExtensionResources, ModeCandidate, ModeProvider, ModeRegistry,
    TeardownPolicy,
};
pub use session::Session;
pub use yivacy_rules::{ExtensionConfig, OpenCcProfile};

#[cfg(test)]
mod tests;
