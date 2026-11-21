//! Ranked dictionary buckets and bounded beam-entry selection.

use super::super::learned::BeamEdgeView;
use super::super::octagram::{OctagramScoringContextKey, PreparedOctagramContext};
use super::super::scoring::{
    segment_boundary_penalty_q16, BeamEntry, BeamModelSettings, BeamScoreCache, BeamScoringContext,
    EntryScoreParts, ExtensionScoreInput, HistoryRankKey, ScoredPathContext,
};
use super::path::PartialPath;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_rules::DecoderParameters;
use yivacy_types::{is_cancelled, retain_top_sorted};

#[derive(Clone, Copy)]
pub(in super::super) struct RelativeScoredBeamEntry<'a> {
    pub(in super::super) entry: BeamEntry<'a>,
    pub(in super::super) parts: EntryScoreParts,
}

#[derive(Hash, Eq, PartialEq)]
pub(in super::super) struct BeamRankCacheKey {
    dictionary_bucket_identity: usize,
    learned_bucket_identity: Option<usize>,
    ends_input: bool,
    penalize_embedded_ascii: bool,
    octagram_suffix: Option<OctagramScoringContextKey>,
    user_history: Option<HistoryRankKey>,
}

pub(super) struct CachedBucketRank<'a> {
    entries: Vec<RelativeScoredBeamEntry<'a>>,
    minimum_relative_prefix: i64,
    maximum_relative_prefix: i64,
    minimum_relative_total: i64,
    maximum_relative_total: i64,
}

#[derive(Hash, Eq, PartialEq)]
struct UserBucketCacheKey {
    dictionary_bucket_identity: usize,
    learned_bucket_identity: Option<usize>,
    history: HistoryRankKey,
    weight_percent: u8,
}

#[derive(Default)]
pub(in super::super) struct BeamRankCache<'a> {
    buckets: HashMap<BeamRankCacheKey, CachedBucketRank<'a>>,
    text_groups: HashMap<(usize, Option<usize>), PreparedTextGroups>,
    user_buckets: HashMap<UserBucketCacheKey, Arc<[i32]>>,
    pub(in super::super) user_bucket_rows: usize,
}

impl BeamRankCache<'_> {
    pub(in super::super) fn begin_position(&mut self) {
        self.buckets.clear();
        self.user_buckets.clear();
        self.user_bucket_rows = 0;
    }

    pub(in super::super) fn user_bucket_scores(
        &mut self,
        scoring: &BeamScoringContext<'_>,
        path: &PartialPath,
        edge: BeamEdgeView<'_, '_, '_>,
        settings: &BeamModelSettings,
        score_cache: &mut BeamScoreCache,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Option<Arc<[i32]>>> {
        let Some(model) = scoring.user_context else {
            return Some(None);
        };
        let history = scoring.history_snapshot(path)?;
        let weight_percent = settings.user_context_weight_percent();
        let key = UserBucketCacheKey {
            dictionary_bucket_identity: edge.dictionary_bucket_identity(),
            learned_bucket_identity: edge.learned_bucket_identity(),
            history: history.rank_key(model),
            weight_percent,
        };
        if let Some(scores) = self.user_buckets.get(&key) {
            return Some(Some(Arc::clone(scores)));
        }
        let row_count = edge.row_count();
        if row_count
            > settings
                .parameters
                .cache
                .max_user_bucket_rows
                .saturating_sub(self.user_bucket_rows)
        {
            return Some(None);
        }
        let mut scores = Vec::with_capacity(row_count);
        for (entry, metadata) in edge.prepared_entries() {
            if is_cancelled(cancellation) {
                return None;
            }
            scores.push(score_cache.user_score_q16_prepared(
                model,
                history,
                entry,
                weight_percent,
                metadata,
            ));
        }
        let scores: Arc<[i32]> = scores.into();
        self.user_bucket_rows += row_count;
        self.user_buckets.insert(key, Arc::clone(&scores));
        Some(Some(scores))
    }

    fn text_groups_for<'edge>(
        &mut self,
        edge: BeamEdgeView<'_, '_, '_>,
        all_parts: &[RelativeScoredBeamEntry<'edge>],
        text_indices: &mut HashMap<&'edge str, usize>,
    ) -> &PreparedTextGroups {
        self.text_groups
            .entry((
                edge.dictionary_bucket_identity(),
                edge.learned_bucket_identity(),
            ))
            .or_insert_with(|| PreparedTextGroups::new(all_parts, text_indices))
    }
}

