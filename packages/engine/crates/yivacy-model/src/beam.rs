//! Deep beam-search lattice and candidate decoding.
//!
//! `path` owns the arena, text history, and pruning; `ranking` scores the
//! entries behind each edge; `learned` folds user words into the graph;
//! `output` emits terminal candidates; and `cache` reuses the prefix snapshot.

mod cache;
mod learned;
mod output;
mod path;
mod ranking;

use crate::analysis::{
    can_reach_end, edge_order, is_exact_fuzzy_edge, is_zero_penalty_full_spelling_edge,
    lookup_edge_entries, pure_pinyin_full_spelling_ends, reachable_from_start, SegmentEdge,
    SegmentationAnalysis,
};
use crate::entry::RankedEntry;
use crate::scoring::{
    BeamModelSettings, BeamScoreCache, BeamScoringContext, PathScoringContext, PreparedEntryCache,
    PreparedEntryMetadata,
};
use crate::unigram::DictionaryWeightScale;
pub use cache::BeamPrefixCache;
use cache::{
    octagram_identity, user_context_identity, BeamModelSignature, BeamPrefixSnapshot,
    SnapshotEdgeBucket,
};
use learned::{
    add_learned_edges, suppress_redundant_beam_abbreviations, BeamEdge, PreparedBeamEdgeData,
};
#[cfg(test)]
use path::{candidate_has_permanent_user_entry, PathFlags};
use path::{
    prune_paths, BeamPathReserve, BeamQuota, EdgeTokenRef, PartialPath, PathArena, PruneScratch,
};
#[cfg(test)]
use ranking::rank_edge_entries;
use ranking::{
    edge_can_reach_floor, rank_edge_entries_with_mode, BeamRankCache, EdgeRankRequest,
    RankEdgeScratch,
};
use rustc_hash::FxHashMap as HashMap;
use std::cmp::Ordering;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use yivacy_dict::MemoryDictionary;
use yivacy_lm::{OctagramContextCache, OctagramModel};
use yivacy_rules::decoder_defaults;
use yivacy_types::{is_cancelled, LearnedWord};
#[cfg(test)]
use yivacy_types::{CandidateAttribute, ContextScoreSnapshot, LearningToken};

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

/// Search limits for one beam decode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BeamSearchSettings {
    /// Maximum number of partial paths retained at each input position.
    pub(crate) beam_width: usize,
    /// Maximum number of complete candidates returned.
    pub(crate) limit: usize,
    /// Maximum paths retained for each two-word history.
    pub(crate) paths_per_context: usize,
}

impl BeamSearchSettings {
    /// Builds settings with the engine's default context diversity.
    pub(crate) const fn new(beam_width: usize, candidate_limit: usize) -> Self {
        Self {
            beam_width,
            limit: candidate_limit,
            paths_per_context: decoder_defaults::PATHS_PER_CONTEXT,
        }
    }

    /// Sets how many paths are retained for each two-word history.
    #[cfg(test)]
    pub(crate) const fn with_paths_per_context(mut self, paths_per_context: usize) -> Self {
        self.paths_per_context = paths_per_context;
        self
    }
}

fn beam_path_reserve(
    full_spelling_coverage: bool,
    max_correction_edits: u8,
    beam_width: usize,
    allow_omission_slots: bool,
) -> BeamPathReserve {
    if max_correction_edits == 0 {
        BeamPathReserve::None
    } else if full_spelling_coverage {
        if beam_width >= 3 {
            let exact = beam_width - beam_width / 3;
            if allow_omission_slots {
                BeamPathReserve::ExactWithOmission(exact)
            } else {
                BeamPathReserve::Exact(exact)
            }
        } else {
            BeamPathReserve::Exact(1)
        }
    } else if beam_width >= 3 {
        BeamPathReserve::Correction(beam_width / 3)
    } else {
        BeamPathReserve::None
    }
}

fn class_floors(
    target: &[PartialPath],
    beam_width: usize,
    reserve: usize,
    is_protected: impl Fn(&PartialPath) -> bool,
) -> (Option<i64>, Option<i64>) {
    let overall_floor = target.last().map(|item| item.score_q16);
    let protected_count = target.iter().filter(|item| is_protected(item)).count();
    let unprotected_count = target.len() - protected_count;
    let unprotected_cap = beam_width.saturating_sub(reserve);
    let protected_floor = (protected_count >= reserve)
        .then_some(overall_floor)
        .flatten();
    let unprotected_floor = if unprotected_count >= unprotected_cap && unprotected_count > 0 {
        target
            .iter()
            .rev()
            .find(|item| !is_protected(item))
            .map(|item| item.score_q16)
    } else {
        overall_floor
    };
    (protected_floor, unprotected_floor)
}

struct StartDiversification {
    positions: Vec<bool>,
    beam_width: usize,
    reserve: BeamPathReserve,
}

impl StartDiversification {
    fn for_decode(
        code_len: usize,
        search: BeamSearchSettings,
        analysis: &SegmentationAnalysis,
        scoring: &BeamScoringContext<'_>,
        edges_by_start: &[Vec<BeamEdge<'_>>],
        reserve: BeamPathReserve,
    ) -> Self {
        let mut positions = vec![false; code_len + 1];
        if scoring.octagram.is_none() || scoring.has_initial_octagram_context() {
            return Self {
                positions,
                beam_width: search.beam_width,
                reserve,
            };
        }
        for edge in edges_by_start.first().into_iter().flatten() {
            if edge.edge.end < code_len {
                positions[edge.edge.end] = true;
            }
        }
        let beam_width = decoder_defaults::OCTAGRAM_START_BEAM_WIDTH
            .max(search.beam_width)
            .min(search.beam_width.saturating_mul(2));
        let reserve = beam_path_reserve(
            analysis.full_spelling_coverage,
            analysis.max_sentence_correction_edits,
            beam_width,
            code_len <= decoder_defaults::FULL_SPELLING_CORRECTION_MAX_LEN,
        );
        Self {
            positions,
            beam_width,
            reserve,
        }
    }
}

struct DecodeScratch<'data> {
    prepared_entries: &'data mut PreparedEntryCache,
    prepared_edges: Vec<Option<PreparedBeamEdgeData>>,
    learned_prepared: HashMap<usize, Arc<PreparedEntryMetadata>>,
    score_cache: BeamScoreCache<'data>,
    rank_cache: BeamRankCache<'data>,
    rank_scratch: RankEdgeScratch<'data>,
}

