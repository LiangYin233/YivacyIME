//! History-independent static buckets, user score buckets, and per-position rank cache.

use super::BeamDecodeEnv;
use super::edge_ranking::{
    PreparedTextGroups, RelativeScoredBeamEntry, resolve_default_max_edge_entries,
};
use super::learned::{BeamEdge, PreparedBeamEdgeData};
use crate::defaults::{cache_defaults, ranking_defaults};
use crate::scoring::{
    BUCKET_HAS_ASCII, BUCKET_HAS_NON_ASCII, BeamEntry, BeamModelSettings, BeamScoreCache,
    BeamScoringContext, HistoryRankKey, PathScoringContext, PreparedBeamBucket, entry_shape_flags,
    function_word_bonus_q16, octagram_net_score_q16,
};
use rustc_hash::FxHashMap as HashMap;
use std::sync::Arc;
use yivacy_dict::MemoryDictionary;
use yivacy_lm::{
    OctagramModel, OctagramScoringContextKey, PreparedOctagramContext, octagram_defaults,
};
use yivacy_types::{ContextScoreSnapshot, is_cancelled};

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
pub(super) struct StaticRankCacheKey {
    dictionary_bucket_identity: usize,
    learned_bucket_identity: Option<usize>,
    penalize_embedded_ascii: bool,
    has_octagram: bool,
}

impl StaticRankCacheKey {
    pub(super) fn new(
        prepared: &PreparedBeamEdgeData,
        edge: &BeamEdge<'_>,
        has_octagram: bool,
    ) -> Self {
        Self {
            dictionary_bucket_identity: prepared.dictionary_bucket_identity(),
            learned_bucket_identity: PreparedBeamEdgeData::learned_bucket_identity(edge),
            penalize_embedded_ascii: edge.edge.penalize_embedded_ascii,
            has_octagram,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct StaticRankEntry<'a> {
    pub(super) entry: BeamEntry<'a>,
    pub(super) base_q16: i32,
    pub(super) function_word_bonus_q16: i32,
    pub(super) phrase_bonus_q16: i32,
    pub(super) shape_flags: u8,
}

impl StaticRankEntry<'_> {
    #[inline]
    pub(super) fn is_ascii(self) -> bool {
        self.shape_flags & BUCKET_HAS_ASCII != 0
    }
}

pub(super) struct StaticRearScores {
    /// Stores `NON_COLLOCATION_PENALTY` when absent or `<= baseline` for branchless `.max(...)`.
    pub(super) raw: Box<[f64]>,
    pub(super) q16: Box<[i32]>,
    pub(super) suffix_max_q16: Box<[i32]>,
    pub(super) max_q16: i32,
}

pub(super) struct StaticRankBucket<'a> {
    // Keeps the backing dictionary bucket alive so its pointer identity cannot be recycled.
    _dictionary_bucket: PreparedBeamBucket,
    pub(super) entries: Box<[StaticRankEntry<'a>]>,
    pub(super) suffix_max_base_q16: Box<[i32]>,
    pub(super) suffix_max_function_word_bonus_q16: Box<[i32]>,
    pub(super) suffix_max_phrase_bonus_q16: Box<[i32]>,
    pub(super) suffix_shape_flags: Box<[u8]>,
    pub(super) sorted_by_base_score: bool,
    pub(super) max_function_word_bonus_q16: i32,
    pub(super) has_nonzero_phrase_bonus: bool,
    pub(super) default_max_edge_entries: usize,
    pub(super) text_groups: Option<PreparedTextGroups>,
    pub(super) rear: Option<StaticRearScores>,
}

impl<'a> StaticRankBucket<'a> {
    #[expect(
        clippy::too_many_arguments,
        reason = "internal static bucket builder takes borrowed decode inputs directly"
    )]
    pub(super) fn build<'dictionary, 'user>(
        dictionary: &'dictionary MemoryDictionary,
        edge: &BeamEdge<'user>,
        prepared: &PreparedBeamEdgeData,
        settings: &BeamModelSettings,
        penalize_embedded_ascii: bool,
        has_octagram: bool,
        user_context: Option<&dyn ContextScoreSnapshot>,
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
        let mut has_nonzero_phrase_bonus = false;
        for (entry, metadata) in prepared.prepared_entries(edge, dictionary) {
            let text = entry.text();
            let shape_flags = entry_shape_flags(text, has_octagram);
            let ascii_penalty =
                if embedded_literal_penalty_q16 > 0 && (shape_flags & BUCKET_HAS_ASCII != 0) {
                    embedded_literal_penalty_q16
                } else {
                    0
                };
            let bonus = function_word_bonus_q16(text, entry.code(), has_octagram);
            let phrase_bonus_q16 = metadata.phrase_bonus_q16_with(user_context, entry);
            has_nonzero_phrase_bonus |= phrase_bonus_q16 != 0;
            entries.push(StaticRankEntry {
                entry,
                base_q16: metadata.score_q16().saturating_sub(ascii_penalty),
                function_word_bonus_q16: bonus,
                phrase_bonus_q16,
                shape_flags,
            });
        }
        let mut suffix_max_base_q16 = vec![i32::MIN; entries.len()];
        let mut suffix_max_function_word_bonus_q16 = vec![0i32; entries.len()];
        let mut suffix_max_phrase_bonus_q16 = vec![0i32; entries.len()];
        let mut suffix_shape_flags = vec![0u8; entries.len()];
        let mut running_base = i32::MIN;
        let mut running_bonus = 0i32;
        let mut running_phrase_bonus = 0i32;
        let mut running_flags = 0u8;
        for index in (0..entries.len()).rev() {
            let entry = &entries[index];
            running_base = running_base.max(entry.base_q16);
            running_bonus = running_bonus.max(entry.function_word_bonus_q16);
            running_phrase_bonus = running_phrase_bonus.max(entry.phrase_bonus_q16.max(0));
            running_flags |= entry.shape_flags;
            suffix_max_base_q16[index] = running_base;
            suffix_max_function_word_bonus_q16[index] = running_bonus;
            suffix_max_phrase_bonus_q16[index] = running_phrase_bonus;
            suffix_shape_flags[index] = running_flags;
        }
        let max_function_word_bonus_q16 = suffix_max_function_word_bonus_q16
            .first()
            .copied()
            .unwrap_or(0);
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
            suffix_max_base_q16: suffix_max_base_q16.into_boxed_slice(),
            suffix_max_function_word_bonus_q16: suffix_max_function_word_bonus_q16
                .into_boxed_slice(),
            suffix_max_phrase_bonus_q16: suffix_max_phrase_bonus_q16.into_boxed_slice(),
            suffix_shape_flags: suffix_shape_flags.into_boxed_slice(),
            sorted_by_base_score,
            max_function_word_bonus_q16,
            has_nonzero_phrase_bonus,
            default_max_edge_entries,
            text_groups,
            rear: None,
        }
    }

    pub(super) fn all_same_ascii(&self) -> bool {
        let flags = self.suffix_shape_flags.first().copied().unwrap_or(0);
        (flags & (BUCKET_HAS_ASCII | BUCKET_HAS_NON_ASCII))
            != (BUCKET_HAS_ASCII | BUCKET_HAS_NON_ASCII)
    }

    pub(super) fn max_edge_entries(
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

    pub(super) fn ensure_rear_scores(
        &mut self,
        model: &OctagramModel,
        prepared: &PreparedBeamEdgeData,
    ) {
        if self.rear.is_some() {
            return;
        }
        let baseline = octagram_defaults::NON_COLLOCATION_PENALTY;
        let mut raw = Vec::with_capacity(self.entries.len());
        let mut q16 = Vec::with_capacity(self.entries.len());
        for metadata in prepared.prepared_metadata() {
            let rear_raw = metadata
                .octagram_word()
                .and_then(|word| model.rear_score_raw(word))
                .filter(|&value| value > baseline);
            let net_q16 = rear_raw.map_or(0, |value| octagram_net_score_q16(value).max(0));
            raw.push(rear_raw.unwrap_or(baseline));
            q16.push(net_q16);
        }
        let mut suffix_max_q16 = vec![0i32; q16.len()];
        let mut running_rear = 0i32;
        for index in (0..q16.len()).rev() {
            running_rear = running_rear.max(q16[index]);
            suffix_max_q16[index] = running_rear;
        }
        let max_q16 = suffix_max_q16.first().copied().unwrap_or(0);
        self.rear = Some(StaticRearScores {
            raw: raw.into_boxed_slice(),
            q16: q16.into_boxed_slice(),
            suffix_max_q16: suffix_max_q16.into_boxed_slice(),
            max_q16,
        });
    }
}

