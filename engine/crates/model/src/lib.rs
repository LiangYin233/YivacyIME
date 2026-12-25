//! Candidate refresh for the portable engine: segmentation, recall, decoding,
//! scoring and final ranking behind one entry point.

mod analysis;
mod beam;
mod defaults;
mod entry;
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
pub const MAX_SHORT_SENTENCE_CANDIDATES: usize =
    defaults::decoder_defaults::MAX_SHORT_SENTENCE_CANDIDATES;
pub use ranking::DictionaryReranker;
pub use refresh::{CandidateInput, CandidateOutput, RefreshCache, refresh};
pub use timings::CandidateStageTimings;