pub(in super::super) struct PreparedTextGroups {
    pub(in super::super) unique_rows: Vec<usize>,
    pub(in super::super) duplicates: Vec<(usize, usize)>,
}

impl PreparedTextGroups {
    pub(in super::super) fn new<'a>(
        rows: &[RelativeScoredBeamEntry<'a>],
        text_indices: &mut HashMap<&'a str, usize>,
    ) -> Self {
        text_indices.clear();
        let mut groups = Self {
            unique_rows: Vec::with_capacity(rows.len()),
            duplicates: Vec::new(),
        };
        for (row_index, row) in rows.iter().enumerate() {
            if let Some(&group_index) = text_indices.get(row.entry.text()) {
                groups.duplicates.push((row_index, group_index));
            } else {
                text_indices.insert(row.entry.text(), groups.unique_rows.len());
                groups.unique_rows.push(row_index);
            }
        }
        groups
    }

    pub(in super::super) fn select_relative<'a>(
        &self,
        rows: &[RelativeScoredBeamEntry<'a>],
        selected: &mut Vec<RelativeScoredBeamEntry<'a>>,
    ) {
        selected.clear();
        selected.extend(self.unique_rows.iter().map(|&index| rows[index]));
        for &(row_index, group_index) in &self.duplicates {
            if rows[row_index].parts.relative_delta() > selected[group_index].parts.relative_delta()
            {
                selected[group_index] = rows[row_index];
            }
        }
    }

    pub(in super::super) fn select_scored<'a>(
        &self,
        rows: &[RelativeScoredBeamEntry<'a>],
        path: &PartialPath,
        selected: &mut Vec<ScoredBeamEntry<'a>>,
    ) {
        selected.clear();
        selected.extend(self.unique_rows.iter().map(|&index| ScoredBeamEntry {
            entry: rows[index].entry,
            scores: rows[index].parts.scores(path),
        }));
        for &(row_index, group_index) in &self.duplicates {
            let row = rows[row_index];
            let scores = row.parts.scores(path);
            if scores.0 > selected[group_index].scores.0 {
                selected[group_index] = ScoredBeamEntry {
                    entry: row.entry,
                    scores,
                };
            }
        }
    }
}

pub(in super::super) struct ScoredBeamEntry<'a> {
    pub(in super::super) entry: BeamEntry<'a>,
    pub(in super::super) scores: (i32, i32, i32),
}

pub(in super::super) struct RankEdgeScratch<'edge> {
    ranked_entries: Vec<ScoredBeamEntry<'edge>>,
    all_parts: Vec<RelativeScoredBeamEntry<'edge>>,
    relative_entries: Vec<RelativeScoredBeamEntry<'edge>>,
    text_indices: HashMap<&'edge str, usize>,
}

impl<'edge> RankEdgeScratch<'edge> {
    pub(in super::super) fn new() -> Self {
        let max_entries = DecoderParameters::DEFAULT.max_edge_entries;
        Self {
            ranked_entries: Vec::with_capacity(max_entries),
            all_parts: Vec::new(),
            relative_entries: Vec::with_capacity(max_entries),
            text_indices: HashMap::with_capacity(max_entries * 2),
        }
    }

    pub(super) fn drain_ranked(&mut self) -> std::vec::Drain<'_, ScoredBeamEntry<'edge>> {
        self.ranked_entries.drain(..)
    }

    #[cfg(test)]
    pub(in super::super) fn ranked_entries(&self) -> &[ScoredBeamEntry<'edge>] {
        &self.ranked_entries
    }
}

pub(in super::super) struct EdgeRankRequest<'a, 'edge, 'dictionary, 'user> {
    pub(in super::super) scoring: &'a BeamScoringContext<'a>,
    pub(in super::super) path: &'a PartialPath,
    pub(in super::super) edge: BeamEdgeView<'edge, 'dictionary, 'user>,
    pub(in super::super) ends_input: bool,
    pub(in super::super) settings: &'a BeamModelSettings,
    pub(in super::super) prepared_context: Option<&'a PreparedOctagramContext>,
}

