//! Candidate refresh for the portable engine: segmentation, recall, decoding,
//! scoring and final ranking behind one entry point.

mod analysis;
mod beam;
mod ranking;
mod recall;
mod refresh;
mod scoring;
mod timings;

#[cfg(test)]
pub(crate) mod tests;

pub use analysis::SegmentationAnalysis;
pub use beam::{BeamPrefixCache, BeamStageTimings};
pub use refresh::{
    refresh, CandidateInput, CandidateOutput, CandidateTextProjection, RefreshedCandidate,
};
pub use timings::CandidateStageTimings;