/// Borrows one cached value out of a shared slot and returns it on drop.
struct CacheLease<T> {
    shared: Option<Arc<Mutex<T>>>,
    value: Option<T>,
    taken: bool,
}

impl<T: Default> CacheLease<T> {
    fn acquire(shared: Option<Arc<Mutex<T>>>) -> Self {
        let (value, taken) = match shared.as_ref().map(|shared| shared.try_lock()) {
            Some(Ok(mut guard)) => (std::mem::take(&mut *guard), true),
            _ => (T::default(), false),
        };
        Self {
            shared,
            value: Some(value),
            taken,
        }
    }

    fn value(&self) -> &T {
        self.value.as_ref().expect("cache lease holds a value")
    }

    fn value_mut(&mut self) -> &mut T {
        self.value.as_mut().expect("cache lease holds a value")
    }

    fn take(&mut self) -> T {
        self.value.take().expect("cache lease holds a value")
    }

    fn put(&mut self, value: T) {
        debug_assert!(self.value.is_none());
        self.value = Some(value);
    }

    fn into_shared(mut self) -> Arc<Mutex<T>> {
        let value = self.value.take().expect("cache lease holds a value");
        match self.shared.take() {
            Some(shared) => {
                if let Ok(mut guard) = shared.try_lock() {
                    *guard = value;
                }
                shared
            }
            None => Arc::new(Mutex::new(value)),
        }
    }
}

impl<T> Drop for CacheLease<T> {
    fn drop(&mut self) {
        if !self.taken {
            return;
        }
        if let (Some(shared), Some(value)) = (self.shared.take(), self.value.take()) {
            if let Ok(mut guard) = shared.try_lock() {
                *guard = value;
            }
        }
    }
}

/// Encapsulates shared read-only services and cancellation for one beam decode.
#[derive(Clone, Copy)]
pub(super) struct BeamDecodeEnv<'a, 'cache, 'user> {
    pub(super) dictionary: &'cache MemoryDictionary,
    pub(super) settings: &'a BeamModelSettings,
    pub(super) scoring: &'a BeamScoringContext<'user>,
    pub(super) cancellation: Option<&'a AtomicBool>,
}

/// Encapsulates beam expansion, batch pruning, and score-floor invariants.
pub(super) struct BeamLattice {
    arena: PathArena,
    beams: Vec<Vec<PartialPath>>,
    pending_prune: Vec<bool>,
    retained_exact_score_floors: Vec<Option<i64>>,
    retained_correction_score_floors: Vec<Option<i64>>,
    retained_embedded_ascii_score_floors: Vec<Option<i64>>,
    prune_scratch: PruneScratch,
    search: BeamSearchSettings,
    max_correction_edits: u8,
    allow_recombination: bool,
    reserve: BeamPathReserve,
    start: StartDiversification,
}

impl BeamLattice {
    #[allow(clippy::too_many_arguments)]
    fn new(
        code_len: usize,
        search: BeamSearchSettings,
        analysis: &SegmentationAnalysis,
        allow_recombination: bool,
        reserve: BeamPathReserve,
        start: StartDiversification,
        arena: PathArena,
        root: Option<PartialPath>,
    ) -> Self {
        let mut beams = vec![Vec::new(); code_len + 1];
        if let Some(root) = root {
            beams[0].push(root);
        }
        Self {
            arena,
            beams,
            pending_prune: vec![false; code_len + 1],
            retained_exact_score_floors: vec![None; code_len + 1],
            retained_correction_score_floors: vec![None; code_len + 1],
            retained_embedded_ascii_score_floors: vec![None; code_len + 1],
            prune_scratch: PruneScratch::default(),
            search,
            max_correction_edits: analysis.max_sentence_correction_edits,
            allow_recombination,
            reserve,
            start,
        }
    }

    fn terminal_pos(&self) -> usize {
        self.beams.len() - 1
    }

    fn beam_width_and_reserve(&self, position: usize) -> (usize, usize, BeamPathReserve, bool) {
        if position == self.terminal_pos() {
            return (
                self.search.limit.max(self.search.beam_width),
                usize::MAX,
                self.reserve,
                false,
            );
        }
        let recombine = self.allow_recombination;
        if self.start.positions[position] {
            (
                self.start.beam_width,
                self.search.paths_per_context,
                self.start.reserve,
                recombine,
            )
        } else {
            (
                self.search.beam_width,
                self.search.paths_per_context,
                self.reserve,
                recombine,
            )
        }
    }

    fn prune_if_pending(&mut self, position: usize) {
        if self.pending_prune[position] {
            let (beam_width, paths_per_context, reserve, recombine) =
                self.beam_width_and_reserve(position);
            prune_paths(
                &mut self.arena,
                &mut self.beams[position],
                beam_width,
                paths_per_context,
                reserve,
                recombine,
                &mut self.prune_scratch,
            );
            self.pending_prune[position] = false;
        }
    }

    fn accepts_score(
        &self,
        position: usize,
        score_q16: i64,
        is_correction: bool,
        is_embedded_ascii: bool,
    ) -> bool {
        let floor = if is_correction {
            self.retained_correction_score_floors[position]
        } else if is_embedded_ascii {
            match (
                self.retained_exact_score_floors[position],
                self.retained_embedded_ascii_score_floors[position],
            ) {
                (Some(exact), Some(embedded)) => Some(exact.min(embedded)),
                _ => None,
            }
        } else {
            self.retained_exact_score_floors[position]
        };
        floor.is_none_or(|floor| score_q16 >= floor)
    }

