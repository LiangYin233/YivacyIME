//! Dictionary, Octagram, user-context, and penalty scoring with per-query caches.

use super::analysis::SegmentEdge;
use super::octagram::{
    OctagramModel, OctagramScoreCache, PreparedOctagramContext, PreparedOctagramWord,
    OCTAGRAM_CONTEXT_CHARS,
};
use super::weights::{entry_score_q16_with_length_bonus, DictionaryWeightScale};
use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, OnceLock};
use yivacy_dict::{DictionaryEntryView, EntryIdentity, MemoryDictionary};
use yivacy_rules::EngineParameters;
#[cfg(test)]
use yivacy_rules::{OctagramParameters, RankingParameters};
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

    fn annotation(self) -> Option<&'a str> {
        match self {
            Self::Image(entry) => entry.annotation(),
            Self::Learned(_) => None,
        }
    }

    fn reading(self) -> Arc<[String]> {
        match self {
            Self::Image(entry) => {
                if entry.reading_is_authoritative() {
                    Arc::from(entry.syllables().map(str::to_owned).collect::<Vec<_>>())
                } else {
                    Arc::from([entry.code().to_owned()])
                }
            }
            Self::Learned(word) => Arc::from(word.reading.as_slice()),
        }
    }
}

pub(super) struct PreparedBeamEntry<'a> {
    pub(super) entry: DictionaryEntryView<'a>,
    pub(super) metadata: Arc<PreparedEntryMetadata>,
}

pub(super) type PreparedBeamBucket<'a> = Arc<[PreparedBeamEntry<'a>]>;

#[derive(Debug)]
pub(super) struct HistorySnapshot {
    pub(super) tokens: Arc<[String]>,
    full_hash: u64,
    window_cache: OnceLock<(usize, Option<usize>, u64)>,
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

    fn window_and_hash(&self, model: &dyn ContextScoreSnapshot) -> (usize, Option<usize>, u64) {
        let scorer_identity = std::ptr::from_ref(model) as *const () as usize;
        let compute = || {
            let window = model.context_history_window(&self.tokens);
            let history_hash = if window.is_some() {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                history_suffix(&self.tokens, window).hash(&mut hasher);
                hasher.finish()
            } else {
                self.full_hash
            };
            (scorer_identity, window, history_hash)
        };
        let cached = *self.window_cache.get_or_init(compute);
        if cached.0 == scorer_identity {
            cached
        } else {
            compute()
        }
    }

    pub(super) fn cache_key(
        &self,
        model: &dyn ContextScoreSnapshot,
    ) -> (&[String], u64, Option<usize>) {
        let (_, window, history_hash) = self.window_and_hash(model);
        (history_suffix(&self.tokens, window), history_hash, window)
    }

    pub(super) fn rank_key(&self, model: &dyn ContextScoreSnapshot) -> HistoryRankKey {
        let (scorer_identity, window, hash) = self.window_and_hash(model);
        HistoryRankKey {
            tokens: Arc::clone(&self.tokens),
            window,
            hash,
            scorer_identity,
        }
    }
}

/// Shares the path history across buckets and compares the scored suffix on a hash match.
#[derive(Debug)]
pub(super) struct HistoryRankKey {
    pub(super) tokens: Arc<[String]>,
    pub(super) window: Option<usize>,
    pub(super) hash: u64,
    pub(super) scorer_identity: usize,
}

impl HistoryRankKey {
    fn suffix(&self) -> &[String] {
        history_suffix(&self.tokens, self.window)
    }
}

impl Hash for HistoryRankKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (self.hash, self.window, self.scorer_identity).hash(state);
    }
}

impl PartialEq for HistoryRankKey {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash
            && self.window == other.window
            && self.scorer_identity == other.scorer_identity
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
    fn score_q16(&self) -> i32;
    fn octagram_score_q16(&self) -> i32;
    fn user_score_q16(&self) -> i32;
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
    history_cache: OnceLock<HistorySnapshot>,
}

