//! Per-stage timing and work-count metrics for beam decoding.

/// Nested decode costs and work counts, populated with `benchmark-timings`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BeamStageTimings {
    #[cfg(feature = "benchmark-timings")]
    pub graph_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub prepare_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub score_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub expand_prune_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub finish_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub cleanup_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub prepared_rows: u64,
    #[cfg(feature = "benchmark-timings")]
    pub prepared_buckets: u64,
    #[cfg(feature = "benchmark-timings")]
    pub bucket_cache_hits: u64,
    #[cfg(feature = "benchmark-timings")]
    pub ranked_rows: u64,
    #[cfg(feature = "benchmark-timings")]
    pub pruned_rows: u64,
    #[cfg(feature = "benchmark-timings")]
    pub pruned_edges: u64,
    #[cfg(feature = "benchmark-timings")]
    pub rank_cache_hits: u64,
    #[cfg(feature = "benchmark-timings")]
    pub static_rank_cache_hits: u64,
    #[cfg(feature = "benchmark-timings")]
    pub static_rank_cache_lookups: u64,
    #[cfg(feature = "benchmark-timings")]
    pub dynamic_score_evals: u64,
    #[cfg(feature = "benchmark-timings")]
    pub expanded_paths: u64,
    #[cfg(feature = "benchmark-timings")]
    pub reused_positions: u64,
    #[cfg(feature = "benchmark-timings")]
    pub expanded_positions: u64,
    #[cfg(feature = "benchmark-timings")]
    pub exact_snapshot_hit: u64,
    #[cfg(feature = "benchmark-timings")]
    pub snapshot_count: u64,
    #[cfg(feature = "benchmark-timings")]
    pub snapshot_bytes: u64,
    #[cfg(feature = "benchmark-timings")]
    pub arena_nodes: u64,
    #[cfg(feature = "benchmark-timings")]
    pub word_pool_len: u64,
    #[cfg(feature = "benchmark-timings")]
    pub arena_copied_nodes: u64,
    #[cfg(feature = "benchmark-timings")]
    pub word_pool_copied_words: u64,
}