    fn edge_score_floor(
        &self,
        end: usize,
        is_correction: bool,
        path_has_embedded_ascii: bool,
        edge_reserve_embedded_ascii: bool,
        edge_has_ascii: bool,
    ) -> Option<i64> {
        if is_correction {
            self.retained_correction_score_floors[end]
        } else if path_has_embedded_ascii || (edge_reserve_embedded_ascii && edge_has_ascii) {
            match (
                self.retained_exact_score_floors[end],
                self.retained_embedded_ascii_score_floors[end],
            ) {
                (Some(exact), Some(embedded)) => Some(exact.min(embedded)),
                _ => None,
            }
        } else {
            self.retained_exact_score_floors[end]
        }
    }

    fn push_and_maybe_prune(&mut self, end: usize, path: PartialPath) {
        let (beam_width, paths_per_context, reserve, recombine) = self.beam_width_and_reserve(end);
        let target = &mut self.beams[end];
        target.push(path);
        let threshold = beam_width
            .saturating_mul(decoder_defaults::PRUNE_BATCH_MULTIPLIER)
            .max(decoder_defaults::PRUNE_BATCH_MINIMUM);
        if target.len() >= threshold {
            prune_paths(
                &mut self.arena,
                target,
                beam_width,
                paths_per_context,
                reserve,
                recombine,
                &mut self.prune_scratch,
            );
            self.pending_prune[end] = false;
            if target.len() == beam_width {
                let mut embedded_count = 0usize;
                let mut embedded_floor = None;
                let mut regular_floor = None;
                for item in target.iter() {
                    if item.is_reservable_embedded_ascii() {
                        embedded_count += 1;
                        embedded_floor = Some(item.score_q16);
                    } else {
                        regular_floor = Some(item.score_q16);
                    }
                }
                // A filled target covers the reserved embedded slots, so the
                // pruning quota also describes its retained-score floors.
                let quota = BeamQuota::new(
                    beam_width,
                    reserve,
                    embedded_count,
                    0,
                    0,
                    target.iter().any(|item| reserve.protects(item)),
                    target
                        .iter()
                        .filter(|item| item.flags.length_changing_correction)
                        .count(),
                );
                self.retained_embedded_ascii_score_floors[end] = (quota.embedded_slots > 0
                    && embedded_count >= quota.embedded_slots)
                    .then_some(embedded_floor)
                    .flatten();
                let regular_target_len = target.len().saturating_sub(embedded_count);
                let (exact_floor, correction_floor) = if regular_target_len < quota.effective_beam {
                    (None, None)
                } else {
                    let (raw_exact_floor, correction_floor) = match reserve {
                        BeamPathReserve::None => (regular_floor, regular_floor),
                        BeamPathReserve::Correction(reserve_slots) => {
                            let (correction_floor, exact_floor) =
                                class_floors(target, beam_width, reserve_slots, |item| {
                                    item.flags.correction_edits > 0
                                });
                            (exact_floor, correction_floor)
                        }
                        BeamPathReserve::Exact(reserve_slots) => {
                            class_floors(target, beam_width, reserve_slots, |item| {
                                item.flags.correction_edits == 0
                            })
                        }
                        BeamPathReserve::ExactWithOmission(reserve_slots) => {
                            if quota.omission_count == 0 {
                                class_floors(target, beam_width, reserve_slots, |item| {
                                    item.flags.correction_edits == 0
                                })
                            } else {
                                let exact_count = target
                                    .iter()
                                    .filter(|item| !item.is_reservable_embedded_ascii())
                                    .filter(|item| item.flags.correction_edits == 0)
                                    .count();
                                let correction_count = target
                                    .iter()
                                    .filter(|item| !item.is_reservable_embedded_ascii())
                                    .filter(|item| item.flags.correction_edits > 0)
                                    .count();
                                (
                                    (exact_count >= reserve_slots)
                                        .then_some(regular_floor)
                                        .flatten(),
                                    (correction_count > 0).then_some(regular_floor).flatten(),
                                )
                            }
                        }
                    };
                    let exact_floor =
                        raw_exact_floor.map(|floor| regular_floor.map_or(floor, |r| floor.max(r)));
                    (exact_floor, correction_floor)
                };
                self.retained_exact_score_floors[end] = exact_floor;
                self.retained_correction_score_floors[end] = correction_floor;
            }
        } else {
            self.pending_prune[end] = true;
        }
    }

    /// Decodes complete paths reusing session-scoped prepared buckets and
    /// optional prefix beam cache from the preceding keystroke.
    pub(super) fn decode(
        env: BeamDecodeEnv<'_, '_, '_>,
        analysis: &SegmentationAnalysis,
        search: BeamSearchSettings,
        previous_beam_cache: Option<&BeamPrefixCache>,
        timings: &mut BeamStageTimings,
    ) -> Option<(Vec<RankedEntry>, Option<BeamPrefixCache>)> {
        Self::decode_with_mode::<true>(env, analysis, search, previous_beam_cache, timings)
    }

