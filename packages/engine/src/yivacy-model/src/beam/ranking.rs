//! Ranked dictionary buckets and bounded beam-entry selection.

use super::super::learned::BeamEdgeView;
use super::super::octagram::{OctagramScoringContextKey, PreparedOctagramContext};
use super::super::scoring::{
    segment_boundary_penalty_q16, BeamEntry, BeamModelSettings, BeamScoreCache, BeamScoringContext,
    EntryScoreParts, ExtensionScoreInput, HistoryRankKey, ScoredPathContext,
};
use super::path::PathScoringContext;
use rustc_hash::FxHashMap as HashMap;
use std::cmp::Ordering;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_rules::{cache_defaults, decoder_defaults, ranking_defaults};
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
    has_prior_edge: bool,
    prior_word_is_ascii: bool,
    is_correction_edge: bool,
    penalize_embedded_ascii: bool,
    octagram_suffix: Option<OctagramScoringContextKey>,
    user_history: Option<HistoryRankKey>,
}

pub(super) struct CachedBucketRank<'a> {
    entries: Vec<RelativeScoredBeamEntry<'a>>,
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

    pub(in super::super) fn user_bucket_scores<'data, 'dictionary, 'user>(
        &mut self,
        scoring: &BeamScoringContext<'_>,
        path: &PathScoringContext<'_>,
        edge: BeamEdgeView<'_, 'dictionary, 'user>,
        settings: &BeamModelSettings,
        score_cache: &mut BeamScoreCache<'data>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Option<Arc<[i32]>>>
    where
        'dictionary: 'data,
        'user: 'data,
    {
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
        if row_count > cache_defaults::MAX_USER_BUCKET_ROWS.saturating_sub(self.user_bucket_rows) {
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
}

pub(in super::super) struct ScoredBeamEntry<'a> {
    pub(in super::super) entry: BeamEntry<'a>,
    pub(in super::super) scores: (i64, i64, i64),
}

pub(in super::super) struct RankEdgeScratch<'edge> {
    ranked_entries: Vec<ScoredBeamEntry<'edge>>,
    all_parts: Vec<RelativeScoredBeamEntry<'edge>>,
    relative_entries: Vec<RelativeScoredBeamEntry<'edge>>,
    text_indices: HashMap<&'edge str, usize>,
}

