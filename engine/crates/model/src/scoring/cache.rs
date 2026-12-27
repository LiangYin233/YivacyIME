//! Prepared dictionary buckets and per-query score caches for beam decoding.

use super::{
    BeamModelSettings, HistoryRankKey, entry_shape_flags, function_word_bonus_q16,
    octagram_net_score_q16, weighted_user_score_q16,
};
use crate::analysis::SegmentEdge;
use crate::defaults::{cache_defaults, decoder_defaults};
use rustc_hash::FxHashMap as HashMap;
use std::sync::{Arc, OnceLock};
use yivacy_dict::{DictionaryEntryView, MemoryDictionary};
use yivacy_lm::{
    OctagramContextCache, OctagramModel, PreparedOctagramContext, PreparedOctagramWord,
    octagram_defaults,
};
use yivacy_types::{ContextScoreSnapshot, LearnedWord};

/// Internal decoder view over a mapped dictionary row or a learned word.
#[derive(Clone, Copy)]
pub(crate) enum BeamEntry<'a> {
    Image(DictionaryEntryView<'a>),
    Learned(&'a LearnedWord),
}

impl<'a> BeamEntry<'a> {
    pub(crate) fn text(self) -> &'a str {
        match self {
            Self::Image(entry) => entry.text(),
            Self::Learned(word) => word.text.as_str(),
        }
    }

    pub(crate) fn code(self) -> &'a str {
        match self {
            Self::Image(entry) => entry.code(),
            Self::Learned(word) => word.code.as_str(),
        }
    }

    fn weight(self) -> i32 {
        match self {
            Self::Image(entry) => entry.weight(),
            Self::Learned(_) => 0,
        }
    }

    pub(crate) fn annotation(self) -> Option<&'a str> {
        match self {
            Self::Image(entry) => entry.annotation(),
            Self::Learned(_) => None,
        }
    }
}

pub(crate) struct PreparedBeamEntry {
    pub(crate) row_id: u32,
    pub(crate) metadata: PreparedEntryMetadata,
}

pub(crate) const BUCKET_HAS_ASCII: u8 = 1 << 0;
pub(crate) const BUCKET_HAS_NON_ASCII: u8 = 1 << 1;
pub(crate) const BUCKET_HAS_SINGLE_CHAR: u8 = 1 << 2;
pub(crate) const BUCKET_HAS_MULTI_CHAR: u8 = 1 << 3;

pub(crate) struct StaticRearScores {
    /// Stores `NON_COLLOCATION_PENALTY` when absent or `<= baseline` for branchless `.max(...)`.
    pub(crate) raw: Box<[f64]>,
    pub(crate) q16: Box<[i32]>,
    pub(crate) suffix_max_q16: Box<[i32]>,
    pub(crate) max_q16: i32,
}

impl StaticRearScores {
    pub(crate) fn build<'a>(
        model: &OctagramModel,
        metadata: impl Iterator<Item = &'a PreparedEntryMetadata>,
    ) -> Self {
        let baseline = octagram_defaults::NON_COLLOCATION_PENALTY;
        let (capacity, _) = metadata.size_hint();
        let mut raw = Vec::with_capacity(capacity);
        let mut q16 = Vec::with_capacity(capacity);
        for entry in metadata {
            let rear_raw = entry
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
        Self {
            raw: raw.into_boxed_slice(),
            q16: q16.into_boxed_slice(),
            suffix_max_q16: suffix_max_q16.into_boxed_slice(),
            max_q16,
        }
    }
}

pub(crate) struct PreparedBeamBucketData {
    pub(crate) key_id: u32,
    pub(crate) entries: Box<[PreparedBeamEntry]>,
    pub(crate) suffix_max_function_word_bonus_q16: Box<[i32]>,
    pub(crate) suffix_max_phrase_bonus_q16: Box<[i32]>,
    pub(crate) suffix_shape_flags: Box<[u8]>,
    pub(crate) max_score_q16: i32,
    pub(crate) max_function_word_bonus_q16: i32,
    pub(crate) max_phrase_bonus_q16: i32,
    pub(crate) shape_flags: u8,
    pub(crate) has_nonzero_phrase_bonus: bool,
    pub(crate) default_max_edge_entries: usize,
    rear: OnceLock<StaticRearScores>,
}

