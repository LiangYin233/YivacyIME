//! Ranked dictionary buckets and bounded beam-entry selection.

use super::learned::{BeamEdge, PreparedBeamEdgeData};
use super::path::ScoredBeamEntry;
use super::BeamDecodeEnv;
use crate::scoring::{
    octagram_miss_boundary_penalty_q16, raw_boundary_penalty_q16, BeamEntry, BeamModelSettings,
    BeamScoreCache, BeamScoringContext, EntryScoreParts, ExtensionScoreInput, HistoryRankKey,
    PathScoringContext,
};
use rustc_hash::FxHashMap as HashMap;
use std::cmp::Ordering;
use std::sync::Arc;
use yivacy_lm::{OctagramScoringContextKey, PreparedOctagramContext};
use yivacy_rules::{cache_defaults, decoder_defaults, ranking_defaults};
use yivacy_types::{is_cancelled, retain_top_sorted};

#[derive(Clone, Copy)]
pub(super) struct RelativeScoredBeamEntry<'a> {
    pub(super) entry: BeamEntry<'a>,
    pub(super) parts: EntryScoreParts,
}

#[derive(Hash, Eq, PartialEq)]
pub(super) struct BeamRankCacheKey {
    dictionary_bucket_identity: usize,
    learned_bucket_identity: Option<usize>,
    ends_input: bool,
    prior_edge_count: u16,
    prior_word_is_ascii: bool,
    is_correction_edge: bool,
    penalize_embedded_ascii: bool,
    octagram_suffix: Option<OctagramScoringContextKey>,
    user_history: Option<HistoryRankKey>,
}

#[derive(Hash, Eq, PartialEq)]
struct UserBucketCacheKey {
    dictionary_bucket_identity: usize,
    learned_bucket_identity: Option<usize>,
    history: HistoryRankKey,
    weight_percent: u8,
}

#[derive(Default)]
pub(super) struct BeamRankCache<'a> {
    buckets: HashMap<BeamRankCacheKey, Vec<RelativeScoredBeamEntry<'a>>>,
    text_groups: HashMap<(usize, Option<usize>), PreparedTextGroups>,
    user_buckets: HashMap<UserBucketCacheKey, Arc<[i32]>>,
    pub(super) user_bucket_rows: usize,
}

