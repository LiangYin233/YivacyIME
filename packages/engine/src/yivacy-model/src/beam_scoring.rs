//! Dictionary, Octagram, and user-context scores with per-query caches.

use yivacy_types::CandidateAttribute;

use super::analysis::SegmentEdge;
use super::beam::BeamSearchSettings;
use super::beam_path::{
    candidate_attributes, octagram_score_q16_with_scale, HistorySnapshot, PartialPath,
};
use super::learned::{PreparedBeamBucket, PreparedBeamEntry};
use super::octagram::{
    OctagramModel, OctagramScoreCache, PreparedOctagramContext, PreparedOctagramWord,
};
use super::weights::{entry_score_q16_with_length_bonus, DictionaryWeightScale};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, OnceLock};
use yivacy_dict::{DictionaryEntryView, EntryIdentity, MemoryDictionary};
#[cfg(test)]
use yivacy_rules::decoder::{DEFAULT_LENGTH_BONUS_PER_CHARACTER_Q16, OCTAGRAM_Q16_PER_SCORE_POINT};
use yivacy_types::{ContextScoreSnapshot, LearningToken};

#[derive(Clone, Copy, Default)]
pub(super) struct BeamScoringContext<'a> {
    pub(super) octagram: Option<&'a OctagramModel>,
    pub(super) initial_context: &'a [LearningToken],
    pub(super) user_context: Option<&'a dyn ContextScoreSnapshot>,
}

pub(super) fn segment_boundary_penalty_q16(edge_count: u16, settings: &BeamModelSettings) -> i32 {
    if edge_count == 0 {
        0
    } else {
        i32::from(
            settings
                .search
                .boundary_penalty_units
                .min(settings.parameters.ranking.max_boundary_penalty_units),
        )
        .saturating_mul(settings.parameters.ranking.segment_boundary_q16_per_unit)
    }
}

pub(super) struct BeamModelSettings {
    pub(super) parameters: Arc<yivacy_rules::EngineParameters>,
    pub(super) search: BeamSearchSettings,
    pub(super) weight_scale: DictionaryWeightScale,
    pub(super) length_bonus_per_character_q16: i32,
    pub(super) octagram_q16_per_score_point: f64,
}

pub(super) struct PreparedEntryMetadata {
    score_q16: i32,
    octagram_word: Option<PreparedOctagramWord>,
    pub(super) word: Arc<str>,
    code_text_hash: u64,
    pub(super) text_id: usize,
    pub(super) reading: Arc<[String]>,
    pub(super) parameters: Arc<yivacy_rules::EngineParameters>,
    user_static_scores: OnceLock<PreparedUserStaticScores>,
}

struct PreparedUserStaticScores {
    scorer_identity: usize,
    word_preference_q16: i32,
    phrase_bonus_q16: i32,
}

fn hash_entry_code_text(code: &str, text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    code.hash(&mut hasher);
    text.hash(&mut hasher);
    hasher.finish()
}

impl PreparedEntryMetadata {
    pub(super) fn new(
        entry: DictionaryEntryView<'_>,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
    ) -> Self {
        Self::new_with_text_id(entry, settings, octagram, 0, Self::entry_reading(entry))
    }

    fn entry_reading(entry: DictionaryEntryView<'_>) -> Arc<[String]> {
        if entry.reading_is_authoritative() {
            Arc::from(entry.syllables().map(str::to_owned).collect::<Vec<_>>())
        } else {
            Arc::from([])
        }
    }

