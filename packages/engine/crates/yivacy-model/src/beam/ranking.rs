//! Ranked dictionary buckets and bounded beam-entry selection.

use super::learned::{BeamEdge, PreparedBeamEdgeData};
use super::path::ScoredBeamEntry;
use super::BeamDecodeEnv;
use crate::scoring::{
    function_word_bonus_q16, octagram_miss_boundary_penalty_q16, octagram_net_score_q16,
    raw_boundary_penalty_q16, BeamEntry, BeamModelSettings, BeamScoreCache, BeamScoringContext,
    EntryScoreParts, HistoryRankKey, PathScoringContext, PreparedBeamBucket,
};
use rustc_hash::FxHashMap as HashMap;
use std::cmp::Ordering;
use std::collections::hash_map::Entry;
use std::sync::Arc;
use yivacy_dict::MemoryDictionary;
use yivacy_lm::{OctagramModel, OctagramScoringContextKey, PreparedOctagramContext};
use yivacy_rules::{cache_defaults, decoder_defaults, octagram_defaults, ranking_defaults};
use yivacy_types::{is_cancelled, retain_top_sorted};

#[derive(Clone, Copy)]
pub(super) struct RelativeScoredBeamEntry<'a> {
    pub(super) entry: BeamEntry<'a>,
    pub(super) is_ascii: bool,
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

/// History-independent key shared across paths with different Octagram suffixes.
#[derive(Clone, Copy, Hash, Eq, PartialEq)]
struct StaticRankCacheKey {
    dictionary_bucket_identity: usize,
    learned_bucket_identity: Option<usize>,
    penalize_embedded_ascii: bool,
    has_octagram: bool,
}

#[derive(Clone, Copy)]
struct StaticRankEntry<'a> {
    entry: BeamEntry<'a>,
    base_q16: i32,
    function_word_bonus_q16: i32,
    is_ascii: bool,
}

struct StaticRankBucket<'a> {
    // Keeps the backing dictionary bucket alive so its pointer identity cannot be recycled.
    _dictionary_bucket: PreparedBeamBucket,
    entries: Box<[StaticRankEntry<'a>]>,
    sorted_by_base_score: bool,
    max_function_word_bonus_q16: i32,
    default_max_edge_entries: usize,
    text_groups: Option<PreparedTextGroups>,
    rear_scores_raw: Vec<Option<f64>>,
    max_rear_q16: i32,
    rear_ready: bool,
}

impl<'a> StaticRankBucket<'a> {
    fn build<'dictionary, 'user>(
        dictionary: &'dictionary MemoryDictionary,
        edge: &BeamEdge<'user>,
        prepared: &PreparedBeamEdgeData,
        settings: &BeamModelSettings,
        penalize_embedded_ascii: bool,
        has_octagram: bool,
        text_indices: &mut HashMap<&'a str, usize>,
    ) -> Self
    where
        'dictionary: 'a,
        'user: 'a,
    {
        let embedded_literal_penalty_q16 = if penalize_embedded_ascii {
            ranking_defaults::EMBEDDED_LITERAL_PENALTY_Q16
        } else {
            0
        };
        let row_count = prepared.row_count(edge);
        let mut entries = Vec::with_capacity(row_count);
        let mut max_function_word_bonus_q16 = 0i32;
        for (entry, metadata) in prepared.prepared_entries(edge, dictionary) {
            let text = entry.text();
            let is_ascii = text.is_ascii();
            let ascii_penalty = if embedded_literal_penalty_q16 > 0 && is_ascii {
                embedded_literal_penalty_q16
            } else {
                0
            };
            let bonus = function_word_bonus_q16(text, entry.code(), has_octagram);
            max_function_word_bonus_q16 = max_function_word_bonus_q16.max(bonus);
            entries.push(StaticRankEntry {
                entry,
                base_q16: metadata.score_q16().saturating_sub(ascii_penalty),
                function_word_bonus_q16: bonus,
                is_ascii,
            });
        }
        let text_groups = edge
            .learned_bucket
            .is_some()
            .then(|| PreparedTextGroups::new(&entries, text_indices));
        let sorted_by_base_score = edge.learned_bucket.is_none()
            && prepared.dictionary_sorted_by_static_score()
            && embedded_literal_penalty_q16 == 0;
        let default_max_edge_entries = resolve_default_max_edge_entries(edge, prepared, settings);
        Self {
            _dictionary_bucket: Arc::clone(&prepared.dictionary_entries),
            entries: entries.into_boxed_slice(),
            sorted_by_base_score,
            max_function_word_bonus_q16,
            default_max_edge_entries,
            text_groups,
            rear_scores_raw: Vec::new(),
            max_rear_q16: 0,
            rear_ready: false,
        }
    }

