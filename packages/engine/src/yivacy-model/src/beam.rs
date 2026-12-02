//! Deep beam-search lattice and candidate decoding.

mod path;
mod ranking;

use super::analysis::{
    edge_order, is_zero_penalty_full_spelling_edge, CandidateMatchKind, SegmentEdge,
    SegmentationAnalysis,
};
use super::learned::{
    add_learned_edges, suppress_redundant_beam_abbreviations, BeamEdge, BeamEdgeView,
    LearnedBucket, PreparedBeamEdgeData,
};
use super::octagram::{OctagramContextCache, OctagramModel};
use super::scoring::{
    candidate_attributes, BeamModelSettings, BeamScoreCache, BeamScoringContext,
    PreparedEntryCache, PreparedEntryMetadata,
};
use path::{
    candidate_has_permanent_user_entry, embedded_ascii_reserve_slots, prune_paths, BeamPathReserve,
    EdgeTokenRef, PartialPath, PathArena, PathScoringContext, PruneScratch,
};
use ranking::{rank_edge_entries, BeamRankCache, EdgeRankRequest, RankEdgeScratch};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use yivacy_dict::MemoryDictionary;
use yivacy_rules::{decoder_defaults, ranking_defaults};
#[cfg(test)]
use yivacy_types::ContextScoreSnapshot;
use yivacy_types::{is_cancelled, Candidate, CandidateAttribute, CandidateSource, LearningToken};

#[cfg(test)]
pub(super) use path::{
    prune_paths as test_prune_paths, BeamPathReserve as TestBeamPathReserve,
    EdgeTokenRef as TestEdgeTokenRef, PartialPath as TestPartialPath, PathArena as TestPathArena,
    PathScoringContext as TestPathScoringContext, PruneScratch as TestPruneScratch,
};
#[cfg(test)]
pub(super) use ranking::{
    beam_rank_cache_key, rank_edge_entries as test_rank_edge_entries,
    BeamRankCache as TestBeamRankCache, EdgeRankRequest as TestEdgeRankRequest,
    RankEdgeScratch as TestRankEdgeScratch,
};

/// A decoded candidate paired with its internal word-level path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecodedCandidate {
    pub(crate) candidate: Candidate,
    pub(crate) match_kind: CandidateMatchKind,
    pub(crate) token_path: Vec<LearningToken>,
    pub(crate) uses_penalized_embedded_literal: bool,
}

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
    pub rank_cache_hits: u64,
    #[cfg(feature = "benchmark-timings")]
    pub expanded_paths: u64,
}

/// Search limits and user-context tuning for one beam decode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BeamSearchSettings {
    /// Maximum number of partial paths retained at each input position.
    pub(crate) beam_width: usize,
    /// Maximum number of complete candidates returned.
    pub(crate) limit: usize,
    /// Percentage of the user-context score added to the path score.
    pub(crate) user_context_weight_percent: u8,
    /// Penalty applied for each additional word boundary.
    pub(crate) boundary_penalty_units: u8,
    /// Maximum paths retained for each two-word history.
    pub(crate) paths_per_context: usize,
}

impl BeamSearchSettings {
    /// Builds settings with the engine's default context tuning.
    pub(crate) const fn new(beam_width: usize, candidate_limit: usize) -> Self {
        Self {
            beam_width,
            limit: candidate_limit,
            user_context_weight_percent: ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
            boundary_penalty_units: ranking_defaults::BOUNDARY_PENALTY_UNITS,
            paths_per_context: decoder_defaults::PATHS_PER_CONTEXT,
        }
    }

    /// Sets the user-context weight, word-boundary penalty, and context diversity.
    pub(crate) const fn with_context_settings(
        mut self,
        user_context_weight_percent: u8,
        boundary_penalty_units: u8,
        paths_per_context: usize,
    ) -> Self {
        self.user_context_weight_percent = user_context_weight_percent;
        self.boundary_penalty_units = boundary_penalty_units;
        self.paths_per_context = paths_per_context;
        self
    }

    pub(super) fn model_settings(self, dictionary: &MemoryDictionary) -> BeamModelSettings {
        BeamModelSettings::for_dictionary(
            dictionary,
            self.user_context_weight_percent,
            self.boundary_penalty_units,
        )
    }
}

