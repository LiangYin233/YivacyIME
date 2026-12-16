//! Deep beam-search lattice and candidate decoding.
//!
//! `path` owns the arena, text history, and pruning; `ranking` scores the
//! entries behind each edge; `learned` folds user words into the graph; and
//! `cache` carries the reusable prefix snapshot between keystrokes.

mod cache;
mod learned;
mod path;
mod ranking;

use crate::analysis::{
    can_reach_end, edge_order, edge_reading_is_pure_pinyin, is_exact_fuzzy_edge,
    is_zero_penalty_full_spelling_edge, lookup_edge_entries, reachable_from_start,
    CandidateMatchKind, SegmentEdge, SegmentationAnalysis,
};
use crate::ranking::RankedEntry;
use crate::scoring::{
    candidate_attributes, BeamModelSettings, BeamScoreCache, BeamScoringContext,
    DictionaryWeightScale, PathScoringContext, PreparedEntryCache, PreparedEntryMetadata,
};
pub use cache::BeamPrefixCache;
use cache::{
    compute_reusable_horizon, learned_bucket_word_ptrs, octagram_identity, user_context_identity,
    BeamPrefixSnapshot,
};
use learned::{
    add_learned_edges, suppress_redundant_beam_abbreviations, BeamEdge, PreparedBeamEdgeData,
};
use path::{
    candidate_has_permanent_user_entry, embedded_ascii_reserve_slots, prune_paths, BeamPathReserve,
    EdgeTokenRef, PartialPath, PathArena, PathFlags, PruneScratch,
};
use ranking::{rank_edge_entries, BeamRankCache, EdgeRankRequest, RankEdgeScratch};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use yivacy_dict::MemoryDictionary;
use yivacy_lm::{OctagramContextCache, OctagramModel};
use yivacy_rules::decoder_defaults;
use yivacy_types::{is_cancelled, Candidate, CandidateAttribute, CandidateSource, LearnedWord};
#[cfg(test)]
use yivacy_types::{ContextScoreSnapshot, LearningToken};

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
                                    item.flags.correction_edits > 0
                                });
                            (exact_floor, correction_floor)
                        }
                        BeamPathReserve::Exact(reserve) => {
                            class_floors(target, beam_width, reserve, |item| {
                                item.flags.correction_edits == 0
                            })
                        }
                        BeamPathReserve::ExactWithOmission(reserve_slots) => {
                            let omission_cap = if beam_width >= 4 {
                                (beam_width / 8).max(1)
                            } else {
                                0
                            };
                            let protected_reserve = reserve_slots.min(effective_beam);
                            let omission_count = target
                                .iter()
                                .filter(|item| item.flags.length_changing_correction)
                                .count()
                                .min(omission_cap)
                                .min(effective_beam.saturating_sub(protected_reserve));
                            if omission_count == 0 {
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
        let octagram_owner_id = octagram_identity(env.scoring.octagram);
        let user_context_owner_id = user_context_identity(env.scoring.user_context);
        let shared_octagram_contexts = previous_beam_cache
            .filter(|prev| prev.octagram_owner_id == octagram_owner_id)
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
            octagram_owner_id,
            user_context_owner_id,
            env.settings,
        );

        let root = PartialPath::root(
            env.scoring.initial_context,
            env.scoring.octagram_context,
            &mut initial_arena,
        );
        let allow_recombination = env
            .scoring
            .user_context
            .is_none_or(|model| model.max_context_history_window().is_some_and(|w| w <= 1));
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
        lattice.prune_scratch.long_sentence_diversity =
            code_len >= decoder_defaults::LONG_SENTENCE_BEAM_MIN_CODE_LEN;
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
            octagram_owner_id,
            user_context_owner_id,
            initial_context: env.scoring.initial_context.to_vec(),
            octagram_context: env.scoring.octagram_context.to_owned(),
            user_context_word: env.scoring.user_context_word.map(str::to_owned),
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
            octagram_owner_id,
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
        prepared_entries: &'data mut PreparedEntryCache,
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
        let mut scratch = DecodeScratch {
            prepared_entries,
            prepared_edges: Vec::new(),
            learned_prepared: HashMap::default(),
            score_cache: BeamScoreCache::with_octagram_contexts(initial_octagram_contexts),
            rank_cache: BeamRankCache::default(),
            rank_scratch: RankEdgeScratch::new(),
        };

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
                scratch.rank_cache.begin_position();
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
            finalized_beams[position] = self.beams[position].clone();
            scratch.rank_cache.begin_position();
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
            scratch.score_cache.into_octagram_contexts(),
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
            let path_history = env.scoring.user_context.map(|_| {
                self.arena.history_snapshot(
                    path.node,
                    env.scoring.user_context_word,
                    env.scoring.initial_context,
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
                let rank_status = {
                    let path_ctx = PathScoringContext {
                        score_q16: path.score_q16,
                        octagram_score_q16: path.octagram_score_q16,
                        user_score_q16: path.user_score_q16,
                        edge_count: path.edge_count,
                        previous_word: self.arena.word(path.previous_word_id),
                        last_word: self.arena.word(path.last_word_id),
                        octagram_history: path.octagram_history.as_slice(),
                        history: path_history.as_ref(),
                    };
                    let request = EdgeRankRequest {
                        env,
                        path: &path_ctx,
                        edge: search_edge,
                        prepared: prepared_data,
                        ends_input: search_edge.edge.end == code_len,
                        prepared_context: prepared_context.as_ref(),
                    };
                    yivacy_rules::measure_stage!(
                        timings,
                        score_ns,
                        rank_edge_entries(&request, score_cache, rank_cache, rank_scratch)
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

    /// Turns the paths that reached the end of the input into candidates.
    fn collect_decoded(
        &mut self,
        dictionary: &MemoryDictionary,
        edges_by_start: &[Vec<BeamEdge<'_>>],
        code: &str,
        scoring: &BeamScoringContext<'_>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<RankedEntry>> {
        let complete_index = self.beams.len() - 1;
        let complete = std::mem::take(&mut self.beams[complete_index]);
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
            BeamPathReserve::Exact(_) | BeamPathReserve::ExactWithOmission(_) => {
                correction_limit.min(candidate_limit.saturating_sub(1))
            }
            BeamPathReserve::None | BeamPathReserve::Correction(_) => correction_limit,
        };
        let embedded_reserve_cap = embedded_ascii_reserve_slots(candidate_limit);
        let mut reserved_embedded = Vec::with_capacity(embedded_reserve_cap);
        let mut heap = BinaryHeap::with_capacity(complete.len());
        let mut structural_items = Vec::new();
        for path in complete {
            let is_reservable_embedded = path.is_reservable_embedded_ascii();
            let nodes = self.arena.collect_chain(path.node);
            let branch_limit = nodes.len();
            let prefix_key = nodes_prefix_key(&self.arena, &nodes);
            let item = KBestDecodedItem {
                score_q16: path.score_q16,
                octagram_score_q16: path.octagram_score_q16,
                flags: path.flags,
                nodes,
                branch_limit,
                deviation_depth: 0,
                prefix_key,
            };
            structural_items.push(item.clone());
            if is_reservable_embedded && reserved_embedded.len() < embedded_reserve_cap {
                reserved_embedded.push(item.clone());
            }
            heap.push(item);
        }
        let regular_limit = candidate_limit.saturating_sub(reserved_embedded.len());
        let consumed_code_len = u16::try_from(code.chars().count()).unwrap_or(u16::MAX);
        let mut sink = DecodedCandidateSink {
            arena: &self.arena,
            dictionary,
            code,
            consumed_code_len,
            max_correction_words,
            reserved_embedded_len: reserved_embedded.len(),
            candidate_limit,
            regular_limit,
            candidates: Vec::with_capacity(candidate_limit),
            seen_texts: HashSet::with_capacity_and_hasher(candidate_limit, Default::default()),
            correction_words: 0,
            correction_first_words: HashMap::default(),
            correction_slots: HashMap::default(),
            embedded_emitted: 0,
            profiles: Vec::with_capacity(candidate_limit),
        };
        let max_pops = candidate_limit
            .saturating_mul(K_BEST_POPS_PER_CANDIDATE)
            .max(K_BEST_MIN_POPS);
        let deep_reserve = (candidate_limit / 4).clamp(1, K_BEST_DEEP_RESERVE_SLOTS);
        let shallow_quota = candidate_limit.saturating_sub(deep_reserve);
        let fork_quota = (candidate_limit.saturating_mul(K_BEST_FORK_SLOT_PERCENT) / 100)
            .min(shallow_quota.saturating_sub(1));
        let mut pops = 0usize;
        let mut forks_emitted = 0usize;
        let mut deferred: Vec<KBestDecodedItem> = Vec::new();
        let mut consecutive_deferred = 0usize;
        let mut deep_heap: BinaryHeap<KBestDecodedItem> = BinaryHeap::new();

        // Slot 1 is always the highest-scoring complete path. Its single-point
        // alternatives are then admitted round-robin before greedy K-best so a
        // Cartesian cluster cannot crowd out a one-branch recovery.
        let Some(best) = heap.pop() else {
            return Some(Vec::new());
        };
        if is_cancelled(cancellation) {
            return None;
        }
        pops += 1;
        let best_text = self.arena.chain_full_text(&best.nodes);
        sink.emit(&best, best_text, edges_by_start, scoring);
        let mut branch_alternatives: Vec<Vec<KBestDecodedItem>> = Vec::new();
        for index in 0..best.branch_limit {
            let recombined = self.arena.recombined(best.nodes[index]);
            if recombined.is_empty() {
                continue;
            }
            let mut local = Vec::with_capacity(recombined.len());
            for arc in recombined {
                let mut child_nodes = self.arena.collect_chain(arc.alt_node);
                let branch_limit = child_nodes.len();
                child_nodes.extend_from_slice(&best.nodes[index + 1..]);
                let prefix_key = nodes_prefix_key(&self.arena, &child_nodes);
                let child = KBestDecodedItem {
                    score_q16: best.score_q16.saturating_sub(arc.score_gap),
                    octagram_score_q16: best.octagram_score_q16.saturating_sub(arc.octagram_gap),
                    flags: best.flags,
                    nodes: child_nodes,
                    branch_limit,
                    deviation_depth: best.deviation_depth.saturating_add(1),
                    prefix_key,
                };
                heap.push(child.clone());
                local.push(child);
            }
            local.sort_by(|left, right| right.cmp(left));
            local.truncate(K_BEST_FORK_ALTERNATIVES_PER_BRANCH);
            branch_alternatives.push(local);
        }
        branch_alternatives.sort_by(|left, right| match (left.first(), right.first()) {
            (Some(left), Some(right)) => right.cmp(left),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        });
        for rank in 0..K_BEST_FORK_ALTERNATIVES_PER_BRANCH {
            if forks_emitted >= fork_quota
                || sink.is_full()
                || sink.candidates.len() >= shallow_quota
            {
                break;
            }
            for group in &branch_alternatives {
                if forks_emitted >= fork_quota
                    || sink.is_full()
                    || sink.candidates.len() >= shallow_quota
                {
                    break;
                }
                let Some(item) = group.get(rank) else {
                    continue;
                };
                let text = self.arena.chain_full_text(&item.nodes);
                if sink.emit(item, text, edges_by_start, scoring) {
                    forks_emitted += 1;
                }
            }
        }
        // Keep one terminal candidate from other segmentation shapes, then one
        // from other opening-word groups, before score-greedy filling.
        structural_items.sort_by(|left, right| right.cmp(left));
        let mut used_edge_counts = vec![best.nodes.len()];
        let mut used_prefixes = vec![best.prefix_key];
        let mut seen_structural_texts: HashSet<String> = HashSet::default();
        let mut structural_emitted = 0usize;
        for item in &structural_items {
            if structural_emitted >= K_BEST_STRUCTURAL_SLOTS / 2
                || sink.is_full()
                || sink.candidates.len() >= shallow_quota
            {
                break;
            }
            let text = self.arena.chain_full_text(&item.nodes);
            if !seen_structural_texts.insert(text.clone()) {
                continue;
            }
            if used_edge_counts.contains(&item.nodes.len()) {
                continue;
            }
            if sink.emit(item, text, edges_by_start, scoring) {
                structural_emitted += 1;
            }
            used_edge_counts.push(item.nodes.len());
            used_prefixes.push(item.prefix_key);
        }
        let mut seen_prefix_texts: HashSet<String> = HashSet::default();
        for item in &structural_items {
            if structural_emitted >= K_BEST_STRUCTURAL_SLOTS
                || sink.is_full()
                || sink.candidates.len() >= shallow_quota
            {
                break;
            }
            let text = self.arena.chain_full_text(&item.nodes);
            if !seen_prefix_texts.insert(text.clone()) {
                continue;
            }
            let prefix = item.prefix_key;
            if used_prefixes.contains(&prefix)
                || (prefix == best.prefix_key && item.nodes.len() == best.nodes.len())
            {
                continue;
            }
            if sink.emit(item, text, edges_by_start, scoring) {
                structural_emitted += 1;
            }
            used_prefixes.push(prefix);
        }

        // Single-deviation paths (depth <= 1) are admitted before deeper
        // combinations. A bounded deep reserve still lets multi-point
        // recoveries compete after the one-branch alternatives.
        while sink.candidates.len() < shallow_quota && !sink.is_full() {
            let Some(item) = heap.pop() else {
                break;
            };
            if is_cancelled(cancellation) {
                return None;
            }
            pops += 1;
            if pops > max_pops {
                break;
            }
            if item.deviation_depth == 0 {
                push_recombined_children(&self.arena, &item, &mut heap);
            } else {
                push_recombined_children(&self.arena, &item, &mut deep_heap);
            }
            let text = self.arena.chain_full_text(&item.nodes);
            if sink.seen_texts.contains(&text) {
                continue;
            }
            if sink.is_similar_variant(&text) {
                deferred.push(item);
                continue;
            }
            if sink.emit(&item, text, edges_by_start, scoring) {
                consecutive_deferred = 0;
            }
        }
        // Once the shallow quota is full, remaining single-deviation paths and
        // deeper combinations compete purely by score so a low-ranked shallow
        // recovery is not hidden behind lower-scoring deep descendants.
        while !sink.is_full() {
            let take_shallow = match (heap.peek(), deep_heap.peek()) {
                (Some(shallow), Some(deep)) => shallow >= deep,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            let Some(item) = (if take_shallow {
                heap.pop()
            } else {
                deep_heap.pop()
            }) else {
                break;
            };
            if is_cancelled(cancellation) {
                return None;
            }
            pops += 1;
            if pops > max_pops {
                break;
            }
            if item.deviation_depth == 0 {
                push_recombined_children(&self.arena, &item, &mut heap);
            } else {
                push_recombined_children(&self.arena, &item, &mut deep_heap);
            }
            let text = self.arena.chain_full_text(&item.nodes);
            if sink.seen_texts.contains(&text) {
                continue;
            }
            if sink.is_similar_variant(&text) {
                deferred.push(item);
                consecutive_deferred += 1;
                if consecutive_deferred >= K_BEST_DEFERRED_FLUSH_THRESHOLD {
                    break;
                }
                continue;
            }
            if sink.emit(&item, text, edges_by_start, scoring) {
                consecutive_deferred = 0;
            }
        }
        if !sink.is_full() && !deferred.is_empty() {
            deferred.sort_by(|left, right| right.cmp(left));
            for item in deferred {
                if is_cancelled(cancellation) {
                    return None;
                }
                if sink.is_full() {
                    break;
                }
                let text = self.arena.chain_full_text(&item.nodes);
                sink.emit(&item, text, edges_by_start, scoring);
            }
        }
        for item in reserved_embedded {
            if is_cancelled(cancellation) {
                return None;
            }
            if sink.candidates.len() >= candidate_limit {
                break;
            }
            let text = self.arena.chain_full_text(&item.nodes);
            sink.emit(&item, text, edges_by_start, scoring);
        }
        Some(sink.candidates)
    }
}

const K_BEST_FORK_SLOT_PERCENT: usize = 60;
const K_BEST_DEEP_RESERVE_SLOTS: usize = 8;
const K_BEST_STRUCTURAL_SLOTS: usize = 6;
const K_BEST_FORK_ALTERNATIVES_PER_BRANCH: usize = 2;
const K_BEST_POPS_PER_CANDIDATE: usize = 32;
const K_BEST_MIN_POPS: usize = 128;
const K_BEST_SIMILAR_PREFIX_PERCENT: usize = 75;
const K_BEST_MAX_SIMILAR_PREFIX_VARIANTS: usize = 4;
const K_BEST_MAX_SAME_TAIL_VARIANTS: usize = 12;
const K_BEST_SIMILAR_TAIL_CHARS: usize = 2;
const K_BEST_DEFERRED_FLUSH_THRESHOLD: usize = 64;

struct EmittedProfile {
    text: String,
    trailing: String,
}

struct DecodedCandidateSink<'a> {
    arena: &'a PathArena,
    dictionary: &'a MemoryDictionary,
    code: &'a str,
    consumed_code_len: u16,
    max_correction_words: usize,
    reserved_embedded_len: usize,
    candidate_limit: usize,
    regular_limit: usize,
    candidates: Vec<RankedEntry>,
    seen_texts: HashSet<String>,
    correction_words: usize,
    correction_first_words: HashMap<String, usize>,
    correction_slots: HashMap<(String, Option<(usize, usize)>), usize>,
    embedded_emitted: usize,
    profiles: Vec<EmittedProfile>,
}

impl DecodedCandidateSink<'_> {
    fn is_full(&self) -> bool {
        self.candidates.len() >= self.candidate_limit
            || self.candidates.len().saturating_sub(self.embedded_emitted) >= self.regular_limit
    }

    fn is_similar_variant(&self, text: &str) -> bool {
        let length = text.chars().count();
        let trailing = trailing_chars(text, K_BEST_SIMILAR_TAIL_CHARS);
        let mut similar_prefix = 0usize;
        let mut same_tail = 0usize;
        for profile in &self.profiles {
            if profile.trailing == trailing {
                same_tail += 1;
            }
            let other_length = profile.text.chars().count();
            let max_length = length.max(other_length);
            if max_length > 0
                && common_prefix_chars(text, &profile.text) * 100
                    > max_length * K_BEST_SIMILAR_PREFIX_PERCENT
            {
                similar_prefix += 1;
            }
        }
        similar_prefix >= K_BEST_MAX_SIMILAR_PREFIX_VARIANTS
            || same_tail >= K_BEST_MAX_SAME_TAIL_VARIANTS
    }

    fn emit<'edge, 'scoring>(
        &mut self,
        item: &KBestDecodedItem,
        text: String,
        edges_by_start: &[Vec<BeamEdge<'edge>>],
        scoring: &BeamScoringContext<'scoring>,
    ) -> bool {
        if self.seen_texts.contains(&text) {
            return false;
        }
        let is_correction_word =
            item.flags.correction_edits > 0 && !yivacy_types::is_single_candidate_char(&text);
        if is_correction_word {
            if self.correction_words >= self.max_correction_words {
                return false;
            }
            let first_word = self
                .arena
                .chain_first_word(&item.nodes)
                .unwrap_or("")
                .to_owned();
            let edit_span = self
                .arena
                .chain_first_correction_span(&item.nodes, edges_by_start);
            let first_word_slots = self
                .correction_first_words
                .get(&first_word)
                .copied()
                .unwrap_or(0);
            let slot_key = (first_word.clone(), edit_span);
            let slot_count = self.correction_slots.get(&slot_key).copied().unwrap_or(0);
            if first_word_slots >= decoder_defaults::MAX_CORRECTION_CANDIDATES_PER_FIRST_WORD
                || slot_count >= decoder_defaults::MAX_CORRECTION_CANDIDATES_PER_EDIT_POSITION
            {
                return false;
            }
            *self.correction_first_words.entry(first_word).or_default() += 1;
            *self.correction_slots.entry(slot_key).or_default() += 1;
            self.correction_words += 1;
        }
        // Quota-rejected paths must not mask another path to the same text.
        self.seen_texts.insert(text.clone());
        let counts_toward_embedded = item.flags.has_reservable_embedded_ascii
            && item.flags.correction_edits == 0
            && self.embedded_emitted < self.reserved_embedded_len;
        self.embedded_emitted += usize::from(counts_toward_embedded);
        self.profiles.push(EmittedProfile {
            text: text.clone(),
            trailing: trailing_chars(&text, K_BEST_SIMILAR_TAIL_CHARS),
        });
        self.candidates.push(build_decoded_candidate(
            self.arena,
            item,
            text,
            self.candidates.len(),
            self.consumed_code_len,
            self.code,
            self.dictionary,
            edges_by_start,
            scoring,
        ));
        true
    }
}

fn common_prefix_chars(left: &str, right: &str) -> usize {
    left.chars()
        .zip(right.chars())
        .take_while(|(left, right)| left == right)
        .count()
}

fn trailing_chars(text: &str, limit: usize) -> String {
    let mut chars: Vec<char> = text.chars().rev().take(limit).collect();
    chars.reverse();
    chars.into_iter().collect()
}

fn push_recombined_children(
    arena: &PathArena,
    item: &KBestDecodedItem,
    target: &mut BinaryHeap<KBestDecodedItem>,
) {
    for index in 0..item.branch_limit {
        let recombined = arena.recombined(item.nodes[index]);
        if recombined.is_empty() {
            continue;
        }
        for arc in recombined {
            let mut child_nodes = arena.collect_chain(arc.alt_node);
            let branch_limit = child_nodes.len();
            child_nodes.extend_from_slice(&item.nodes[index + 1..]);
            let prefix_key = nodes_prefix_key(arena, &child_nodes);
            target.push(KBestDecodedItem {
                score_q16: item.score_q16.saturating_sub(arc.score_gap),
                octagram_score_q16: item.octagram_score_q16.saturating_sub(arc.octagram_gap),
                flags: item.flags,
                nodes: child_nodes,
                branch_limit,
                deviation_depth: item.deviation_depth.saturating_add(1),
                prefix_key,
            });
        }
    }
}

fn nodes_prefix_key(arena: &PathArena, nodes: &[u32]) -> [u32; 3] {
    let mut key = [0u32; 3];
    for (slot, &node) in key.iter_mut().zip(nodes.iter()) {
        *slot = arena.node_word_id(node);
    }
    key
}

#[allow(clippy::too_many_arguments)]
fn build_decoded_candidate(
    arena: &PathArena,
    item: &KBestDecodedItem,
    text: String,
    index: usize,
    consumed_code_len: u16,
    code: &str,
    dictionary: &MemoryDictionary,
    edges_by_start: &[Vec<BeamEdge<'_>>],
    scoring: &BeamScoringContext<'_>,
) -> RankedEntry {
    let token_path = arena.chain_learning_tokens(&item.nodes, dictionary, edges_by_start);
    let permanent_user_entry = item.flags.correction_edits == 0
        && candidate_has_permanent_user_entry(scoring.user_context, code, &text, &token_path);
    let match_kind = if item.flags.ends_with_partial {
        CandidateMatchKind::PrefixCompletion
    } else if item.flags.abbreviation_used {
        CandidateMatchKind::Abbreviation
    } else {
        CandidateMatchKind::FullSpelling
    };
    let annotation = arena.chain_first_annotation(&item.nodes);
    RankedEntry::decoded(
        Candidate {
            id: (index as u32).saturating_add(1),
            text,
            consumed_code_len,
            code: code.to_owned(),
            source: CandidateSource::Dictionary,
            score_q16: item
                .score_q16
                .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            attributes: {
                let mut attributes = candidate_attributes(
                    item.octagram_score_q16
                        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
                    permanent_user_entry,
                    item.flags.abbreviation_used,
                );
                if item.flags.correction_edits > 0 {
                    attributes.insert(0, CandidateAttribute::Correction);
                }
                attributes
            },
            annotation,
        },
        match_kind,
        token_path,
        item.flags.uses_penalized_embedded_literal,
        item.flags.has_reservable_embedded_ascii,
    )
}

#[derive(Clone, Eq, PartialEq)]
struct KBestDecodedItem {
    score_q16: i64,
    octagram_score_q16: i64,
    flags: PathFlags,
    nodes: Vec<u32>,
    branch_limit: usize,
    deviation_depth: u8,
    prefix_key: [u32; 3],
}

impl Ord for KBestDecodedItem {
    fn cmp(&self, other: &Self) -> Ordering {
        self.score_q16
            .cmp(&other.score_q16)
            .then_with(|| {
                other
                    .flags
                    .correction_edits
                    .cmp(&self.flags.correction_edits)
            })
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
            && !is_exact_fuzzy_edge(&edge)
            && (!edge.ends_input_with_reading(code_len) || edge.is_abbreviation)
        {
            continue;
        }
        if edge.is_search_edge(code_len) {
            let start = edge.start;
            edges_by_start[start].push(plain_beam_edge(edge, false));
        }
    }
    if max_correction_edits > 0 {
        let weight_scale = DictionaryWeightScale::new(dictionary);
        let mut full_spelling_ends = vec![Vec::new(); code_len];
        for (start, ordinary) in edges_by_start.iter().enumerate() {
            for item in ordinary {
                let edge = &item.edge;
                if is_zero_penalty_full_spelling_edge(edge)
                    && edge_reading_is_pure_pinyin(dictionary, edge)
                {
                    full_spelling_ends[start].push(edge.end);
                }
            }
        }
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
