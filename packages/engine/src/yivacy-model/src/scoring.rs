//! Dictionary, Octagram, user-context, and penalty scoring with per-query caches.

use super::analysis::SegmentEdge;
use super::octagram::{
    OctagramContextCache, OctagramModel, PreparedOctagramContext, PreparedOctagramWord,
    OCTAGRAM_CONTEXT_CHARS,
};
use super::weights::{entry_score_q16_with_length_bonus, DictionaryWeightScale};
use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, OnceLock};
use yivacy_dict::{DictionaryEntryView, MemoryDictionary};
use yivacy_rules::{cache_defaults, decoder_defaults, octagram_defaults, ranking_defaults};
use yivacy_types::{CandidateAttribute, ContextScoreSnapshot, LearnedWord, LearningToken};

/// Internal decoder view over a mapped dictionary row or a learned word.
#[derive(Clone, Copy)]
pub(super) enum BeamEntry<'a> {
    Image(DictionaryEntryView<'a>),
    Learned(&'a LearnedWord),
}

impl<'a> BeamEntry<'a> {
    pub(super) fn text(self) -> &'a str {
        match self {
            Self::Image(entry) => entry.text(),
            Self::Learned(word) => word.text.as_str(),
        }
    }

    pub(super) fn code(self) -> &'a str {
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

    pub(super) fn annotation(self) -> Option<&'a str> {
        match self {
            Self::Image(entry) => entry.annotation(),
            Self::Learned(_) => None,
        }
    }
}

pub(super) struct PreparedBeamEntry<'a> {
    pub(super) entry: DictionaryEntryView<'a>,
    pub(super) metadata: PreparedEntryMetadata,
}

pub(super) struct PreparedBeamBucketData<'a> {
    pub(super) entries: Box<[PreparedBeamEntry<'a>]>,
    pub(super) sorted_by_static_score: bool,
}

pub(super) type PreparedBeamBucket<'a> = Arc<PreparedBeamBucketData<'a>>;

#[derive(Debug)]
pub(super) struct HistorySnapshot {
    pub(super) tokens: Arc<[String]>,
    full_hash: u64,
    window_cache: OnceLock<(Option<usize>, u64)>,
}

impl HistorySnapshot {
    pub(super) fn new(tokens: Vec<String>) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        tokens.hash(&mut hasher);
        Self {
            tokens: tokens.into(),
            full_hash: hasher.finish(),
            window_cache: OnceLock::new(),
        }
    }

    fn window_and_hash(&self, model: &dyn ContextScoreSnapshot) -> (Option<usize>, u64) {
        *self.window_cache.get_or_init(|| {
            let window = model.context_history_window(&self.tokens);
            let history_hash = if window.is_some() {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                history_suffix(&self.tokens, window).hash(&mut hasher);
                hasher.finish()
            } else {
                self.full_hash
            };
            (window, history_hash)
        })
    }

    pub(super) fn rank_key(&self, model: &dyn ContextScoreSnapshot) -> HistoryRankKey {
        let (window, hash) = self.window_and_hash(model);
        HistoryRankKey {
            tokens: Arc::clone(&self.tokens),
            window,
            hash,
        }
    }
}

/// Shares the path history across buckets and compares the scored suffix on a hash match.
#[derive(Debug)]
pub(super) struct HistoryRankKey {
    pub(super) tokens: Arc<[String]>,
    pub(super) window: Option<usize>,
    pub(super) hash: u64,
}

impl HistoryRankKey {
    fn suffix(&self) -> &[String] {
        history_suffix(&self.tokens, self.window)
    }
}

impl Hash for HistoryRankKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (self.hash, self.window).hash(state);
    }
}

impl PartialEq for HistoryRankKey {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash
            && self.window == other.window
            && (Arc::ptr_eq(&self.tokens, &other.tokens) || self.suffix() == other.suffix())
    }
}

impl Eq for HistoryRankKey {}

fn history_suffix(tokens: &[String], window: Option<usize>) -> &[String] {
    let start = window.map_or(0, |window| tokens.len().saturating_sub(window));
    &tokens[start..]
}

