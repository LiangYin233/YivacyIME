//! Dictionary, Octagram, user-context, and penalty scoring with per-query caches.

use crate::analysis::SegmentEdge;
use rustc_hash::FxHashMap as HashMap;
use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, OnceLock};
use yivacy_dict::{DictionaryEntryView, MemoryDictionary};
use yivacy_lm::{
    OctagramContextCache, OctagramModel, PreparedOctagramContext, PreparedOctagramWord,
    OCTAGRAM_CONTEXT_CHARS,
};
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

pub(super) struct PreparedBeamEntry {
    pub(super) key_id: u32,
    pub(super) row_id: u32,
    pub(super) metadata: PreparedEntryMetadata,
}

pub(super) struct PreparedBeamBucketData {
    pub(super) entries: Box<[PreparedBeamEntry]>,
    pub(super) sorted_by_static_score: bool,
}

pub(super) type PreparedBeamBucket = Arc<PreparedBeamBucketData>;

#[derive(Debug)]
pub(super) struct HistorySnapshot {
    pub(super) tokens: Arc<[String]>,
    full_hash: u64,
    window_cache: OnceLock<(Option<usize>, u64)>,
}

impl HistorySnapshot {
    pub(super) fn from_context<'a>(
        user_context_word: Option<&str>,
        initial_context: &[LearningToken],
        extra_words: impl ExactSizeIterator<Item = &'a str>,
    ) -> Self {
        let user_word = user_context_word.filter(|w| !w.is_empty());
        let mut tokens = Vec::with_capacity(
            usize::from(user_word.is_some())
                + initial_context.len().saturating_add(extra_words.len()),
        );
        if let Some(word) = user_word {
            tokens.push(word.to_owned());
        }
        tokens.extend(initial_context.iter().map(|token| token.text.clone()));
        tokens.extend(extra_words.map(str::to_owned));
        Self::new(tokens)
    }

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

/// Trailing Unicode scalars that form the live Octagram context of a beam path.
///
/// Keeping the last five characters independent of word segmentation lets
/// consecutive single-character words contribute the full context window.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct OctagramHistory {
    characters: [char; OCTAGRAM_CONTEXT_CHARS],
    length: u8,
}

impl OctagramHistory {
    pub(super) fn from_initial(initial_context: &[LearningToken], octagram_context: &str) -> Self {
        let mut history = Self::default();
        history.push_str(octagram_context);
        for token in initial_context {
            history.push_str(&token.text);
        }
        history
    }

    pub(super) fn push_str(&mut self, text: &str) {
        for character in text.chars() {
            let length = usize::from(self.length);
            if length < OCTAGRAM_CONTEXT_CHARS {
                self.characters[length] = character;
                self.length += 1;
            } else {
                self.characters.copy_within(1.., 0);
                self.characters[OCTAGRAM_CONTEXT_CHARS - 1] = character;
            }
        }
    }

    pub(super) fn extended(mut self, text: &str) -> Self {
        self.push_str(text);
        self
    }

    pub(super) fn as_slice(&self) -> &[char] {
        &self.characters[..usize::from(self.length)]
    }

    /// Stable FNV-1a fingerprint used to keep distinct rolling histories apart
    /// only where the trailing two words do not already determine the window.
    pub(super) fn stable_hash(&self) -> u64 {
        let mut hash = 0xcbf29ce484222325u64;
        for &character in self.as_slice() {
            hash ^= u64::from(character as u32);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash
    }
}

/// Read-only snapshot of the beam path whose next edge is being scored.
#[derive(Clone, Copy)]
pub(super) struct PathScoringContext<'a> {
    pub(super) score_q16: i64,
    pub(super) octagram_score_q16: i64,
    pub(super) user_score_q16: i64,
    pub(super) edge_count: u16,
    pub(super) previous_word: &'a str,
    pub(super) last_word: &'a str,
    pub(super) octagram_history: &'a [char],
    pub(super) history: Option<&'a HistorySnapshot>,
}

#[derive(Clone, Copy, Default)]
pub(super) struct BeamScoringContext<'a> {
    pub(super) octagram: Option<&'a OctagramModel>,
    pub(super) initial_context: &'a [LearningToken],
    pub(super) octagram_context: &'a str,
    pub(super) user_context: Option<&'a dyn ContextScoreSnapshot>,
    pub(super) user_context_word: Option<&'a str>,
}