    pub(super) fn decode_with_mode<const PRUNE: bool>(
        env: BeamDecodeEnv<'_, '_, '_>,
        analysis: &SegmentationAnalysis,
        search: BeamSearchSettings,
        previous_beam_cache: Option<&BeamPrefixCache>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut BeamStageTimings,
    ) -> Option<(Vec<RankedEntry>, Option<BeamPrefixCache>)> {
        let code = analysis.code();
        if code.is_empty() || search.beam_width == 0 || search.limit == 0 {
            return Some((Vec::new(), None));
        }
        analysis.assert_dictionary(env.dictionary);
        if is_cancelled(env.cancellation) {
            return None;
        }
        let code_len = code.chars().count();
        let max_correction_edits = analysis.max_sentence_correction_edits;
        let reserve = beam_path_reserve(
            analysis.full_spelling_coverage,
            max_correction_edits,
            search.beam_width,
            code_len <= decoder_defaults::FULL_SPELLING_CORRECTION_MAX_LEN,
        );
        let long_sentence_diversity = code_len >= decoder_defaults::LONG_SENTENCE_BEAM_MIN_CODE_LEN;
        let allow_recombination = env
            .scoring
            .user_context
            .is_none_or(|model| model.max_context_history_window().is_some_and(|w| w <= 1));
        if PRUNE {
            if let Some(prev_cache) = previous_beam_cache {
                if let Some(exact) = prev_cache.find_exact_hit(
                    env,
                    analysis,
                    search,
                    reserve,
                    long_sentence_diversity,
                    allow_recombination,
                ) {
                    let candidates = exact
                        .decoded_candidates
                        .as_ref()
                        .expect("exact hit carries decoded candidates")
                        .to_vec();
                    let cache = BeamPrefixCache::with_promoted(prev_cache, exact);
                    #[cfg(feature = "benchmark-timings")]
                    {
                        timings.exact_snapshot_hit = 1;
                        timings.reused_positions = code_len as u64;
                        timings.expanded_positions = 0;
                        timings.snapshot_count = cache.snapshot_count() as u64;
                        timings.snapshot_bytes = cache.snapshot_bytes() as u64;
                        timings.arena_nodes = exact.arena.len() as u64;
                        timings.word_pool_len = exact.arena.word_pool_len() as u64;
                    }
                    return Some((candidates, Some(cache)));
                }
            }
        }
        let edges_by_start = yivacy_rules::measure_stage!(timings, graph_ns, {
            build_beam_edges(
                env.dictionary,
                analysis,
                code_len,
                max_correction_edits,
                env.scoring,
                env.cancellation,
            )?
        });
        if is_cancelled(env.cancellation) {
            return None;
        }

        let can_reach_end = crate::analysis::can_reach_end(
            code_len,
            &edges_by_start,
            |edge| edge.edge.end,
            |edge| edge.edge.end <= code_len,
        );
        let start = StartDiversification::for_decode(
            code_len,
            search,
            analysis,
            env.scoring,
            &edges_by_start,
            reserve,
        );
        let (prev_slot, horizon) = previous_beam_cache.map_or((None, 0), |cache| {
            cache.select_best_snapshot(
                env,
                analysis,
                search,
                reserve,
                long_sentence_diversity,
                allow_recombination,
                &start,
                &edges_by_start,
                &can_reach_end,
            )
        });
        let (initial_arena, _arena_copied_nodes, _word_pool_copied_words) = if horizon > 0 {
            let prev = prev_slot.expect("horizon > 0 requires previous snapshot");
            let arena_len = prev
                .arena_len_before_pos
                .get(horizon)
                .copied()
                .unwrap_or_else(|| prev.arena.len());
            let word_pool_len = prev
                .word_pool_len_before_pos
                .get(horizon)
                .copied()
                .unwrap_or_else(|| prev.arena.word_pool_len());
            prev.arena.clone_prefix(arena_len, word_pool_len)
        } else {
            (PathArena::default(), 0, 0)
        };
        let mut initial_arena = initial_arena;
        let octagram_owner_id = octagram_identity(env.scoring.octagram);
        let user_context_owner_id = user_context_identity(env.scoring.user_context);
        let shared_octagram_contexts = previous_beam_cache
            .filter(|prev| prev.octagram_owner_id == octagram_owner_id)
            .map(|prev| Arc::clone(&prev.octagram_contexts));
        let mut octagram_lease = CacheLease::acquire(shared_octagram_contexts);
        if !octagram_lease.value().has_capacity() {
            *octagram_lease.value_mut() = OctagramContextCache::with_default_limit();
        }
        octagram_lease.value_mut().trim_between_refreshes();

        let mut prepared_lease =
            CacheLease::acquire(previous_beam_cache.map(|prev| Arc::clone(&prev.prepared_entries)));
        prepared_lease.value_mut().prepare_for_decode(
            env.dictionary.owner_id(),
            octagram_owner_id,
            user_context_owner_id,
            env.settings,
        );

        let root = (horizon == 0).then(|| {
            PartialPath::root(
                env.scoring.initial_context,
                env.scoring.octagram_context,
                &mut initial_arena,
            )
        });
        let mut lattice = Self::new(
            code_len,
            search,
            analysis,
            allow_recombination,
            reserve,
            start,
            initial_arena,
            root,
        );
        if env.scoring.octagram.is_none() {
            lattice.prune_scratch.last_word_limit = decoder_defaults::LAST_WORD_LIMIT;
        }
        lattice.prune_scratch.octagram_history_diversity = env.scoring.octagram.is_some();
        lattice.prune_scratch.long_sentence_diversity = long_sentence_diversity;
        let initial_octagram_contexts = octagram_lease.take();
        let (expanded, octagram_contexts) = lattice.expand_positions::<PRUNE>(
            env,
            &edges_by_start,
            &can_reach_end,
            prepared_lease.value_mut(),
            prev_slot,
            horizon,
            initial_octagram_contexts,
            timings,
        );
        octagram_lease.put(octagram_contexts);
        let (finalized_beams, arena_len_before_pos, word_pool_len_before_pos) = expanded?;
        if is_cancelled(env.cancellation) {
            return None;
        }
        let candidates = yivacy_rules::measure_stage!(timings, finish_ns, {
            lattice.collect_decoded(
                env.dictionary,
                &edges_by_start,
                code,
                env.scoring,
                env.cancellation,
            )?
        });
        #[cfg(feature = "benchmark-timings")]
        {
            let prepared_entries = prepared_lease.value();
            timings.prepared_rows = prepared_entries.row_count() as u64;
            timings.prepared_buckets = prepared_entries.bucket_count() as u64;
            timings.bucket_cache_hits = prepared_entries.bucket_cache_hits;
            timings.reused_positions = horizon as u64;
            timings.expanded_positions = code_len.saturating_sub(horizon) as u64;
            timings.arena_copied_nodes = _arena_copied_nodes as u64;
            timings.word_pool_copied_words = _word_pool_copied_words as u64;
        }
        let mut snapshot_arena = std::mem::take(&mut lattice.arena);
        snapshot_arena.freeze_for_snapshot();
        #[cfg(feature = "benchmark-timings")]
        {
            timings.arena_nodes = snapshot_arena.len() as u64;
            timings.word_pool_len = snapshot_arena.word_pool_len() as u64;
        }
        let snapshot_edges_by_start = edges_by_start
            .iter()
            .enumerate()
            .map(|(pos, edges)| {
                if pos < horizon {
                    let prev = prev_slot.expect("horizon > 0 requires previous snapshot");
                    Arc::clone(&prev.edges_by_start[pos])
                } else {
                    Arc::new(SnapshotEdgeBucket::from_beam_edges(edges))
                }
            })
            .collect();
        let decoded_candidates = PRUNE.then(|| Arc::from(candidates.as_slice()));
        let snapshot = Arc::new(BeamPrefixSnapshot {
            code: Arc::from(code),
            analysis_id: analysis.analysis_id(),
            dictionary_owner_id: env.dictionary.owner_id(),
            octagram_owner_id,
            user_context_owner_id,
            settings_signature: BeamModelSignature::from_settings(env.settings),
            initial_context: env.scoring.initial_context.to_vec().into_boxed_slice(),
            octagram_context: env.scoring.octagram_context.into(),
            user_context_word: env.scoring.user_context_word.map(Box::from),
            search,
            full_spelling_coverage: analysis.full_spelling_coverage,
            max_correction_edits,
            reserve,
            long_sentence_diversity,
            allow_recombination,
            start_beam_width: lattice.start.beam_width,
            start_positions: Arc::from(std::mem::take(&mut lattice.start.positions)),
            prev_code_len: code_len,
            can_reach_end: Arc::from(can_reach_end),
            edges_by_start: snapshot_edges_by_start,
            finalized_beams,
            arena_len_before_pos,
            word_pool_len_before_pos,
            arena: snapshot_arena,
            decoded_candidates,
        });
        let snapshots = BeamPrefixCache::next_snapshots(previous_beam_cache, snapshot);
        let cache = BeamPrefixCache::new(
            octagram_owner_id,
            octagram_lease.into_shared(),
            prepared_lease.into_shared(),
            snapshots,
        );
        #[cfg(feature = "benchmark-timings")]
        {
            timings.snapshot_count = cache.snapshot_count() as u64;
            timings.snapshot_bytes = cache.snapshot_bytes() as u64;
        }
        yivacy_rules::measure_stage!(timings, cleanup_ns, {
            drop(lattice);
            drop(edges_by_start);
        });
        Some((candidates, Some(cache)))
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn expand_positions<'cache, 'user, 'data, const PRUNE: bool>(
        &mut self,
        env: BeamDecodeEnv<'_, 'cache, 'user>,
        edges_by_start: &[Vec<BeamEdge<'user>>],
        can_reach_end: &[bool],
        prepared_entries: &'data mut PreparedEntryCache,
        previous_beam_cache: Option<&BeamPrefixSnapshot>,
        horizon: usize,
        initial_octagram_contexts: OctagramContextCache,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut BeamStageTimings,
    ) -> (
        Option<(Vec<Arc<[PartialPath]>>, Vec<usize>, Vec<usize>)>,
        OctagramContextCache,
    )
    where
        'cache: 'data,
        'user: 'data,
    {
        let code_len = edges_by_start.len();
        let mut finalized_beams: Vec<Arc<[PartialPath]>> =
            (0..code_len).map(|_| Arc::from(&[][..])).collect();
        let mut arena_len_before_pos = vec![0usize; code_len];
        let mut word_pool_len_before_pos = vec![0usize; code_len];
        let mut scratch = DecodeScratch {
            prepared_entries,
            prepared_edges: Vec::new(),
            learned_prepared: HashMap::default(),
            score_cache: BeamScoreCache::with_octagram_contexts(initial_octagram_contexts),
            rank_cache: BeamRankCache::default(),
            rank_scratch: RankEdgeScratch::new(),
        };

        let expanded: Option<(Vec<Arc<[PartialPath]>>, Vec<usize>, Vec<usize>)> = (|| {
            if horizon > 0 {
                let prev = previous_beam_cache.expect("horizon > 0 requires previous cache");
                self.beams[0].clear();
                self.pending_prune[0] = false;
                for position in 0..horizon {
                    if is_cancelled(env.cancellation) {
                        return None;
                    }
                    finalized_beams[position] = Arc::clone(&prev.finalized_beams[position]);
                    arena_len_before_pos[position] = prev.arena_len_before_pos[position];
                    word_pool_len_before_pos[position] = prev.word_pool_len_before_pos[position];
                    let search_edges = &edges_by_start[position];
                    if prev.edges_by_start[position].max_end < horizon
                        || finalized_beams[position].is_empty()
                        || !search_edges.iter().any(|search_edge| {
                            search_edge.edge.end >= horizon && can_reach_end[search_edge.edge.end]
                        })
                    {
                        continue;
                    }
                    scratch.rank_cache.begin_position();
                    self.expand_position_paths::<PRUNE>(
                        env,
                        position,
                        code_len,
                        horizon,
                        can_reach_end,
                        &finalized_beams[position],
                        search_edges,
                        &mut scratch,
                        timings,
                    )?;
                }
            }

            for (position, search_edges) in edges_by_start.iter().enumerate().skip(horizon) {
                if is_cancelled(env.cancellation) {
                    return None;
                }
                if self.pending_prune[position] {
                    yivacy_rules::measure_stage!(timings, expand_prune_ns, {
                        self.prune_if_pending(position);
                    });
                }
                arena_len_before_pos[position] = self.arena.len();
                word_pool_len_before_pos[position] = self.arena.word_pool_len();
                let current: Arc<[PartialPath]> =
                    Arc::from(std::mem::take(&mut self.beams[position]));
                finalized_beams[position] = Arc::clone(&current);
                scratch.rank_cache.begin_position();
                if current.is_empty() || !can_reach_end[position] {
                    continue;
                }
                self.expand_position_paths::<PRUNE>(
                    env,
                    position,
                    code_len,
                    0,
                    can_reach_end,
                    &current,
                    search_edges,
                    &mut scratch,
                    timings,
                )?;
            }
            // Forward edges finish appending before a position is read. The terminal
            // position needs the same prune before results are collected.
            if self.pending_prune[code_len] {
                yivacy_rules::measure_stage!(timings, expand_prune_ns, {
                    self.prune_if_pending(code_len);
                });
            }
            Some((
                finalized_beams,
                arena_len_before_pos,
                word_pool_len_before_pos,
            ))
        })();
        (expanded, scratch.score_cache.into_octagram_contexts())
    }

    #[allow(clippy::too_many_arguments)]
    fn expand_position_paths<'cache, 'user, 'data, const PRUNE: bool>(
        &mut self,
        env: BeamDecodeEnv<'_, 'cache, 'user>,
        position: usize,
        code_len: usize,
        min_edge_end: usize,
        can_reach_end: &[bool],
        current: &[PartialPath],
        search_edges: &[BeamEdge<'user>],
        scratch: &mut DecodeScratch<'data>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut BeamStageTimings,
    ) -> Option<()>
    where
        'cache: 'data,
        'user: 'data,
    {
        let DecodeScratch {
            prepared_entries,
            prepared_edges,
            learned_prepared,
            score_cache,
            rank_cache,
            rank_scratch,
        } = scratch;
        prepared_edges.clear();
        yivacy_rules::measure_stage!(timings, prepare_ns, {
            prepared_edges.reserve(search_edges.len());
            for search_edge in search_edges {
                if is_cancelled(env.cancellation) {
                    return None;
                }
                if search_edge.edge.end < min_edge_end || !can_reach_end[search_edge.edge.end] {
                    prepared_edges.push(None);
                    continue;
                }
                let dictionary_entries = prepared_entries.get_or_prepare_bucket(
                    env.dictionary,
                    &search_edge.edge,
                    env.settings,
                    env.scoring.octagram,
                    env.scoring.user_context,
                );
                let learned_metadata = prepare_learned_metadata(
                    search_edge.learned_bucket.as_ref(),
                    prepared_entries,
                    learned_prepared,
                    env.settings,
                    env.scoring.octagram,
                );
                prepared_edges.push(Some(PreparedBeamEdgeData {
                    dictionary_entries,
                    learned_metadata,
                }));
            }
        });
        let position_u16 = u16::try_from(position).unwrap_or(u16::MAX);
        for path in current {
            if is_cancelled(env.cancellation) {
                return None;
            }
            let path_history = env.scoring.user_context.map(|model| {
                self.arena.history_snapshot_bounded(
                    path.node,
                    env.scoring.user_context_word,
                    env.scoring.initial_context,
                    model.max_context_history_window(),
                )
            });
            let prepared_context = env.scoring.prepared_octagram_context(
                path.edge_count,
                path.octagram_history.as_slice(),
                Some(score_cache),
            );
            for (edge_index, (search_edge, prepared_slot)) in
                search_edges.iter().zip(prepared_edges.iter()).enumerate()
            {
                let Some(prepared_data) = prepared_slot.as_ref() else {
                    continue;
                };
                if is_cancelled(env.cancellation) {
                    return None;
                }
                if path
                    .flags
                    .correction_edits
                    .saturating_add(search_edge.edge.correction_edits)
                    > self.max_correction_edits
                {
                    continue;
                }
                let path_ctx = PathScoringContext {
                    score_q16: path.score_q16,
                    octagram_score_q16: path.octagram_score_q16,
                    edge_count: path.edge_count,
                    last_word: self.arena.word(path.last_word_id),
                    history: path_history.as_ref(),
                };
                let ends_input = search_edge.edge.end == code_len;
                let request = EdgeRankRequest {
                    env,
                    path: &path_ctx,
                    edge: search_edge,
                    prepared: prepared_data,
                    ends_input,
                    prepared_context: prepared_context.as_ref(),
                };
                let rank_status = {
                    if PRUNE {
                        let is_correction = path.flags.correction_edits > 0
                            || search_edge.edge.correction_edits > 0;
                        let path_has_embedded =
                            !is_correction && path.flags.has_reservable_embedded_ascii;
                        let edge_has_ascii = prepared_data.dictionary_entries.shape_flags
                            & crate::scoring::BUCKET_HAS_ASCII
                            != 0;
                        if let Some(floor) = self.edge_score_floor(
                            search_edge.edge.end,
                            is_correction,
                            path_has_embedded,
                            search_edge.edge.reserve_embedded_ascii,
                            edge_has_ascii,
                        ) {
                            let prior_word_is_ascii =
                                path.edge_count > 0 && path_ctx.last_word.is_ascii();
                            let reachable = yivacy_rules::measure_stage!(
                                timings,
                                score_ns,
                                edge_can_reach_floor(
                                    &request,
                                    prior_word_is_ascii,
                                    floor,
                                    rank_cache
                                )
                            );
                            if !reachable {
                                #[cfg(feature = "benchmark-timings")]
                                {
                                    timings.pruned_edges += 1;
                                    timings.pruned_rows +=
                                        prepared_data.row_count(search_edge) as u64;
                                }
                                continue;
                            }
                        }
                    }
                    yivacy_rules::measure_stage!(
                        timings,
                        score_ns,
                        rank_edge_entries_with_mode::<PRUNE>(
                            &request,
                            score_cache,
                            rank_cache,
                            rank_scratch
                        )
                    )
                }?;
                #[cfg(feature = "benchmark-timings")]
                {
                    timings.ranked_rows += rank_status.scanned_rows as u64;
                    timings.pruned_rows += rank_status.pruned_rows as u64;
                    timings.rank_cache_hits += u64::from(rank_status.cache_hit);
                    timings.static_rank_cache_hits += u64::from(rank_status.static_cache_hit);
                    timings.static_rank_cache_lookups += u64::from(rank_status.static_cache_lookup);
                    timings.dynamic_score_evals += rank_status.dynamic_score_evals as u64;
                }
                #[cfg(not(feature = "benchmark-timings"))]
                let _ = rank_status;
                let token_ref = EdgeTokenRef {
                    position: position_u16,
                    edge_index: u16::try_from(edge_index).unwrap_or(u16::MAX),
                };
                self.push_ranked_edge_paths(
                    path,
                    &search_edge.edge,
                    search_edge.length_changing_correction,
                    token_ref,
                    rank_scratch,
                    timings,
                );
            }
        }
        Some(())
    }

    fn push_ranked_edge_paths(
        &mut self,
        path: &PartialPath,
        edge: &SegmentEdge,
        length_changing_correction: bool,
        token_ref: EdgeTokenRef,
        rank_scratch: &mut RankEdgeScratch<'_>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut BeamStageTimings,
    ) {
        yivacy_rules::measure_stage!(timings, expand_prune_ns, {
            let end = edge.end;
            let is_correction = path.flags.correction_edits > 0 || edge.correction_edits > 0;
            let can_early_break =
                !edge.reserve_embedded_ascii && !path.flags.has_reservable_embedded_ascii;
            for scored in rank_scratch.drain_ranked() {
                let is_embedded_ascii = !is_correction
                    && (path.flags.has_reservable_embedded_ascii
                        || (edge.reserve_embedded_ascii && scored.entry.text().is_ascii()));
                // A full destination beam already has enough eligible
                // paths ahead of this entry and the rest of this edge.
                if !self.accepts_score(end, scored.scores.0, is_correction, is_embedded_ascii) {
                    if can_early_break || is_embedded_ascii || is_correction {
                        break;
                    }
                    continue;
                }
                #[cfg(feature = "benchmark-timings")]
                {
                    timings.expanded_paths += 1;
                }
                let next_path = path.extend_edge(
                    &mut self.arena,
                    edge,
                    token_ref,
                    scored,
                    length_changing_correction,
                );
                self.push_and_maybe_prune(end, next_path);
            }
        });
    }
}

/// Decodes complete paths from one refresh analysis.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn beam_candidates_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    search: BeamSearchSettings,
    settings: &BeamModelSettings,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn ContextScoreSnapshot>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<RankedEntry>> {
    let scoring = BeamScoringContext {
        octagram,
        initial_context,
        octagram_context: "",
        user_context,
        user_context_word: None,
    };
    let mut timings = BeamStageTimings::default();
    BeamLattice::decode(
        BeamDecodeEnv {
            dictionary,
            settings,
            scoring: &scoring,
            cancellation,
        },
        analysis,
        search,
        None,
        &mut timings,
    )
    .map(|(candidates, _)| candidates)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn beam_candidates_full_scan(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    search: BeamSearchSettings,
    settings: &BeamModelSettings,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn ContextScoreSnapshot>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<RankedEntry>> {
    let scoring = BeamScoringContext {
        octagram,
        initial_context,
        octagram_context: "",
        user_context,
        user_context_word: None,
    };
    let mut timings = BeamStageTimings::default();
    BeamLattice::decode_with_mode::<false>(
        BeamDecodeEnv {
            dictionary,
            settings,
            scoring: &scoring,
            cancellation,
        },
        analysis,
        search,
        None,
        &mut timings,
    )
    .map(|(candidates, _)| candidates)
}

/// Builds the per-position search edges from the analysis graphs.
fn build_beam_edges<'user>(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    code_len: usize,
    max_correction_edits: u8,
    scoring: &BeamScoringContext<'user>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Vec<BeamEdge<'user>>>> {
    let full_spelling_coverage = analysis.full_spelling_coverage;
    let mut edges_by_start: Vec<Vec<BeamEdge<'user>>> = (0..code_len).map(|_| Vec::new()).collect();
    for edge in &analysis.edges {
        if is_cancelled(cancellation) {
            return None;
        }
        if full_spelling_coverage
            && !is_zero_penalty_full_spelling_edge(edge)
            && !is_exact_fuzzy_edge(edge)
            && (!edge.ends_input_with_reading(code_len) || edge.is_abbreviation)
        {
            continue;
        }
        if edge.is_search_edge(code_len) {
            let start = edge.start;
            edges_by_start[start].push(plain_beam_edge(edge.clone(), false));
        }
    }
    if max_correction_edits > 0 {
        let weight_scale = DictionaryWeightScale::new(dictionary);
        let full_spelling_ends = pure_pinyin_full_spelling_ends(
            dictionary,
            code_len,
            edges_by_start.iter().flatten().map(|item| &item.edge),
        );
        let ordinary_reachable =
            reachable_from_start(code_len, &full_spelling_ends, |end| end, |_| true);
        let full_spelling_can_complete =
            can_reach_end(code_len, &full_spelling_ends, |&end| end, |_| true);
        let uncovered_starts: Vec<bool> = (0..code_len)
            .map(|start| {
                ordinary_reachable[start]
                    && (full_spelling_ends[start].is_empty() || !full_spelling_can_complete[start])
            })
            .collect();
        let fragile_positions = &analysis.fragile_positions;
        let touches_fragile = |edge: &SegmentEdge| {
            edge.start < edge.end
                && edge.end <= fragile_positions.len()
                && fragile_positions[edge.start..edge.end]
                    .iter()
                    .any(|&fragile| fragile)
        };
        let mut priority_by_start = vec![[Vec::new(), Vec::new()]; code_len];
        let mut secondary_by_start = vec![[Vec::new(), Vec::new()]; code_len];
        for edge in analysis
            .correction_edges
            .iter()
            .filter(|edge| edge.is_search_edge(code_len))
        {
            if is_cancelled(cancellation) {
                return None;
            }
            let changed = edge.code_str(dictionary).len() != edge.end - edge.start;
            let target = if uncovered_starts[edge.start] || touches_fragile(edge) {
                &mut priority_by_start[edge.start]
            } else {
                &mut secondary_by_start[edge.start]
            };
            target[usize::from(changed)].push(edge);
        }
        for edges in priority_by_start
            .iter_mut()
            .chain(secondary_by_start.iter_mut())
            .flatten()
        {
            edges.sort_by(|left, right| {
                correction_edge_order(dictionary, weight_scale, left, right)
            });
        }
        if !full_spelling_coverage {
            for start in 0..code_len {
                let has_same_length_correction = priority_by_start[start][0]
                    .iter()
                    .chain(secondary_by_start[start][0].iter())
                    .any(|edge| {
                        !edge.is_abbreviation
                            && edge.end - edge.start >= 4
                            && edge.penalty_q16 == analysis.correction_edit_penalty_q16()
                    });
                if has_same_length_correction {
                    for item in &mut edges_by_start[start] {
                        let edge = &mut item.edge;
                        if edge.is_abbreviation && edge.end == edge.start + 1 {
                            edge.penalty_q16 =
                                edge.penalty_q16.max(analysis.correction_edit_penalty_q16());
                        }
                    }
                }
            }
        }
        let mut remaining = decoder_defaults::MAX_SEGMENT_EDGES;
        for by_start in [&priority_by_start, &secondary_by_start] {
            let mut active: Vec<_> = by_start
                .iter()
                .flatten()
                .filter(|bucket| !bucket.is_empty())
                .map(Vec::as_slice)
                .collect();
            while remaining > 0 && !active.is_empty() {
                if is_cancelled(cancellation) {
                    return None;
                }
                for bucket in active.iter_mut().take(remaining) {
                    let edge = bucket[0];
                    let length_changing_correction = edge.correction_edits > 0
                        && edge.syllable_len().is_some_and(|syllables| syllables >= 2)
                        && edge.code_str(dictionary).chars().count()
                            != edge.end.saturating_sub(edge.start);
                    edges_by_start[edge.start]
                        .push(plain_beam_edge(edge.clone(), length_changing_correction));
                    *bucket = &bucket[1..];
                    remaining -= 1;
                }
                active.retain(|bucket| !bucket.is_empty());
            }
            if remaining == 0 {
                break;
            }
        }
    }
    if let Some(user_context) = scoring.user_context {
        add_learned_edges(
            dictionary,
            analysis,
            user_context,
            &mut edges_by_start,
            cancellation,
        )?;
    }
    suppress_redundant_beam_abbreviations(&mut edges_by_start);
    for edges in &mut edges_by_start {
        if is_cancelled(cancellation) {
            return None;
        }
        edges.sort_by(|left, right| edge_order(dictionary, &left.edge, &right.edge));
    }
    Some(edges_by_start)
}

fn correction_edge_order(
    dictionary: &MemoryDictionary,
    weight_scale: DictionaryWeightScale,
    left: &SegmentEdge,
    right: &SegmentEdge,
) -> Ordering {
    let utility = |edge: &SegmentEdge| {
        let best_weight = lookup_edge_entries(dictionary, edge, 1)
            .next()
            .map_or(0, |entry| entry.weight());
        i64::from(weight_scale.score_q16(best_weight)).saturating_sub(i64::from(edge.penalty_q16))
    };
    right
        .syllable_len()
        .unwrap_or(0)
        .cmp(&left.syllable_len().unwrap_or(0))
        .then_with(|| utility(right).cmp(&utility(left)))
        .then_with(|| left.penalty_q16.cmp(&right.penalty_q16))
        .then_with(|| edge_order(dictionary, left, right))
}

/// Wraps one analysis edge with no learned words.
fn plain_beam_edge<'a>(edge: SegmentEdge, length_changing_correction: bool) -> BeamEdge<'a> {
    BeamEdge {
        edge,
        learned_bucket: None,
        length_changing_correction,
    }
}

/// Prepares metadata once per distinct learned word referenced by an edge bucket.
fn prepare_learned_metadata(
    learned_bucket: Option<&Arc<[&LearnedWord]>>,
    prepared_entries: &mut PreparedEntryCache,
    learned_prepared: &mut HashMap<usize, Arc<PreparedEntryMetadata>>,
    settings: &BeamModelSettings,
    octagram: Option<&OctagramModel>,
) -> Vec<Arc<PreparedEntryMetadata>> {
    let Some(bucket) = learned_bucket else {
        return Vec::new();
    };
    bucket
        .iter()
        .map(|&word| {
            let key = std::ptr::from_ref(word) as usize;
            if let Some(metadata) = learned_prepared.get(&key) {
                return Arc::clone(metadata);
            }
            let metadata = prepared_entries.prepare_learned_word(word, settings, octagram);
            learned_prepared.insert(key, Arc::clone(&metadata));
            metadata
        })
        .collect()
}

#[cfg(test)]
mod tests {
    include!("beam/tests.rs");
    yivacy_tests!(beam);
}