/// Read-only view of a partial or root scoring context without exposing beam internals.
pub(super) trait ScoredPathContext {
    fn score_q16(&self) -> i64;
    fn octagram_score_q16(&self) -> i64;
    fn user_score_q16(&self) -> i64;
    fn edge_count(&self) -> u16;
    fn previous_word(&self) -> &str;
    fn last_word(&self) -> &str;
    fn history_snapshot(&self, initial_context: &[LearningToken]) -> &HistorySnapshot;
}

/// Resolves the two trailing Octagram context words from earlier committed
/// session text followed by partially selected tokens in the current composition.
pub(super) fn resolve_initial_octagram_words<'a>(
    initial_context: &'a [LearningToken],
    octagram_context: &'a str,
) -> (Cow<'a, str>, Cow<'a, str>) {
    match initial_context {
        [] => (Cow::Borrowed(""), Cow::Borrowed(octagram_context)),
        [last] => (
            Cow::Borrowed(octagram_context),
            Cow::Borrowed(last.text.as_str()),
        ),
        [.., previous, last] => {
            let suffix_chars = previous.text.chars().count() + last.text.chars().count();
            let previous_word =
                if !octagram_context.is_empty() && suffix_chars < OCTAGRAM_CONTEXT_CHARS {
                    Cow::Owned(format!("{octagram_context}{}", previous.text))
                } else {
                    Cow::Borrowed(previous.text.as_str())
                };
            (previous_word, Cow::Borrowed(last.text.as_str()))
        }
    }
}

/// Zero-edge context derived from committed session text and `initial_context`.
pub(super) struct RootScoringPath<'a> {
    previous_word: Cow<'a, str>,
    last_word: Cow<'a, str>,
    history: HistorySnapshot,
}

impl<'a> RootScoringPath<'a> {
    pub(super) fn new(initial_context: &'a [LearningToken], octagram_context: &'a str) -> Self {
        let (previous_word, last_word) =
            resolve_initial_octagram_words(initial_context, octagram_context);
        let history = HistorySnapshot::new(
            initial_context
                .iter()
                .map(|token| token.text.clone())
                .collect(),
        );
        Self {
            previous_word,
            last_word,
            history,
        }
    }
}

impl ScoredPathContext for RootScoringPath<'_> {
    fn score_q16(&self) -> i64 {
        0
    }

    fn octagram_score_q16(&self) -> i64 {
        0
    }

    fn user_score_q16(&self) -> i64 {
        0
    }

    fn edge_count(&self) -> u16 {
        0
    }

    fn previous_word(&self) -> &str {
        self.previous_word.as_ref()
    }

    fn last_word(&self) -> &str {
        self.last_word.as_ref()
    }

    fn history_snapshot(&self, _initial_context: &[LearningToken]) -> &HistorySnapshot {
        &self.history
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct BeamScoringContext<'a> {
    pub(super) octagram: Option<&'a OctagramModel>,
    pub(super) initial_context: &'a [LearningToken],
    pub(super) octagram_context: &'a str,
    pub(super) user_context: Option<&'a dyn ContextScoreSnapshot>,
}

pub(super) fn function_word_bonus_q16(text: &str, code: &str) -> i32 {
    match (text, code) {
        ("的" | "地" | "得", "de") | ("了", "le") | ("着", "zhe") | ("过", "guo") => {
            ranking_defaults::FUNCTION_WORD_BONUS_Q16
        }
        _ => 0,
    }
}

pub(super) fn segment_boundary_penalty_q16(edge_count: u16, settings: &BeamModelSettings) -> i32 {
    if edge_count == 0 {
        0
    } else {
        i32::from(
            settings
                .boundary_penalty_units
                .min(ranking_defaults::MAX_BOUNDARY_PENALTY_UNITS),
        )
        .saturating_mul(ranking_defaults::SEGMENT_BOUNDARY_Q16_PER_UNIT)
    }
}

pub(super) fn multi_syllable_length_penalty(text_len: usize) -> i32 {
    let extra_characters = text_len
        .saturating_sub(1)
        .min(ranking_defaults::LENGTH_BONUS_CHARACTER_LIMIT) as i32;
    extra_characters.saturating_mul(ranking_defaults::MULTI_SYLLABLE_LENGTH_DISCOUNT_Q16)
}