impl<'a> RootScoringPath<'a> {
    pub(super) fn new(initial_context: &'a [LearningToken], octagram_context: &'a str) -> Self {
        let (previous_word, last_word) =
            resolve_initial_octagram_words(initial_context, octagram_context);
        Self {
            previous_word,
            last_word,
            history_cache: OnceLock::new(),
        }
    }
}

impl ScoredPathContext for RootScoringPath<'_> {
    fn score_q16(&self) -> i32 {
        0
    }

    fn octagram_score_q16(&self) -> i32 {
        0
    }

    fn user_score_q16(&self) -> i32 {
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

    fn history_snapshot(&self, initial_context: &[LearningToken]) -> &HistorySnapshot {
        self.history_cache.get_or_init(|| {
            HistorySnapshot::new(
                initial_context
                    .iter()
                    .map(|token| token.text.clone())
                    .collect(),
            )
        })
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct BeamScoringContext<'a> {
    pub(super) octagram: Option<&'a OctagramModel>,
    pub(super) initial_context: &'a [LearningToken],
    pub(super) octagram_context: &'a str,
    pub(super) user_context: Option<&'a dyn ContextScoreSnapshot>,
}

pub(super) fn segment_boundary_penalty_q16(edge_count: u16, settings: &BeamModelSettings) -> i32 {
    if edge_count == 0 {
        0
    } else {
        i32::from(
            settings
                .boundary_penalty_units
                .min(settings.parameters.ranking.max_boundary_penalty_units),
        )
        .saturating_mul(settings.parameters.ranking.segment_boundary_q16_per_unit)
    }
}

pub(super) fn multi_syllable_length_penalty(text_len: usize, parameters: &EngineParameters) -> i32 {
    let extra_characters = text_len
        .saturating_sub(1)
        .min(parameters.ranking.length_bonus_character_limit) as i32;
    extra_characters.saturating_mul(parameters.ranking.multi_syllable_length_discount_q16)
}

pub(super) fn subtract_prefix_penalties(
    score_q16: i32,
    penalize_extension: bool,
    parameters: &EngineParameters,
) -> i32 {
    let score_q16 = score_q16.saturating_sub(parameters.ranking.partial_prefix_penalty_q16);
    if penalize_extension {
        score_q16.saturating_sub(parameters.ranking.complete_code_extension_penalty_q16)
    } else {
        score_q16
    }
}

pub(super) fn octagram_score_q16_with_scale(score: f64, q16_per_score_point: f64) -> i32 {
    let scaled = score * q16_per_score_point;
    if scaled.is_nan() {
        return 0;
    }
    if scaled >= f64::from(i32::MAX) {
        return i32::MAX;
    }
    if scaled <= f64::from(i32::MIN) {
        return i32::MIN;
    }
    scaled.round() as i32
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
    pub(super) parameters: Arc<EngineParameters>,
    pub(super) user_context_weight_percent: u8,
    pub(super) boundary_penalty_units: u8,
    pub(super) weight_scale: DictionaryWeightScale,
    pub(super) length_bonus_per_character_q16: i32,
    pub(super) octagram_q16_per_score_point: f64,
}

pub(super) struct PreparedEntryMetadata {
    score_q16: i32,
    octagram_word: Option<PreparedOctagramWord>,
    pub(super) word: Arc<str>,
    pub(super) annotation: Option<Arc<str>>,
    code_text_hash: u64,
    pub(super) text_id: usize,
    pub(super) reading: Arc<[String]>,
    pub(super) parameters: Arc<EngineParameters>,
    user_static_scores: OnceLock<PreparedUserStaticScores>,
}

struct PreparedUserStaticScores {
    scorer_identity: usize,
    word_preference_q16: i32,
    phrase_bonus_q16: i32,
}

impl PreparedEntryMetadata {
    #[cfg(test)]
    pub(super) fn new(
        entry: BeamEntry<'_>,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
    ) -> Self {
        Self::new_with_text_id(entry, settings, octagram, 0, entry.reading())
    }

    fn new_with_text_id(
        entry: BeamEntry<'_>,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
        text_id: usize,
        reading: Arc<[String]>,
    ) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        entry.code().hash(&mut hasher);
        entry.text().hash(&mut hasher);
        Self {
            parameters: Arc::clone(&settings.parameters),
            score_q16: entry_score_q16_with_length_bonus(
                entry.weight(),
                entry.text(),
                settings.length_bonus_per_character_q16,
                settings.weight_scale,
            ),
            octagram_word: octagram.map(|model| model.prepare_word(entry.text())),
            word: Arc::from(entry.text()),
            annotation: entry.annotation().map(Arc::from),
            code_text_hash: hasher.finish(),
            text_id,
            reading,
            user_static_scores: OnceLock::new(),
        }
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
        let scorer_identity = std::ptr::from_ref(model) as *const () as usize;
        let (word_preference, phrase_bonus) = match self.user_static_scores.get() {
            Some(scores) if scores.scorer_identity == scorer_identity => {
                (scores.word_preference_q16, scores.phrase_bonus_q16)
            }
            _ => {
                let scores = (
                    model.word_preference_q16(text),
                    model.phrase_bonus_q16(entry.code(), text),
                );
                let _ = self.user_static_scores.set(PreparedUserStaticScores {
                    scorer_identity,
                    word_preference_q16: scores.0,
                    phrase_bonus_q16: scores.1,
                });
                scores
            }
        };
        let weighted_context = context_score.saturating_mul(i32::from(weight_percent)) / 100;
        weighted_context.saturating_add(word_preference.max(phrase_bonus))
    }
}

