//! Ranked dictionary buckets and bounded beam-entry selection.

use super::analysis::is_cancelled;
use super::beam_path::PartialPath;
use super::beam_scoring::{
    segment_boundary_penalty_q16, BeamModelSettings, BeamScoreCache, BeamScoringContext,
    EntryScoreParts, PreparedEntryMetadata,
};
use super::learned::BeamEdge;
use super::octagram::{OctagramScoringContextKey, PreparedOctagramContext};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_dict::DictionaryEntryView;
use yivacy_rules::decoder::MAX_EDGE_ENTRIES;

#[derive(Clone, Copy)]
pub(super) struct RelativeScoredBeamEntry<'a> {
    pub(super) entry: DictionaryEntryView<'a>,
    pub(super) metadata: &'a PreparedEntryMetadata,
    pub(super) parts: EntryScoreParts,
}

#[derive(Hash, Eq, PartialEq)]
pub(super) struct BeamRankCacheKey {
    dictionary_bucket_identity: usize,
    learned_bucket_identity: Option<usize>,
    ends_input: bool,
    octagram_suffix: Option<OctagramScoringContextKey>,
    pub(super) user_history_window: Option<usize>,
    pub(super) user_history: Vec<String>,
}

pub(super) struct CachedBucketRank<'a> {
    entries: Vec<RelativeScoredBeamEntry<'a>>,
    minimum_relative_prefix: i64,
    maximum_relative_prefix: i64,
    minimum_relative_total: i64,
    maximum_relative_total: i64,
}

#[cfg(test)]
pub(super) const MAX_CACHED_USER_BUCKET_ROWS: usize = 65_536;

#[derive(Hash, Eq, PartialEq)]
struct UserBucketCacheKey {
    dictionary_bucket_identity: usize,
    learned_bucket_identity: Option<usize>,
    history_window: Option<usize>,
    history: Vec<String>,
    scorer_identity: usize,
    weight_percent: u8,
}

#[derive(Default)]
pub(super) struct BeamRankCache<'a> {
    buckets: HashMap<BeamRankCacheKey, CachedBucketRank<'a>>,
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

    pub(super) fn user_bucket_scores(
        &mut self,
        scoring: &BeamScoringContext<'_>,
        path: &PartialPath,
        edge: &BeamEdge<'_>,
        settings: &BeamModelSettings,
        score_cache: &mut BeamScoreCache,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Option<Arc<[i32]>>> {
        let Some(model) = scoring.user_context else {
            return Some(None);
        };
        let history = scoring.history_snapshot(path)?;
        let (tokens, _, history_window) = history.cache_key(model);
        let weight_percent = settings
            .search
            .user_context_weight_percent
            .min(settings.parameters.ranking.max_user_context_weight_percent);
        let key = UserBucketCacheKey {
            dictionary_bucket_identity: Arc::as_ptr(&edge.dictionary_entries) as *const () as usize,
            learned_bucket_identity: (!edge.learned_bucket.is_empty()).then_some(Arc::as_ptr(
                &edge.learned_bucket,
            )
                as *const ()
                as usize),
            history_window,
            history: tokens.to_vec(),
            scorer_identity: std::ptr::from_ref(model) as *const () as usize,
            weight_percent,
        };
        if let Some(scores) = self.user_buckets.get(&key) {
            return Some(Some(Arc::clone(scores)));
        }
        let row_count = edge.dictionary_entries.len() + edge.learned_bucket.len();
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
        for (entry, metadata) in edge
            .dictionary_entries
            .iter()
            .map(|row| (row.entry, row.metadata.as_ref()))
            .chain(
                edge.learned_bucket
                    .iter()
                    .zip(&edge.learned_metadata)
                    .map(|(entry, metadata)| (entry, metadata.as_ref())),
            )
        {
            if is_cancelled(cancellation) {
                return None;
            }
            scores.push(score_cache.user_score_q16_prepared(
                model,
                history,
                entry,
                weight_percent,
                Some(metadata),
            ));
        }
        let scores: Arc<[i32]> = scores.into();
        self.user_bucket_rows += row_count;
        self.user_buckets.insert(key, Arc::clone(&scores));
        Some(Some(scores))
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

    pub(super) fn select_scored<'a>(
        &self,
        rows: &[RelativeScoredBeamEntry<'a>],
        path: &PartialPath,
        selected: &mut Vec<ScoredBeamEntry<'a>>,
    ) {
        selected.clear();
        selected.extend(self.unique_rows.iter().map(|&index| ScoredBeamEntry {
            entry: rows[index].entry,
            metadata: rows[index].metadata,
            scores: rows[index].parts.scores(path),
        }));
        for &(row_index, group_index) in &self.duplicates {
            let row = rows[row_index];
            let scores = row.parts.scores(path);
            if scores.0 > selected[group_index].scores.0 {
                selected[group_index] = ScoredBeamEntry {
                    entry: row.entry,
                    metadata: row.metadata,
                    scores,
                };
            }
        }
    }
}

pub(super) struct ScoredBeamEntry<'a> {
    pub(super) entry: DictionaryEntryView<'a>,
    pub(super) metadata: &'a PreparedEntryMetadata,
    pub(super) scores: (i32, i32, i32),
}