pub(super) fn subtract_prefix_penalties(score_q16: i32, penalize_extension: bool) -> i32 {
    let score_q16 = score_q16.saturating_sub(ranking_defaults::PARTIAL_PREFIX_PENALTY_Q16);
    if penalize_extension {
        score_q16.saturating_sub(ranking_defaults::COMPLETE_CODE_EXTENSION_PENALTY_Q16)
    } else {
        score_q16
    }
}

pub(super) fn octagram_score_q16_with_scale(score: f64, q16_per_score_point: f64) -> i32 {
    let scaled = score * q16_per_score_point;
    if scaled.is_nan() {
        return 0;
    }
    scaled
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

pub(super) fn candidate_attributes(
    octagram_score_q16: i32,
    permanent_user_entry: bool,
    abbreviation_used: bool,
) -> Vec<CandidateAttribute> {
    let mut attributes = Vec::with_capacity(3);
    if octagram_score_q16 > 0 {
        attributes.push(CandidateAttribute::Gram);
    }
    if permanent_user_entry {
        attributes.push(CandidateAttribute::User);
    }
    if abbreviation_used {
        attributes.push(CandidateAttribute::Abbreviation);
    }
    attributes
}

pub(super) struct BeamModelSettings {
    pub(super) user_context_weight_percent: u8,
    pub(super) boundary_penalty_units: u8,
    pub(super) weight_scale: DictionaryWeightScale,
    pub(super) length_bonus_per_character_q16: i32,
    pub(super) octagram_q16_per_score_point: f64,
    #[cfg(test)]
    pub(super) max_edge_entries: usize,
    #[cfg(test)]
    pub(super) max_octagram_single_syllable_entries: usize,
    #[cfg(test)]
    pub(super) max_octagram_multi_syllable_entries: usize,
    #[cfg(test)]
    pub(super) octagram_start_edge_entries: usize,
}

pub(super) struct PreparedEntryMetadata {
    score_q16: i32,
    octagram_word: Option<PreparedOctagramWord>,
    user_static_scores: OnceLock<(i32, i32)>,
}

impl PreparedEntryMetadata {
    pub(super) fn new(
        entry: BeamEntry<'_>,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
    ) -> Self {
        let score_q16 = entry_score_q16_with_length_bonus(
            entry.weight(),
            entry.text(),
            settings.length_bonus_per_character_q16,
            settings.weight_scale,
        );
        Self::with_score(score_q16, entry, octagram)
    }

    fn with_score(score_q16: i32, entry: BeamEntry<'_>, octagram: Option<&OctagramModel>) -> Self {
        Self {
            score_q16,
            octagram_word: octagram.map(|model| model.prepare_word(entry.text())),
            user_static_scores: OnceLock::new(),
        }
    }

    pub(super) fn score_q16(&self) -> i32 {
        self.score_q16
    }

    fn user_score_q16(
        &self,
        model: &dyn ContextScoreSnapshot,
        history: &HistorySnapshot,
        entry: BeamEntry<'_>,
        weight_percent: u8,
    ) -> i32 {
        let text = entry.text();
        let context_score = model.score_context_q16(&history.tokens, text);
        let &(word_preference, phrase_bonus) = self.user_static_scores.get_or_init(|| {
            (
                model.word_preference_q16(text),
                model.phrase_bonus_q16(entry.code(), text),
            )
        });
        weighted_user_score_q16(context_score, word_preference, phrase_bonus, weight_percent)
    }
}

fn weighted_user_score_q16(
    context_score_q16: i32,
    word_preference_q16: i32,
    phrase_bonus_q16: i32,
    weight_percent: u8,
) -> i32 {
    let weighted_context = context_score_q16.saturating_mul(i32::from(weight_percent)) / 100;
    weighted_context.saturating_add(word_preference_q16.max(phrase_bonus_q16))
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum BucketCacheKey {
    KeyId(u32),
    Unmatched(String, Option<Vec<String>>),
}

#[derive(Clone)]
pub(super) struct TextInternerSnapshot {
    text_ids: HashMap<Arc<str>, usize>,
    next_text_id: usize,
}

pub(super) struct PreparedEntryCache<'a> {
    buckets: HashMap<BucketCacheKey, PreparedBeamBucket<'a>>,
    text_ids: HashMap<Arc<str>, usize>,
    empty_word: Arc<str>,
    next_text_id: usize,
    #[cfg(feature = "benchmark-timings")]
    prepared_rows: usize,
    #[cfg(feature = "benchmark-timings")]
    pub(super) bucket_cache_hits: u64,
}

impl Default for PreparedEntryCache<'_> {
    fn default() -> Self {
        Self {
            buckets: HashMap::new(),
            text_ids: HashMap::new(),
            empty_word: Arc::from(""),
            next_text_id: 1,
            #[cfg(feature = "benchmark-timings")]
            prepared_rows: 0,
            #[cfg(feature = "benchmark-timings")]
            bucket_cache_hits: 0,
        }
    }
}