fn extend_ranked_entries_from_cache<'edge>(
    cached: &CachedBucketRank<'edge>,
    path: &PartialPath,
    edge: BeamEdgeView<'_, '_, '_>,
    settings: &BeamModelSettings,
    ranked_entries: &mut Vec<ScoredBeamEntry<'edge>>,
) -> bool {
    let boundary_penalty = segment_boundary_penalty_q16(path.edge_count(), settings);
    let edge_penalty = edge.edge().penalty_q16;
    let (minimum_prefix, maximum_prefix) = cached_bucket_prefix_bounds(
        cached.minimum_relative_prefix,
        cached.maximum_relative_prefix,
        cached.minimum_relative_total,
        cached.maximum_relative_total,
        boundary_penalty,
        edge_penalty,
    );
    if !relative_rank_is_exact(path.score_q16, minimum_prefix, maximum_prefix) {
        return false;
    }
    ranked_entries.extend(cached.entries.iter().map(|entry| {
        ScoredBeamEntry {
            entry: entry.entry,
            scores: entry
                .parts
                .with_penalties(boundary_penalty, edge_penalty)
                .scores(path),
        }
    }));
    true
}

pub(in super::super) fn beam_rank_cache_key(
    scoring: &BeamScoringContext<'_>,
    path: &PartialPath,
    edge: BeamEdgeView<'_, '_, '_>,
    ends_input: bool,
    prepared_context: Option<&PreparedOctagramContext>,
) -> Option<BeamRankCacheKey> {
    let user_history = if let Some(model) = scoring.user_context {
        let key = scoring.history_snapshot(path)?.rank_key(model);
        key.window?;
        Some(key)
    } else {
        None
    };
    Some(BeamRankCacheKey {
        dictionary_bucket_identity: edge.dictionary_bucket_identity(),
        learned_bucket_identity: edge.learned_bucket_identity(),
        ends_input,
        penalize_embedded_ascii: edge.edge().penalize_embedded_ascii,
        octagram_suffix: prepared_context.map(PreparedOctagramContext::scoring_suffix_key),
        user_history,
    })
}

fn relative_scored_entry_order(
    left: &RelativeScoredBeamEntry<'_>,
    right: &RelativeScoredBeamEntry<'_>,
) -> Ordering {
    right
        .parts
        .relative_delta()
        .cmp(&left.parts.relative_delta())
        .then_with(|| left.entry.text().cmp(right.entry.text()))
        .then_with(|| left.entry.code().cmp(right.entry.code()))
}

pub(in super::super) fn relative_rank_is_exact(
    path_score: i32,
    minimum_prefix: i64,
    maximum_prefix: i64,
) -> bool {
    let lowest = i64::from(path_score) + minimum_prefix;
    let highest = i64::from(path_score) + maximum_prefix;
    lowest >= i64::from(i32::MIN) && highest <= i64::from(i32::MAX)
}

pub(in super::super) fn cached_bucket_prefix_bounds(
    minimum_relative_prefix: i64,
    maximum_relative_prefix: i64,
    minimum_relative_total: i64,
    maximum_relative_total: i64,
    boundary_penalty: i32,
    edge_penalty: i32,
) -> (i64, i64) {
    let after_boundary_minimum = minimum_relative_total - i64::from(boundary_penalty);
    let after_boundary_maximum = maximum_relative_total - i64::from(boundary_penalty);
    let after_edge_minimum = after_boundary_minimum - i64::from(edge_penalty);
    let after_edge_maximum = after_boundary_maximum - i64::from(edge_penalty);
    (
        minimum_relative_prefix
            .min(after_boundary_minimum)
            .min(after_edge_minimum),
        maximum_relative_prefix
            .max(after_boundary_maximum)
            .max(after_edge_maximum),
    )
}