fn beam_path_reserve(
    full_spelling_coverage: bool,
    max_correction_edits: u8,
    beam_width: usize,
) -> BeamPathReserve {
    if max_correction_edits == 0 {
        BeamPathReserve::None
    } else if full_spelling_coverage {
        if beam_width >= 3 {
            BeamPathReserve::Exact(beam_width - beam_width / 3)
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
        );
        Self {
            positions,
            beam_width,
            reserve,
        }
    }
}

fn learned_bucket_word_ptrs(learned_bucket: Option<&Arc<LearnedBucket<'_>>>) -> Option<Vec<usize>> {
    learned_bucket.map(|bucket| {
        bucket
            .words()
            .iter()
            .map(|&word| std::ptr::from_ref(word) as usize)
            .collect()
    })
}

#[derive(Clone)]
struct BeamPrefixSnapshot {
    dictionary_owner_id: u64,
    octagram_ptr: Option<usize>,
    user_context_ptr: Option<usize>,
    initial_context: Vec<LearningToken>,
    octagram_context: String,
    search: BeamSearchSettings,
    full_spelling_coverage: bool,
    max_correction_edits: u8,
    start_beam_width: usize,
    start_positions: Vec<bool>,
    prev_code_len: usize,
    can_reach_end: Vec<bool>,
    edges_by_start: Vec<Vec<SegmentEdge>>,
    learned_words_by_start: Vec<Vec<Option<Vec<usize>>>>,
    finalized_beams: Vec<Vec<PartialPath>>,
    arena_len_before_pos: Vec<usize>,
    word_pool_len_before_pos: Vec<usize>,
    arena: PathArena,
}

/// Reusable dual-slot prefix beam state and cross-keystroke Octagram/bucket caches.
#[derive(Clone)]
pub struct BeamPrefixCache {
    octagram_ptr: Option<usize>,
    octagram_contexts: Arc<Mutex<OctagramContextCache>>,
    prepared_entries: Arc<Mutex<PreparedEntryCache>>,
    slots: [Option<Arc<BeamPrefixSnapshot>>; 2],
}

fn octagram_identity(octagram: Option<&OctagramModel>) -> Option<usize> {
    octagram.map(|model| std::ptr::from_ref(model) as usize)
}

fn user_context_identity(
    user_context: Option<&dyn yivacy_types::ContextScoreSnapshot>,
) -> Option<usize> {
    user_context.map(|snapshot| std::ptr::from_ref(snapshot) as *const () as usize)
}

