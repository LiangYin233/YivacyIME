//! Candidate refresh for the portable engine: segmentation, recall, decoding,
//! scoring and final ranking behind one entry point.

mod analysis;
mod beam;
mod beam_path;
mod beam_ranking;
mod beam_scoring;
mod learned;
mod octagram;
mod ranking;
mod recall;
mod refresh;
mod timings;
mod weights;

pub use analysis::SegmentationAnalysis;
pub use beam::BeamStageTimings;
pub use octagram::{validate_octagram_file, OctagramModel};
pub use ranking::rank_final_candidates;
pub use recall::{candidate_order, exact_candidates_with_analysis};
pub use refresh::{
    refresh, CandidateInput, CandidateOutput, CandidateTextProjection, RefreshedCandidate,
};
pub use timings::CandidateStageTimings;

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(model);
}
