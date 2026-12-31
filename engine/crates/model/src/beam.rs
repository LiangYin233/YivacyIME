//! Deep beam-search lattice and candidate decoding.
//!
//! `path` owns the arena, text history, and pruning; `edge_ranking` scores the
//! entries behind each edge; `learned` folds user words into the graph;
//! `output` emits terminal candidates; and `cache` reuses the prefix snapshot.

mod cache;
mod edge_ranking;
mod edges;
mod expand;
mod learned;
mod output;
mod path;
mod prune;
mod rank_cache;
mod timings;
mod word_pool;

use crate::analysis::SegmentationAnalysis;
use crate::defaults::decoder_defaults;
use crate::entry::RankedEntry;
use crate::scoring::{
    BeamModelSettings, BeamScoreCache, BeamScoringContext, PreparedEntryCache,
    PreparedEntryMetadata,
};
pub use cache::BeamPrefixCache;
use cache::{BeamPrefixSnapshot, SessionEnvKey, SnapshotEdgeBucket, SnapshotReuseQuery};
use edge_ranking::{BeamRankCache, RankEdgeScratch};
use learned::PreparedBeamEdgeData;
#[cfg(test)]
use path::candidate_has_permanent_user_entry;
use path::{BeamPathReserve, PartialPath, PathArena, PruneScratch, prune_paths};
use prune::PathCounts;
use rustc_hash::FxHashMap as HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use yivacy_dict::MemoryDictionary;
#[cfg(test)]
use yivacy_lm::{OctagramContextCache, OctagramModel};
use yivacy_types::is_cancelled;
#[cfg(test)]
use yivacy_types::{CandidateAttribute, LearningToken};
#[cfg(test)]
use yivacy_user::UserOverlay;