fn compute_can_reach_end(code_len: usize, edges_by_start: &[Vec<BeamEdge<'_>>]) -> Vec<bool> {
    let mut can_reach = vec![false; code_len + 1];
    can_reach[code_len] = true;
    for pos in (0..code_len).rev() {
        can_reach[pos] = edges_by_start[pos]
            .iter()
            .any(|beam_edge| beam_edge.edge.end <= code_len && can_reach[beam_edge.edge.end]);
    }
    can_reach
}

fn compute_reusable_horizon(
    previous: Option<&BeamPrefixSnapshot>,
    env: BeamDecodeEnv<'_, '_, '_>,
    analysis: &SegmentationAnalysis,
    search: BeamSearchSettings,
    start: &StartDiversification,
    edges_by_start: &[Vec<BeamEdge<'_>>],
    can_reach_end: &[bool],
) -> usize {
    let Some(prev) = previous else {
        return 0;
    };
    if prev.dictionary_owner_id != env.dictionary.owner_id()
        || prev.octagram_ptr != octagram_identity(env.scoring.octagram)
        || prev.user_context_ptr != user_context_identity(env.scoring.user_context)
        || prev.initial_context != env.scoring.initial_context
        || prev.octagram_context != env.scoring.octagram_context
        || prev.search != search
        || prev.full_spelling_coverage != analysis.full_spelling_coverage
        || prev.max_correction_edits != analysis.max_sentence_correction_edits
        || prev.start_beam_width != start.beam_width
    {
        return 0;
    }
    let code_len = edges_by_start.len();
    let limit = code_len.min(prev.prev_code_len);
    let mut horizon = 0;
    for (pos, curr_edges) in edges_by_start.iter().enumerate().take(limit) {
        if prev.start_positions[pos] != start.positions[pos]
            || prev.can_reach_end[pos] != can_reach_end[pos]
        {
            break;
        }
        let prev_edges = &prev.edges_by_start[pos];
        let prev_learned = &prev.learned_words_by_start[pos];
        if prev_edges.len() != curr_edges.len()
            || prev_edges
                .iter()
                .zip(curr_edges.iter())
                .zip(prev_learned.iter())
                .any(|((left, right), prev_words)| {
                    left != &right.edge
                        || *prev_words != learned_bucket_word_ptrs(right.learned_bucket.as_ref())
                })
        {
            break;
        }
        if prev_edges.iter().any(|edge| edge.end >= prev.prev_code_len)
            || curr_edges.iter().any(|edge| edge.edge.end >= code_len)
        {
            break;
        }
        horizon = pos + 1;
    }
    horizon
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
        root: PartialPath,
    ) -> Self {
        let mut beams = vec![Vec::new(); code_len + 1];
        beams[0].push(root);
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
                let embedded_reserve = embedded_ascii_reserve_slots(beam_width);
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
                self.retained_embedded_ascii_score_floors[end] = (embedded_reserve > 0
                    && embedded_count >= embedded_reserve)
                    .then_some(embedded_floor)
                    .flatten();
                let regular_target_len = target.len().saturating_sub(embedded_count);
                let effective_beam =
                    beam_width.saturating_sub(embedded_count.min(embedded_reserve));
                let (exact_floor, correction_floor) = if regular_target_len < effective_beam {
                    (None, None)
                } else {
                    let (raw_exact_floor, correction_floor) = match reserve {
                        BeamPathReserve::None => (regular_floor, regular_floor),
                        BeamPathReserve::Correction(reserve) => {
                            let (correction_floor, exact_floor) =
                                class_floors(target, beam_width, reserve, |item| {
                                    item.correction_edits > 0
                                });
                            (exact_floor, correction_floor)
                        }
                        BeamPathReserve::Exact(reserve) => {
                            class_floors(target, beam_width, reserve, |item| {
                                item.correction_edits == 0
                            })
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
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut BeamStageTimings,
    ) -> Option<(Vec<DecodedCandidate>, Option<BeamPrefixCache>)> {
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
        );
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

        let can_reach_end = compute_can_reach_end(code_len, &edges_by_start);
        let start = StartDiversification::for_decode(
            code_len,
            search,
            analysis,
            env.scoring,
            &edges_by_start,
            reserve,
        );
        let slot_index = usize::from(analysis.full_spelling_coverage);
        let prev_slot = previous_beam_cache.and_then(|cache| cache.slots[slot_index].as_deref());
        let horizon = compute_reusable_horizon(
            prev_slot,
            env,
            analysis,
            search,
            &start,
            &edges_by_start,
            &can_reach_end,
        );
        let mut initial_arena = if horizon > 0 {
            let prev = prev_slot.expect("horizon > 0 requires previous slot");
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
            PathArena::default()
        };
        let octagram_ptr = octagram_identity(env.scoring.octagram);
        let user_context_ptr = user_context_identity(env.scoring.user_context);
        let shared_octagram_contexts = previous_beam_cache
            .filter(|prev| prev.octagram_ptr == octagram_ptr)
            .map(|prev| Arc::clone(&prev.octagram_contexts));
        let mut initial_octagram_contexts = shared_octagram_contexts
            .as_ref()
            .and_then(|shared| {
                shared
                    .try_lock()
                    .ok()
                    .map(|mut guard| std::mem::take(&mut *guard))
            })
            .filter(|cache| cache.has_capacity())
            .unwrap_or_else(OctagramContextCache::with_default_limit);
        initial_octagram_contexts.trim_between_refreshes();

        let shared_prepared_entries =
            previous_beam_cache.map(|prev| Arc::clone(&prev.prepared_entries));
        let mut prepared_entries = shared_prepared_entries
            .as_ref()
            .and_then(|shared| {
                shared
                    .try_lock()
                    .ok()
                    .map(|mut guard| std::mem::take(&mut *guard))
            })
            .unwrap_or_default();
        prepared_entries.prepare_for_decode(
            env.dictionary.owner_id(),
            octagram_ptr,
            user_context_ptr,
            env.settings,
        );

        let root = PartialPath::root(
            env.scoring.initial_context,
            env.scoring.octagram_context,
            &mut initial_arena,
        );
        let allow_recombination = env.scoring.user_context.is_none();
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
        let (finalized_beams, arena_len_before_pos, word_pool_len_before_pos, octagram_contexts) =
            lattice.expand_positions(
                env,
                &edges_by_start,
                &can_reach_end,
                &mut prepared_entries,
                prev_slot,
                horizon,
                initial_octagram_contexts,
                timings,
            )?;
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
            timings.prepared_rows = prepared_entries.row_count() as u64;
            timings.prepared_buckets = prepared_entries.bucket_count() as u64;
            timings.bucket_cache_hits = prepared_entries.bucket_cache_hits;
        }
        let snapshot = Arc::new(BeamPrefixSnapshot {
            dictionary_owner_id: env.dictionary.owner_id(),
            octagram_ptr,
            user_context_ptr,
            initial_context: env.scoring.initial_context.to_vec(),
            octagram_context: env.scoring.octagram_context.to_owned(),
            search,
            full_spelling_coverage: analysis.full_spelling_coverage,
            max_correction_edits,
            start_beam_width: lattice.start.beam_width,
            start_positions: std::mem::take(&mut lattice.start.positions),
            prev_code_len: code_len,
            can_reach_end,
            edges_by_start: edges_by_start
                .iter()
                .map(|edges| {
                    edges
                        .iter()
                        .map(|beam_edge| beam_edge.edge.clone())
                        .collect()
                })
                .collect(),
            learned_words_by_start: edges_by_start
                .iter()
                .map(|edges| {
                    edges
                        .iter()
                        .map(|beam_edge| {
                            learned_bucket_word_ptrs(beam_edge.learned_bucket.as_ref())
                        })
                        .collect()
                })
                .collect(),
            finalized_beams,
            arena_len_before_pos,
            word_pool_len_before_pos,
            arena: std::mem::take(&mut lattice.arena),
        });
        let other_slot = previous_beam_cache.and_then(|prev| prev.slots[1 - slot_index].clone());
        let slots = if slot_index == 0 {
            [Some(snapshot), other_slot]
        } else {
            [other_slot, Some(snapshot)]
        };
        let octagram_contexts = match shared_octagram_contexts {
            Some(shared) => {
                if let Ok(mut guard) = shared.try_lock() {
                    *guard = octagram_contexts;
                }
                shared
            }
            None => Arc::new(Mutex::new(octagram_contexts)),
        };
        let prepared_entries = match shared_prepared_entries {
            Some(shared) => {
                if let Ok(mut guard) = shared.try_lock() {
                    *guard = prepared_entries;
                }
                shared
            }
            None => Arc::new(Mutex::new(prepared_entries)),
        };
        let cache = BeamPrefixCache {
            octagram_ptr,
            octagram_contexts,
            prepared_entries,
            slots,
        };
        yivacy_rules::measure_stage!(timings, cleanup_ns, {
            drop(lattice);
            drop(edges_by_start);
        });
        Some((candidates, Some(cache)))
    }

    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn expand_positions<'cache, 'user, 'data>(
        &mut self,
        env: BeamDecodeEnv<'_, 'cache, 'user>,
        edges_by_start: &[Vec<BeamEdge<'user>>],
        can_reach_end: &[bool],
        prepared_entries: &mut PreparedEntryCache,
        previous_beam_cache: Option<&BeamPrefixSnapshot>,
        horizon: usize,
        initial_octagram_contexts: OctagramContextCache,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut BeamStageTimings,
    ) -> Option<(
        Vec<Vec<PartialPath>>,
        Vec<usize>,
        Vec<usize>,
        OctagramContextCache,
    )>
    where
        'cache: 'data,
        'user: 'data,
    {
        let code_len = edges_by_start.len();
        let mut finalized_beams = vec![Vec::new(); code_len];
        let mut arena_len_before_pos = vec![0usize; code_len];
        let mut word_pool_len_before_pos = vec![0usize; code_len];
        let mut prepared_edges: Vec<Option<PreparedBeamEdgeData>> = Vec::new();
        let mut learned_prepared = HashMap::<usize, Arc<PreparedEntryMetadata>>::default();
        let mut score_cache =
            BeamScoreCache::<'data>::with_octagram_contexts(initial_octagram_contexts);
        let mut rank_cache = BeamRankCache::<'data>::default();
        let mut rank_scratch = RankEdgeScratch::<'data>::new();

        if horizon > 0 {
            let prev = previous_beam_cache.expect("horizon > 0 requires previous cache");
            self.beams[0].clear();
            self.pending_prune[0] = false;
            for position in 0..horizon {
                if is_cancelled(env.cancellation) {
                    return None;
                }
                finalized_beams[position] = prev.finalized_beams[position].clone();
                arena_len_before_pos[position] = prev.arena_len_before_pos[position];
                word_pool_len_before_pos[position] = prev.word_pool_len_before_pos[position];
                rank_cache.begin_position();
                let search_edges = &edges_by_start[position];
                if finalized_beams[position].is_empty()
                    || !search_edges.iter().any(|search_edge| {
                        search_edge.edge.end >= horizon && can_reach_end[search_edge.edge.end]
                    })
                {
                    continue;
                }
                self.expand_position_paths(
                    env,
                    position,
                    code_len,
                    horizon,
                    can_reach_end,
                    &finalized_beams[position],
                    search_edges,
                    prepared_entries,
                    &mut prepared_edges,
                    &mut learned_prepared,
                    &mut score_cache,
                    &mut rank_cache,
                    &mut rank_scratch,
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
            finalized_beams[position] = self.beams[position].clone();
            rank_cache.begin_position();
            let current = std::mem::take(&mut self.beams[position]);
            if current.is_empty() || !can_reach_end[position] {
                continue;
            }
            self.expand_position_paths(
                env,
                position,
                code_len,
                0,
                can_reach_end,
                &current,
                search_edges,
                prepared_entries,
                &mut prepared_edges,
                &mut learned_prepared,
                &mut score_cache,
                &mut rank_cache,
                &mut rank_scratch,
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
            score_cache.into_octagram_contexts(),
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn expand_position_paths<'cache, 'user, 'data>(
        &mut self,
        env: BeamDecodeEnv<'_, 'cache, 'user>,
        position: usize,
        code_len: usize,
        min_edge_end: usize,
        can_reach_end: &[bool],
        current: &[PartialPath],
        search_edges: &[BeamEdge<'user>],
        prepared_entries: &mut PreparedEntryCache,
        prepared_edges: &mut Vec<Option<PreparedBeamEdgeData>>,
        learned_prepared: &mut HashMap<usize, Arc<PreparedEntryMetadata>>,
        score_cache: &mut BeamScoreCache<'data>,
        rank_cache: &mut BeamRankCache<'data>,
        rank_scratch: &mut RankEdgeScratch<'data>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut BeamStageTimings,
    ) -> Option<()>
    where
        'cache: 'data,
        'user: 'data,
    {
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
                    env.scoring.user_context.is_some(),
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
            let path_history = env.scoring.user_context.map(|_| {
                self.arena.history_snapshot(
                    path.node,
                    path.token_count,
                    env.scoring.initial_context,
                )
            });
            let prepared_context = {
                let path_ctx = PathScoringContext {
                    arena: &self.arena,
                    path,
                    history: path_history.as_ref(),
                };
                env.scoring
                    .prepared_octagram_context(&path_ctx, Some(score_cache))
            };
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
                    .correction_edits
                    .saturating_add(search_edge.edge.correction_edits)
                    > self.max_correction_edits
                {
                    continue;
                }
                let rank_status = {
                    let path_ctx = PathScoringContext {
                        arena: &self.arena,
                        path,
                        history: path_history.as_ref(),
                    };
                    let request = EdgeRankRequest {
                        scoring: env.scoring,
                        path: &path_ctx,
                        edge: BeamEdgeView {
                            beam_edge: search_edge,
                            dictionary: env.dictionary,
                            dictionary_entries: &prepared_data.dictionary_entries,
                            learned_metadata: &prepared_data.learned_metadata,
                        },
                        ends_input: search_edge.edge.end == code_len,
                        settings: env.settings,
                        prepared_context: prepared_context.as_ref(),
                    };
                    yivacy_rules::measure_stage!(
                        timings,
                        score_ns,
                        rank_edge_entries(
                            &request,
                            score_cache,
                            rank_cache,
                            rank_scratch,
                            env.cancellation,
                        )
                    )
                }?;
                #[cfg(feature = "benchmark-timings")]
                {
                    timings.ranked_rows += rank_status.scanned_rows as u64;
                    timings.rank_cache_hits += u64::from(rank_status.cache_hit);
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
        token_ref: EdgeTokenRef,
        rank_scratch: &mut RankEdgeScratch<'_>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut BeamStageTimings,
    ) {
        yivacy_rules::measure_stage!(timings, expand_prune_ns, {
            let end = edge.end;
            let is_correction = path.correction_edits > 0 || edge.correction_edits > 0;
            let edge_allows_embedded_reserve =
                edge.penalize_embedded_ascii && edge.end.saturating_sub(edge.start) >= 2;
            let can_early_break =
                !edge_allows_embedded_reserve && !path.has_reservable_embedded_ascii;
            for scored in rank_scratch.drain_ranked() {
                let is_embedded_ascii = !is_correction
                    && (path.has_reservable_embedded_ascii
                        || (edge_allows_embedded_reserve && scored.entry.text().is_ascii()));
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
                let next_path = path.extend_edge(&mut self.arena, edge, token_ref, scored);
                self.push_and_maybe_prune(end, next_path);
            }
        });
    }

    /// Turns the paths that reached the end of the input into candidates.
    fn collect_decoded(
        &mut self,
        dictionary: &MemoryDictionary,
        edges_by_start: &[Vec<BeamEdge<'_>>],
        code: &str,
        scoring: &BeamScoringContext<'_>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<DecodedCandidate>> {
        let complete_index = self.beams.len() - 1;
        let complete = std::mem::take(&mut self.beams[complete_index]);
        let mut candidates: Vec<DecodedCandidate> = Vec::new();
        let correction_limit = if self.max_correction_edits > 0 {
            decoder_defaults::MAX_CORRECTION_CANDIDATES
        } else {
            0
        };
        let candidate_limit = self
            .search
            .limit
            .min(decoder_defaults::MAX_BEAM_CANDIDATES + correction_limit);
        let max_correction_words = match self.reserve {
            BeamPathReserve::Exact(_) => correction_limit.min(candidate_limit.saturating_sub(1)),
            BeamPathReserve::None | BeamPathReserve::Correction(_) => correction_limit,
        };
        let embedded_reserve_cap = embedded_ascii_reserve_slots(candidate_limit);
        let mut reserved_embedded = Vec::with_capacity(embedded_reserve_cap);
        let mut heap = BinaryHeap::with_capacity(complete.len());
        for path in complete {
            let is_reservable_embedded = path.is_reservable_embedded_ascii();
            let nodes = self.arena.collect_chain(path.node);
            let branch_limit = nodes.len();
            let item = KBestDecodedItem {
                score_q16: path.score_q16,
                octagram_score_q16: path.octagram_score_q16,
                correction_edits: path.correction_edits,
                abbreviation_used: path.abbreviation_used,
                ends_with_partial: path.ends_with_partial,
                uses_penalized_embedded_literal: path.uses_penalized_embedded_literal,
                has_reservable_embedded_ascii: path.has_reservable_embedded_ascii,
                nodes,
                branch_limit,
            };
            if is_reservable_embedded && reserved_embedded.len() < embedded_reserve_cap {
                reserved_embedded.push(item.clone());
            }
            heap.push(item);
        }
        let regular_limit = candidate_limit.saturating_sub(reserved_embedded.len());
        let mut seen_texts = HashSet::with_capacity_and_hasher(candidate_limit, Default::default());
        let mut correction_words = 0usize;
        let mut embedded_emitted = 0usize;
        let max_pops = (candidate_limit * 16).max(64);
        let mut pops = 0usize;
        let consumed_code_len = u16::try_from(code.chars().count()).unwrap_or(u16::MAX);
        while let Some(item) = heap.pop() {
            if is_cancelled(cancellation) {
                return None;
            }
            pops += 1;
            if pops > max_pops {
                break;
            }
            for index in 0..item.branch_limit {
                let recombined = self.arena.recombined(item.nodes[index]);
                if recombined.is_empty() {
                    continue;
                }
                for arc in recombined {
                    let mut child_nodes = self.arena.collect_chain(arc.alt_node);
                    let branch_limit = child_nodes.len();
                    child_nodes.extend_from_slice(&item.nodes[index + 1..]);
                    heap.push(KBestDecodedItem {
                        score_q16: item.score_q16.saturating_sub(arc.score_gap),
                        octagram_score_q16: item
                            .octagram_score_q16
                            .saturating_sub(arc.octagram_gap),
                        correction_edits: item.correction_edits,
                        abbreviation_used: item.abbreviation_used,
                        ends_with_partial: item.ends_with_partial,
                        uses_penalized_embedded_literal: item.uses_penalized_embedded_literal,
                        has_reservable_embedded_ascii: item.has_reservable_embedded_ascii,
                        nodes: child_nodes,
                        branch_limit,
                    });
                }
            }
            let text = self.arena.chain_full_text(&item.nodes);
            let is_correction_word =
                item.correction_edits > 0 && !yivacy_types::is_single_candidate_char(&text);
            if (is_correction_word && correction_words >= max_correction_words)
                || !seen_texts.insert(text.clone())
            {
                continue;
            }
            correction_words += usize::from(is_correction_word);
            let counts_toward_embedded = item.has_reservable_embedded_ascii
                && item.correction_edits == 0
                && embedded_emitted < reserved_embedded.len();
            embedded_emitted += usize::from(counts_toward_embedded);
            candidates.push(self.build_decoded_candidate(
                &item,
                text,
                candidates.len(),
                consumed_code_len,
                code,
                dictionary,
                edges_by_start,
                scoring,
            ));
            if candidates.len().saturating_sub(embedded_emitted) >= regular_limit
                || candidates.len() >= candidate_limit
            {
                break;
            }
        }
        for item in reserved_embedded {
            if is_cancelled(cancellation) {
                return None;
            }
            if candidates.len() >= candidate_limit {
                break;
            }
            let text = self.arena.chain_full_text(&item.nodes);
            if !seen_texts.insert(text.clone()) {
                continue;
            }
            candidates.push(self.build_decoded_candidate(
                &item,
                text,
                candidates.len(),
                consumed_code_len,
                code,
                dictionary,
                edges_by_start,
                scoring,
            ));
        }
        Some(candidates)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_decoded_candidate(
        &self,
        item: &KBestDecodedItem,
        text: String,
        index: usize,
        consumed_code_len: u16,
        code: &str,
        dictionary: &MemoryDictionary,
        edges_by_start: &[Vec<BeamEdge<'_>>],
        scoring: &BeamScoringContext<'_>,
    ) -> DecodedCandidate {
        let token_path = self
            .arena
            .chain_learning_tokens(&item.nodes, dictionary, edges_by_start);
        let permanent_user_entry = item.correction_edits == 0
            && candidate_has_permanent_user_entry(scoring.user_context, code, &text, &token_path);
        let match_kind = if item.ends_with_partial {
            CandidateMatchKind::PrefixCompletion
        } else if item.abbreviation_used {
            CandidateMatchKind::Abbreviation
        } else {
            CandidateMatchKind::FullSpelling
        };
        let annotation = self.arena.chain_first_annotation(&item.nodes);
        DecodedCandidate {
            candidate: Candidate {
                id: (index as u32).saturating_add(1),
                text,
                consumed_code_len,
                code: code.to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: item
                    .score_q16
                    .clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                    as i32,
                attributes: {
                    let mut attributes = candidate_attributes(
                        item.octagram_score_q16
                            .clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                            as i32,
                        permanent_user_entry,
                        item.abbreviation_used,
                    );
                    if item.correction_edits > 0 {
                        attributes.insert(0, CandidateAttribute::Correction);
                    }
                    attributes
                },
                annotation,
            },
            match_kind,
            token_path,
            uses_penalized_embedded_literal: item.uses_penalized_embedded_literal,
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
struct KBestDecodedItem {
    score_q16: i64,
    octagram_score_q16: i64,
    correction_edits: u8,
    abbreviation_used: bool,
    ends_with_partial: bool,
    uses_penalized_embedded_literal: bool,
    has_reservable_embedded_ascii: bool,
    nodes: Vec<u32>,
    branch_limit: usize,
}

impl Ord for KBestDecodedItem {
    fn cmp(&self, other: &Self) -> Ordering {
        self.score_q16
            .cmp(&other.score_q16)
            .then_with(|| other.correction_edits.cmp(&self.correction_edits))
            .then_with(|| self.nodes.len().cmp(&other.nodes.len()))
            .then_with(|| other.nodes.cmp(&self.nodes))
    }
}

impl PartialOrd for KBestDecodedItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Decodes complete paths from one refresh analysis.
#[cfg(test)]
pub(crate) fn beam_candidates_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    search: BeamSearchSettings,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn ContextScoreSnapshot>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<DecodedCandidate>> {
    let settings = search.model_settings(dictionary);
    let scoring = BeamScoringContext {
        octagram,
        initial_context,
        octagram_context: "",
        user_context,
    };
    let mut timings = BeamStageTimings::default();
    BeamLattice::decode(
        BeamDecodeEnv {
            dictionary,
            settings: &settings,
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
    for edge in analysis.edges.iter().cloned() {
        if is_cancelled(cancellation) {
            return None;
        }
        if full_spelling_coverage
            && !is_zero_penalty_full_spelling_edge(&edge)
            && (!edge.ends_input_with_reading(code_len) || edge.is_abbreviation)
        {
            continue;
        }
        if edge.is_search_edge(code_len) {
            let start = edge.start;
            edges_by_start[start].push(plain_beam_edge(edge));
        }
    }
    if max_correction_edits > 0 {
        let mut by_start: Vec<Vec<&SegmentEdge>> = (0..code_len).map(|_| Vec::new()).collect();
        for edge in analysis
            .correction_edges
            .iter()
            .filter(|edge| edge.is_search_edge(code_len))
        {
            by_start[edge.start].push(edge);
        }
        for edges in &mut by_start {
            edges.sort_by(|left, right| edge_order(dictionary, left, right));
        }
        let budget = decoder_defaults::MAX_SEGMENT_EDGES;
        let mut selected = 0usize;
        let mut round = 0usize;
        while selected < budget {
            let mut added_any = false;
            for (start, edges) in by_start.iter().enumerate() {
                if let Some(&edge) = edges.get(round) {
                    edges_by_start[start].push(plain_beam_edge(edge.clone()));
                    selected += 1;
                    added_any = true;
                    if selected == budget {
                        break;
                    }
                }
            }
            if !added_any {
                break;
            }
            round += 1;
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
        edges.sort_by(|left, right| edge_order(dictionary, &left.edge, &right.edge));
    }
    Some(edges_by_start)
}

/// Wraps one analysis edge with no learned words.
fn plain_beam_edge<'a>(edge: SegmentEdge) -> BeamEdge<'a> {
    BeamEdge {
        edge,
        learned_bucket: None,
    }
}

/// Prepares metadata once per distinct learned word referenced by an edge bucket.
fn prepare_learned_metadata(
    learned_bucket: Option<&Arc<LearnedBucket<'_>>>,
    prepared_entries: &mut PreparedEntryCache,
    learned_prepared: &mut HashMap<usize, Arc<PreparedEntryMetadata>>,
    settings: &BeamModelSettings,
    octagram: Option<&OctagramModel>,
) -> Vec<Arc<PreparedEntryMetadata>> {
    let Some(bucket) = learned_bucket else {
        return Vec::new();
    };
    bucket
        .words()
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
    include!("tests.rs");
    yivacy_tests!(beam);
}