/// Scores reused across paths in one beam decode with immutable scoring models.
pub(super) struct BeamScoreCache<'data> {
    limit: usize,
    octagram_contexts: OctagramContextCache,
    pub(super) user_scores: HashMap<(HistoryRankKey, &'data str, &'data str, u8), i32>,
}

impl Default for BeamScoreCache<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'data> BeamScoreCache<'data> {
    pub(super) fn new() -> Self {
        Self::with_octagram_contexts(OctagramContextCache::with_default_limit())
    }

    pub(super) fn with_octagram_contexts(octagram_contexts: OctagramContextCache) -> Self {
        Self {
            limit: cache_defaults::MAX_BEAM_USER_SCORES,
            octagram_contexts,
            user_scores: HashMap::new(),
        }
    }

    pub(super) fn into_octagram_contexts(self) -> OctagramContextCache {
        self.octagram_contexts
    }

    pub(super) fn prepare_octagram_parts(
        &mut self,
        model: &OctagramModel,
        previous_word: &str,
        last_word: &str,
    ) -> PreparedOctagramContext {
        self.octagram_contexts
            .prepare_parts_cached(model, previous_word, last_word)
    }

    pub(super) fn user_score_q16_prepared(
        &mut self,
        model: &dyn ContextScoreSnapshot,
        history: &HistorySnapshot,
        entry: BeamEntry<'data>,
        weight_percent: u8,
        prepared_entry: &PreparedEntryMetadata,
    ) -> i32 {
        let key = (
            history.rank_key(model),
            entry.code(),
            entry.text(),
            weight_percent,
        );
        if let Some(&score_q16) = self.user_scores.get(&key) {
            return score_q16;
        }
        let score_q16 = prepared_entry.user_score_q16(model, history, entry, weight_percent);
        if self.user_scores.len() < self.limit {
            self.user_scores.insert(key, score_q16);
        }
        score_q16
    }
}

impl<'a> PreparedEntryCache<'a> {
    pub(super) fn snapshot_interner(&self) -> TextInternerSnapshot {
        TextInternerSnapshot {
            text_ids: self.text_ids.clone(),
            next_text_id: self.next_text_id,
        }
    }

    pub(super) fn restore_interner(&mut self, snapshot: &TextInternerSnapshot) {
        self.text_ids = snapshot.text_ids.clone();
        self.next_text_id = snapshot.next_text_id;
    }

    #[cfg(feature = "benchmark-timings")]
    pub(super) fn row_count(&self) -> usize {
        self.prepared_rows
    }

    #[cfg(feature = "benchmark-timings")]
    pub(super) fn bucket_count(&self) -> usize {
        self.buckets.len()
    }

    pub(super) fn intern_text_id(&mut self, text: &str) -> usize {
        self.intern_word(text).0
    }

    pub(super) fn intern_word(&mut self, text: &str) -> (usize, Arc<str>) {
        if text.is_empty() {
            return (0, Arc::clone(&self.empty_word));
        }
        if let Some((word, &text_id)) = self.text_ids.get_key_value(text) {
            return (text_id, Arc::clone(word));
        }
        let text_id = self.next_text_id;
        self.next_text_id = self.next_text_id.saturating_add(1);
        let word: Arc<str> = Arc::from(text);
        self.text_ids.insert(Arc::clone(&word), text_id);
        (text_id, word)
    }

