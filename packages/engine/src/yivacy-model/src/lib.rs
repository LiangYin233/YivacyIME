//! Deterministic bounded segmentation, recall, and beam ranking for the portable runtime.

mod analysis;
mod beam;
mod beam_path;
mod beam_ranking;
mod beam_scoring;
mod learned;
pub mod ranking;
mod recall;
mod weights;

mod octagram;
pub use octagram::{validate_octagram_file, OctagramModel};
pub use yivacy_rules::decoder::*;

pub use analysis::{
    best_segments_with_analysis_settings, CandidateMatchKind, SegmentEdge, SegmentationAnalysis,
};
#[cfg(test)]
use beam::beam_candidates_with_analysis;
pub use beam::{
    beam_candidates_with_analysis_and_timings, BeamSearchSettings, BeamStageTimings,
    DecodedCandidate,
};
pub use beam_scoring::score_dictionary_entry_with_context;
pub use recall::{
    abbreviation_candidates, candidate_order, exact_candidates_with_analysis,
    exact_texts_with_analysis, prefix_candidates, prefix_unit_candidates_with_ranking,
    retain_candidate_budget,
};

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(model);
}