pub(super) struct PreparedEntryCache<'a> {
    entries: HashMap<EntryIdentity, Arc<PreparedEntryMetadata>>,
    buckets: HashMap<(String, Option<Vec<String>>), PreparedBeamBucket<'a>>,
    text_ids: HashMap<String, usize>,
    next_text_id: usize,
    #[cfg(feature = "benchmark-timings")]
    pub(super) bucket_cache_hits: u64,
}

impl Default for PreparedEntryCache<'_> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            buckets: HashMap::new(),
            text_ids: HashMap::new(),
            next_text_id: 1,
            #[cfg(feature = "benchmark-timings")]
            bucket_cache_hits: 0,
        }
    }
}

/// Scores reused across paths in one beam decode with immutable scoring models.
pub(super) struct BeamScoreCache {
    limit: usize,
    octagram_scores: OctagramScoreCache,
    pub(super) user_scores: HashMap<u64, Vec<CachedUserScore>>,
    pub(super) cached_user_score_count: usize,
}

pub(super) struct CachedUserScore {
    history: Vec<String>,
    history_window: Option<usize>,
    code: String,
    text: String,
    weight_percent: u8,
    scorer_identity: usize,
    score_q16: i32,
}

impl Default for BeamScoreCache {
    fn default() -> Self {
        Self::from_cache(&yivacy_rules::CacheParameters::DEFAULT)
    }
}

impl BeamScoreCache {
    pub(super) fn from_cache(cache: &yivacy_rules::CacheParameters) -> Self {
        Self {
            limit: cache.max_beam_user_scores,
            octagram_scores: OctagramScoreCache::new(cache.max_correction_scores),
            user_scores: HashMap::new(),
            cached_user_score_count: 0,
        }
    }

    pub(super) fn prepare_octagram_parts(
        &mut self,
        model: &OctagramModel,
        previous_word: &str,
        last_word: &str,
    ) -> PreparedOctagramContext {
        self.octagram_scores
            .prepare_parts_cached(model, previous_word, last_word)
    }

