//! Ranked dictionary buckets and bounded beam-entry selection.

use super::BeamDecodeEnv;
use super::learned::{BeamEdge, PreparedBeamEdgeData};
use super::path::ScoredBeamEntry;
use crate::defaults::{cache_defaults, decoder_defaults, ranking_defaults};
use crate::scoring::{
    BUCKET_HAS_ASCII, BUCKET_HAS_MULTI_CHAR, BUCKET_HAS_NON_ASCII, BUCKET_HAS_SINGLE_CHAR,
    BeamEntry, BeamModelSettings, BeamScoreCache, BeamScoringContext, PathScoringContext,
    PreparedBeamBucketData, PreparedEntryMetadata, StaticRearScores,
    octagram_miss_boundary_penalty_q16, octagram_net_score_q16, raw_boundary_penalty_q16,
};
use rustc_hash::FxHashMap as HashMap;
use std::cmp::Ordering;
use std::collections::hash_map::Entry;
use yivacy_dict::MemoryDictionary;
use yivacy_lm::{CollocationUpperQ16, OctagramModel, PreparedOctagramContext, octagram_defaults};
use yivacy_types::{is_cancelled, retain_top_sorted};

#[cfg(test)]
pub(super) use super::rank_cache::beam_rank_cache_key;
use super::rank_cache::beam_rank_cache_key_with_ascii;
pub(super) use super::rank_cache::{
    BeamRankCache, StaticRankBucket, StaticRankCacheKey, StaticRankEntry,
};

#[derive(Clone, Copy)]
pub(super) struct RelativeScoredBeamEntry<'a> {
    pub(super) entry: BeamEntry<'a>,
    pub(super) relative_delta: i64,
    pub(super) octagram: i32,
}

pub(super) struct PreparedTextGroups {
    pub(super) unique_rows: Vec<usize>,
    pub(super) duplicates: Vec<(usize, usize)>,
}