    fn new_with_text_id(
        entry: DictionaryEntryView<'_>,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
        text_id: usize,
        reading: Arc<[String]>,
    ) -> Self {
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
            code_text_hash: hash_entry_code_text(&entry.code(), entry.text()),
            text_id,
            reading,
            user_static_scores: OnceLock::new(),
        }
    }

    fn cached_user_static_scores(&self, model: &dyn ContextScoreSnapshot) -> Option<(i32, i32)> {
        let scorer_identity = std::ptr::from_ref(model) as *const () as usize;
        if let Some(scores) = self.user_static_scores.get() {
            if scores.scorer_identity == scorer_identity {
                return Some((scores.word_preference_q16, scores.phrase_bonus_q16));
            }
        }
        None
    }

    fn store_user_static_scores(&self, model: &dyn ContextScoreSnapshot, scores: (i32, i32)) {
        let scorer_identity = std::ptr::from_ref(model) as *const () as usize;
        let _ = self.user_static_scores.set(PreparedUserStaticScores {
            scorer_identity,
            word_preference_q16: scores.0,
            phrase_bonus_q16: scores.1,
        });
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

pub(super) const MAX_CACHED_BEAM_USER_SCORES: usize = 16_384;

/// Scores reused across paths in one beam decode with immutable scoring models.
pub(super) struct BeamScoreCache {
    limit: usize,
    octagram_scores: OctagramScoreCache,
    pub(super) user_scores: HashMap<u64, Vec<CachedUserScore>>,
    user_static_scores: HashMap<u64, Vec<CachedUserStaticScore>>,
    pub(super) cached_user_score_count: usize,
    cached_user_static_score_count: usize,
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

struct CachedUserStaticScore {
    code: String,
    text: String,
    scorer_identity: usize,
    word_preference_q16: i32,
    phrase_bonus_q16: i32,
}

impl Default for BeamScoreCache {
    fn default() -> Self {
        Self::new(MAX_CACHED_BEAM_USER_SCORES)
    }
}
impl BeamScoreCache {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit,
            octagram_scores: OctagramScoreCache::default(),
            user_scores: HashMap::new(),
            user_static_scores: HashMap::new(),
            cached_user_score_count: 0,
            cached_user_static_score_count: 0,
        }
    }

    fn user_static_scores_q16(
        &mut self,
        model: &dyn ContextScoreSnapshot,
        entry: DictionaryEntryView<'_>,
    ) -> (i32, i32) {
        let code = entry.code();
        let scorer_identity = std::ptr::from_ref(model) as *const () as usize;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        code.hash(&mut hasher);
        entry.text().hash(&mut hasher);
        scorer_identity.hash(&mut hasher);
        let key = hasher.finish();
        if let Some(scores) = self.user_static_scores.get(&key).and_then(|bucket| {
            bucket.iter().find(|cached| {
                cached.code == code
                    && cached.text == entry.text()
                    && cached.scorer_identity == scorer_identity
            })
        }) {
            return (scores.word_preference_q16, scores.phrase_bonus_q16);
        }
        let scores = (
            model.word_preference_q16(entry.text()),
            model.phrase_bonus_q16(&code, entry.text()),
        );
        if self.cached_user_static_score_count < self.limit {
            self.user_static_scores
                .entry(key)
                .or_default()
                .push(CachedUserStaticScore {
                    code: code.to_owned(),
                    text: entry.text().to_owned(),
                    scorer_identity,
                    word_preference_q16: scores.0,
                    phrase_bonus_q16: scores.1,
                });
            self.cached_user_static_score_count += 1;
        }
        scores
    }

    #[cfg(test)]
    pub(super) fn user_score_q16(
        &mut self,
        model: &dyn ContextScoreSnapshot,
        history: &HistorySnapshot,
        entry: DictionaryEntryView<'_>,
        weight_percent: u8,
    ) -> i32 {
        self.user_score_q16_prepared(model, history, entry, weight_percent, None)
    }

    pub(super) fn user_score_q16_prepared(
        &mut self,
        model: &dyn ContextScoreSnapshot,
        history: &HistorySnapshot,
        entry: DictionaryEntryView<'_>,
        weight_percent: u8,
        prepared_entry: Option<&PreparedEntryMetadata>,
    ) -> i32 {
        let code = entry.code();
        let scorer_identity = std::ptr::from_ref(model) as *const () as usize;
        let (cache_history, history_hash, history_window) = history.cache_key(model);
        let code_text_hash = prepared_entry.map_or_else(
            || hash_entry_code_text(&code, entry.text()),
            |metadata| metadata.code_text_hash,
        );
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        history_hash.hash(&mut hasher);
        history_window.hash(&mut hasher);
        code_text_hash.hash(&mut hasher);
        weight_percent.hash(&mut hasher);
        scorer_identity.hash(&mut hasher);
        let key = hasher.finish();
        if let Some(score) = self.user_scores.get(&key).and_then(|bucket| {
            bucket.iter().find(|cached| {
                cached.history.as_slice() == cache_history
                    && cached.history_window == history_window
                    && cached.code == code
                    && cached.text == entry.text()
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
        let context_score = model.score_context_q16(&history.tokens, entry.text());
        let (word_preference, phrase_bonus) = if let Some(metadata) = prepared_entry {
            if let Some(scores) = metadata.cached_user_static_scores(model) {
                scores
            } else {
                let scores = self.user_static_scores_q16(model, entry);
                metadata.store_user_static_scores(model, scores);
                scores
            }
        } else {
            self.user_static_scores_q16(model, entry)
        };
        let weighted_context = context_score.saturating_mul(i32::from(weight_percent)) / 100;
        let score_q16 = weighted_context.saturating_add(word_preference.max(phrase_bonus));
        if let Some((cache_history, history_window, key)) = cache_slot {
            self.user_scores
                .entry(key)
                .or_default()
                .push(CachedUserScore {
                    history: cache_history.to_vec(),
                    history_window,
                    code: code.to_owned(),
                    text: entry.text().to_owned(),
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

    pub(super) fn root_path(&mut self, initial_context: &[LearningToken]) -> PartialPath {
        let mut path = PartialPath::root(initial_context);
        path.last_word_id = self.intern_text_id(&path.last_word);
        path.previous_word_id = self.intern_text_id(&path.previous_word);
        path
    }

    pub(super) fn get_or_prepare(
        &mut self,
        entry: DictionaryEntryView<'_>,
        settings: &BeamModelSettings,
        octagram: Option<&OctagramModel>,
    ) -> Arc<PreparedEntryMetadata> {
        self.get_or_prepare_with_reading(entry, settings, octagram, None)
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
        let metadata = Arc::new(PreparedEntryMetadata::new_with_text_id(
            entry,
            settings,
            octagram,
            text_id,
            reading
                .cloned()
                .unwrap_or_else(|| PreparedEntryMetadata::entry_reading(entry)),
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
    ) -> Arc<[PreparedBeamEntry<'a>]> {
        let key = (edge.code.clone(), edge.reading.clone());
        if let Some(bucket) = self.buckets.get(&key) {
            #[cfg(feature = "benchmark-timings")]
            {
                self.bucket_cache_hits += 1;
            }
            return Arc::clone(bucket);
        }

        let reading: Arc<[String]> = Arc::from(edge.reading.clone().unwrap_or_default());
        let rows = match edge.key_id {
            Some(key_id) => dictionary.lookup_key(key_id, usize::MAX),
            None => dictionary.lookup_edge(&edge.code, edge.reading.as_deref(), usize::MAX),
        };
        let entries = rows
            .map(|entry| PreparedBeamEntry {
                entry,
                metadata: self.get_or_prepare_with_reading(
                    entry,
                    settings,
                    octagram,
                    Some(&reading),
                ),
            })
            .collect::<Vec<_>>();
        let bucket: Arc<[PreparedBeamEntry<'a>]> = entries.into();
        self.buckets.insert(key, Arc::clone(&bucket));
        bucket
    }
}

impl BeamModelSettings {
    pub(super) fn for_dictionary(
        search: BeamSearchSettings,
        dictionary: &MemoryDictionary,
    ) -> Self {
        Self {
            parameters: dictionary.parameter_snapshot(),
            search,
            weight_scale: DictionaryWeightScale::new(dictionary),
            length_bonus_per_character_q16: dictionary
                .parameters()
                .ranking
                .length_bonus_per_character_q16,
            octagram_q16_per_score_point: dictionary.parameters().octagram.q16_per_score_point,
        }
    }

    #[cfg(test)]
    pub(super) fn new(search: BeamSearchSettings) -> Self {
        Self {
            parameters: Arc::new(yivacy_rules::EngineParameters::default()),
            search,
            weight_scale: DictionaryWeightScale::default(),
            length_bonus_per_character_q16: DEFAULT_LENGTH_BONUS_PER_CHARACTER_Q16,
            octagram_q16_per_score_point: OCTAGRAM_Q16_PER_SCORE_POINT,
        }
    }
}

impl BeamScoringContext<'_> {
    fn extension_score_parts_q16(
        &self,
        path: &PartialPath,
        entry: DictionaryEntryView<'_>,
        ends_input: bool,
        settings: &BeamModelSettings,
        edge_penalty_q16: i32,
    ) -> EntryScoreParts {
        let prepared_context = self.prepared_octagram_context(path);
        let prepared_entry = PreparedEntryMetadata::new(entry, settings, self.octagram);
        self.extension_score_parts_q16_cached(
            path,
            entry,
            ends_input,
            settings,
            edge_penalty_q16,
            None,
            prepared_context.as_ref(),
            Some(&prepared_entry),
            None,
        )
    }

    fn prepared_octagram_context(&self, path: &PartialPath) -> Option<PreparedOctagramContext> {
        self.octagram
            .filter(|_| path.edge_count > 0 || !self.initial_context.is_empty())
            .map(|model| model.prepare_context_parts(&path.previous_word, &path.last_word))
    }

    pub(super) fn prepare_octagram_context_cached(
        &self,
        path: &PartialPath,
        score_cache: &mut BeamScoreCache,
    ) -> Option<PreparedOctagramContext> {
        self.octagram
            .filter(|_| path.edge_count > 0 || !self.initial_context.is_empty())
            .map(|model| {
                score_cache.octagram_scores.prepare_parts_cached(
                    model,
                    &path.previous_word,
                    &path.last_word,
                )
            })
    }

    pub(super) fn history_snapshot<'a>(
        &self,
        path: &'a PartialPath,
    ) -> Option<&'a HistorySnapshot> {
        self.user_context.map(|_| {
            path.shared.history_cache.get_or_init(|| {
                let mut history = Vec::with_capacity(
                    self.initial_context
                        .len()
                        .saturating_add(path.shared.token_count),
                );
                if path.shared.token_count == 0 && path.edge_count > 0 {
                    if !path.previous_word.is_empty() {
                        history.push(path.previous_word.to_string());
                    }
                    if !path.last_word.is_empty() {
                        history.push(path.last_word.to_string());
                    }
                } else {
                    history.extend(self.initial_context.iter().map(|token| token.text.clone()));
                    history.extend(path.shared.learning_token_texts());
                }
                HistorySnapshot::new(history)
            })
        })
    }

    pub(super) fn extension_score_parts_q16_cached(
        &self,
        path: &PartialPath,
        entry: DictionaryEntryView<'_>,
        ends_input: bool,
        settings: &BeamModelSettings,
        edge_penalty_q16: i32,
        mut score_cache: Option<&mut BeamScoreCache>,
        prepared_context: Option<&PreparedOctagramContext>,
        prepared_entry: Option<&PreparedEntryMetadata>,
        prepared_user_score: Option<i32>,
    ) -> EntryScoreParts {
        let octagram_score = self
            .octagram
            .filter(|_| path.edge_count > 0 || !self.initial_context.is_empty())
            .map_or(0, |model| {
                let raw_score = if let Some(cache) = score_cache.as_deref_mut() {
                    if let Some(context) = prepared_context {
                        if let Some(word) =
                            prepared_entry.and_then(|metadata| metadata.octagram_word.as_ref())
                        {
                            cache
                                .octagram_scores
                                .score_prepared_cached(model, context, word, ends_input)
                        } else {
                            let word = model.prepare_word(entry.text());
                            cache
                                .octagram_scores
                                .score_prepared_cached(model, context, &word, ends_input)
                        }
                    } else {
                        if let Some(word) =
                            prepared_entry.and_then(|metadata| metadata.octagram_word.as_ref())
                        {
                            cache.octagram_scores.score_parts(
                                model,
                                &path.previous_word,
                                &path.last_word,
                                word,
                                ends_input,
                            )
                        } else {
                            let word = model.prepare_word(entry.text());
                            cache.octagram_scores.score_parts(
                                model,
                                &path.previous_word,
                                &path.last_word,
                                &word,
                                ends_input,
                            )
                        }
                    }
                } else if let Some(context) = prepared_context {
                    if let Some(word) =
                        prepared_entry.and_then(|metadata| metadata.octagram_word.as_ref())
                    {
                        model.score_prepared_word(context, word, ends_input)
                    } else {
                        model.score_prepared(context, entry.text(), ends_input)
                    }
                } else {
                    let context = match (path.previous_word.is_empty(), path.last_word.is_empty()) {
                        (true, true) => String::new(),
                        (true, false) => path.last_word.to_string(),
                        (false, true) => path.previous_word.to_string(),
                        (false, false) => format!("{}{}", path.previous_word, path.last_word),
                    };
                    model.score(&context, entry.text(), ends_input)
                };
                octagram_score_q16_with_scale(raw_score, settings.octagram_q16_per_score_point)
            });
        let user_score_q16 = prepared_user_score.unwrap_or_else(|| {
            self.user_context.map_or(0, |model| {
                let history = self
                    .history_snapshot(path)
                    .expect("user context creates a history snapshot");
                let weight_percent = settings
                    .search
                    .user_context_weight_percent
                    .min(settings.parameters.ranking.max_user_context_weight_percent);
                if let Some(cache) = score_cache {
                    cache.user_score_q16_prepared(
                        model,
                        history,
                        entry,
                        weight_percent,
                        prepared_entry,
                    )
                } else {
                    let context = model
                        .score_context_q16(&history.tokens, entry.text())
                        .saturating_mul(i32::from(weight_percent))
                        / 100;
                    let preference = model
                        .word_preference_q16(entry.text())
                        .max(model.phrase_bonus_q16(&entry.code(), entry.text()));
                    context.saturating_add(preference)
                }
            })
        });
        EntryScoreParts {
            base: prepared_entry.map_or_else(
                || {
                    entry_score_q16_with_length_bonus(
                        entry.weight(),
                        entry.text(),
                        settings.length_bonus_per_character_q16,
                        settings.weight_scale,
                    )
                },
                |metadata| metadata.score_q16,
            ),
            user: user_score_q16,
            octagram: octagram_score,
            boundary_penalty: segment_boundary_penalty_q16(path.edge_count, settings),
            edge_penalty: edge_penalty_q16,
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
    pub(super) fn scores(self, path: &PartialPath) -> (i32, i32, i32) {
        let score = path
            .score_q16
            .saturating_add(self.base)
            .saturating_add(self.user)
            .saturating_add(self.octagram)
            .saturating_sub(self.boundary_penalty)
            .saturating_sub(self.edge_penalty);
        (
            score,
            path.octagram_score_q16.saturating_add(self.octagram),
            path.user_score_q16.saturating_add(self.user),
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

/// Scores one dictionary row with the same context path used by beam edges.
/// This is used by exact and leading-word rows before their category cap.
pub fn score_dictionary_entry_with_context(
    dictionary: &MemoryDictionary,
    entry: DictionaryEntryView<'_>,
    ends_input: bool,
    search: BeamSearchSettings,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn ContextScoreSnapshot>,
) -> (i32, Vec<CandidateAttribute>) {
    let scoring = BeamScoringContext {
        octagram,
        initial_context,
        user_context,
    };
    let path = PartialPath::root(initial_context);
    let settings = BeamModelSettings::for_dictionary(search, dictionary);
    let parts = scoring.extension_score_parts_q16(&path, entry, ends_input, &settings, 0);
    let (score, octagram_score, _user_score) = parts.scores(&path);
    let base_score = parts.base;
    (
        score.saturating_sub(base_score),
        candidate_attributes(
            octagram_score,
            user_context
                .is_some_and(|model| model.is_permanent_phrase(&entry.code(), entry.text())),
            false,
        ),
    )
}