    fn max_edge_entries(
        &self,
        scoring: &BeamScoringContext<'_>,
        edge_count: u16,
        settings: &BeamModelSettings,
    ) -> usize {
        if scoring.octagram.is_some() && !scoring.has_initial_octagram_context() && edge_count == 0
        {
            settings
                .octagram_start_edge_entries
                .max(settings.max_edge_entries)
        } else {
            self.default_max_edge_entries
        }
    }

    fn ensure_rear_scores(&mut self, model: &OctagramModel, prepared: &PreparedBeamEdgeData) {
        if self.rear_ready {
            return;
        }
        let mut rear_scores_raw = Vec::with_capacity(self.entries.len());
        let mut max_rear_q16 = 0i32;
        for metadata in prepared.prepared_metadata() {
            let rear_raw = metadata
                .octagram_word()
                .and_then(|word| model.rear_score_raw(word))
                .filter(|&raw| raw > octagram_defaults::NON_COLLOCATION_PENALTY);
            if let Some(raw) = rear_raw {
                let net_q16 = octagram_net_score_q16(raw, octagram_defaults::Q16_PER_SCORE_POINT);
                max_rear_q16 = max_rear_q16.max(net_q16);
            }
            rear_scores_raw.push(rear_raw);
        }
        self.rear_scores_raw = rear_scores_raw;
        self.max_rear_q16 = max_rear_q16;
        self.rear_ready = true;
    }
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
    buckets: HashMap<BeamRankCacheKey, (u32, u32)>,
    bucket_arena: Vec<RelativeScoredBeamEntry<'a>>,
    static_buckets: HashMap<StaticRankCacheKey, StaticRankBucket<'a>>,
    user_buckets: HashMap<UserBucketCacheKey, Arc<[i32]>>,
    pub(super) user_bucket_rows: usize,
}

impl BeamRankCache<'_> {
    pub(super) fn begin_position(&mut self) {
        self.buckets.clear();
        self.bucket_arena.clear();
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
}

pub(super) struct PreparedTextGroups {
    pub(super) unique_rows: Vec<usize>,
    pub(super) duplicates: Vec<(usize, usize)>,
}

