//! Beam position expansion, start-word diversification, and reserve policies.

use super::cache::BeamPrefixSnapshot;
use super::edge_ranking::{
    BeamRankCache, EdgeRankRequest, RankEdgeScratch, edge_can_reach_floor,
    rank_edge_entries_with_mode,
};
use super::edges::prepare_learned_metadata;
use super::learned::{BeamEdge, PreparedBeamEdgeData};
use super::path::{BeamPathReserve, EdgeTokenRef, PartialPath};
use super::timings::BeamStageTimings;
use super::{BeamDecodeEnv, BeamLattice, BeamSearchSettings, DecodeScratch};
use crate::analysis::{SegmentEdge, SegmentationAnalysis};
use crate::defaults::decoder_defaults;
use crate::scoring::{BeamScoreCache, BeamScoringContext, PathScoringContext, PreparedEntryCache};
use rustc_hash::FxHashMap as HashMap;
use std::sync::Arc;
use yivacy_lm::OctagramContextCache;
use yivacy_types::is_cancelled;

pub(super) fn beam_path_reserve(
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

pub(super) fn class_floors(
    target: &[PartialPath],
    effective_beam: usize,
    reserve: usize,
    is_protected: impl Fn(&PartialPath) -> bool,
) -> (Option<i64>, Option<i64>) {
    let overall_floor = target
        .iter()
        .rev()
        .find(|item| !item.is_reservable_embedded_ascii())
        .map(|item| item.score_q16);
    let mut protected_count = 0usize;
    let mut unprotected_count = 0usize;
    let mut unprotected_last = None;
    for item in target
        .iter()
        .filter(|item| !item.is_reservable_embedded_ascii())
    {
        if is_protected(item) {
            protected_count += 1;
        } else {
            unprotected_count += 1;
            unprotected_last = Some(item.score_q16);
        }
    }
    let unprotected_cap = effective_beam.saturating_sub(reserve);
    let protected_floor = (protected_count >= reserve)
        .then_some(overall_floor)
        .flatten();
    let unprotected_floor = if unprotected_count >= unprotected_cap && unprotected_count > 0 {
        unprotected_last
    } else {
        overall_floor
    };
    (protected_floor, unprotected_floor)
}

pub(super) struct StartDiversification {
    pub(super) positions: Vec<bool>,
    pub(super) beam_width: usize,
    pub(super) reserve: BeamPathReserve,
}

impl StartDiversification {
    pub(super) fn for_decode(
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

impl BeamLattice {
    #[expect(
        clippy::too_many_arguments,
        reason = "hot-path beam expansion avoids allocating a parameter bundle"
    )]
    #[expect(
        clippy::type_complexity,
        reason = "return tuple carries transient expansion buffers without newtype overhead"
    )]
    pub(super) fn expand_positions<'cache, 'user, 'data, const PRUNE: bool>(
        &mut self,
        env: BeamDecodeEnv<'_, 'cache, 'user>,
        edges_by_start: &[Vec<BeamEdge<'user>>],
        min_suffix_edits: &[u8],
        prepared_entries: &'data mut PreparedEntryCache,
        previous_beam_cache: Option<&BeamPrefixSnapshot>,
        horizon: usize,
        octagram_contexts: &'data mut OctagramContextCache,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut BeamStageTimings,
    ) -> Option<(Vec<Arc<[PartialPath]>>, Vec<usize>, Vec<usize>)>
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
            score_cache: BeamScoreCache::new(
                octagram_contexts,
                env.settings.user_context_weight_percent(),
            ),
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
                finalized_beams[position] = Arc::clone(&prev.finalized_beams[position]);
                arena_len_before_pos[position] = prev.arena_len_before_pos[position];
                word_pool_len_before_pos[position] = prev.word_pool_len_before_pos[position];
                let search_edges = &edges_by_start[position];
                if prev.edges_by_start[position].max_end < horizon
                    || finalized_beams[position].is_empty()
                    || !search_edges.iter().any(|search_edge| {
                        search_edge.edge.end >= horizon
                            && min_suffix_edits[search_edge.edge.end] <= self.max_correction_edits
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
                    min_suffix_edits,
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
                crate::measure_stage!(timings, expand_prune_ns, {
                    self.prune_if_pending(position);
                });
            }
            arena_len_before_pos[position] = self.arena.len();
            word_pool_len_before_pos[position] = self.arena.word_pool_len();
            let current: Arc<[PartialPath]> = Arc::from(std::mem::take(&mut self.beams[position]));
            finalized_beams[position] = Arc::clone(&current);
            scratch.rank_cache.begin_position();
            if current.is_empty() || min_suffix_edits[position] > self.max_correction_edits {
                continue;
            }
            self.expand_position_paths::<PRUNE>(
                env,
                position,
                code_len,
                0,
                min_suffix_edits,
                &current,
                search_edges,
                &mut scratch,
                timings,
            )?;
        }
        // Forward edges finish appending before a position is read. The terminal
        // position needs the same prune before results are collected.
        if self.pending_prune[code_len] {
            crate::measure_stage!(timings, expand_prune_ns, {
                self.prune_if_pending(code_len);
            });
        }
        Some((
            finalized_beams,
            arena_len_before_pos,
            word_pool_len_before_pos,
        ))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "hot-path position expansion passes mutable scratch slices directly"
    )]
    fn expand_position_paths<'cache, 'user, 'data, const PRUNE: bool>(
        &mut self,
        env: BeamDecodeEnv<'_, 'cache, 'user>,
        position: usize,
        code_len: usize,
        min_edge_end: usize,
        min_suffix_edits: &[u8],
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
        crate::measure_stage!(timings, prepare_ns, {
            prepared_edges.reserve(search_edges.len());
            for search_edge in search_edges {
                if is_cancelled(env.cancellation) {
                    return None;
                }
                if search_edge.edge.end < min_edge_end
                    || min_suffix_edits[search_edge.edge.end] > self.max_correction_edits
                {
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
                    env.scoring.user_context,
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
                    .saturating_add(min_suffix_edits[search_edge.edge.end])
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
                        let is_embedded_ascii = path_has_embedded
                            || (search_edge.edge.reserve_embedded_ascii && edge_has_ascii);
                        if let Some(floor) =
                            self.score_floor(search_edge.edge.end, is_correction, is_embedded_ascii)
                        {
                            let prior_word_is_ascii =
                                path.edge_count > 0 && path_ctx.last_word.is_ascii();
                            let reachable = crate::measure_stage!(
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
                    crate::measure_stage!(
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
        crate::measure_stage!(timings, expand_prune_ns, {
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
                if self
                    .score_floor(end, is_correction, is_embedded_ascii)
                    .is_some_and(|floor| scored.scores.0 < floor)
                {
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