    pub(super) fn prepare_learned_word(
        &mut self,
        word: &LearnedWord,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
    ) -> Arc<PreparedEntryMetadata> {
        #[cfg(feature = "benchmark-timings")]
        {
            self.prepared_rows += 1;
        }
        Arc::new(PreparedEntryMetadata::new(
            BeamEntry::Learned(word),
            settings,
            octagram,
        ))
    }

    pub(super) fn get_or_prepare_bucket(
        &mut self,
        dictionary: &'a MemoryDictionary,
        edge: &SegmentEdge,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
        has_user_context: bool,
    ) -> PreparedBeamBucket<'a> {
        let resolved_key_id = edge.key_id().or_else(|| {
            let (code, reading) = edge.owned_parts()?;
            dictionary.resolve_edge_key_id(code, reading)
        });
        let key = match resolved_key_id {
            Some(key_id) => BucketCacheKey::KeyId(key_id),
            None => {
                let (code, reading) = edge.owned_parts().expect("unmatched edge owns text");
                BucketCacheKey::Unmatched(code.to_owned(), reading.map(ToOwned::to_owned))
            }
        };
        if let Some(bucket) = self.buckets.get(&key) {
            #[cfg(feature = "benchmark-timings")]
            {
                self.bucket_cache_hits += 1;
            }
            return Arc::clone(bucket);
        }

        let (entries, sorted_by_static_score) = match resolved_key_id {
            Some(key_id) => prepare_bucket_entries(
                dictionary,
                key_id,
                edge,
                settings,
                octagram,
                has_user_context,
            ),
            None => (Vec::new(), true),
        };
        #[cfg(feature = "benchmark-timings")]
        {
            self.prepared_rows += entries.len();
        }
        let bucket: PreparedBeamBucket<'a> = Arc::new(PreparedBeamBucketData {
            entries: entries.into_boxed_slice(),
            sorted_by_static_score,
        });
        self.buckets.insert(key, Arc::clone(&bucket));
        bucket
    }
}

fn octagram_bucket_limit(edge: &SegmentEdge, settings: &BeamModelSettings) -> usize {
    let is_multi_syllable = edge.syllable_len().is_some_and(|len| len > 1);
    #[cfg(test)]
    let (multi, single, max_edge) = (
        settings.max_octagram_multi_syllable_entries,
        settings.max_octagram_single_syllable_entries,
        settings.max_edge_entries,
    );
    #[cfg(not(test))]
    let (multi, single, max_edge) = (
        decoder_defaults::MAX_OCTAGRAM_MULTI_SYLLABLE_ENTRIES,
        decoder_defaults::MAX_OCTAGRAM_SINGLE_SYLLABLE_ENTRIES,
        decoder_defaults::MAX_EDGE_ENTRIES,
    );
    let _ = settings;
    let limit = if is_multi_syllable { multi } else { single };
    limit.max(max_edge)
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

fn prepare_bucket_entries<'a>(
    dictionary: &'a MemoryDictionary,
    key_id: u32,
    edge: &SegmentEdge,
    settings: &BeamModelSettings,
    octagram: Option<&OctagramModel>,
    has_user_context: bool,
) -> (Vec<PreparedBeamEntry<'a>>, bool) {
    #[cfg(test)]
    let max_edge_entries = settings.max_edge_entries;
    #[cfg(not(test))]
    let max_edge_entries = decoder_defaults::MAX_EDGE_ENTRIES;
    let limit = if octagram.is_some() {
        Some(octagram_bucket_limit(edge, settings))
    } else if !has_user_context {
        Some(max_edge_entries)
    } else {
        None
    };
    let Some(limit) = limit else {
        let entries = dictionary
            .lookup_key(key_id, usize::MAX)
            .map(|entry| PreparedBeamEntry {
                entry,
                metadata: PreparedEntryMetadata::new(BeamEntry::Image(entry), settings, octagram),
            })
            .collect();
        return (entries, false);
    };

    let uniform_by_weight = dictionary.key_has_uniform_unit_len(key_id)
        && ranking_defaults::ZERO_WEIGHT_MASS_RATIO <= 1.0;
    if uniform_by_weight {
        let mut entries: Vec<_> = dictionary
            .lookup_key(key_id, limit)
            .map(|entry| PreparedBeamEntry {
                entry,
                metadata: PreparedEntryMetadata::new(BeamEntry::Image(entry), settings, octagram),
            })
            .collect();
        entries.sort_by(|left, right| {
            static_entry_order(
                (left.entry, left.metadata.score_q16()),
                (right.entry, right.metadata.score_q16()),
            )
        });
        return (entries, true);
    }

    let mut scored: Vec<_> = dictionary
        .lookup_key(key_id, usize::MAX)
        .map(|entry| {
            let score_q16 = entry_score_q16_with_length_bonus(
                entry.weight(),
                entry.text(),
                settings.length_bonus_per_character_q16,
                settings.weight_scale,
            );
            (entry, score_q16)
        })
        .collect();
    yivacy_types::retain_top_sorted(&mut scored, limit, |left, right| {
        static_entry_order(*left, *right)
    });
    let entries = scored
        .into_iter()
        .map(|(entry, score_q16)| PreparedBeamEntry {
            entry,
            metadata: PreparedEntryMetadata::with_score(
                score_q16,
                BeamEntry::Image(entry),
                octagram,
            ),
        })
        .collect();
    (entries, true)
}