impl PreparedBeamBucketData {
    pub(crate) fn ensure_rear_scores(&self, model: &OctagramModel) -> &StaticRearScores {
        self.rear.get_or_init(|| {
            StaticRearScores::build(model, self.entries.iter().map(|e| &e.metadata))
        })
    }

    pub(crate) fn cached_rear_scores(&self) -> Option<&StaticRearScores> {
        self.rear.get()
    }

    pub(crate) fn cached_rear_max_q16(&self) -> Option<i32> {
        self.rear.get().map(|rear| rear.max_q16)
    }

    pub(crate) fn all_same_ascii(&self) -> bool {
        (self.shape_flags & (BUCKET_HAS_ASCII | BUCKET_HAS_NON_ASCII))
            != (BUCKET_HAS_ASCII | BUCKET_HAS_NON_ASCII)
    }
}

pub(crate) type PreparedBeamBucket = Arc<PreparedBeamBucketData>;

pub(crate) struct PreparedEntryMetadata {
    score_q16: i32,
    octagram_word: Option<PreparedOctagramWord>,
    function_word_bonus_q16: i32,
    shape_flags: u8,
    phrase_bonus_q16: i32,
}

impl PreparedEntryMetadata {
    pub(crate) fn new(
        entry: BeamEntry<'_>,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
        phrase_bonus_q16: i32,
    ) -> Self {
        let score_q16 = match entry {
            BeamEntry::Image(_) => settings.weight_scale.score_q16(entry.weight()),
            BeamEntry::Learned(_) => settings.weight_scale.learned_score_q16(),
        };
        let has_octagram = octagram.is_some();
        let text = entry.text();
        Self {
            score_q16,
            octagram_word: octagram.map(|model| model.prepare_word(text)),
            function_word_bonus_q16: function_word_bonus_q16(text, entry.code(), has_octagram),
            shape_flags: entry_shape_flags(text, has_octagram),
            phrase_bonus_q16,
        }
    }

    pub(crate) fn score_q16(&self) -> i32 {
        self.score_q16
    }

    pub(crate) fn octagram_word(&self) -> Option<&PreparedOctagramWord> {
        self.octagram_word.as_ref()
    }

    pub(crate) fn function_word_bonus_q16(&self) -> i32 {
        self.function_word_bonus_q16
    }

    pub(crate) fn shape_flags(&self) -> u8 {
        self.shape_flags
    }

    pub(crate) fn phrase_bonus_q16(&self) -> i32 {
        self.phrase_bonus_q16
    }

    fn user_score_q16(
        &self,
        model: &dyn ContextScoreSnapshot,
        history_tokens: &[String],
        entry_text: &str,
        weight_percent: u8,
    ) -> i32 {
        let context_score = model.score_context_q16(history_tokens, entry_text);
        weighted_user_score_q16(context_score, self.phrase_bonus_q16, weight_percent)
    }
}

#[derive(Default)]
pub(crate) struct PreparedEntryCache {
    dictionary_owner_id: u64,
    octagram_owner_id: Option<u64>,
    user_context_owner_id: Option<u64>,
    buckets: HashMap<u32, PreparedBeamBucket>,
    #[cfg(feature = "benchmark-timings")]
    prepared_rows: usize,
    #[cfg(feature = "benchmark-timings")]
    pub(crate) bucket_cache_hits: u64,
}

/// Scores reused across paths in one beam decode with immutable scoring models.
pub(crate) struct BeamScoreCache<'data> {
    limit: usize,
    weight_percent: u8,
    octagram_contexts: &'data mut OctagramContextCache,
    pub(super) user_scores: HashMap<(HistoryRankKey, &'data str, &'data str), i32>,
}