#[derive(Clone, Copy, Default)]
pub(in super::super) struct BucketRankStatus {
    #[cfg(test)]
    pub(in super::super) cache_eligible: bool,
    pub(in super::super) cache_hit: bool,
    pub(in super::super) saturation_fallback: bool,
    pub(in super::super) scanned_rows: usize,
}

pub(in super::super) fn rank_edge_entries<'edge, 'dictionary, 'user>(
    request: &EdgeRankRequest<'_, 'edge, 'dictionary, 'user>,
    score_cache: &mut BeamScoreCache,
    rank_cache: &mut BeamRankCache<'edge>,
    scratch: &mut RankEdgeScratch<'edge>,
    cancellation: Option<&AtomicBool>,
) -> Option<BucketRankStatus>
where
    'dictionary: 'edge,
    'user: 'edge,
{
    let EdgeRankRequest {
        scoring,
        path,
        edge,
        ends_input,
        settings,
        prepared_context,
    } = *request;
    let RankEdgeScratch {
        ranked_entries,
        all_parts,
        relative_entries,
        text_indices,
    } = scratch;
    ranked_entries.clear();
    let key = beam_rank_cache_key(scoring, path, edge, ends_input, prepared_context);
    let mut status = BucketRankStatus {
        #[cfg(test)]
        cache_eligible: key.is_some(),
        ..BucketRankStatus::default()
    };
    if let Some(key) = key.as_ref() {
        if let Some(cached) = rank_cache.buckets.get(key) {
            status.cache_hit = true;
            if extend_ranked_entries_from_cache(cached, path, edge, settings, ranked_entries) {
                return Some(status);
            }
            status.saturation_fallback = true;
        }
    }
    let user_bucket_scores =
        rank_cache.user_bucket_scores(scoring, path, edge, settings, score_cache, cancellation)?;
    let mut user_scores = user_bucket_scores
        .as_deref()
        .map(|scores| scores.iter().copied());
    let constant_octagram_q16 =
        scoring.constant_octagram_score_q16(path, ends_input, settings, prepared_context);
    let is_octagram_sentence_start = scoring.octagram.is_some()
        && !scoring.has_initial_octagram_context()
        && path.edge_count() == 0;
    let max_entries = if is_octagram_sentence_start {
        settings
            .parameters
            .decoder
            .octagram_start_edge_entries
            .max(settings.parameters.decoder.max_edge_entries)
    } else {
        settings.parameters.decoder.max_edge_entries
    };
    let boundary_penalty = segment_boundary_penalty_q16(path.edge_count(), settings);
    let edge_penalty = edge.edge().penalty_q16;
    let embedded_literal_penalty_q16 = if edge.edge().penalize_embedded_ascii {
        settings.parameters.ranking.embedded_literal_penalty_q16
    } else {
        0
    };
    let total_rows = edge.row_count();
    let early_stop_tail = match (
        constant_octagram_q16,
        scoring.user_context.is_none(),
        edge.beam_edge.learned_bucket.is_none(),
        edge.dictionary_sorted_by_static_score(),
        embedded_literal_penalty_q16 == 0,
        total_rows > max_entries,
    ) {
        (Some(octagram), true, true, true, true, true) => {
            edge.last_dictionary_base_score()
                .map(|base| EntryScoreParts {
                    base,
                    user: 0,
                    octagram,
                    boundary_penalty,
                    edge_penalty,
                })
        }
        _ => None,
    };
    all_parts.clear();
    let reserve_rows = if early_stop_tail.is_some() {
        max_entries
    } else {
        total_rows
    };
    all_parts.reserve(reserve_rows.saturating_sub(all_parts.len()));
    let mut minimum_relative_prefix = 0_i64;
    let mut maximum_relative_prefix = 0_i64;
    let mut minimum_relative_total = 0_i64;
    let mut maximum_relative_total = 0_i64;
    for (entry, metadata) in edge.prepared_entries() {
        if is_cancelled(cancellation) {
            return None;
        }
        let input = ExtensionScoreInput {
            entry,
            ends_input,
            settings,
            edge_penalty_q16: edge_penalty,
            embedded_literal_penalty_q16,
            prepared_context,
            prepared_entry: metadata,
            prepared_user_score: user_scores.as_mut().and_then(Iterator::next),
            prepared_octagram_score: constant_octagram_q16,
        };
        let parts = scoring.extension_score_parts_q16(path, &input, Some(&mut *score_cache));
        let (minimum, maximum, total) = parts.relative_prefix_bounds();
        minimum_relative_prefix = minimum_relative_prefix.min(minimum);
        maximum_relative_prefix = maximum_relative_prefix.max(maximum);
        minimum_relative_total = minimum_relative_total.min(total);
        maximum_relative_total = maximum_relative_total.max(total);
        all_parts.push(RelativeScoredBeamEntry { entry, parts });
        if all_parts.len() == max_entries {
            if let Some(tail_parts) = early_stop_tail {
                let (tail_min, tail_max, tail_total) = tail_parts.relative_prefix_bounds();
                let full_min_relative_prefix = minimum_relative_prefix.min(tail_min);
                let full_max_relative_prefix = maximum_relative_prefix.max(tail_max);
                let full_min_relative_total = minimum_relative_total.min(tail_total);
                let full_max_relative_total = maximum_relative_total.max(tail_total);
                let (cand_min_prefix, cand_max_prefix) = cached_bucket_prefix_bounds(
                    full_min_relative_prefix,
                    full_max_relative_prefix,
                    full_min_relative_total,
                    full_max_relative_total,
                    boundary_penalty,
                    edge_penalty,
                );
                if relative_rank_is_exact(path.score_q16, cand_min_prefix, cand_max_prefix) {
                    minimum_relative_prefix = full_min_relative_prefix;
                    maximum_relative_prefix = full_max_relative_prefix;
                    minimum_relative_total = full_min_relative_total;
                    maximum_relative_total = full_max_relative_total;
                    break;
                }
            }
        }
    }
    status.scanned_rows = all_parts.len();

    let (minimum_prefix, maximum_prefix) = cached_bucket_prefix_bounds(
        minimum_relative_prefix,
        maximum_relative_prefix,
        minimum_relative_total,
        maximum_relative_total,
        boundary_penalty,
        edge_penalty,
    );
    let has_unique_texts = edge.beam_edge.learned_bucket.is_none();
    if relative_rank_is_exact(path.score_q16, minimum_prefix, maximum_prefix) {
        let selected = if has_unique_texts {
            retain_top_sorted(all_parts, max_entries, relative_scored_entry_order);
            all_parts
        } else {
            rank_cache
                .text_groups_for(edge, all_parts, text_indices)
                .select_relative(all_parts, relative_entries);
            retain_top_sorted(relative_entries, max_entries, relative_scored_entry_order);
            relative_entries
        };
        if let Some(key) = key {
            if rank_cache.buckets.len() < settings.parameters.cache.max_beam_ranks {
                rank_cache.buckets.insert(
                    key,
                    CachedBucketRank {
                        entries: selected
                            .iter()
                            .map(|entry| RelativeScoredBeamEntry {
                                parts: entry.parts.with_penalties(0, 0),
                                ..*entry
                            })
                            .collect(),
                        minimum_relative_prefix,
                        maximum_relative_prefix,
                        minimum_relative_total,
                        maximum_relative_total,
                    },
                );
            }
        }
        ranked_entries.extend(selected.iter().map(|entry| ScoredBeamEntry {
            entry: entry.entry,
            scores: entry.parts.scores(path),
        }));
    } else {
        status.saturation_fallback = true;
        if has_unique_texts {
            ranked_entries.extend(all_parts.iter().map(|row| ScoredBeamEntry {
                entry: row.entry,
                scores: row.parts.scores(path),
            }));
        } else {
            rank_cache
                .text_groups_for(edge, all_parts, text_indices)
                .select_scored(all_parts, path, ranked_entries);
        }
        retain_top_sorted(ranked_entries, max_entries, scored_entry_order);
    }
    Some(status)
}

fn scored_entry_order(left: &ScoredBeamEntry<'_>, right: &ScoredBeamEntry<'_>) -> Ordering {
    right
        .scores
        .0
        .cmp(&left.scores.0)
        .then_with(|| left.entry.text().cmp(right.entry.text()))
        .then_with(|| left.entry.code().cmp(right.entry.code()))
}