pub(super) struct RankEdgeScratch<'edge> {
    pub(super) ranked_entries: Vec<ScoredBeamEntry<'edge>>,
    all_parts: Vec<RelativeScoredBeamEntry<'edge>>,
    relative_entries: Vec<RelativeScoredBeamEntry<'edge>>,
    text_indices: HashMap<&'edge str, usize>,
}

fn extend_ranked_entries_from_cache<'edge>(
    cached: &CachedBucketRank<'edge>,
    path: &PartialPath,
    edge: &BeamEdge<'_>,
    settings: &BeamModelSettings,
    ranked_entries: &mut Vec<ScoredBeamEntry<'edge>>,
) -> bool {
    let boundary_penalty = segment_boundary_penalty_q16(path.edge_count, settings);
    let (minimum_prefix, maximum_prefix) = cached_bucket_prefix_bounds(
        cached.minimum_relative_prefix,
        cached.maximum_relative_prefix,
        cached.minimum_relative_total,
        cached.maximum_relative_total,
        boundary_penalty,
        edge.edge.penalty_q16,
    );
    if !relative_rank_is_exact(path.score_q16, minimum_prefix, maximum_prefix) {
        return false;
    }
    ranked_entries.extend(cached.entries.iter().map(|entry| {
        ScoredBeamEntry {
            entry: entry.entry,
            metadata: entry.metadata,
            scores: entry
                .parts
                .with_penalties(boundary_penalty, edge.edge.penalty_q16)
                .scores(path),
        }
    }));
    true
}

impl<'edge> RankEdgeScratch<'edge> {
    pub(super) fn new() -> Self {
        Self {
            ranked_entries: Vec::with_capacity(MAX_EDGE_ENTRIES),
            all_parts: Vec::new(),
            relative_entries: Vec::with_capacity(MAX_EDGE_ENTRIES),
            text_indices: HashMap::with_capacity(MAX_EDGE_ENTRIES * 2),
        }
    }
}

