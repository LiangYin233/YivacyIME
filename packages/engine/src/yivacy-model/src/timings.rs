//! Per-refresh phase timings for the candidate pipeline.

/// Per-refresh phase timings, populated only with the `benchmark-timings` feature.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CandidateStageTimings {
    #[cfg(feature = "benchmark-timings")]
    pub analysis_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub segments_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub exact_candidates_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub direct_texts_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub decode_beam_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub abbreviation_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub prefix_recall_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub prefix_unit_candidates_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub classification_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub decoded_merge_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub learning_paths_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub final_merge_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub cleanup_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub snapshot_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub learning_bucket_scans: u64,
    #[cfg(feature = "benchmark-timings")]
    pub learning_rows_scanned: u64,
    #[cfg(feature = "benchmark-timings")]
    pub prefix_rows_scored: u64,
    #[cfg(feature = "benchmark-timings")]
    pub abbreviation_rows_scored: u64,
    #[cfg(feature = "benchmark-timings")]
    pub beam: crate::BeamStageTimings,
}