pub(super) fn function_word_bonus_q16(text: &str, code: &str, has_octagram: bool) -> i32 {
    match (text, code) {
        ("的" | "地" | "得", "de") | ("了", "le") | ("着", "zhe") | ("过", "guo") => {
            if has_octagram {
                ranking_defaults::OCTAGRAM_FUNCTION_WORD_BONUS_Q16
            } else {
                ranking_defaults::FUNCTION_WORD_BONUS_Q16
            }
        }
        _ => 0,
    }
}

pub(super) fn raw_boundary_penalty_q16(
    has_octagram: bool,
    edge_count: u16,
    last_word_is_ascii: bool,
    settings: &BeamModelSettings,
) -> i32 {
    if !has_octagram && edge_count == 1 && last_word_is_ascii {
        i32::from(ranking_defaults::ASCII_BOUNDARY_PENALTY_UNITS)
            * ranking_defaults::SEGMENT_BOUNDARY_Q16_PER_UNIT
    } else {
        segment_boundary_penalty_q16(edge_count, settings)
    }
}

/// Boundary baseline for an Octagram context with no positive collocation support.
pub(super) fn octagram_miss_boundary_penalty_q16(edge_count: u16, ascii_boundary: bool) -> i32 {
    if edge_count == 0 {
        return 0;
    }
    let units = if ascii_boundary {
        ranking_defaults::ASCII_BOUNDARY_PENALTY_UNITS
            .max(ranking_defaults::OCTAGRAM_MISS_BOUNDARY_PENALTY_UNITS)
    } else {
        ranking_defaults::OCTAGRAM_MISS_BOUNDARY_PENALTY_UNITS
    };
    i32::from(units.min(ranking_defaults::MAX_BOUNDARY_PENALTY_UNITS))
        .saturating_mul(ranking_defaults::SEGMENT_BOUNDARY_Q16_PER_UNIT)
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

pub(super) fn subtract_prefix_penalties(score_q16: i32, penalize_extension: bool) -> i32 {
    let score_q16 = score_q16.saturating_sub(ranking_defaults::PARTIAL_PREFIX_PENALTY_Q16);
    if penalize_extension {
        score_q16.saturating_sub(ranking_defaults::COMPLETE_CODE_EXTENSION_PENALTY_Q16)
    } else {
        score_q16
    }
}

pub(super) fn octagram_net_score_q16(raw_score: f64, q16_per_score_point: f64) -> i32 {
    let scaled = (raw_score - octagram_defaults::NON_COLLOCATION_PENALTY) * q16_per_score_point;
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
    pub(super) octagram_q16_per_score_point: f64,
    pub(super) max_edge_entries: usize,
    pub(super) max_octagram_single_syllable_entries: usize,
    pub(super) max_octagram_multi_syllable_entries: usize,
    pub(super) octagram_start_edge_entries: usize,
}

pub(super) struct PreparedEntryMetadata {
    score_q16: i32,
    octagram_word: Option<PreparedOctagramWord>,
    phrase_bonus_q16: OnceLock<i32>,
}

impl PreparedEntryMetadata {
    pub(super) fn new(
        entry: BeamEntry<'_>,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
    ) -> Self {
        let score_q16 = match entry {
            BeamEntry::Image(_) => settings.weight_scale.score_q16(entry.weight()),
            BeamEntry::Learned(_) => settings.weight_scale.learned_score_q16(),
        };
        Self {
            score_q16,
            octagram_word: octagram.map(|model| model.prepare_word(entry.text())),
            phrase_bonus_q16: OnceLock::new(),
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
        let phrase_bonus = *self
            .phrase_bonus_q16
            .get_or_init(|| model.phrase_bonus_q16(entry.code(), text));
        weighted_user_score_q16(context_score, phrase_bonus, weight_percent)
    }
}

fn weighted_user_score_q16(
    context_score_q16: i32,
    phrase_bonus_q16: i32,
    weight_percent: u8,
) -> i32 {
    let weighted_context = context_score_q16.saturating_mul(i32::from(weight_percent)) / 100;
    weighted_context.saturating_add(phrase_bonus_q16)
}

#[derive(Default)]
pub(super) struct PreparedEntryCache {
    dictionary_owner_id: u64,
    octagram_owner_id: Option<u64>,
    user_context_owner_id: Option<u64>,
    budget_signature: (usize, usize, usize),
    buckets: HashMap<u32, PreparedBeamBucket>,
    #[cfg(feature = "benchmark-timings")]
    prepared_rows: usize,
    #[cfg(feature = "benchmark-timings")]
    pub(super) bucket_cache_hits: u64,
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
            user_scores: HashMap::default(),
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

    pub(super) fn prepare_octagram_history(
        &mut self,
        model: &OctagramModel,
        history: &[char],
    ) -> PreparedOctagramContext {
        self.octagram_contexts
            .prepare_history_cached(model, history)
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

impl PreparedEntryCache {
    pub(super) fn prepare_for_decode(
        &mut self,
        dictionary_owner_id: u64,
        octagram_owner_id: Option<u64>,
        user_context_owner_id: Option<u64>,
        settings: &BeamModelSettings,
    ) {
        let budget_signature = (
            settings.max_edge_entries,
            settings.max_octagram_single_syllable_entries,
            settings.max_octagram_multi_syllable_entries,
        );
        if self.dictionary_owner_id != dictionary_owner_id
            || self.octagram_owner_id != octagram_owner_id
            || self.user_context_owner_id != user_context_owner_id
            || self.budget_signature != budget_signature
        {
            self.buckets.clear();
            self.dictionary_owner_id = dictionary_owner_id;
            self.octagram_owner_id = octagram_owner_id;
            self.user_context_owner_id = user_context_owner_id;
            self.budget_signature = budget_signature;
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
    pub(super) fn row_count(&self) -> usize {
        self.prepared_rows
    }

    #[cfg(feature = "benchmark-timings")]
    pub(super) fn bucket_count(&self) -> usize {
        self.buckets.len()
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
                        entries: Box::default(),
                        sorted_by_static_score: true,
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

        let (entries, sorted_by_static_score) =
            prepare_bucket_entries(dictionary, key, edge, settings, octagram, user_context);
        #[cfg(feature = "benchmark-timings")]
        {
            self.prepared_rows += entries.len();
        }
        let bucket: PreparedBeamBucket = Arc::new(PreparedBeamBucketData {
            entries: entries.into_boxed_slice(),
            sorted_by_static_score,
        });
        if self.buckets.len() < cache_defaults::MAX_PREPARED_BUCKETS {
            self.buckets.insert(key, Arc::clone(&bucket));
        }
        bucket
    }
}

fn octagram_bucket_limit(edge: &SegmentEdge, settings: &BeamModelSettings) -> usize {
    let is_multi_syllable = edge.syllable_len().is_some_and(|len| len > 1);
    let limit = if is_multi_syllable {
        settings.max_octagram_multi_syllable_entries
    } else {
        settings.max_octagram_single_syllable_entries
    };
    limit.max(settings.max_edge_entries)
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
) -> (Vec<PreparedBeamEntry>, bool) {
    let plain_bucket_limit = if settings.max_edge_entries == decoder_defaults::MAX_EDGE_ENTRIES {
        decoder_defaults::EXTENDED_EDGE_ENTRIES
    } else {
        settings.max_edge_entries
    };
    let limit = if octagram.is_some() {
        Some(octagram_bucket_limit(edge, settings))
    } else if user_context.is_none() {
        Some(plain_bucket_limit)
    } else {
        None
    };
    let build_entry = |entry: DictionaryEntryView<'_>| PreparedBeamEntry {
        key_id,
        row_id: entry.row_id(),
        metadata: PreparedEntryMetadata::new(BeamEntry::Image(entry), settings, octagram),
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
    if limit.is_none() {
        return (entries, false);
    }
    entries.sort_by(|left, right| {
        static_entry_order(
            (
                dictionary.entry_view(left.key_id, left.row_id),
                left.metadata.score_q16(),
            ),
            (
                dictionary.entry_view(right.key_id, right.row_id),
                right.metadata.score_q16(),
            ),
        )
    });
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
    pub(super) fn new(user_context_weight_percent: u8, boundary_penalty_units: u8) -> Self {
        Self {
            user_context_weight_percent,
            boundary_penalty_units,
            weight_scale: DictionaryWeightScale::default(),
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
    fn octagram_for(&self, edge_count: u16) -> Option<&'model OctagramModel> {
        self.octagram
            .filter(|_| edge_count > 0 || self.has_initial_octagram_context())
    }

    pub(super) fn constant_octagram_score_q16(
        &self,
        edge_count: u16,
        ends_input: bool,
        settings: &BeamModelSettings,
        prepared_context: Option<&PreparedOctagramContext>,
    ) -> Option<i32> {
        if self.octagram_for(edge_count).is_none() {
            return Some(0);
        }
        prepared_context?
            .constant_score(ends_input)
            .map(|raw_score| {
                octagram_net_score_q16(raw_score, settings.octagram_q16_per_score_point)
            })
    }

    pub(super) fn prepared_octagram_context(
        &self,
        edge_count: u16,
        history: &[char],
        score_cache: Option<&mut BeamScoreCache<'_>>,
    ) -> Option<PreparedOctagramContext> {
        self.octagram_for(edge_count)
            .map(|model| match score_cache {
                Some(cache) => cache.prepare_octagram_history(model, history),
                None => model.prepare_context_history(history),
            })
    }

    pub(super) fn history_snapshot<'a>(
        &self,
        path: &PathScoringContext<'a>,
    ) -> Option<&'a HistorySnapshot> {
        self.user_context.map(|_| {
            path.history
                .expect("user context creates a history snapshot")
        })
    }

    pub(super) fn extension_score_parts_q16<'data>(
        &self,
        path: &PathScoringContext<'_>,
        input: &ExtensionScoreInput<'_, 'data>,
        mut score_cache: Option<&mut BeamScoreCache<'data>>,
    ) -> EntryScoreParts {
        let settings = input.settings;
        let octagram_score = input.prepared_octagram_score.unwrap_or_else(|| {
            self.octagram_for(path.edge_count).map_or(0, |model| {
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
                        prepared = if path.octagram_history.is_empty() {
                            match score_cache.as_deref_mut() {
                                Some(cache) => cache.prepare_octagram_parts(
                                    model,
                                    path.previous_word,
                                    path.last_word,
                                ),
                                None => {
                                    model.prepare_context_parts(path.previous_word, path.last_word)
                                }
                            }
                        } else {
                            match score_cache.as_deref_mut() {
                                Some(cache) => {
                                    cache.prepare_octagram_history(model, path.octagram_history)
                                }
                                None => model.prepare_context_history(path.octagram_history),
                            }
                        };
                        &prepared
                    }
                };
                let raw_score = model.score_prepared_word(context, word, input.ends_input);
                octagram_net_score_q16(raw_score, settings.octagram_q16_per_score_point)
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
        let ascii_boundary = path.last_word.is_ascii() || input.entry.text().is_ascii();
        let has_octagram = self.octagram.is_some();
        let hit_boundary = raw_boundary_penalty_q16(
            has_octagram,
            path.edge_count,
            path.last_word.is_ascii(),
            settings,
        );
        let raw_boundary = if has_octagram && octagram_score <= 0 {
            octagram_miss_boundary_penalty_q16(path.edge_count, ascii_boundary)
        } else {
            hit_boundary
        };
        let boundary_relief = if input.has_prior_edge {
            let function_word_bonus =
                function_word_bonus_q16(input.entry.text(), input.entry.code(), has_octagram);
            let ascii_boundary_relief = if has_octagram
                && octagram_score == 0
                && settings.boundary_penalty_units > ranking_defaults::ASCII_BOUNDARY_PENALTY_UNITS
                && ascii_boundary
            {
                let base_boundary = i32::from(ranking_defaults::ASCII_BOUNDARY_PENALTY_UNITS)
                    .saturating_mul(ranking_defaults::SEGMENT_BOUNDARY_Q16_PER_UNIT);
                raw_boundary.saturating_sub(base_boundary)
            } else {
                0
            };
            function_word_bonus
                .max(ascii_boundary_relief)
                .min(raw_boundary)
        } else {
            0
        };
        EntryScoreParts {
            base: input.prepared_entry.score_q16.saturating_sub(ascii_penalty),
            user: user_score_q16,
            octagram: octagram_score,
            boundary_relief,
            boundary_penalty: raw_boundary.saturating_sub(boundary_relief),
            edge_penalty: input.edge_penalty_q16,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct EntryScoreParts {
    pub(super) base: i32,
    pub(super) user: i32,
    pub(super) octagram: i32,
    pub(super) boundary_relief: i32,
    pub(super) boundary_penalty: i32,
    pub(super) edge_penalty: i32,
}

impl EntryScoreParts {
    pub(super) fn scores(self, path: &PathScoringContext<'_>) -> (i64, i64, i64) {
        let score =
            path.score_q16 + i64::from(self.base) + i64::from(self.user) + i64::from(self.octagram)
                - i64::from(self.boundary_penalty)
                - i64::from(self.edge_penalty);
        (
            score,
            path.octagram_score_q16 + i64::from(self.octagram),
            path.user_score_q16 + i64::from(self.user),
        )
    }

    pub(super) fn relative_delta(self) -> i64 {
        i64::from(self.base) + i64::from(self.user) + i64::from(self.octagram)
            - i64::from(self.boundary_penalty)
    }

    /// Applies path- and entry-dependent penalties to cached relative scores.
    ///
    /// Octagram hits keep the stronger boundary baseline while misses fall back
    /// to the milder baseline, so the cached entry's own Octagram score selects
    /// the applicable base before its boundary relief is applied.
    pub(super) fn with_penalties(
        self,
        hit_boundary_penalty: i32,
        miss_boundary_penalty: i32,
        edge_penalty: i32,
    ) -> Self {
        let raw_boundary = if self.octagram > 0 {
            hit_boundary_penalty
        } else {
            miss_boundary_penalty
        };
        let effective_boundary =
            raw_boundary.saturating_sub(self.boundary_relief.min(raw_boundary));
        Self {
            boundary_penalty: effective_boundary,
            edge_penalty,
            ..self
        }
    }
}

/// Scores one dictionary `(code, text)` pair against committed session history,
/// which is the root context every beam edge extends from.
pub(super) fn score_dictionary_text_with_context(
    code: &str,
    text: &str,
    ends_input: bool,
    scoring: &BeamScoringContext<'_>,
    history: &HistorySnapshot,
    settings: &BeamModelSettings,
    prepared_context: Option<&PreparedOctagramContext>,
) -> (i32, Vec<CandidateAttribute>) {
    let octagram_score = scoring
        .octagram
        .zip(prepared_context)
        .map_or(0, |(model, context)| {
            let word = model.prepare_word(text);
            let raw_score = model.score_prepared_word(context, &word, ends_input);
            octagram_net_score_q16(raw_score, settings.octagram_q16_per_score_point)
        });
    let user_score = scoring.user_context.map_or(0, |model| {
        weighted_user_score_q16(
            model.score_context_q16(&history.tokens, text),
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

/// Dictionary frequency normalization: a corpus-relative unigram prior.
///
/// Multiplying every positive source weight by the same factor leaves
/// probabilities (including zero-weight smoothing) equal.
#[derive(Clone, Copy)]
pub(crate) struct DictionaryWeightScale {
    total_mass: f64,
    zero_mass: f64,
    learned_reference_mass: f64,
    score_unit: i32,
}

impl Default for DictionaryWeightScale {
    fn default() -> Self {
        Self {
            total_mass: 1.0,
            zero_mass: ranking_defaults::ZERO_WEIGHT_MASS_RATIO,
            learned_reference_mass: 1.0,
            score_unit: ranking_defaults::Q16_SCORE_UNIT,
        }
    }
}

impl DictionaryWeightScale {
    pub(crate) fn new(dictionary: &MemoryDictionary) -> Self {
        let Some(minimum) = dictionary.minimum_positive_weight() else {
            return Self {
                total_mass: dictionary.candidate_count().max(1) as f64,
                zero_mass: 1.0,
                learned_reference_mass: 1.0,
                score_unit: ranking_defaults::Q16_SCORE_UNIT,
            };
        };
        let zero_mass = f64::from(minimum) * ranking_defaults::ZERO_WEIGHT_MASS_RATIO;
        // `minimum_positive_weight` is `Some` only while `total_weight > 0`, so at
        // least one row carries a positive weight and the divisor cannot be zero.
        let positive_rows = dictionary
            .candidate_count()
            .saturating_sub(dictionary.zero_weight_count());
        Self {
            total_mass: dictionary.total_weight() as f64
                + dictionary.zero_weight_count() as f64 * zero_mass,
            zero_mass,
            learned_reference_mass: dictionary.total_weight() as f64 / positive_rows as f64,
            score_unit: ranking_defaults::Q16_SCORE_UNIT,
        }
    }

    fn score_for_mass(self, mass: f64) -> i32 {
        ((mass / self.total_mass).log2() * f64::from(self.score_unit)).round() as i32
    }

    pub(crate) fn score_q16(self, weight: i32) -> i32 {
        let mass = if weight > 0 {
            f64::from(weight)
        } else {
            self.zero_mass
        };
        self.score_for_mass(mass)
    }

    /// Base score for a phrase that exists only in the user's learned layers.
    ///
    /// Anchoring to the mean positive weight rather than the zero-weight floor
    /// puts learned phrases on the same scale as dictionary rows: a learned phrase
    /// used `f` times carries the implicit mass `mean * (1 + f)`, exactly as a
    /// dictionary row of weight `W` used `f` times carries `W * (1 + f)`. Because
    /// the anchor scales with the corpus, the resulting order is invariant under a
    /// uniform rescaling of every source weight.
    pub(crate) fn learned_score_q16(self) -> i32 {
        self.score_for_mass(self.learned_reference_mass)
    }
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(scoring);
}