impl<'edge> RankEdgeScratch<'edge> {
    pub(in super::super) fn new() -> Self {
        let max_entries = decoder_defaults::MAX_EDGE_ENTRIES;
        Self {
            ranked_entries: Vec::with_capacity(max_entries),
            all_parts: Vec::new(),
            relative_entries: Vec::with_capacity(max_entries),
            text_indices: HashMap::with_capacity_and_hasher(max_entries * 2, Default::default()),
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
    pub(in super::super) path: &'a PathScoringContext<'a>,
    pub(in super::super) edge: BeamEdgeView<'edge, 'dictionary, 'user>,
    pub(in super::super) ends_input: bool,
    pub(in super::super) settings: &'a BeamModelSettings,
    pub(in super::super) prepared_context: Option<&'a PreparedOctagramContext>,
}

fn extend_ranked_entries_from_cache<'edge>(
    cached: &CachedBucketRank<'edge>,
    path: &PathScoringContext<'_>,
    edge: BeamEdgeView<'_, '_, '_>,
    settings: &BeamModelSettings,
    ranked_entries: &mut Vec<ScoredBeamEntry<'edge>>,
) {
    let boundary_penalty = segment_boundary_penalty_q16(path.edge_count(), settings);
    let edge_penalty = edge.edge().penalty_q16;
    ranked_entries.extend(cached.entries.iter().map(|entry| {
        ScoredBeamEntry {
            entry: entry.entry,
            scores: entry
                .parts
                .with_penalties(boundary_penalty, edge_penalty)
                .scores(path),
        }
    }));
}

pub(in super::super) fn beam_rank_cache_key(
    scoring: &BeamScoringContext<'_>,
    path: &PathScoringContext<'_>,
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
        has_prior_edge: path.edge_count() > 0,
        prior_word_is_ascii: path.edge_count() > 0 && path.last_word().is_ascii(),
        is_correction_edge: edge.edge().correction_edits > 0,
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

#[derive(Clone, Copy, Default)]
pub(in super::super) struct BucketRankStatus {
    #[cfg(test)]
    pub(in super::super) cache_eligible: bool,
    pub(in super::super) cache_hit: bool,
    pub(in super::super) scanned_rows: usize,
}

#[derive(Clone, Copy)]
struct EdgeRankParams {
    edge_penalty: i32,
    embedded_literal_penalty_q16: i32,
    constant_octagram_q16: Option<i32>,
    max_entries: usize,
    early_stop_on_limit: bool,
}

impl EdgeRankParams {
    fn new(request: &EdgeRankRequest<'_, '_, '_, '_>) -> Self {
        let EdgeRankRequest {
            scoring,
            path,
            edge,
            ends_input,
            settings,
            prepared_context,
        } = *request;
        let constant_octagram_q16 =
            scoring.constant_octagram_score_q16(path, ends_input, settings, prepared_context);
        let max_entries = resolve_max_edge_entries(scoring, path, settings);
        let edge_penalty = edge.edge().penalty_q16;
        let embedded_literal_penalty_q16 = if edge.edge().penalize_embedded_ascii {
            ranking_defaults::EMBEDDED_LITERAL_PENALTY_Q16
        } else {
            0
        };
        let early_stop_on_limit = constant_octagram_q16.is_some()
            && scoring.user_context.is_none()
            && edge.beam_edge.learned_bucket.is_none()
            && edge.dictionary_sorted_by_static_score()
            && embedded_literal_penalty_q16 == 0
            && (edge.edge().has_reading()
                || settings.boundary_penalty_units <= ranking_defaults::BOUNDARY_PENALTY_UNITS
                || (path.edge_count() > 0 && path.last_word().is_ascii()))
            && edge.row_count() > max_entries;
        Self {
            edge_penalty,
            embedded_literal_penalty_q16,
            constant_octagram_q16,
            max_entries,
            early_stop_on_limit,
        }
    }
}

fn resolve_max_edge_entries(
    scoring: &BeamScoringContext<'_>,
    path: &PathScoringContext<'_>,
    settings: &BeamModelSettings,
) -> usize {
    let is_octagram_sentence_start = scoring.octagram.is_some()
        && !scoring.has_initial_octagram_context()
        && path.edge_count() == 0;
    if is_octagram_sentence_start {
        settings
            .octagram_start_edge_entries
            .max(settings.max_edge_entries)
    } else {
        settings.max_edge_entries
    }
}

fn score_edge_entries<'data, 'dictionary, 'user>(
    request: &EdgeRankRequest<'_, '_, 'dictionary, 'user>,
    params: EdgeRankParams,
    user_bucket_scores: Option<&[i32]>,
    score_cache: &mut BeamScoreCache<'data>,
    all_parts: &mut Vec<RelativeScoredBeamEntry<'data>>,
    cancellation: Option<&AtomicBool>,
) -> Option<()>
where
    'dictionary: 'data,
    'user: 'data,
{
    let mut user_scores = user_bucket_scores.map(|scores| scores.iter().copied());
    all_parts.clear();
    let reserve_rows = if params.early_stop_on_limit {
        params.max_entries
    } else {
        request.edge.row_count()
    };
    all_parts.reserve(reserve_rows.saturating_sub(all_parts.len()));

    for (entry, metadata) in request.edge.prepared_entries() {
        if is_cancelled(cancellation) {
            return None;
        }
        let is_correction_edge = request.edge.edge().correction_edits > 0;
        let input = ExtensionScoreInput {
            entry,
            ends_input: request.ends_input,
            has_prior_edge: request.path.edge_count() > 0,
            is_correction_edge,
            settings: request.settings,
            edge_penalty_q16: params.edge_penalty,
            embedded_literal_penalty_q16: params.embedded_literal_penalty_q16,
            prepared_context: request.prepared_context,
            prepared_entry: metadata,
            prepared_user_score: user_scores.as_mut().and_then(Iterator::next),
            prepared_octagram_score: params.constant_octagram_q16,
        };
        let parts = request.scoring.extension_score_parts_q16(
            request.path,
            &input,
            Some(&mut *score_cache),
        );
        all_parts.push(RelativeScoredBeamEntry { entry, parts });
        if all_parts.len() == params.max_entries && params.early_stop_on_limit {
            break;
        }
    }
    Some(())
}

fn finalize_ranked_entries<'data>(
    request: &EdgeRankRequest<'_, '_, '_, '_>,
    params: EdgeRankParams,
    key: Option<BeamRankCacheKey>,
    rank_cache: &mut BeamRankCache<'data>,
    scratch: &mut RankEdgeScratch<'data>,
) {
    let RankEdgeScratch {
        ranked_entries,
        all_parts,
        relative_entries,
        text_indices,
    } = scratch;
    let has_unique_texts = request.edge.beam_edge.learned_bucket.is_none();
    let selected = if has_unique_texts {
        retain_top_sorted(all_parts, params.max_entries, relative_scored_entry_order);
        all_parts
    } else {
        rank_cache
            .text_groups_for(request.edge, all_parts, text_indices)
            .select_relative(all_parts, relative_entries);
        retain_top_sorted(
            relative_entries,
            params.max_entries,
            relative_scored_entry_order,
        );
        relative_entries
    };
    if let Some(key) = key {
        if rank_cache.buckets.len() < cache_defaults::MAX_BEAM_RANKS {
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
                },
            );
        }
    }
    ranked_entries.extend(selected.iter().map(|entry| ScoredBeamEntry {
        entry: entry.entry,
        scores: entry.parts.scores(request.path),
    }));
}