    pub(super) fn user_score_q16_prepared(
        &mut self,
        model: &dyn ContextScoreSnapshot,
        history: &HistorySnapshot,
        entry: BeamEntry<'_>,
        weight_percent: u8,
        prepared_entry: &PreparedEntryMetadata,
    ) -> i32 {
        let code = entry.code();
        let text = entry.text();
        let scorer_identity = std::ptr::from_ref(model) as *const () as usize;
        let (cache_history, history_hash, history_window) = history.cache_key(model);
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        history_hash.hash(&mut hasher);
        history_window.hash(&mut hasher);
        prepared_entry.code_text_hash.hash(&mut hasher);
        weight_percent.hash(&mut hasher);
        scorer_identity.hash(&mut hasher);
        let key = hasher.finish();
        if let Some(score) = self.user_scores.get(&key).and_then(|bucket| {
            bucket.iter().find(|cached| {
                cached.history.as_slice() == cache_history
                    && cached.history_window == history_window
                    && cached.code == code
                    && cached.text == text
                    && cached.weight_percent == weight_percent
                    && cached.scorer_identity == scorer_identity
            })
        }) {
            return score.score_q16;
        }
        let cache_slot = if self.cached_user_score_count < self.limit {
            Some((cache_history, history_window, key))
        } else {
            None
        };
        let score_q16 = prepared_entry.user_score_q16(model, history, entry, weight_percent);
        if let Some((cache_history, history_window, key)) = cache_slot {
            self.user_scores
                .entry(key)
                .or_default()
                .push(CachedUserScore {
                    history: cache_history.to_vec(),
                    history_window,
                    code: code.to_owned(),
                    text: text.to_owned(),
                    weight_percent,
                    scorer_identity,
                    score_q16,
                });
            self.cached_user_score_count += 1;
        }
        score_q16
    }
}

impl<'a> PreparedEntryCache<'a> {
    #[cfg(feature = "benchmark-timings")]
    pub(super) fn row_count(&self) -> usize {
        self.entries.len()
    }

    #[cfg(feature = "benchmark-timings")]
    pub(super) fn bucket_count(&self) -> usize {
        self.buckets.len()
    }

    pub(super) fn intern_text_id(&mut self, text: &str) -> usize {
        if text.is_empty() {
            return 0;
        }
        if let Some(text_id) = self.text_ids.get(text) {
            return *text_id;
        }
        let text_id = self.next_text_id;
        self.next_text_id = self.next_text_id.saturating_add(1);
        self.text_ids.insert(text.to_owned(), text_id);
        text_id
    }

    pub(super) fn get_or_prepare(
        &mut self,
        entry: DictionaryEntryView<'_>,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
    ) -> Arc<PreparedEntryMetadata> {
        self.get_or_prepare_with_reading(entry, settings, octagram, None)
    }

    pub(super) fn prepare_learned_word(
        &mut self,
        word: &LearnedWord,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
    ) -> Arc<PreparedEntryMetadata> {
        let text_id = self.intern_text_id(&word.text);
        let beam_entry = BeamEntry::Learned(word);
        Arc::new(PreparedEntryMetadata::new_with_text_id(
            beam_entry,
            settings,
            octagram,
            text_id,
            beam_entry.reading(),
        ))
    }

    fn get_or_prepare_with_reading(
        &mut self,
        entry: DictionaryEntryView<'_>,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
        reading: Option<&Arc<[String]>>,
    ) -> Arc<PreparedEntryMetadata> {
        let key = entry.identity();
        if let Some(metadata) = self.entries.get(&key) {
            return Arc::clone(metadata);
        }
        let text_id = self.intern_text_id(entry.text());
        let beam_entry = BeamEntry::Image(entry);
        let metadata = Arc::new(PreparedEntryMetadata::new_with_text_id(
            beam_entry,
            settings,
            octagram,
            text_id,
            reading.cloned().unwrap_or_else(|| beam_entry.reading()),
        ));
        self.entries.insert(key, Arc::clone(&metadata));
        metadata
    }