impl<'data> BeamScoreCache<'data> {
    pub(crate) fn new(
        octagram_contexts: &'data mut OctagramContextCache,
        weight_percent: u8,
    ) -> Self {
        Self {
            limit: cache_defaults::MAX_BEAM_USER_SCORES,
            weight_percent,
            octagram_contexts,
            user_scores: HashMap::default(),
        }
    }

    pub(crate) fn prepare_octagram_history(
        &mut self,
        model: &OctagramModel,
        history: &[char],
    ) -> PreparedOctagramContext {
        self.octagram_contexts
            .prepare_history_cached(model, history)
    }

    pub(crate) fn user_score_q16_prepared(
        &mut self,
        model: &dyn ContextScoreSnapshot,
        history_key: &HistoryRankKey,
        entry: BeamEntry<'data>,
        prepared_entry: &PreparedEntryMetadata,
    ) -> i32 {
        let key = (history_key.clone(), entry.code(), entry.text());
        if let Some(&score_q16) = self.user_scores.get(&key) {
            return score_q16;
        }
        let score_q16 = prepared_entry.user_score_q16(
            model,
            &history_key.tokens,
            entry.text(),
            self.weight_percent,
        );
        if self.user_scores.len() < self.limit {
            self.user_scores.insert(key, score_q16);
        }
        score_q16
    }
}

impl PreparedEntryCache {
    /// Prepares bucket caching for one decode.
    ///
    /// Cross-refresh reuse assumes `BeamModelSettings` is derived solely from
    /// `(dictionary, octagram.is_some())`, so owner IDs uniquely identify it.
    pub(crate) fn prepare_for_decode(
        &mut self,
        dictionary_owner_id: u64,
        octagram_owner_id: Option<u64>,
        user_context_owner_id: Option<u64>,
    ) {
        if self.dictionary_owner_id != dictionary_owner_id
            || self.octagram_owner_id != octagram_owner_id
            || self.user_context_owner_id != user_context_owner_id
        {
            self.buckets.clear();
            self.dictionary_owner_id = dictionary_owner_id;
            self.octagram_owner_id = octagram_owner_id;
            self.user_context_owner_id = user_context_owner_id;
        } else if self.buckets.len() > (cache_defaults::MAX_PREPARED_BUCKETS * 3) / 4 {
            self.buckets.clear();
        }
        #[cfg(feature = "benchmark-timings")]
        {
            self.prepared_rows = 0;
            self.bucket_cache_hits = 0;
        }
    }

    #[cfg(feature = "benchmark-timings")]
    pub(crate) fn row_count(&self) -> usize {
        self.prepared_rows
    }

    #[cfg(feature = "benchmark-timings")]
    pub(crate) fn bucket_count(&self) -> usize {
        self.buckets.len()
    }

    pub(crate) fn prepare_learned_word(
        &mut self,
        word: &LearnedWord,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
        user_context: Option<&dyn ContextScoreSnapshot>,
    ) -> Arc<PreparedEntryMetadata> {
        #[cfg(feature = "benchmark-timings")]
        {
            self.prepared_rows += 1;
        }
        let phrase_bonus_q16 =
            user_context.map_or(0, |model| model.phrase_bonus_q16(&word.code, &word.text));
        Arc::new(PreparedEntryMetadata::new(
            BeamEntry::Learned(word),
            settings,
            octagram,
            phrase_bonus_q16,
        ))
    }