pub(in super::super) fn rank_edge_entries<'data, 'dictionary, 'user>(
    request: &EdgeRankRequest<'_, '_, 'dictionary, 'user>,
    score_cache: &mut BeamScoreCache<'data>,
    rank_cache: &mut BeamRankCache<'data>,
    scratch: &mut RankEdgeScratch<'data>,
    cancellation: Option<&AtomicBool>,
) -> Option<BucketRankStatus>
where
    'dictionary: 'data,
    'user: 'data,
{
    scratch.ranked_entries.clear();
    let key = beam_rank_cache_key(
        request.scoring,
        request.path,
        request.edge,
        request.ends_input,
        request.prepared_context,
    );
    let mut status = BucketRankStatus {
        #[cfg(test)]
        cache_eligible: key.is_some(),
        ..BucketRankStatus::default()
    };
    if let Some(key) = key.as_ref() {
        if let Some(cached) = rank_cache.buckets.get(key) {
            status.cache_hit = true;
            extend_ranked_entries_from_cache(
                cached,
                request.path,
                request.edge,
                request.settings,
                &mut scratch.ranked_entries,
            );
            return Some(status);
        }
    }
    let user_bucket_scores = rank_cache.user_bucket_scores(
        request.scoring,
        request.path,
        request.edge,
        request.settings,
        score_cache,
        cancellation,
    )?;
    let params = EdgeRankParams::new(request);
    score_edge_entries(
        request,
        params,
        user_bucket_scores.as_deref(),
        score_cache,
        &mut scratch.all_parts,
        cancellation,
    )?;
    status.scanned_rows = scratch.all_parts.len();
    finalize_ranked_entries(request, params, key, rank_cache, scratch);
    Some(status)
}
