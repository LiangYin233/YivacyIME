//! Candidate refresh for the portable engine: segmentation, recall, decoding,
//! scoring and final ranking behind one entry point.
//!
//! Internal module layering (enforced by `cargo xtask check`):
//! - Base primitives: `defaults`, `policy`, `entry`, `unigram`, `timings` (no upward deps;
//!   `timings` may embed `BeamStageTimings`)
//! - `analysis` depends only on base primitives
//! - `scoring` depends on `analysis` and base primitives
//! - `beam`, `recall`, and `ranking` are strictly independent siblings
//! - `refresh` orchestrates all stages

mod analysis;
mod beam;
mod defaults;
mod entry;
mod policy;
mod ranking;
mod recall;
mod refresh;
mod scoring;
mod timings;
mod unigram;

#[cfg(test)]
pub(crate) mod tests;

pub use beam::BeamStageTimings;
#[doc(hidden)]
pub const MAX_SHORT_SENTENCE_CANDIDATES: usize = defaults::display::SHORT_SENTENCES.slots;
pub use ranking::DictionaryReranker;
pub use refresh::{CandidateInput, CandidateOutput, RefreshCache, refresh};
pub use timings::CandidateStageTimings;