pub(super) fn beam_rank_cache_key(
    scoring: &BeamScoringContext<'_>,
    path: &PartialPath,
    edge: &BeamEdge<'_>,
    ends_input: bool,
    prepared_context: Option<&PreparedOctagramContext>,
) -> Option<BeamRankCacheKey> {
    let (user_history_window, user_history) = if let Some(model) = scoring.user_context {
        let history = scoring.history_snapshot(path)?;
        let (tokens, _, window) = history.cache_key(model);
        let window = window?;
        (Some(window), tokens.to_vec())
    } else {
        (None, Vec::new())
    };
    Some(BeamRankCacheKey {
        dictionary_bucket_identity: Arc::as_ptr(&edge.dictionary_entries) as *const () as usize,
        learned_bucket_identity: (!edge.learned_bucket.is_empty())
            .then_some(Arc::as_ptr(&edge.learned_bucket) as *const () as usize),
        ends_input,
        octagram_suffix: prepared_context.map(PreparedOctagramContext::scoring_suffix_key),
        user_history_window,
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
        .then_with(|| left.entry.text().cmp(&right.entry.text()))
        .then_with(|| left.entry.code().cmp(&right.entry.code()))
}

#[cfg(test)]
pub(super) fn retain_relative_scored_entry<'a>(
    entries: &mut Vec<RelativeScoredBeamEntry<'a>>,
    text_indices: &mut HashMap<&'a str, usize>,
    entry: DictionaryEntryView<'a>,
    metadata: &'a PreparedEntryMetadata,
    parts: EntryScoreParts,
) {
    if let Some(existing_index) = text_indices.get(entry.text()).copied() {
        if parts.relative_delta() > entries[existing_index].parts.relative_delta() {
            entries[existing_index] = RelativeScoredBeamEntry {
                entry,
                metadata,
                parts,
            };
        }
        return;
    }
    text_indices.insert(entry.text(), entries.len());
    entries.push(RelativeScoredBeamEntry {
        entry,
        metadata,
        parts,
    });
}

#[cfg(test)]
pub(super) fn rank_relative_scored_entries(entries: &mut Vec<RelativeScoredBeamEntry<'_>>) {
    rank_relative_scored_entries_with_limit(entries, MAX_EDGE_ENTRIES);
}
fn rank_relative_scored_entries_with_limit(
    entries: &mut Vec<RelativeScoredBeamEntry<'_>>,
    limit: usize,
) {
    if entries.len() > limit {
        entries.select_nth_unstable_by(limit - 1, relative_scored_entry_order);
        entries.truncate(limit);
    }
    entries.sort_unstable_by(relative_scored_entry_order);
}

pub(super) fn relative_rank_is_exact(
    path_score: i32,
    minimum_prefix: i64,
    maximum_prefix: i64,
) -> bool {
    let lowest = i64::from(path_score) + minimum_prefix;
    let highest = i64::from(path_score) + maximum_prefix;
    lowest >= i64::from(i32::MIN) && highest <= i64::from(i32::MAX)
}

pub(super) fn cached_bucket_prefix_bounds(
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
pub(super) struct BucketRankStatus {
    #[cfg(test)]
    pub(super) cache_eligible: bool,
    pub(super) cache_hit: bool,
    pub(super) saturation_fallback: bool,
    pub(super) scanned_rows: usize,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn rank_edge_entries<'edge, 'dictionary>(
    scoring: &BeamScoringContext<'_>,
    path: &PartialPath,
    edge: &'edge BeamEdge<'dictionary>,
    ends_input: bool,
    settings: &BeamModelSettings,
    score_cache: &mut BeamScoreCache,
    rank_cache: &mut BeamRankCache<'edge>,
    prepared_context: Option<&PreparedOctagramContext>,
    scratch: &mut RankEdgeScratch<'edge>,
    cancellation: Option<&AtomicBool>,
) -> Option<BucketRankStatus>
where
    'dictionary: 'edge,
{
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
    all_parts.clear();
    let total_rows = edge.dictionary_entries.len() + edge.learned_bucket.len();
    all_parts.reserve(total_rows.saturating_sub(all_parts.len()));
    let mut minimum_relative_prefix = 0_i64;
    let mut maximum_relative_prefix = 0_i64;
    let mut minimum_relative_total = 0_i64;
    let mut maximum_relative_total = 0_i64;
    for prepared_entry in edge.dictionary_entries.iter() {
        if is_cancelled(cancellation) {
            return None;
        }
        let parts = scoring.extension_score_parts_q16_cached(
            path,
            prepared_entry.entry,
            ends_input,
            settings,
            edge.edge.penalty_q16,
            Some(&mut *score_cache),
            prepared_context,
            Some(prepared_entry.metadata.as_ref()),
            user_scores.as_mut().and_then(Iterator::next),
        );
        let (minimum, maximum, total) = parts.relative_prefix_bounds();
        minimum_relative_prefix = minimum_relative_prefix.min(minimum);
        maximum_relative_prefix = maximum_relative_prefix.max(maximum);
        minimum_relative_total = minimum_relative_total.min(total);
        maximum_relative_total = maximum_relative_total.max(total);
        all_parts.push(RelativeScoredBeamEntry {
            entry: prepared_entry.entry,
            metadata: prepared_entry.metadata.as_ref(),
            parts,
        });
    }
    for (entry, metadata) in edge.learned_bucket.iter().zip(&edge.learned_metadata) {
        if is_cancelled(cancellation) {
            return None;
        }
        let parts = scoring.extension_score_parts_q16_cached(
            path,
            entry,
            ends_input,
            settings,
            edge.edge.penalty_q16,
            Some(&mut *score_cache),
            prepared_context,
            Some(metadata.as_ref()),
            user_scores.as_mut().and_then(Iterator::next),
        );
        let (minimum, maximum, total) = parts.relative_prefix_bounds();
        minimum_relative_prefix = minimum_relative_prefix.min(minimum);
        maximum_relative_prefix = maximum_relative_prefix.max(maximum);
        minimum_relative_total = minimum_relative_total.min(total);
        maximum_relative_total = maximum_relative_total.max(total);
        all_parts.push(RelativeScoredBeamEntry {
            entry,
            metadata: metadata.as_ref(),
            parts,
        });
    }
    status.scanned_rows = all_parts.len();

    let group_key = (
        Arc::as_ptr(&edge.dictionary_entries) as *const () as usize,
        (!edge.learned_bucket.is_empty())
            .then_some(Arc::as_ptr(&edge.learned_bucket) as *const () as usize),
    );
    let text_groups = rank_cache
        .text_groups
        .entry(group_key)
        .or_insert_with(|| PreparedTextGroups::new(all_parts, text_indices));
    let (minimum_prefix, maximum_prefix) = cached_bucket_prefix_bounds(
        minimum_relative_prefix,
        maximum_relative_prefix,
        minimum_relative_total,
        maximum_relative_total,
        segment_boundary_penalty_q16(path.edge_count, settings),
        edge.edge.penalty_q16,
    );
    if relative_rank_is_exact(path.score_q16, minimum_prefix, maximum_prefix) {
        text_groups.select_relative(all_parts, relative_entries);
        rank_relative_scored_entries_with_limit(
            relative_entries,
            settings.parameters.decoder.max_edge_entries,
        );
        if let Some(key) = key {
            if rank_cache.buckets.len() < settings.parameters.cache.max_beam_ranks {
                rank_cache.buckets.insert(
                    key,
                    CachedBucketRank {
                        entries: relative_entries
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
        ranked_entries.extend(relative_entries.iter().map(|entry| ScoredBeamEntry {
            entry: entry.entry,
            metadata: entry.metadata,
            scores: entry.parts.scores(path),
        }));
    } else {
        status.saturation_fallback = true;
        text_groups.select_scored(all_parts, path, ranked_entries);
        rank_scored_entries_with_limit(
            ranked_entries,
            settings.parameters.decoder.max_edge_entries,
        );
    }
    Some(status)
}

fn scored_entry_order(left: &ScoredBeamEntry<'_>, right: &ScoredBeamEntry<'_>) -> Ordering {
    right
        .scores
        .0
        .cmp(&left.scores.0)
        .then_with(|| left.entry.text().cmp(&right.entry.text()))
        .then_with(|| left.entry.code().cmp(&right.entry.code()))
}

#[cfg(test)]
pub(super) fn retain_scored_entry<'a>(
    entries: &mut Vec<ScoredBeamEntry<'a>>,
    text_indices: &mut HashMap<&'a str, usize>,
    entry: DictionaryEntryView<'a>,
    metadata: &'a PreparedEntryMetadata,
    scores: (i32, i32, i32),
) {
    if let Some(existing_index) = text_indices.get(entry.text()).copied() {
        if scores.0 > entries[existing_index].scores.0 {
            entries[existing_index] = ScoredBeamEntry {
                entry,
                metadata,
                scores,
            };
        }
        return;
    }
    text_indices.insert(entry.text(), entries.len());
    entries.push(ScoredBeamEntry {
        entry,
        metadata,
        scores,
    });
}

#[cfg(test)]
pub(super) fn rank_scored_entries(entries: &mut Vec<ScoredBeamEntry<'_>>) {
    rank_scored_entries_with_limit(entries, MAX_EDGE_ENTRIES);
}
fn rank_scored_entries_with_limit(entries: &mut Vec<ScoredBeamEntry<'_>>, limit: usize) {
    if entries.len() > limit {
        entries.select_nth_unstable_by(limit - 1, scored_entry_order);
        entries.truncate(limit);
    }
    entries.sort_unstable_by(scored_entry_order);
}