    pub(crate) fn get_or_prepare_bucket(
        &mut self,
        dictionary: &MemoryDictionary,
        edge: &SegmentEdge,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
        user_context: Option<&dyn ContextScoreSnapshot>,
    ) -> PreparedBeamBucket {
        let Some(key) = edge.key_id().or_else(|| {
            let (code, reading) = edge.owned_parts()?;
            dictionary.resolve_edge_key_id(code, Some(reading))
        }) else {
            static EMPTY: std::sync::LazyLock<PreparedBeamBucket> =
                std::sync::LazyLock::new(|| {
                    Arc::new(PreparedBeamBucketData {
                        key_id: 0,
                        entries: Box::default(),
                        suffix_max_function_word_bonus_q16: Box::default(),
                        suffix_max_phrase_bonus_q16: Box::default(),
                        suffix_shape_flags: Box::default(),
                        max_score_q16: i32::MIN,
                        max_function_word_bonus_q16: 0,
                        max_phrase_bonus_q16: 0,
                        shape_flags: 0,
                        has_nonzero_phrase_bonus: false,
                        default_max_edge_entries: decoder_defaults::MAX_EDGE_ENTRIES,
                        rear: OnceLock::new(),
                    })
                });
            return Arc::clone(&EMPTY);
        };
        if let Some(bucket) = self.buckets.get(&key) {
            #[cfg(feature = "benchmark-timings")]
            {
                self.bucket_cache_hits += 1;
            }
            return Arc::clone(bucket);
        }

        let entries =
            prepare_bucket_entries(dictionary, key, edge, settings, octagram, user_context);
        let len = entries.len();
        let mut suffix_max_function_word_bonus_q16 = vec![0i32; len];
        let mut suffix_max_phrase_bonus_q16 = vec![0i32; len];
        let mut suffix_shape_flags = vec![0u8; len];
        let mut running_bonus = 0i32;
        let mut running_phrase_bonus = 0i32;
        let mut running_flags = 0u8;
        let mut has_nonzero_phrase_bonus = false;
        for index in (0..len).rev() {
            let meta = &entries[index].metadata;
            let phrase_bonus_q16 = meta.phrase_bonus_q16();
            has_nonzero_phrase_bonus |= phrase_bonus_q16 != 0;
            running_bonus = running_bonus.max(meta.function_word_bonus_q16());
            running_phrase_bonus = running_phrase_bonus.max(phrase_bonus_q16.max(0));
            running_flags |= meta.shape_flags();
            suffix_max_function_word_bonus_q16[index] = running_bonus;
            suffix_max_phrase_bonus_q16[index] = running_phrase_bonus;
            suffix_shape_flags[index] = running_flags;
        }
        let max_score_q16 = entries
            .first()
            .map_or(i32::MIN, |row| row.metadata.score_q16());
        let max_function_word_bonus_q16 = suffix_max_function_word_bonus_q16
            .first()
            .copied()
            .unwrap_or(0);
        let max_phrase_bonus_q16 = suffix_max_phrase_bonus_q16.first().copied().unwrap_or(0);
        let shape_flags = suffix_shape_flags.first().copied().unwrap_or(0);
        let default_max_edge_entries = resolve_plain_max_edge_entries(&entries, settings);
        #[cfg(feature = "benchmark-timings")]
        {
            self.prepared_rows += len;
        }
        let bucket: PreparedBeamBucket = Arc::new(PreparedBeamBucketData {
            key_id: key,
            entries: entries.into_boxed_slice(),
            suffix_max_function_word_bonus_q16: suffix_max_function_word_bonus_q16
                .into_boxed_slice(),
            suffix_max_phrase_bonus_q16: suffix_max_phrase_bonus_q16.into_boxed_slice(),
            suffix_shape_flags: suffix_shape_flags.into_boxed_slice(),
            max_score_q16,
            max_function_word_bonus_q16,
            max_phrase_bonus_q16,
            shape_flags,
            has_nonzero_phrase_bonus,
            default_max_edge_entries,
            rear: OnceLock::new(),
        });
        if self.buckets.len() < cache_defaults::MAX_PREPARED_BUCKETS {
            self.buckets.insert(key, Arc::clone(&bucket));
        }
        bucket
    }
}