impl BeamModelSettings {
    pub(super) fn for_dictionary(
        dictionary: &MemoryDictionary,
        user_context_weight_percent: u8,
        boundary_penalty_units: u8,
    ) -> Self {
        let weight_scale = DictionaryWeightScale::new(dictionary);
        Self {
            user_context_weight_percent,
            boundary_penalty_units,
            weight_scale,
            length_bonus_per_character_q16: ranking_defaults::LENGTH_BONUS_PER_CHARACTER_Q16,
            octagram_q16_per_score_point: octagram_defaults::Q16_PER_SCORE_POINT,
            #[cfg(test)]
            max_edge_entries: decoder_defaults::MAX_EDGE_ENTRIES,
            #[cfg(test)]
            max_octagram_single_syllable_entries:
                decoder_defaults::MAX_OCTAGRAM_SINGLE_SYLLABLE_ENTRIES,
            #[cfg(test)]
            max_octagram_multi_syllable_entries:
                decoder_defaults::MAX_OCTAGRAM_MULTI_SYLLABLE_ENTRIES,
            #[cfg(test)]
            octagram_start_edge_entries: decoder_defaults::OCTAGRAM_START_EDGE_ENTRIES,
        }
    }

    #[cfg(test)]
    pub(super) fn new(user_context_weight_percent: u8, boundary_penalty_units: u8) -> Self {
        Self {
            user_context_weight_percent,
            boundary_penalty_units,
            weight_scale: DictionaryWeightScale::default(),
            length_bonus_per_character_q16: ranking_defaults::LENGTH_BONUS_PER_CHARACTER_Q16,
            octagram_q16_per_score_point: octagram_defaults::Q16_PER_SCORE_POINT,
            max_edge_entries: decoder_defaults::MAX_EDGE_ENTRIES,
            max_octagram_single_syllable_entries:
                decoder_defaults::MAX_OCTAGRAM_SINGLE_SYLLABLE_ENTRIES,
            max_octagram_multi_syllable_entries:
                decoder_defaults::MAX_OCTAGRAM_MULTI_SYLLABLE_ENTRIES,
            octagram_start_edge_entries: decoder_defaults::OCTAGRAM_START_EDGE_ENTRIES,
        }
    }

    #[cfg(test)]
    pub(super) fn default_test() -> Self {
        Self::new(
            ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
            ranking_defaults::BOUNDARY_PENALTY_UNITS,
        )
    }

    pub(super) fn user_context_weight_percent(&self) -> u8 {
        self.user_context_weight_percent
            .min(ranking_defaults::MAX_USER_CONTEXT_WEIGHT_PERCENT)
    }
}