use edges::{build_beam_edges, suppress_redundant_beam_abbreviations};
use expand::{BeamMode, BeamPlan};
pub use timings::BeamStageTimings;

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

    fn value_mut(&mut self) -> &mut T {
        self.value.as_mut().expect("cache lease holds a value")
    }

    fn into_shared(mut self) -> Arc<Mutex<T>> {
        let value = self.value.take().expect("cache lease holds a value");
        match self.shared.take() {
            Some(shared) => {
                if self.taken
                    && let Ok(mut guard) = shared.try_lock()
                {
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
        if let (Some(shared), Some(value)) = (self.shared.take(), self.value.take())
            && let Ok(mut guard) = shared.try_lock()
        {
            *guard = value;
        }
    }
}

/// Encapsulates shared read-only services and cancellation for one beam decode.
#[derive(Clone, Copy)]
pub(crate) struct BeamDecodeEnv<'a, 'cache, 'user> {
    pub(crate) dictionary: &'cache MemoryDictionary,
    pub(crate) settings: &'a BeamModelSettings,
    pub(crate) scoring: &'a BeamScoringContext<'user>,
    pub(crate) cancellation: Option<&'a AtomicBool>,
}

/// Encapsulates beam expansion, batch pruning, and score-floor invariants.
pub(crate) struct BeamLattice {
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
    plan: BeamPlan,
}

impl BeamLattice {
    #[expect(
        clippy::too_many_arguments,
        reason = "internal beam lattice constructor takes pre-sliced decode inputs"
    )]
    fn new(
        code_len: usize,
        search: BeamSearchSettings,
        analysis: &SegmentationAnalysis,
        allow_recombination: bool,
        reserve: BeamPathReserve,
        plan: BeamPlan,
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
            plan,
        }
    }

    fn terminal_pos(&self) -> usize {
        self.beams.len() - 1
    }

    fn beam_width_and_reserve(&self, position: usize) -> (usize, usize, BeamPathReserve, bool) {
        let (width, reserve) = match self.plan.modes[position] {
            BeamMode::Standard => (self.search.beam_width, self.reserve),
            BeamMode::OctagramStart | BeamMode::AmbiguousInitials => {
                (self.plan.beam_width, self.plan.reserve)
            }
        };
        if position == self.terminal_pos() {
            (self.search.limit.max(width), usize::MAX, reserve, false)
        } else {
            (
                width,
                self.search.paths_per_context,
                reserve,
                self.allow_recombination,
            )
        }
    }

    fn diversify_at(&self, position: usize) -> bool {
        decoder_defaults::is_long_input(self.terminal_pos())
            || self.plan.modes[position] == BeamMode::AmbiguousInitials
    }

    fn prune_if_pending(&mut self, position: usize) {
        if self.pending_prune[position] {
            let (beam_width, paths_per_context, reserve, recombine) =
                self.beam_width_and_reserve(position);
            self.prune_scratch.long_sentence_diversity = self.diversify_at(position);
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

    fn score_floor(
        &self,
        position: usize,
        is_correction: bool,
        is_embedded_ascii: bool,
    ) -> Option<i64> {
        if is_correction {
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
        }
    }

    fn push_and_maybe_prune(&mut self, end: usize, path: PartialPath) {
        let (beam_width, paths_per_context, reserve, recombine) = self.beam_width_and_reserve(end);
        let diversify = self.diversify_at(end);
        let target = &mut self.beams[end];
        target.push(path);
        let threshold = beam_width
            .saturating_mul(decoder_defaults::PRUNE_BATCH_MULTIPLIER)
            .max(decoder_defaults::PRUNE_BATCH_MINIMUM);
        if target.len() >= threshold {
            self.prune_scratch.long_sentence_diversity = diversify;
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
                let mut counts = PathCounts::default();
                let mut embedded_floor = None;
                let mut regular_floor = None;
                let mut protected = 0;
                let mut other_floor = None;
                for item in target.iter() {
                    let (embedded, is_protected) = counts.record(item, reserve);
                    if embedded {
                        embedded_floor = Some(item.score_q16);
                    } else {
                        regular_floor = Some(item.score_q16);
                        if is_protected {
                            protected += 1;
                        } else {
                            other_floor = regular_floor;
                        }
                    }
                }
                // A filled target covers the reserved embedded slots, so the
                // pruning quota also describes its retained-score floors.
                let embedded_count = counts.embedded;
                let quota = counts.quota(beam_width, reserve, 0);
                self.retained_embedded_ascii_score_floors[end] = (quota.embedded_slots > 0
                    && embedded_count >= quota.embedded_slots)
                    .then_some(embedded_floor)
                    .flatten();
                let regular_target_len = target.len().saturating_sub(embedded_count);
                let (exact_floor, correction_floor) = if regular_target_len < quota.normal_beam {
                    (None, None)
                } else {
                    let (raw_exact_floor, correction_floor) = if reserve == BeamPathReserve::None {
                        (regular_floor, regular_floor)
                    } else {
                        let other = regular_target_len - protected;
                        let protected_floor = (protected >= reserve.slots())
                            .then_some(regular_floor)
                            .flatten();
                        let other_floor = if quota.omission_count > 0 {
                            (other > 0).then_some(regular_floor).flatten()
                        } else if other > 0
                            && other >= quota.normal_beam.saturating_sub(reserve.slots())
                        {
                            other_floor
                        } else {
                            regular_floor
                        };
                        if matches!(reserve, BeamPathReserve::Correction(_)) {
                            (other_floor, protected_floor)
                        } else {
                            (protected_floor, other_floor)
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
    pub(crate) fn decode(
        env: BeamDecodeEnv<'_, '_, '_>,
        analysis: &SegmentationAnalysis,
        search: BeamSearchSettings,
        previous_beam_cache: Option<&BeamPrefixCache>,
        timings: &mut BeamStageTimings,
    ) -> Option<(Vec<RankedEntry>, Option<BeamPrefixCache>)> {
        Self::decode_with_mode::<true>(env, analysis, search, previous_beam_cache, timings)
    }

    pub(crate) fn decode_with_mode<const PRUNE: bool>(
        env: BeamDecodeEnv<'_, '_, '_>,
        analysis: &SegmentationAnalysis,
        search: BeamSearchSettings,
        previous_beam_cache: Option<&BeamPrefixCache>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut BeamStageTimings,
    ) -> Option<(Vec<RankedEntry>, Option<BeamPrefixCache>)> {
        let code = analysis.code();
        if code.is_empty() {
            return Some((Vec::new(), None));
        }
        analysis.assert_dictionary(env.dictionary);
        if is_cancelled(env.cancellation) {
            return None;
        }
        let env_key = SessionEnvKey::from_env(env);
        let code_len = analysis.pinyin_graph.input_len();
        let max_correction_edits = analysis.max_sentence_correction_edits;
        let reserve = BeamPathReserve::new(
            analysis.spelling.is_full(),
            max_correction_edits,
            search.beam_width,
            code_len,
        );
        let long_sentence_diversity = decoder_defaults::is_long_input(code_len);
        let allow_recombination = true;
        if PRUNE
            && let Some(prev_cache) = previous_beam_cache
            && let Some(exact) = prev_cache.find_exact_hit(env_key, analysis, search)
        {
            let candidates = exact.decoded_candidates.to_vec();
            let cache = BeamPrefixCache::with_promoted(prev_cache, exact);
            #[cfg(feature = "benchmark-timings")]
            {
                timings.exact_snapshot_hit = 1;
                timings.reused_positions = code_len as u64;
                timings.expanded_positions = 0;
                timings.snapshot_count = cache.snapshot_count() as u64;
                timings.arena_nodes = exact.arena.len() as u64;
                timings.word_pool_len = exact.arena.word_pool_len() as u64;
            }
            return Some((candidates, Some(cache)));
        }
        let mut edges_by_start = crate::measure_stage!(timings, graph_ns, {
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

        let min_suffix_edits = suppress_redundant_beam_abbreviations(&mut edges_by_start);
        let plan = BeamPlan::for_decode(
            code_len,
            search,
            analysis,
            env.scoring,
            &edges_by_start,
            reserve,
        );
        let (prev_slot, horizon) = previous_beam_cache.map_or((None, 0), |cache| {
            cache.select_best_snapshot(&SnapshotReuseQuery {
                env_key,
                analysis,
                search,
                reserve,
                long_sentence_diversity,
                plan: &plan,
                edges_by_start: &edges_by_start,
                min_suffix_edits: &min_suffix_edits,
            })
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
        let octagram_owner_id = env_key.octagram_owner_id;
        let user_context_owner_id = env_key.user_context_owner_id;
        let shared_octagram_contexts = previous_beam_cache
            .filter(|prev| prev.octagram_owner_id == octagram_owner_id)
            .map(|prev| Arc::clone(&prev.octagram_contexts));
        let mut octagram_lease = CacheLease::acquire(shared_octagram_contexts);
        octagram_lease.value_mut().trim_between_refreshes();

        let mut prepared_lease =
            CacheLease::acquire(previous_beam_cache.map(|prev| Arc::clone(&prev.prepared_entries)));
        prepared_lease.value_mut().prepare_for_decode(
            env.dictionary.owner_id(),
            octagram_owner_id,
            user_context_owner_id,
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
            plan,
            initial_arena,
            root,
        );
        if env.scoring.octagram.is_none() {
            lattice.prune_scratch.last_word_limit = decoder_defaults::LAST_WORD_LIMIT;
        }
        lattice.prune_scratch.octagram_history_diversity = env.scoring.octagram.is_some();
        let (finalized_beams, arena_len_before_pos, word_pool_len_before_pos) = lattice
            .expand_positions::<PRUNE>(
                env,
                &edges_by_start,
                &min_suffix_edits,
                prepared_lease.value_mut(),
                prev_slot,
                horizon,
                octagram_lease.value_mut(),
                timings,
            )?;
        if is_cancelled(env.cancellation) {
            return None;
        }
        let candidates = crate::measure_stage!(timings, finish_ns, {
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
            let prepared_entries = prepared_lease
                .value
                .as_ref()
                .expect("cache lease holds a value");
            timings.prepared_rows = prepared_entries.row_count() as u64;
            timings.prepared_buckets = prepared_entries.bucket_count() as u64;
            timings.bucket_cache_hits = prepared_entries.bucket_cache_hits;
            timings.reused_positions = horizon as u64;
            timings.expanded_positions = code_len.saturating_sub(horizon) as u64;
            timings.arena_copied_nodes = _arena_copied_nodes as u64;
            timings.word_pool_copied_words = _word_pool_copied_words as u64;
        }
        if !PRUNE {
            crate::measure_stage!(timings, cleanup_ns, {
                drop(lattice);
                drop(edges_by_start);
            });
            return Some((candidates, None));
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
        let decoded_candidates = Arc::from(candidates.as_slice());
        let snapshot = Arc::new(BeamPrefixSnapshot {
            code: Arc::from(code),
            analysis_id: analysis.analysis_id(),
            dictionary_owner_id: env_key.dictionary_owner_id,
            octagram_owner_id,
            user_context_owner_id,
            initial_context: env.scoring.initial_context.to_vec().into_boxed_slice(),
            octagram_context: env.scoring.octagram_context.into(),
            user_context_word: env.scoring.user_context_word.map(Box::from),
            search,
            full_spelling_coverage: analysis.spelling.is_full(),
            max_correction_edits,
            widened_beam_width: lattice.plan.beam_width,
            modes: Arc::from(std::mem::take(&mut lattice.plan.modes)),
            min_suffix_edits: Arc::from(min_suffix_edits),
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
        }
        crate::measure_stage!(timings, cleanup_ns, {
            drop(lattice);
            drop(edges_by_start);
        });
        Some((candidates, Some(cache)))
    }
}

/// Decodes complete paths from one refresh analysis.
#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "test helper mirrors internal beam decode parameters"
)]
pub(crate) fn beam_candidates_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    search: BeamSearchSettings,
    settings: &BeamModelSettings,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&UserOverlay>,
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
#[expect(
    clippy::too_many_arguments,
    reason = "test helper mirrors internal beam decode parameters"
)]
pub(crate) fn beam_candidates_full_scan(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    search: BeamSearchSettings,
    settings: &BeamModelSettings,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&UserOverlay>,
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

#[cfg(test)]
mod tests {
    use super::edge_ranking::EdgeRankRequest;
    use super::path::{EdgeTokenRef, PathFlags};
    use crate::analysis::SegmentEdge;
    include!("beam/tests.rs");
    yivacy_tests!(beam);
}