fn resolve_plain_max_edge_entries(
    entries: &[PreparedBeamEntry],
    settings: &BeamModelSettings,
) -> usize {
    let max_edge_entries = settings.max_edge_entries();
    if max_edge_entries != decoder_defaults::MAX_EDGE_ENTRIES || entries.len() <= max_edge_entries {
        return max_edge_entries;
    }
    let rank16_score = entries[max_edge_entries - 1].metadata.score_q16();
    let tail_index = decoder_defaults::EXTENDED_EDGE_ENTRIES
        .min(entries.len())
        .saturating_sub(1);
    let tail_score = entries[tail_index].metadata.score_q16();
    if rank16_score.saturating_sub(tail_score) <= decoder_defaults::EDGE_ENTRY_EXTENSION_GAP_Q16 {
        decoder_defaults::EXTENDED_EDGE_ENTRIES.min(entries.len())
    } else {
        max_edge_entries
    }
}

fn octagram_bucket_limit(edge: &SegmentEdge, settings: &BeamModelSettings) -> usize {
    let is_multi_syllable = edge.syllable_len().is_some_and(|len| len > 1);
    let limit = if is_multi_syllable {
        settings.max_octagram_multi_syllable_entries()
    } else {
        settings.max_octagram_single_syllable_entries()
    };
    limit.max(settings.max_edge_entries())
}

fn static_entry_order(
    left: (DictionaryEntryView<'_>, i32),
    right: (DictionaryEntryView<'_>, i32),
) -> std::cmp::Ordering {
    right
        .1
        .cmp(&left.1)
        .then_with(|| left.0.text().cmp(right.0.text()))
        .then_with(|| left.0.code().cmp(right.0.code()))
}

fn prepare_bucket_entries(
    dictionary: &MemoryDictionary,
    key_id: u32,
    edge: &SegmentEdge,
    settings: &BeamModelSettings,
    octagram: Option<&OctagramModel>,
    user_context: Option<&dyn ContextScoreSnapshot>,
) -> Vec<PreparedBeamEntry> {
    let max_edge_entries = settings.max_edge_entries();
    let plain_bucket_limit = if max_edge_entries == decoder_defaults::MAX_EDGE_ENTRIES {
        decoder_defaults::EXTENDED_EDGE_ENTRIES
    } else {
        max_edge_entries
    };
    let limit = if octagram.is_some() {
        Some(octagram_bucket_limit(edge, settings))
    } else if user_context.is_none() {
        Some(plain_bucket_limit)
    } else {
        None
    };
    let code_phrase_zero = user_context.is_some_and(|snapshot| {
        snapshot.code_phrase_bonus_bounds_q16(dictionary.key_code(key_id)) == Some((0, 0))
    });
    let build_entry = |entry: DictionaryEntryView<'_>| {
        let phrase_bonus_q16 = match user_context {
            Some(snapshot) if !code_phrase_zero => {
                snapshot.phrase_bonus_q16(entry.code(), entry.text())
            }
            _ => 0,
        };
        PreparedBeamEntry {
            row_id: entry.row_id(),
            metadata: PreparedEntryMetadata::new(
                BeamEntry::Image(entry),
                settings,
                octagram,
                phrase_bonus_q16,
            ),
        }
    };
    let mut entries: Vec<_> = match (limit, octagram.is_some(), user_context) {
        (Some(limit), true, Some(snapshot)) => {
            let mut all_rows = dictionary.lookup_key(key_id, usize::MAX);
            let mut selected: Vec<_> = all_rows.by_ref().take(limit).map(&build_entry).collect();
            selected.extend(
                all_rows
                    .filter(|entry| {
                        snapshot.phrase_bonus_q16(entry.code(), entry.text()) > 0
                            || snapshot.is_permanent_phrase(entry.code(), entry.text())
                    })
                    .map(&build_entry),
            );
            selected
        }
        _ => dictionary
            .lookup_key(key_id, limit.unwrap_or(usize::MAX))
            .map(&build_entry)
            .collect(),
    };
    entries.sort_by(|left, right| {
        static_entry_order(
            (
                dictionary.entry_view(key_id, left.row_id),
                left.metadata.score_q16(),
            ),
            (
                dictionary.entry_view(key_id, right.row_id),
                right.metadata.score_q16(),
            ),
        )
    });
    entries
}