pub(super) struct ExtensionScoreInput<'a, 'data> {
    pub(super) entry: BeamEntry<'data>,
    pub(super) ends_input: bool,
    pub(super) has_prior_edge: bool,
    pub(super) is_correction_edge: bool,
    pub(super) settings: &'a BeamModelSettings,
    pub(super) edge_penalty_q16: i32,
    pub(super) embedded_literal_penalty_q16: i32,
    pub(super) prepared_context: Option<&'a PreparedOctagramContext>,
    pub(super) prepared_entry: &'a PreparedEntryMetadata,
    pub(super) prepared_user_score: Option<i32>,
    pub(super) prepared_octagram_score: Option<i32>,
}

impl<'model> BeamScoringContext<'model> {
    pub(super) fn has_initial_octagram_context(&self) -> bool {
        !self.initial_context.is_empty() || !self.octagram_context.is_empty()
    }

    /// Octagram model for paths that already carry context.
    fn octagram_for(&self, path: &impl ScoredPathContext) -> Option<&'model OctagramModel> {
        self.octagram
            .filter(|_| path.edge_count() > 0 || self.has_initial_octagram_context())
    }

    pub(super) fn constant_octagram_score_q16(
        &self,
        path: &impl ScoredPathContext,
        ends_input: bool,
        settings: &BeamModelSettings,
        prepared_context: Option<&PreparedOctagramContext>,
    ) -> Option<i32> {
        if self.octagram_for(path).is_none() {
            return Some(0);
        }
        prepared_context?
            .constant_score(ends_input)
            .map(|raw_score| {
                octagram_score_q16_with_scale(raw_score, settings.octagram_q16_per_score_point)
            })
    }

    pub(super) fn prepared_octagram_context(
        &self,
        path: &impl ScoredPathContext,
        score_cache: Option<&mut BeamScoreCache<'_>>,
    ) -> Option<PreparedOctagramContext> {
        self.octagram_for(path).map(|model| match score_cache {
            Some(cache) => {
                cache.prepare_octagram_parts(model, path.previous_word(), path.last_word())
            }
            None => model.prepare_context_parts(path.previous_word(), path.last_word()),
        })
    }

    pub(super) fn history_snapshot<'a>(
        &self,
        path: &'a impl ScoredPathContext,
    ) -> Option<&'a HistorySnapshot> {
        self.user_context
            .map(|_| path.history_snapshot(self.initial_context))
    }

    pub(super) fn extension_score_parts_q16<'data>(
        &self,
        path: &impl ScoredPathContext,
        input: &ExtensionScoreInput<'_, 'data>,
        mut score_cache: Option<&mut BeamScoreCache<'data>>,
    ) -> EntryScoreParts {
        let settings = input.settings;
        let octagram_score = input.prepared_octagram_score.unwrap_or_else(|| {
            self.octagram_for(path).map_or(0, |model| {
                let prepared_word;
                let word = match input.prepared_entry.octagram_word.as_ref() {
                    Some(word) => word,
                    None => {
                        prepared_word = model.prepare_word(input.entry.text());
                        &prepared_word
                    }
                };
                let prepared;
                let context = match input.prepared_context {
                    Some(context) => context,
                    None => {
                        prepared = match score_cache.as_deref_mut() {
                            Some(cache) => cache.prepare_octagram_parts(
                                model,
                                path.previous_word(),
                                path.last_word(),
                            ),
                            None => {
                                model.prepare_context_parts(path.previous_word(), path.last_word())
                            }
                        };
                        &prepared
                    }
                };
                let raw_score = model.score_prepared_word(context, word, input.ends_input);
                octagram_score_q16_with_scale(raw_score, settings.octagram_q16_per_score_point)
            })
        });
        let user_score_q16 = input.prepared_user_score.unwrap_or_else(|| {
            self.user_context.map_or(0, |model| {
                let history = self
                    .history_snapshot(path)
                    .expect("user context creates a history snapshot");
                let weight_percent = settings.user_context_weight_percent();
                if let Some(cache) = score_cache {
                    cache.user_score_q16_prepared(
                        model,
                        history,
                        input.entry,
                        weight_percent,
                        input.prepared_entry,
                    )
                } else {
                    input
                        .prepared_entry
                        .user_score_q16(model, history, input.entry, weight_percent)
                }
            })
        });
        let user_score_q16 = if input.is_correction_edge {
            user_score_q16.min(0)
        } else {
            user_score_q16
        };
        let ascii_penalty =
            if input.embedded_literal_penalty_q16 > 0 && input.entry.text().is_ascii() {
                input.embedded_literal_penalty_q16
            } else {
                0
            };
        let raw_boundary = segment_boundary_penalty_q16(path.edge_count(), settings);
        let function_word_bonus = if input.has_prior_edge {
            function_word_bonus_q16(input.entry.text(), input.entry.code()).min(raw_boundary)
        } else {
            0
        };
        EntryScoreParts {
            base: input.prepared_entry.score_q16.saturating_sub(ascii_penalty),
            user: user_score_q16,
            octagram: octagram_score,
            function_word_bonus,
            boundary_penalty: raw_boundary.saturating_sub(function_word_bonus),
            edge_penalty: input.edge_penalty_q16,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct EntryScoreParts {
    pub(super) base: i32,
    pub(super) user: i32,
    pub(super) octagram: i32,
    pub(super) function_word_bonus: i32,
    pub(super) boundary_penalty: i32,
    pub(super) edge_penalty: i32,
}

impl EntryScoreParts {
    pub(super) fn scores(self, path: &impl ScoredPathContext) -> (i64, i64, i64) {
        let score = path.score_q16()
            + i64::from(self.base)
            + i64::from(self.user)
            + i64::from(self.octagram)
            - i64::from(self.boundary_penalty)
            - i64::from(self.edge_penalty);
        (
            score,
            path.octagram_score_q16() + i64::from(self.octagram),
            path.user_score_q16() + i64::from(self.user),
        )
    }

    pub(super) fn relative_delta(self) -> i64 {
        i64::from(self.base)
            + i64::from(self.user)
            + i64::from(self.octagram)
            + i64::from(self.function_word_bonus)
    }

    pub(super) fn with_penalties(self, boundary_penalty: i32, edge_penalty: i32) -> Self {
        let effective_boundary =
            boundary_penalty.saturating_sub(self.function_word_bonus.min(boundary_penalty));
        Self {
            boundary_penalty: effective_boundary,
            edge_penalty,
            ..self
        }
    }
}

/// Scores one dictionary `(code, text)` pair with the same root context path used
/// by beam edges.
pub(super) fn score_dictionary_text_with_context(
    code: &str,
    text: &str,
    ends_input: bool,
    scoring: &BeamScoringContext<'_>,
    path: &RootScoringPath<'_>,
    settings: &BeamModelSettings,
    prepared_context: Option<&PreparedOctagramContext>,
) -> (i32, Vec<CandidateAttribute>) {
    let octagram_score = if scoring.has_initial_octagram_context() {
        scoring.octagram.map_or(0, |model| {
            let word = model.prepare_word(text);
            let prepared;
            let context = match prepared_context {
                Some(context) => context,
                None => {
                    prepared = model.prepare_context_parts(path.previous_word(), path.last_word());
                    &prepared
                }
            };
            let raw_score = model.score_prepared_word(context, &word, ends_input);
            octagram_score_q16_with_scale(raw_score, settings.octagram_q16_per_score_point)
        })
    } else {
        0
    };
    let user_score = scoring.user_context.map_or(0, |model| {
        let history = scoring
            .history_snapshot(path)
            .expect("user context creates a history snapshot");
        weighted_user_score_q16(
            model.score_context_q16(&history.tokens, text),
            model.word_preference_q16(text),
            model.phrase_bonus_q16(code, text),
            settings.user_context_weight_percent(),
        )
    });
    (
        user_score.saturating_add(octagram_score),
        candidate_attributes(
            octagram_score,
            scoring
                .user_context
                .is_some_and(|model| model.is_permanent_phrase(code, text)),
            false,
        ),
    )
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(scoring);
}