#[derive(Hash, Eq, PartialEq)]
pub(super) struct UserBucketCacheKey {
    dictionary_bucket_identity: usize,
    learned_bucket_identity: Option<usize>,
    history: HistoryRankKey,
    weight_percent: u8,
}

#[derive(Default)]
pub(super) struct BeamRankCache<'a> {
    pub(super) buckets: HashMap<BeamRankCacheKey, (u32, u32)>,
    pub(super) bucket_arena: Vec<RelativeScoredBeamEntry<'a>>,
    pub(super) static_buckets: HashMap<StaticRankCacheKey, StaticRankBucket<'a>>,
    pub(super) user_buckets: HashMap<UserBucketCacheKey, Arc<[i32]>>,
    pub(super) user_bucket_rows: usize,
}

impl BeamRankCache<'_> {
    pub(super) fn begin_position(&mut self) {
        self.buckets.clear();
        self.bucket_arena.clear();
        self.user_buckets.clear();
        self.user_bucket_rows = 0;
    }

    pub(super) fn cached_rear_upper_q16(
        &self,
        prepared: &PreparedBeamEdgeData,
        edge: &BeamEdge<'_>,
        has_octagram: bool,
    ) -> Option<i32> {
        let key = StaticRankCacheKey::new(prepared, edge, has_octagram);
        let bucket = self.static_buckets.get(&key)?;
        bucket.rear.as_ref().map(|rear| rear.max_q16)
    }

    pub(super) fn user_bucket_scores<'data, 'dictionary, 'user>(
        user_buckets: &mut HashMap<UserBucketCacheKey, Arc<[i32]>>,
        user_bucket_rows: &mut usize,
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
        if let Some(scores) = user_buckets.get(&key) {
            return Some(Some(Arc::clone(scores)));
        }
        let row_count = prepared.row_count(edge);
        if row_count > cache_defaults::MAX_USER_BUCKET_ROWS.saturating_sub(*user_bucket_rows) {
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
        *user_bucket_rows += row_count;
        user_buckets.insert(key, Arc::clone(&scores));
        Some(Some(scores))
    }
}

pub(super) fn beam_rank_cache_key_with_ascii(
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