impl PreparedTextGroups {
    fn new<'a>(rows: &[StaticRankEntry<'a>], text_indices: &mut HashMap<&'a str, usize>) -> Self {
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
    prior_word_is_ascii: bool,
    ranked_entries: &mut Vec<ScoredBeamEntry<'edge>>,
) {
    let hit_boundary_penalty =
        raw_boundary_penalty_q16(has_octagram, path.edge_count, prior_word_is_ascii, settings);
    let miss_boundary_non_ascii = if has_octagram {
        octagram_miss_boundary_penalty_q16(path.edge_count, prior_word_is_ascii)
    } else {
        hit_boundary_penalty
    };
    let miss_boundary_ascii = if has_octagram {
        octagram_miss_boundary_penalty_q16(path.edge_count, true)
    } else {
        hit_boundary_penalty
    };
    let edge_penalty = edge.edge.penalty_q16;
    ranked_entries.extend(cached.iter().map(|entry| {
        let miss_boundary_penalty = if entry.is_ascii {
            miss_boundary_ascii
        } else {
            miss_boundary_non_ascii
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

fn beam_rank_cache_key_with_ascii(
    scoring: &BeamScoringContext<'_>,
    path: &PathScoringContext<'_>,
    edge: &BeamEdge<'_>,
    prepared: &PreparedBeamEdgeData,
    ends_input: bool,
    prepared_context: Option<&PreparedOctagramContext>,
    prior_word_is_ascii: bool,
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
        prior_word_is_ascii,
        is_correction_edge: edge.edge.correction_edits > 0,
        penalize_embedded_ascii: edge.edge.penalize_embedded_ascii,
        octagram_suffix: prepared_context.map(PreparedOctagramContext::scoring_suffix_key),
        user_history,
    })
}

#[cfg(test)]
pub(super) fn beam_rank_cache_key(
    scoring: &BeamScoringContext<'_>,
    path: &PathScoringContext<'_>,
    edge: &BeamEdge<'_>,
    prepared: &PreparedBeamEdgeData,
    ends_input: bool,
    prepared_context: Option<&PreparedOctagramContext>,
) -> Option<BeamRankCacheKey> {
    let prior_word_is_ascii = path.edge_count > 0 && path.last_word.is_ascii();
    beam_rank_cache_key_with_ascii(
        scoring,
        path,
        edge,
        prepared,
        ends_input,
        prepared_context,
        prior_word_is_ascii,
    )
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
    pub(super) static_cache_lookup: bool,
    pub(super) static_cache_hit: bool,
    pub(super) dynamic_score_evals: usize,
    pub(super) scanned_rows: usize,
}

fn resolve_default_max_edge_entries(
    edge: &BeamEdge<'_>,
    prepared: &PreparedBeamEdgeData,
    settings: &BeamModelSettings,
) -> usize {
    if settings.max_edge_entries != decoder_defaults::MAX_EDGE_ENTRIES
        || edge.learned_bucket.is_some()
        || !prepared.dictionary_sorted_by_static_score()
    {
        return settings.max_edge_entries;
    }
    let entries = &prepared.dictionary_entries.entries;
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

struct ScoreEdgeOutcome {
    scanned_rows: usize,
    dynamic_score_evals: usize,
    top_k_sorted: bool,
}

#[inline]
fn insert_top_sorted<'a>(
    top: &mut Vec<RelativeScoredBeamEntry<'a>>,
    candidate: RelativeScoredBeamEntry<'a>,
) {
    let pos = top.partition_point(|existing| {
        relative_scored_entry_order(existing, &candidate) == Ordering::Less
    });
    if pos < top.len() {
        let last = top.len() - 1;
        top.copy_within(pos..last, pos + 1);
        top[pos] = candidate;
    }
}

#[allow(clippy::too_many_arguments)]
fn score_edge_entries<'data, 'dictionary, 'user>(
    request: &EdgeRankRequest<'_, '_, 'dictionary, 'user>,
    static_bucket: &mut StaticRankBucket<'data>,
    max_entries: usize,
    prior_word_is_ascii: bool,
    user_bucket_scores: Option<&[i32]>,
    score_cache: &mut BeamScoreCache<'data>,
    all_parts: &mut Vec<RelativeScoredBeamEntry<'data>>,
) -> Option<ScoreEdgeOutcome>
where
    'dictionary: 'data,
    'user: 'data,
{
    let constant_octagram_q16 = request.env.scoring.constant_octagram_score_q16(
        request.path.edge_count,
        request.ends_input,
        request.prepared_context,
    );
    let has_octagram = request.env.scoring.octagram.is_some();
    let octagram_model = if constant_octagram_q16.is_none() {
        request.env.scoring.octagram
    } else {
        None
    };
    let use_rear = octagram_model.is_some() && request.ends_input;
    if let Some(model) = octagram_model {
        if use_rear {
            static_bucket.ensure_rear_scores(model, request.prepared);
        }
    }
    let has_live_context = octagram_model.is_some()
        && request
            .prepared_context
            .is_some_and(PreparedOctagramContext::has_live_context);
    let effective_constant_octagram = match constant_octagram_q16 {
        Some(score) => Some(score),
        None if !has_live_context && (!use_rear || static_bucket.max_rear_q16 == 0) => Some(0),
        None => None,
    };
    let octagram_upper_q16 = if effective_constant_octagram.is_none() {
        octagram_model
            .zip(request.prepared_context)
            .map(|(model, context)| {
                let collocation_upper = model
                    .max_context_collocation_score_q16(
                        context,
                        octagram_defaults::Q16_PER_SCORE_POINT,
                    )
                    .max(0);
                let rear_upper = if use_rear {
                    static_bucket.max_rear_q16
                } else {
                    0
                };
                collocation_upper.max(rear_upper)
            })
    } else {
        None
    };
    let octagram_array = if has_live_context {
        octagram_model.map(OctagramModel::raw_array_view)
    } else {
        None
    };
    let has_prior_edge = request.path.edge_count > 0;
    let is_correction_edge = request.edge.edge.correction_edits > 0;
    let edge_penalty_q16 = request.edge.edge.penalty_q16;
    let hit_boundary = raw_boundary_penalty_q16(
        has_octagram,
        request.path.edge_count,
        prior_word_is_ascii,
        request.env.settings,
    );
    let miss_boundary_non_ascii = if has_octagram {
        octagram_miss_boundary_penalty_q16(request.path.edge_count, prior_word_is_ascii)
    } else {
        hit_boundary
    };
    let miss_boundary_ascii = if has_octagram {
        octagram_miss_boundary_penalty_q16(request.path.edge_count, true)
    } else {
        hit_boundary
    };
    let min_hit_boundary =
        hit_boundary.saturating_sub(static_bucket.max_function_word_bonus_q16.min(hit_boundary));
    let min_miss_boundary = miss_boundary_non_ascii.saturating_sub(
        static_bucket
            .max_function_word_bonus_q16
            .min(miss_boundary_non_ascii),
    );
    let early_stop_on_limit = effective_constant_octagram.is_some()
        && request.env.scoring.user_context.is_none()
        && static_bucket.sorted_by_base_score
        && (request.edge.edge.has_reading()
            || request.env.settings.boundary_penalty_units
                <= ranking_defaults::ASCII_BOUNDARY_PENALTY_UNITS
            || prior_word_is_ascii)
        && static_bucket.entries.len() > max_entries;
    let can_prune_by_upper_bound = octagram_upper_q16.is_some()
        && request.env.scoring.user_context.is_none()
        && static_bucket.sorted_by_base_score
        && static_bucket.entries.len() > max_entries;
    let mut user_scores = user_bucket_scores.map(|scores| scores.iter().copied());
    all_parts.clear();
    let reserve_rows = if early_stop_on_limit || can_prune_by_upper_bound {
        max_entries
    } else {
        static_bucket.entries.len()
    };
    all_parts.reserve(reserve_rows.saturating_sub(all_parts.len()));
    let mut scanned_rows = 0usize;
    let mut dynamic_score_evals = 0usize;
    let mut top_k_sorted = false;
    let mut threshold = i64::MIN;
    let rear_scores = if use_rear {
        static_bucket.rear_scores_raw.as_slice()
    } else {
        &[]
    };
    let user_context = request.env.scoring.user_context;
    let weight_percent = request.env.settings.user_context_weight_percent();
    let dict_entries = &request.prepared.dictionary_entries.entries;
    let dict_only = request.edge.learned_bucket.is_none();

    for row_index in 0..static_bucket.entries.len() {
        if is_cancelled(request.env.cancellation) {
            return None;
        }
        let static_entry = &static_bucket.entries[row_index];
        if can_prune_by_upper_bound && top_k_sorted {
            let upper_q16 = octagram_upper_q16.expect("can_prune_by_upper_bound implies Some");
            let base = i64::from(static_entry.base_q16);
            let miss_upper = base - i64::from(min_miss_boundary);
            let hit_upper = base - i64::from(min_hit_boundary) + i64::from(upper_q16);
            if miss_upper.max(hit_upper) < threshold {
                break;
            }
        }
        let metadata = if dict_only || row_index < dict_entries.len() {
            &dict_entries[row_index].metadata
        } else {
            request.prepared.learned_metadata[row_index - dict_entries.len()].as_ref()
        };
        scanned_rows += 1;
        let octagram_score = match effective_constant_octagram {
            Some(score) => score,
            None => {
                let rear_raw = rear_scores.get(row_index).copied().flatten();
                let raw_score = if let Some(array) = octagram_array {
                    let model = octagram_model.expect("has_live_context implies octagram model");
                    let context = request
                        .prepared_context
                        .expect("has_live_context implies prepared context");
                    let prepared_word;
                    let word = match metadata.octagram_word() {
                        Some(word) => word,
                        None => {
                            prepared_word = model.prepare_word(static_entry.entry.text());
                            &prepared_word
                        }
                    };
                    dynamic_score_evals += 1;
                    let mut score =
                        OctagramModel::score_prepared_word_context_in(array, context, word);
                    if let Some(rear) = rear_raw {
                        score = score.max(rear);
                    }
                    score
                } else {
                    rear_raw.unwrap_or(octagram_defaults::NON_COLLOCATION_PENALTY)
                };
                if raw_score == octagram_defaults::NON_COLLOCATION_PENALTY {
                    0
                } else {
                    octagram_net_score_q16(raw_score, octagram_defaults::Q16_PER_SCORE_POINT)
                }
            }
        };
        let raw_user_score = match user_scores.as_mut().and_then(Iterator::next) {
            Some(score) => score,
            None => match user_context {
                Some(model) => {
                    let history = request
                        .env
                        .scoring
                        .history_snapshot(request.path)
                        .expect("user context creates a history snapshot");
                    score_cache.user_score_q16_prepared(
                        model,
                        history,
                        static_entry.entry,
                        weight_percent,
                        metadata,
                    )
                }
                None => 0,
            },
        };
        let user_score = if is_correction_edge {
            raw_user_score.min(0)
        } else {
            raw_user_score
        };
        let raw_boundary = if has_octagram && octagram_score <= 0 {
            if prior_word_is_ascii || static_entry.is_ascii {
                miss_boundary_ascii
            } else {
                miss_boundary_non_ascii
            }
        } else {
            hit_boundary
        };
        let boundary_relief = if has_prior_edge {
            static_entry.function_word_bonus_q16.min(raw_boundary)
        } else {
            0
        };
        let candidate = RelativeScoredBeamEntry {
            entry: static_entry.entry,
            is_ascii: static_entry.is_ascii,
            parts: EntryScoreParts {
                base: static_entry.base_q16,
                user: user_score,
                octagram: octagram_score,
                boundary_relief,
                boundary_penalty: raw_boundary.saturating_sub(boundary_relief),
                edge_penalty: edge_penalty_q16,
            },
        };
        if !top_k_sorted {
            all_parts.push(candidate);
            if all_parts.len() == max_entries {
                if early_stop_on_limit {
                    break;
                }
                if can_prune_by_upper_bound {
                    all_parts.sort_unstable_by(relative_scored_entry_order);
                    top_k_sorted = true;
                    threshold = all_parts[max_entries - 1].parts.relative_delta();
                }
            }
        } else if relative_scored_entry_order(&candidate, &all_parts[max_entries - 1])
            == Ordering::Less
        {
            insert_top_sorted(all_parts, candidate);
            threshold = all_parts[max_entries - 1].parts.relative_delta();
        }
    }
    Some(ScoreEdgeOutcome {
        scanned_rows,
        dynamic_score_evals,
        top_k_sorted,
    })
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
    let has_octagram = request.env.scoring.octagram.is_some();
    let prior_word_is_ascii = request.path.edge_count > 0 && request.path.last_word.is_ascii();
    let key = beam_rank_cache_key_with_ascii(
        request.env.scoring,
        request.path,
        request.edge,
        request.prepared,
        request.ends_input,
        request.prepared_context,
        prior_word_is_ascii,
    );
    let mut status = BucketRankStatus {
        #[cfg(test)]
        cache_eligible: key.is_some(),
        ..BucketRankStatus::default()
    };
    if let Some(key) = key.as_ref() {
        if let Some(&(start, len)) = rank_cache.buckets.get(key) {
            status.cache_hit = true;
            let start = start as usize;
            let cached = &rank_cache.bucket_arena[start..start + len as usize];
            extend_ranked_entries_from_cache(
                cached,
                request.path,
                request.edge,
                request.env.settings,
                has_octagram,
                prior_word_is_ascii,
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
    let static_key = StaticRankCacheKey {
        dictionary_bucket_identity: request.prepared.dictionary_bucket_identity(),
        learned_bucket_identity: PreparedBeamEdgeData::learned_bucket_identity(request.edge),
        penalize_embedded_ascii: request.edge.edge.penalize_embedded_ascii,
        has_octagram,
    };
    status.static_cache_lookup = true;
    let can_insert_static = rank_cache.static_buckets.len() < cache_defaults::MAX_STATIC_BEAM_RANKS;
    let mut uncached_static = None;
    let static_bucket = match rank_cache.static_buckets.entry(static_key) {
        Entry::Occupied(entry) => {
            status.static_cache_hit = true;
            entry.into_mut()
        }
        Entry::Vacant(entry) => {
            let bucket = StaticRankBucket::build(
                request.env.dictionary,
                request.edge,
                request.prepared,
                request.env.settings,
                request.edge.edge.penalize_embedded_ascii,
                has_octagram,
                &mut scratch.text_indices,
            );
            if can_insert_static {
                entry.insert(bucket)
            } else {
                uncached_static.insert(bucket)
            }
        }
    };
    let max_entries = static_bucket.max_edge_entries(
        request.env.scoring,
        request.path.edge_count,
        request.env.settings,
    );
    let outcome = score_edge_entries(
        request,
        static_bucket,
        max_entries,
        prior_word_is_ascii,
        user_bucket_scores.as_deref(),
        score_cache,
        &mut scratch.all_parts,
    )?;
    status.scanned_rows = outcome.scanned_rows;
    status.dynamic_score_evals = outcome.dynamic_score_evals;
    let selected = if request.edge.learned_bucket.is_none() {
        if !outcome.top_k_sorted {
            retain_top_sorted(
                &mut scratch.all_parts,
                max_entries,
                relative_scored_entry_order,
            );
        }
        &scratch.all_parts
    } else {
        static_bucket
            .text_groups
            .as_ref()
            .expect("learned bucket prepares text groups")
            .select_relative(&scratch.all_parts, &mut scratch.relative_entries);
        retain_top_sorted(
            &mut scratch.relative_entries,
            max_entries,
            relative_scored_entry_order,
        );
        &scratch.relative_entries
    };
    if let Some(key) = key {
        if rank_cache.buckets.len() < cache_defaults::MAX_BEAM_RANKS {
            if let (Ok(start), Ok(len)) = (
                u32::try_from(rank_cache.bucket_arena.len()),
                u32::try_from(selected.len()),
            ) {
                rank_cache.bucket_arena.extend(selected.iter().map(|entry| {
                    RelativeScoredBeamEntry {
                        parts: entry.parts.with_penalties(0, 0, 0),
                        ..*entry
                    }
                }));
                rank_cache.buckets.insert(key, (start, len));
            }
        }
    }
    scratch
        .ranked_entries
        .extend(selected.iter().map(|entry| ScoredBeamEntry {
            entry: entry.entry,
            scores: entry.parts.scores(request.path),
        }));
    Some(status)
}