    pub(super) fn get_or_prepare_bucket(
        &mut self,
        dictionary: &'a MemoryDictionary,
        edge: &SegmentEdge,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
    ) -> PreparedBeamBucket<'a> {
        let key = (edge.code.clone(), edge.reading.clone());
        if let Some(bucket) = self.buckets.get(&key) {
            #[cfg(feature = "benchmark-timings")]
            {
                self.bucket_cache_hits += 1;
            }
            return Arc::clone(bucket);
        }

        let reading: Arc<[String]> = match &edge.reading {
            Some(syllables) => Arc::from(syllables.as_slice()),
            None => Arc::from([edge.code.clone()]),
        };
        let entries: Vec<_> = crate::analysis::lookup_edge_entries(dictionary, edge, usize::MAX)
            .map(|entry| PreparedBeamEntry {
                entry,
                metadata: self.get_or_prepare_with_reading(
                    entry,
                    settings,
                    octagram,
                    Some(&reading),
                ),
            })
            .collect();
        let bucket: PreparedBeamBucket<'a> = entries.into();
        self.buckets.insert(key, Arc::clone(&bucket));
        bucket
    }
}

impl BeamModelSettings {
    pub(super) fn for_dictionary(
        dictionary: &MemoryDictionary,
        parameters: Arc<EngineParameters>,
        user_context_weight_percent: u8,
        boundary_penalty_units: u8,
    ) -> Self {
        let weight_scale = DictionaryWeightScale::new(dictionary, &parameters.ranking);
        let length_bonus_per_character_q16 = parameters.ranking.length_bonus_per_character_q16;
        let octagram_q16_per_score_point = parameters.octagram.q16_per_score_point;
        Self {
            parameters,
            user_context_weight_percent,
            boundary_penalty_units,
            weight_scale,
            length_bonus_per_character_q16,
            octagram_q16_per_score_point,
        }
    }

    #[cfg(test)]
    pub(super) fn new(user_context_weight_percent: u8, boundary_penalty_units: u8) -> Self {
        Self {
            parameters: Arc::new(EngineParameters::default()),
            user_context_weight_percent,
            boundary_penalty_units,
            weight_scale: DictionaryWeightScale::default(),
            length_bonus_per_character_q16: RankingParameters::DEFAULT
                .length_bonus_per_character_q16,
            octagram_q16_per_score_point: OctagramParameters::DEFAULT.q16_per_score_point,
        }
    }

    #[cfg(test)]
    pub(super) fn default_test() -> Self {
        Self::new(
            RankingParameters::DEFAULT.user_context_weight_percent,
            RankingParameters::DEFAULT.boundary_penalty_units,
        )
    }

    pub(super) fn user_context_weight_percent(&self) -> u8 {
        self.user_context_weight_percent
            .min(self.parameters.ranking.max_user_context_weight_percent)
    }
}