impl PreparedTextGroups {
    pub(super) fn new<'a>(
        rows: &[StaticRankEntry<'a>],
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
            if rows[row_index].relative_delta > selected[group_index].relative_delta {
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

#[derive(Clone, Copy)]
struct EdgeBoundaryPenalties {
    hit: i32,
    miss_non_ascii: i32,
    miss_ascii: i32,
}

impl EdgeBoundaryPenalties {
    fn new(
        has_octagram: bool,
        edge_count: u16,
        prior_word_is_ascii: bool,
        settings: &BeamModelSettings,
    ) -> Self {
        let hit = raw_boundary_penalty_q16(has_octagram, edge_count, prior_word_is_ascii, settings);
        let (miss_non_ascii, miss_ascii) = if has_octagram {
            (
                octagram_miss_boundary_penalty_q16(edge_count, prior_word_is_ascii),
                octagram_miss_boundary_penalty_q16(edge_count, true),
            )
        } else {
            (hit, hit)
        };
        Self {
            hit,
            miss_non_ascii,
            miss_ascii,
        }
    }

    #[inline]
    fn miss_for(self, entry_is_ascii: bool) -> i32 {
        if entry_is_ascii {
            self.miss_ascii
        } else {
            self.miss_non_ascii
        }
    }

    #[inline]
    fn min_miss_for_flags(self, flags: u8) -> i32 {
        if flags & BUCKET_HAS_NON_ASCII == 0 {
            self.miss_ascii
        } else if flags & BUCKET_HAS_ASCII == 0 {
            self.miss_non_ascii
        } else {
            self.miss_non_ascii.min(self.miss_ascii)
        }
    }
}

fn extend_ranked_entries_from_cache<'edge>(
    cached: &[RelativeScoredBeamEntry<'edge>],
    path: &PathScoringContext<'_>,
    edge: &BeamEdge<'_>,
    ranked_entries: &mut Vec<ScoredBeamEntry<'edge>>,
) {
    let edge_penalty = i64::from(edge.edge.penalty_q16);
    ranked_entries.extend(cached.iter().map(|entry| ScoredBeamEntry {
        entry: entry.entry,
        scores: (
            path.score_q16 + entry.relative_delta - edge_penalty,
            path.octagram_score_q16 + i64::from(entry.octagram),
        ),
    }));
}

fn relative_scored_entry_order(
    left: &RelativeScoredBeamEntry<'_>,
    right: &RelativeScoredBeamEntry<'_>,
) -> Ordering {
    right
        .relative_delta
        .cmp(&left.relative_delta)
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
    pub(super) pruned_rows: usize,
}

pub(super) fn resolve_default_max_edge_entries(
    edge: &BeamEdge<'_>,
    prepared: &PreparedBeamEdgeData,
    settings: &BeamModelSettings,
) -> usize {
    if edge.learned_bucket.is_some() {
        return settings.max_edge_entries();
    }
    prepared.dictionary_entries.default_max_edge_entries
}

struct ScoreEdgeOutcome {
    scanned_rows: usize,
    pruned_rows: usize,
    dynamic_score_evals: usize,
    top_k_sorted: bool,
}

#[inline]
fn collocation_upper_for_flags(bounds: CollocationUpperQ16, flags: u8) -> i32 {
    let mut upper = 0i32;
    if flags & BUCKET_HAS_SINGLE_CHAR != 0 {
        upper = upper.max(bounds.single_char);
    }
    if flags & BUCKET_HAS_MULTI_CHAR != 0 {
        upper = upper.max(bounds.multi_char);
    }
    upper
}

#[inline]
pub(super) fn entry_upper_bound(
    base_q16: i32,
    bonus_q16: i32,
    collocation_upper_q16: i32,
    rear_upper_q16: i32,
    has_prior_edge: bool,
    hit_boundary: i32,
    miss_boundary: i32,
) -> i64 {
    let base = i64::from(base_q16);
    let relief_cap = if has_prior_edge { bonus_q16 } else { 0 };
    let miss_boundary_eff = miss_boundary.saturating_sub(relief_cap.min(miss_boundary));
    let miss_upper = base - i64::from(miss_boundary_eff);
    let oct_upper = collocation_upper_q16.max(rear_upper_q16);
    if oct_upper <= 0 {
        return miss_upper;
    }
    let weak_hit_upper =
        miss_upper + i64::from(relief_cap.saturating_sub(miss_boundary).min(oct_upper));
    let hit_boundary_eff = hit_boundary.saturating_sub(relief_cap.min(hit_boundary));
    let hit_upper = base - i64::from(hit_boundary_eff) + i64::from(oct_upper);
    weak_hit_upper.max(hit_upper)
}

/// Checks whether any entry on `edge` can possibly reach `floor` when extending `path`.
///
/// Returns `true` whenever a safe upper bound cannot be proven (e.g. unbounded user
/// context, learned buckets, or uncached terminal rear scores).
#[inline]
pub(super) fn edge_can_reach_floor(
    request: &EdgeRankRequest<'_, '_, '_, '_>,
    prior_word_is_ascii: bool,
    floor: i64,
    rank_cache: &BeamRankCache<'_>,
) -> bool {
    let EdgeRankRequest {
        env,
        path,
        edge,
        prepared,
        ends_input,
        prepared_context,
    } = *request;
    if edge.learned_bucket.is_some() {
        return true;
    }
    let bucket = &prepared.dictionary_entries;
    if bucket.entries.is_empty() {
        return false;
    }
    let user_upper_q16 = if edge.edge.correction_edits > 0 {
        0
    } else if let Some(model) = env.scoring.user_context {
        let Some(history) = env.scoring.history_snapshot(path) else {
            return true;
        };
        let Some((_, ctx_hi)) = model.context_score_bounds_q16(&history.tokens) else {
            return true;
        };
        let weighted_ctx = ctx_hi
            .max(0)
            .saturating_mul(i32::from(env.settings.user_context_weight_percent()))
            / 100;
        weighted_ctx.saturating_add(bucket.max_phrase_bonus_q16.max(0))
    } else {
        0
    };
    let has_octagram = env.scoring.octagram.is_some();
    let is_zero_octagram =
        env.scoring
            .is_zero_octagram(path.edge_count, ends_input, prepared_context);
    let use_rear = !is_zero_octagram && ends_input;
    let rear_upper_q16 = if use_rear {
        match rank_cache.cached_rear_upper_q16(prepared, edge) {
            Some(rear) => rear,
            None => return true,
        }
    } else {
        0
    };
    let shape_flags = bucket.shape_flags;
    let max_base_q16 =
        if edge.edge.penalize_embedded_ascii && (shape_flags & BUCKET_HAS_NON_ASCII == 0) {
            bucket
                .max_score_q16
                .saturating_sub(ranking_defaults::EMBEDDED_LITERAL_PENALTY_Q16)
        } else {
            bucket.max_score_q16
        };
    let boundaries = EdgeBoundaryPenalties::new(
        has_octagram,
        path.edge_count,
        prior_word_is_ascii,
        env.settings,
    );
    let min_miss = boundaries.min_miss_for_flags(shape_flags);
    let has_prior_edge = path.edge_count > 0;
    let bonus_q16 = bucket.max_function_word_bonus_q16;
    let coll_upper = if is_zero_octagram {
        0
    } else {
        prepared_context.map_or(0, |ctx| {
            collocation_upper_for_flags(ctx.collocation_bounds_q16(), shape_flags)
        })
    };
    let delta_upper = entry_upper_bound(
        max_base_q16,
        bonus_q16,
        coll_upper,
        rear_upper_q16,
        has_prior_edge,
        boundaries.hit,
        min_miss,
    ) + i64::from(user_upper_q16);
    let best_score =
        i128::from(path.score_q16) + i128::from(delta_upper) - i128::from(edge.edge.penalty_q16);
    best_score >= i128::from(floor)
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

enum BucketView<'a, 'b> {
    Plain(&'b PreparedBeamBucketData),
    Overlay(&'b mut StaticRankBucket<'a>),
}

impl<'a> BucketView<'a, '_> {
    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Plain(bucket) => bucket.entries.len(),
            Self::Overlay(bucket) => bucket.entries.len(),
        }
    }

    #[inline]
    fn all_same_ascii(&self) -> bool {
        match self {
            Self::Plain(bucket) => bucket.all_same_ascii(),
            Self::Overlay(bucket) => bucket.all_same_ascii(),
        }
    }

    #[inline]
    fn has_nonzero_phrase_bonus(&self) -> bool {
        match self {
            Self::Plain(bucket) => bucket.has_nonzero_phrase_bonus,
            Self::Overlay(bucket) => bucket.has_nonzero_phrase_bonus,
        }
    }

    #[inline]
    fn sorted_by_base_score(&self) -> bool {
        match self {
            Self::Plain(_) => true,
            Self::Overlay(bucket) => bucket.sorted_by_base_score,
        }
    }

    #[inline]
    fn max_function_word_bonus_q16(&self) -> i32 {
        match self {
            Self::Plain(bucket) => bucket.max_function_word_bonus_q16,
            Self::Overlay(bucket) => bucket.max_function_word_bonus_q16,
        }
    }

    #[inline]
    fn max_edge_entries(
        &self,
        scoring: &BeamScoringContext<'_>,
        edge_count: u16,
        settings: &BeamModelSettings,
    ) -> usize {
        match self {
            Self::Plain(bucket) => {
                if scoring.octagram.is_some()
                    && !scoring.has_initial_octagram_context()
                    && edge_count == 0
                {
                    settings
                        .octagram_start_edge_entries()
                        .max(settings.max_edge_entries())
                } else {
                    bucket.default_max_edge_entries
                }
            }
            Self::Overlay(bucket) => bucket.max_edge_entries(scoring, edge_count, settings),
        }
    }

    #[inline]
    fn ensure_rear_scores(&mut self, model: &OctagramModel, prepared: &PreparedBeamEdgeData) {
        match self {
            Self::Plain(bucket) => {
                bucket.ensure_rear_scores(model);
            }
            Self::Overlay(bucket) => {
                bucket.ensure_rear_scores(model, prepared);
            }
        }
    }

    #[inline]
    fn rear_scores(&self) -> Option<&StaticRearScores> {
        match self {
            Self::Plain(bucket) => bucket.cached_rear_scores(),
            Self::Overlay(bucket) => bucket.rear.as_ref(),
        }
    }

    #[inline]
    fn suffix_bounds(&self, row_index: usize) -> (i32, i32, i32, u8) {
        match self {
            Self::Plain(bucket) => (
                bucket.entries[row_index].metadata.score_q16(),
                bucket.suffix_max_function_word_bonus_q16[row_index],
                bucket.suffix_max_phrase_bonus_q16[row_index],
                bucket.suffix_shape_flags[row_index],
            ),
            Self::Overlay(bucket) => (
                bucket.suffix_max_base_q16[row_index],
                bucket.suffix_max_function_word_bonus_q16[row_index],
                bucket.suffix_max_phrase_bonus_q16[row_index],
                bucket.suffix_shape_flags[row_index],
            ),
        }
    }

    #[inline]
    fn row<'b, 'dictionary>(
        &'b self,
        row_index: usize,
        prepared: &'b PreparedBeamEdgeData,
        dictionary: &'dictionary MemoryDictionary,
    ) -> (StaticRankEntry<'a>, &'b PreparedEntryMetadata)
    where
        'dictionary: 'a,
    {
        match self {
            Self::Plain(bucket) => {
                let row = &bucket.entries[row_index];
                let meta = &row.metadata;
                (
                    StaticRankEntry {
                        entry: BeamEntry::Image(dictionary.entry_view(bucket.key_id, row.row_id)),
                        base_q16: meta.score_q16(),
                        function_word_bonus_q16: meta.function_word_bonus_q16(),
                        phrase_bonus_q16: meta.phrase_bonus_q16(),
                        shape_flags: meta.shape_flags(),
                    },
                    meta,
                )
            }
            Self::Overlay(bucket) => {
                let dict_len = prepared.dictionary_entries.entries.len();
                let meta = if row_index < dict_len {
                    &prepared.dictionary_entries.entries[row_index].metadata
                } else {
                    prepared.learned_metadata[row_index - dict_len].as_ref()
                };
                (bucket.entries[row_index], meta)
            }
        }
    }
}

fn score_edge_entries<'data, 'dictionary, 'user, const PRUNE: bool>(
    request: &EdgeRankRequest<'_, '_, 'dictionary, 'user>,
    bucket: &mut BucketView<'data, '_>,
    max_entries: usize,
    prior_word_is_ascii: bool,
    ctx_bounds: Option<(i32, i32)>,
    score_cache: &mut BeamScoreCache<'data>,
    all_parts: &mut Vec<RelativeScoredBeamEntry<'data>>,
) -> Option<ScoreEdgeOutcome>
where
    'dictionary: 'data,
    'user: 'data,
{
    let has_octagram = request.env.scoring.octagram.is_some();
    let octagram_model = request.env.scoring.octagram.filter(|_| {
        !request.env.scoring.is_zero_octagram(
            request.path.edge_count,
            request.ends_input,
            request.prepared_context,
        )
    });
    let use_rear = octagram_model.is_some() && request.ends_input;
    if let Some(model) = octagram_model
        && use_rear
    {
        bucket.ensure_rear_scores(model, request.prepared);
    }
    let has_live_context = octagram_model.is_some()
        && request
            .prepared_context
            .is_some_and(PreparedOctagramContext::has_live_context);
    let rear_scores = use_rear
        .then(|| bucket.rear_scores())
        .flatten()
        .filter(|rear| rear.max_q16 > 0);
    let is_zero_octagram = !has_live_context && rear_scores.is_none();
    let octagram_array = if has_live_context {
        octagram_model.map(OctagramModel::raw_array_view)
    } else {
        None
    };
    let has_prior_edge = request.path.edge_count > 0;
    let is_correction_edge = request.edge.edge.correction_edits > 0;
    let boundaries = EdgeBoundaryPenalties::new(
        has_octagram,
        request.path.edge_count,
        prior_word_is_ascii,
        request.env.settings,
    );
    let all_same_constant_boundary = !has_octagram
        || boundaries.miss_ascii == boundaries.miss_non_ascii
        || bucket.all_same_ascii();
    let user_context = request.env.scoring.user_context;
    let weight_percent = request.env.settings.user_context_weight_percent();
    let ctx_identically_zero = ctx_bounds == Some((0, 0));
    let weighted_ctx_upper =
        ctx_bounds.map(|(_, hi)| hi.max(0).saturating_mul(i32::from(weight_percent)) / 100);
    let user_zero_for_edge =
        user_context.is_none() || (ctx_identically_zero && !bucket.has_nonzero_phrase_bonus());
    let user_bounded_for_edge =
        user_context.is_none() || is_correction_edge || weighted_ctx_upper.is_some();
    let bucket_len = bucket.len();
    let early_stop_on_limit = PRUNE
        && is_zero_octagram
        && user_zero_for_edge
        && bucket.sorted_by_base_score()
        && (!has_prior_edge
            || (bucket.max_function_word_bonus_q16() == 0 && all_same_constant_boundary))
        && max_entries > 0
        && bucket_len > max_entries;
    let can_prune_by_upper_bound = PRUNE
        && !early_stop_on_limit
        && user_bounded_for_edge
        && request.edge.learned_bucket.is_none()
        && max_entries > 0
        && bucket_len > max_entries;
    let collocation_bounds = if has_live_context {
        request
            .prepared_context
            .map(PreparedOctagramContext::collocation_bounds_q16)
            .unwrap_or_default()
    } else {
        CollocationUpperQ16::default()
    };
    let history_key = if !ctx_identically_zero {
        user_context.map(|model| {
            request
                .env
                .scoring
                .history_snapshot(request.path)
                .expect("user context creates a history snapshot")
                .rank_key(model)
        })
    } else {
        None
    };
    all_parts.clear();
    let reserve_rows = if early_stop_on_limit || can_prune_by_upper_bound {
        max_entries
    } else {
        bucket_len
    };
    all_parts.reserve(reserve_rows.saturating_sub(all_parts.len()));
    let mut scanned_rows = 0usize;
    let mut dynamic_score_evals = 0usize;
    let mut top_k_sorted = false;
    let mut threshold = i64::MIN;

    for row_index in 0..bucket_len {
        if is_cancelled(request.env.cancellation) {
            return None;
        }
        let (static_entry, metadata) =
            bucket.row(row_index, request.prepared, request.env.dictionary);
        if can_prune_by_upper_bound && top_k_sorted {
            let (suffix_base, suffix_bonus, suffix_phrase_bonus, suffix_flags) =
                bucket.suffix_bounds(row_index);
            let suffix_miss = boundaries.min_miss_for_flags(suffix_flags);
            let row_miss = boundaries.min_miss_for_flags(static_entry.shape_flags);
            let (suffix_coll, row_coll, suffix_rear, row_rear) = if is_zero_octagram {
                (0, 0, 0, 0)
            } else {
                let (suffix_rear, row_rear) = rear_scores.map_or((0, 0), |rear| {
                    (rear.suffix_max_q16[row_index], rear.q16[row_index])
                });
                (
                    collocation_upper_for_flags(collocation_bounds, suffix_flags),
                    collocation_upper_for_flags(collocation_bounds, static_entry.shape_flags),
                    suffix_rear,
                    row_rear,
                )
            };
            let (suffix_user_upper, row_user_upper) =
                if user_context.is_none() || is_correction_edge {
                    (0, 0)
                } else {
                    let ctx_hi = weighted_ctx_upper.unwrap_or(0);
                    (
                        ctx_hi.saturating_add(suffix_phrase_bonus),
                        ctx_hi.saturating_add(static_entry.phrase_bonus_q16.max(0)),
                    )
                };
            let suffix_upper = entry_upper_bound(
                suffix_base,
                suffix_bonus,
                suffix_coll,
                suffix_rear,
                has_prior_edge,
                boundaries.hit,
                suffix_miss,
            ) + i64::from(suffix_user_upper);
            let row_upper = entry_upper_bound(
                static_entry.base_q16,
                static_entry.function_word_bonus_q16,
                row_coll,
                row_rear,
                has_prior_edge,
                boundaries.hit,
                row_miss,
            ) + i64::from(row_user_upper);
            // Strict `<` is required because ties break by ascending text, then code.
            if suffix_upper < threshold {
                break;
            }
            if row_upper < threshold {
                continue;
            }
        }
        scanned_rows += 1;
        let octagram_score = if is_zero_octagram {
            0
        } else if let Some(array) = octagram_array {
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
            let mut raw_score = OctagramModel::score_prepared_word_context_in(array, context, word);
            if let Some(rear) = rear_scores {
                raw_score = raw_score.max(rear.raw[row_index]);
            }
            if raw_score == octagram_defaults::NON_COLLOCATION_PENALTY {
                0
            } else {
                octagram_net_score_q16(raw_score)
            }
        } else {
            rear_scores
                .expect("non-zero octagram without live context requires rear scores")
                .q16[row_index]
        };
        let raw_user_score = match user_context {
            None => 0,
            Some(_) if ctx_identically_zero => static_entry.phrase_bonus_q16,
            Some(model) => score_cache.user_score_q16_prepared(
                model,
                history_key
                    .as_ref()
                    .expect("non-zero user context computes a history rank key"),
                static_entry.entry,
                metadata,
            ),
        };
        let user_score = if is_correction_edge {
            raw_user_score.min(0)
        } else {
            raw_user_score
        };
        let is_ascii = static_entry.is_ascii();
        let raw_boundary = if has_octagram {
            let miss = boundaries.miss_for(is_ascii);
            if octagram_score <= 0 {
                miss
            } else {
                boundaries.hit.min(miss.saturating_add(octagram_score))
            }
        } else {
            boundaries.hit
        };
        let boundary_relief = if has_prior_edge {
            static_entry.function_word_bonus_q16.min(raw_boundary)
        } else {
            0
        };
        let boundary_penalty = raw_boundary.saturating_sub(boundary_relief);
        let candidate = RelativeScoredBeamEntry {
            entry: static_entry.entry,
            relative_delta: i64::from(static_entry.base_q16)
                + i64::from(user_score)
                + i64::from(octagram_score)
                - i64::from(boundary_penalty),
            octagram: octagram_score,
        };
        if !top_k_sorted {
            all_parts.push(candidate);
            if all_parts.len() == max_entries {
                if early_stop_on_limit {
                    top_k_sorted = true;
                    break;
                }
                if can_prune_by_upper_bound {
                    all_parts.sort_unstable_by(relative_scored_entry_order);
                    top_k_sorted = true;
                    threshold = all_parts[max_entries - 1].relative_delta;
                }
            }
        } else if relative_scored_entry_order(&candidate, &all_parts[max_entries - 1])
            == Ordering::Less
        {
            insert_top_sorted(all_parts, candidate);
            threshold = all_parts[max_entries - 1].relative_delta;
        }
    }
    Some(ScoreEdgeOutcome {
        scanned_rows,
        pruned_rows: bucket_len.saturating_sub(scanned_rows),
        dynamic_score_evals,
        top_k_sorted,
    })
}

pub(super) fn rank_edge_entries_with_mode<'data, 'dictionary, 'user, const PRUNE: bool>(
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
    if let Some(key) = key.as_ref()
        && let Some(&(start, len)) = rank_cache.buckets.get(key)
    {
        status.cache_hit = true;
        let start = start as usize;
        let cached = &rank_cache.bucket_arena[start..start + len as usize];
        extend_ranked_entries_from_cache(
            cached,
            request.path,
            request.edge,
            &mut scratch.ranked_entries,
        );
        return Some(status);
    }
    let needs_overlay =
        request.edge.learned_bucket.is_some() || request.edge.edge.penalize_embedded_ascii;
    let mut uncached_static = None;
    let mut bucket = if needs_overlay {
        let static_key = StaticRankCacheKey::new(request.prepared, request.edge);
        status.static_cache_lookup = true;
        let can_insert_static =
            rank_cache.static_buckets.len() < cache_defaults::MAX_STATIC_BEAM_RANKS;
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
                    &mut scratch.text_indices,
                );
                if can_insert_static {
                    entry.insert(bucket)
                } else {
                    uncached_static.insert(bucket)
                }
            }
        };
        BucketView::Overlay(static_bucket)
    } else {
        BucketView::Plain(&request.prepared.dictionary_entries)
    };
    let max_entries = bucket.max_edge_entries(
        request.env.scoring,
        request.path.edge_count,
        request.env.settings,
    );
    let ctx_bounds = request.env.scoring.user_context.and_then(|model| {
        let history = request.env.scoring.history_snapshot(request.path)?;
        model.context_score_bounds_q16(&history.tokens)
    });
    let outcome = score_edge_entries::<PRUNE>(
        request,
        &mut bucket,
        max_entries,
        prior_word_is_ascii,
        ctx_bounds,
        score_cache,
        &mut scratch.all_parts,
    )?;
    status.scanned_rows = outcome.scanned_rows;
    status.pruned_rows = outcome.pruned_rows;
    status.dynamic_score_evals = outcome.dynamic_score_evals;
    let selected = match &bucket {
        BucketView::Plain(_) => {
            if !outcome.top_k_sorted {
                retain_top_sorted(
                    &mut scratch.all_parts,
                    max_entries,
                    relative_scored_entry_order,
                );
            }
            &scratch.all_parts
        }
        BucketView::Overlay(static_bucket) => {
            if request.edge.learned_bucket.is_none() {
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
            }
        }
    };
    if let Some(key) = key
        && rank_cache.buckets.len() < cache_defaults::MAX_BEAM_RANKS
        && let (Ok(start), Ok(len)) = (
            u32::try_from(rank_cache.bucket_arena.len()),
            u32::try_from(selected.len()),
        )
    {
        rank_cache.bucket_arena.extend_from_slice(selected);
        rank_cache.buckets.insert(key, (start, len));
    }
    let edge_penalty = i64::from(request.edge.edge.penalty_q16);
    scratch
        .ranked_entries
        .extend(selected.iter().map(|entry| ScoredBeamEntry {
            entry: entry.entry,
            scores: (
                request.path.score_q16 + entry.relative_delta - edge_penalty,
                request.path.octagram_score_q16 + i64::from(entry.octagram),
            ),
        }));
    Some(status)
}