impl BeamRankCache<'_> {
    pub(super) fn begin_position(&mut self) {
        self.buckets.clear();
        self.user_buckets.clear();
        self.user_bucket_rows = 0;
    }

    pub(super) fn user_bucket_scores<'data, 'dictionary, 'user>(
        &mut self,
        env: BeamDecodeEnv<'_, 'dictionary, 'user>,
        path: &PathScoringContext<'_>,
        edge: &BeamEdge<'user>,
        prepared: &PreparedBeamEdgeData,
        score_cache: &mut BeamScoreCache<'data>,
    ) -> Option<Option<Arc<[i32]>>>
    where
        'dictionary: 'data,
        'user: 'data,
    {
        let Some(model) = env.scoring.user_context else {
            return Some(None);
        };
        let history = env.scoring.history_snapshot(path)?;
        let weight_percent = env.settings.user_context_weight_percent();
        let key = UserBucketCacheKey {
            dictionary_bucket_identity: prepared.dictionary_bucket_identity(),
            learned_bucket_identity: PreparedBeamEdgeData::learned_bucket_identity(edge),
            history: history.rank_key(model),
            weight_percent,
        };
        if let Some(scores) = self.user_buckets.get(&key) {
            return Some(Some(Arc::clone(scores)));
        }
        let row_count = prepared.row_count(edge);
        if row_count > cache_defaults::MAX_USER_BUCKET_ROWS.saturating_sub(self.user_bucket_rows) {
            return Some(None);
        }
        let mut scores = Vec::with_capacity(row_count);
        for (entry, metadata) in prepared.prepared_entries(edge, env.dictionary) {
            if is_cancelled(env.cancellation) {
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
        edge: &BeamEdge<'_>,
        prepared: &PreparedBeamEdgeData,
        all_parts: &[RelativeScoredBeamEntry<'edge>],
        text_indices: &mut HashMap<&'edge str, usize>,
    ) -> &PreparedTextGroups {
        self.text_groups
            .entry((
                prepared.dictionary_bucket_identity(),
                PreparedBeamEdgeData::learned_bucket_identity(edge),
            ))
            .or_insert_with(|| PreparedTextGroups::new(all_parts, text_indices))
    }
}

pub(super) struct PreparedTextGroups {
    pub(super) unique_rows: Vec<usize>,
    pub(super) duplicates: Vec<(usize, usize)>,
}

impl PreparedTextGroups {
    pub(super) fn new<'a>(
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

    pub(super) fn select_relative<'a>(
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

pub(super) struct RankEdgeScratch<'edge> {
    ranked_entries: Vec<ScoredBeamEntry<'edge>>,
    all_parts: Vec<RelativeScoredBeamEntry<'edge>>,
    relative_entries: Vec<RelativeScoredBeamEntry<'edge>>,
    text_indices: HashMap<&'edge str, usize>,
}

impl<'edge> RankEdgeScratch<'edge> {
    pub(super) fn new() -> Self {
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
    pub(super) fn ranked_entries(&self) -> &[ScoredBeamEntry<'edge>] {
        &self.ranked_entries
    }
}

pub(super) struct EdgeRankRequest<'a, 'edge, 'dictionary, 'user> {
    pub(super) env: BeamDecodeEnv<'a, 'dictionary, 'user>,
    pub(super) path: &'a PathScoringContext<'a>,
    pub(super) edge: &'edge BeamEdge<'user>,
    pub(super) prepared: &'edge PreparedBeamEdgeData,
    pub(super) ends_input: bool,
    pub(super) prepared_context: Option<&'a PreparedOctagramContext>,
}

fn extend_ranked_entries_from_cache<'edge>(
    cached: &[RelativeScoredBeamEntry<'edge>],
    path: &PathScoringContext<'_>,
    edge: &BeamEdge<'_>,
    settings: &BeamModelSettings,
    has_octagram: bool,
    ranked_entries: &mut Vec<ScoredBeamEntry<'edge>>,
) {
    let hit_boundary_penalty = raw_boundary_penalty_q16(
        has_octagram,
        path.edge_count,
        path.last_word.is_ascii(),
        settings,
    );
    let edge_penalty = edge.edge.penalty_q16;
    ranked_entries.extend(cached.iter().map(|entry| {
        let miss_boundary_penalty = if !has_octagram {
            hit_boundary_penalty
        } else if entry.entry.text().is_ascii() {
            octagram_miss_boundary_penalty_q16(path.edge_count, true)
        } else {
            octagram_miss_boundary_penalty_q16(path.edge_count, path.last_word.is_ascii())
        };
        ScoredBeamEntry {
            entry: entry.entry,
            scores: entry
                .parts
                .with_penalties(hit_boundary_penalty, miss_boundary_penalty, edge_penalty)
                .scores(path),
        }
    }));
}

pub(super) fn beam_rank_cache_key(
    scoring: &BeamScoringContext<'_>,
    path: &PathScoringContext<'_>,
    edge: &BeamEdge<'_>,
    prepared: &PreparedBeamEdgeData,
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
        dictionary_bucket_identity: prepared.dictionary_bucket_identity(),
        learned_bucket_identity: PreparedBeamEdgeData::learned_bucket_identity(edge),
        ends_input,
        prior_edge_count: path.edge_count,
        prior_word_is_ascii: path.edge_count > 0 && path.last_word.is_ascii(),
        is_correction_edge: edge.edge.correction_edits > 0,
        penalize_embedded_ascii: edge.edge.penalize_embedded_ascii,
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
pub(super) struct BucketRankStatus {
    #[cfg(test)]
    pub(super) cache_eligible: bool,
    pub(super) cache_hit: bool,
    pub(super) scanned_rows: usize,
}

fn resolve_max_edge_entries(request: &EdgeRankRequest<'_, '_, '_, '_>) -> usize {
    let scoring = request.env.scoring;
    let path = request.path;
    let settings = request.env.settings;
    let is_octagram_sentence_start = scoring.octagram.is_some()
        && !scoring.has_initial_octagram_context()
        && path.edge_count == 0;
    if is_octagram_sentence_start {
        return settings
            .octagram_start_edge_entries
            .max(settings.max_edge_entries);
    }
    if settings.max_edge_entries != decoder_defaults::MAX_EDGE_ENTRIES
        || request.edge.learned_bucket.is_some()
        || !request.prepared.dictionary_sorted_by_static_score()
    {
        return settings.max_edge_entries;
    }
    let entries = &request.prepared.dictionary_entries.entries;
    if entries.len() <= settings.max_edge_entries {
        return settings.max_edge_entries;
    }
    let rank16_score = entries[settings.max_edge_entries - 1].metadata.score_q16();
    let tail_index = decoder_defaults::EXTENDED_EDGE_ENTRIES
        .min(entries.len())
        .saturating_sub(1);
    let tail_score = entries[tail_index].metadata.score_q16();
    if rank16_score.saturating_sub(tail_score) <= decoder_defaults::EDGE_ENTRY_EXTENSION_GAP_Q16 {
        decoder_defaults::EXTENDED_EDGE_ENTRIES.min(entries.len())
    } else {
        settings.max_edge_entries
    }
}

fn score_edge_entries<'data, 'dictionary, 'user>(
    request: &EdgeRankRequest<'_, '_, 'dictionary, 'user>,
    max_entries: usize,
    user_bucket_scores: Option<&[i32]>,
    score_cache: &mut BeamScoreCache<'data>,
    all_parts: &mut Vec<RelativeScoredBeamEntry<'data>>,
) -> Option<usize>
where
    'dictionary: 'data,
    'user: 'data,
{
    let constant_octagram_q16 = request.env.scoring.constant_octagram_score_q16(
        request.path.edge_count,
        request.ends_input,
        request.env.settings,
        request.prepared_context,
    );
    let octagram_upper_q16 = if constant_octagram_q16.is_none() {
        request
            .env
            .scoring
            .octagram
            .zip(request.prepared_context)
            .map(|(model, context)| {
                model
                    .max_context_score_q16(
                        context,
                        request.env.settings.octagram_q16_per_score_point,
                    )
                    .max(0)
            })
    } else {
        None
    };
    let embedded_literal_penalty_q16 = if request.edge.edge.penalize_embedded_ascii {
        ranking_defaults::EMBEDDED_LITERAL_PENALTY_Q16
    } else {
        0
    };
    let early_stop_on_limit = constant_octagram_q16.is_some()
        && request.env.scoring.user_context.is_none()
        && request.edge.learned_bucket.is_none()
        && request.prepared.dictionary_sorted_by_static_score()
        && embedded_literal_penalty_q16 == 0
        && (request.edge.edge.has_reading()
            || request.env.settings.boundary_penalty_units
                <= ranking_defaults::ASCII_BOUNDARY_PENALTY_UNITS
            || (request.path.edge_count > 0 && request.path.last_word.is_ascii()))
        && request.prepared.row_count(request.edge) > max_entries;
    let mut user_scores = user_bucket_scores.map(|scores| scores.iter().copied());
    all_parts.clear();
    let mut scanned_rows = 0usize;
    let reserve_rows = if early_stop_on_limit {
        max_entries
    } else {
        request.prepared.row_count(request.edge)
    };
    all_parts.reserve(reserve_rows.saturating_sub(all_parts.len()));

    for (entry, metadata) in request
        .prepared
        .prepared_entries(request.edge, request.env.dictionary)
    {
        if is_cancelled(request.env.cancellation) {
            return None;
        }
        scanned_rows += 1;
        let is_correction_edge = request.edge.edge.correction_edits > 0;
        let input = ExtensionScoreInput {
            entry,
            ends_input: request.ends_input,
            has_prior_edge: request.path.edge_count > 0,
            is_correction_edge,
            settings: request.env.settings,
            edge_penalty_q16: request.edge.edge.penalty_q16,
            embedded_literal_penalty_q16,
            prepared_context: request.prepared_context,
            prepared_entry: metadata,
            prepared_user_score: user_scores.as_mut().and_then(Iterator::next),
            prepared_octagram_score: constant_octagram_q16,
        };
        let parts = request.env.scoring.extension_score_parts_q16(
            request.path,
            &input,
            Some(&mut *score_cache),
        );
        all_parts.push(RelativeScoredBeamEntry { entry, parts });
        if all_parts.len() == max_entries && early_stop_on_limit {
            break;
        }
        if let Some(octagram_upper_q16) = octagram_upper_q16 {
            if request.env.scoring.user_context.is_none()
                && request.edge.learned_bucket.is_none()
                && request.prepared.dictionary_sorted_by_static_score()
                && embedded_literal_penalty_q16 == 0
                && all_parts.len() >= max_entries
            {
                if all_parts.len() > max_entries {
                    retain_top_sorted(all_parts, max_entries, relative_scored_entry_order);
                }
                let threshold = all_parts
                    .iter()
                    .map(|part| part.parts.relative_delta())
                    .min()
                    .unwrap_or(i64::MIN);
                let upper_bound =
                    i64::from(metadata.score_q16()).saturating_add(i64::from(octagram_upper_q16));
                if upper_bound < threshold {
                    break;
                }
            }
        }
    }
    Some(scanned_rows)
}

fn finalize_ranked_entries<'data>(
    request: &EdgeRankRequest<'_, '_, '_, '_>,
    max_entries: usize,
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
    let has_unique_texts = request.edge.learned_bucket.is_none();
    let selected = if has_unique_texts {
        retain_top_sorted(all_parts, max_entries, relative_scored_entry_order);
        all_parts
    } else {
        rank_cache
            .text_groups_for(request.edge, request.prepared, all_parts, text_indices)
            .select_relative(all_parts, relative_entries);
        retain_top_sorted(relative_entries, max_entries, relative_scored_entry_order);
        relative_entries
    };
    if let Some(key) = key {
        if rank_cache.buckets.len() < cache_defaults::MAX_BEAM_RANKS {
            rank_cache.buckets.insert(
                key,
                selected
                    .iter()
                    .map(|entry| RelativeScoredBeamEntry {
                        parts: entry.parts.with_penalties(0, 0, 0),
                        ..*entry
                    })
                    .collect(),
            );
        }
    }
    ranked_entries.extend(selected.iter().map(|entry| ScoredBeamEntry {
        entry: entry.entry,
        scores: entry.parts.scores(request.path),
    }));
}

pub(super) fn rank_edge_entries<'data, 'dictionary, 'user>(
    request: &EdgeRankRequest<'_, '_, 'dictionary, 'user>,
    score_cache: &mut BeamScoreCache<'data>,
    rank_cache: &mut BeamRankCache<'data>,
    scratch: &mut RankEdgeScratch<'data>,
) -> Option<BucketRankStatus>
where
    'dictionary: 'data,
    'user: 'data,
{
    scratch.ranked_entries.clear();
    let key = beam_rank_cache_key(
        request.env.scoring,
        request.path,
        request.edge,
        request.prepared,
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
                request.env.settings,
                request.env.scoring.octagram.is_some(),
                &mut scratch.ranked_entries,
            );
            return Some(status);
        }
    }
    let user_bucket_scores = rank_cache.user_bucket_scores(
        request.env,
        request.path,
        request.edge,
        request.prepared,
        score_cache,
    )?;
    let max_entries = resolve_max_edge_entries(request);
    let scanned_rows = score_edge_entries(
        request,
        max_entries,
        user_bucket_scores.as_deref(),
        score_cache,
        &mut scratch.all_parts,
    )?;
    status.scanned_rows = scanned_rows;
    finalize_ranked_entries(request, max_entries, key, rank_cache, scratch);
    Some(status)
}