pub(super) struct ExtensionScoreInput<'a> {
    pub(super) entry: BeamEntry<'a>,
    pub(super) ends_input: bool,
    pub(super) settings: &'a BeamModelSettings,
    pub(super) edge_penalty_q16: i32,
    pub(super) prepared_context: Option<&'a PreparedOctagramContext>,
    pub(super) prepared_entry: &'a PreparedEntryMetadata,
    pub(super) prepared_user_score: Option<i32>,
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

    pub(super) fn prepared_octagram_context(
        &self,
        path: &impl ScoredPathContext,
        score_cache: Option<&mut BeamScoreCache>,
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

    pub(super) fn extension_score_parts_q16(
        &self,
        path: &impl ScoredPathContext,
        input: &ExtensionScoreInput<'_>,
        mut score_cache: Option<&mut BeamScoreCache>,
    ) -> EntryScoreParts {
        let settings = input.settings;
        let octagram_score = self.octagram_for(path).map_or(0, |model| {
            let prepared_word;
            let word = match input.prepared_entry.octagram_word.as_ref() {
                Some(word) => word,
                None => {
                    prepared_word = model.prepare_word(input.entry.text());
                    &prepared_word
                }
            };
            let octagram_parameters = &settings.parameters.octagram;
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
                        None => model.prepare_context_parts(path.previous_word(), path.last_word()),
                    };
                    &prepared
                }
            };
            let raw_score = match score_cache.as_deref_mut() {
                Some(cache) => cache.octagram_scores.score_prepared_cached(
                    model,
                    context,
                    word,
                    input.ends_input,
                    octagram_parameters,
                ),
                None => {
                    model.score_prepared_word(context, word, input.ends_input, octagram_parameters)
                }
            };
            octagram_score_q16_with_scale(raw_score, settings.octagram_q16_per_score_point)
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
        EntryScoreParts {
            base: input.prepared_entry.score_q16,
            user: user_score_q16,
            octagram: octagram_score,
            boundary_penalty: segment_boundary_penalty_q16(path.edge_count(), settings),
            edge_penalty: input.edge_penalty_q16,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct EntryScoreParts {
    pub(super) base: i32,
    pub(super) user: i32,
    pub(super) octagram: i32,
    pub(super) boundary_penalty: i32,
    pub(super) edge_penalty: i32,
}

impl EntryScoreParts {
    pub(super) fn scores(self, path: &impl ScoredPathContext) -> (i32, i32, i32) {
        let score = path
            .score_q16()
            .saturating_add(self.base)
            .saturating_add(self.user)
            .saturating_add(self.octagram)
            .saturating_sub(self.boundary_penalty)
            .saturating_sub(self.edge_penalty);
        (
            score,
            path.octagram_score_q16().saturating_add(self.octagram),
            path.user_score_q16().saturating_add(self.user),
        )
    }

    pub(super) fn relative_delta(self) -> i64 {
        i64::from(self.base) + i64::from(self.user) + i64::from(self.octagram)
    }

    pub(super) fn relative_prefix_bounds(self) -> (i64, i64, i64) {
        let increments = [
            i64::from(self.base),
            i64::from(self.user),
            i64::from(self.octagram),
        ];
        let mut total = 0_i64;
        let mut minimum = 0_i64;
        let mut maximum = 0_i64;
        for increment in increments {
            total += increment;
            minimum = minimum.min(total);
            maximum = maximum.max(total);
        }
        (minimum, maximum, total)
    }

    pub(super) fn with_penalties(self, boundary_penalty: i32, edge_penalty: i32) -> Self {
        Self {
            boundary_penalty,
            edge_penalty,
            ..self
        }
    }
}

/// Scores one prepared dictionary row with the same context path used by beam
/// edges. This is used by exact and leading-word rows before their category cap.
pub(super) fn score_dictionary_entry_with_context(
    entry: DictionaryEntryView<'_>,
    ends_input: bool,
    scoring: &BeamScoringContext<'_>,
    path: &RootScoringPath<'_>,
    settings: &BeamModelSettings,
    prepared_context: Option<&PreparedOctagramContext>,
    metadata: &PreparedEntryMetadata,
) -> (i32, Vec<CandidateAttribute>) {
    let input = ExtensionScoreInput {
        entry: BeamEntry::Image(entry),
        ends_input,
        settings,
        edge_penalty_q16: 0,
        prepared_context,
        prepared_entry: metadata,
        prepared_user_score: None,
    };
    let parts = scoring.extension_score_parts_q16(path, &input, None);
    let (score, octagram_score, _user_score) = parts.scores(path);
    (
        score.saturating_sub(parts.base),
        candidate_attributes(
            octagram_score,
            scoring
                .user_context
                .is_some_and(|model| model.is_permanent_phrase(entry.code(), entry.text())),
            false,
        ),
    )
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(scoring);
}
