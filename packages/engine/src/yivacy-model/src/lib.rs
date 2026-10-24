//! Deterministic bounded segmentation, recall, and beam ranking for the portable runtime.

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

mod analysis;
mod beam;
mod beam_path;
mod beam_ranking;
mod beam_scoring;
mod learned;
mod recall;
mod weights;

mod octagram;
pub use octagram::{validate_octagram_file, OctagramModel};
pub use yivacy_rules::decoder::*;

pub use analysis::{
    best_segments_with_analysis_settings, CandidateMatchKind, SegmentEdge, SegmentationAnalysis,
};
pub use beam::{
    beam_candidates_with_analysis, beam_candidates_with_analysis_and_timings, BeamSearchSettings,
    BeamStageTimings, DecodedCandidate,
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
