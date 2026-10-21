//! Local user learning storage.
//!
//! The input hot path admits events into a bounded in-memory queue without
//! waiting for SQLite. A single writer thread owns SQLite and enables WAL;
//! uncommitted preedit text never enters this crate. During a write failure,
//! accepted events retry in FIFO order while the store runs; controls that need
//! a flush return an I/O error while events remain pending, and shutdown may
//! leave those events unpersisted.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use yivacy_types::{
    CandidateSource, ContextScoreSnapshot, ErrorCode, LearnedWord, LearnedWordIndex, LearningSink,
    YivacyError,
};
pub use yivacy_types::{LearningEvent, LearningToken};

mod storage;
use storage::{
    clear_user_rows, delete_dictionary_entry, load_overlay, open_connection, overlay_from_export,
    parse_user_export, read_dictionary_page, replace_data, write_event,
};

const DEFAULT_COUNT_LIMIT: i64 = 1_000_000;
const MAX_CONTEXT_ENTRIES: usize = 65_536;
const MAX_PENDING_EVENTS: u64 = 8_192;
const MAX_EVENT_PUBLICATION_BATCH: usize = 128;
const LEARNING_HALF_LIFE_EVENTS: i64 = 1_440;
const CONTEXT_Q16_PER_LOG2_POINT: f64 = 4_096.0;
const DEFAULT_SELECTION_WEIGHT: f64 = 1.0;
const CHANGED_DEFAULT_SELECTION_WEIGHT: f64 = 2.0;

/// An explicit user-data export. Export is opt-in and may contain
/// committed text; the runtime never writes this structure to its diagnostics.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UserDataExport {
    pub event_sequence: i64,
    pub entries: Vec<UserDataEntry>,
    pub context_unigrams: Vec<UserContextUnigram>,
    pub context_bigrams: Vec<UserContextBigram>,
}

/// One persisted learning row in an export or import document.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UserDataEntry {
    pub layer: UserDictionaryLayer,
    pub code: String,
    pub text: String,
    /// Canonical syllables of the selected token path, when known.
    pub reading: Vec<String>,
    pub frequency: Option<i64>,
    /// Decayed effective observations at `last_sequence`.
    pub effective_frequency: f64,
    pub last_sequence: Option<i64>,
    pub source: Option<CandidateSource>,
}

/// One managed dictionary layer.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UserDictionaryLayer {
    Frequency,
    Permanent,
}

/// Scope used to clear managed dictionary data.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UserDictionaryClearScope {
    Frequency,
    Permanent,
    All,
}

/// A single page row returned to the settings service.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserDictionaryRow {
    pub code: String,
    pub text: String,
    pub frequency: Option<u64>,
}

/// A bounded page and database count for one dictionary layer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserDictionaryPage {
    pub total_count: u64,
    pub entries: Vec<UserDictionaryRow>,
}

/// One persisted word count used by the contextual ranker.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UserContextUnigram {
    pub word: String,
    pub frequency: i64,
    /// Decayed effective observations at `last_sequence`.
    pub effective_frequency: f64,
    pub last_sequence: i64,
}

/// One persisted adjacent-word transition used by the contextual ranker.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UserContextBigram {
    pub previous_word: String,
    pub next_word: String,
    pub frequency: i64,
    /// Decayed effective observations at `last_sequence`.
    pub effective_frequency: f64,
    pub last_sequence: i64,
}

impl UserDataExport {
    fn validate(&self) -> Result<(), YivacyError> {
        if self.event_sequence < 0
            || self.context_unigrams.len() > MAX_CONTEXT_ENTRIES
            || self.context_bigrams.len() > MAX_CONTEXT_ENTRIES
        {
            return Err(YivacyError::new(ErrorCode::Parse));
        }
        let mut keys = std::collections::HashSet::with_capacity(self.entries.len());
        for entry in &self.entries {
            if entry.code.is_empty()
                || entry.code.len() > 256
                || entry.text.is_empty()
                || entry.text.chars().count() > 256
                || !valid_reading(&entry.reading)
                || match entry.layer {
                    UserDictionaryLayer::Frequency => {
                        !entry
                            .frequency
                            .is_some_and(|value| (0..=DEFAULT_COUNT_LIMIT).contains(&value))
                            || !entry
                                .last_sequence
                                .is_some_and(|value| (0..=self.event_sequence).contains(&value))
                            || entry.source.is_none()
                            || !valid_effective_frequency(entry.effective_frequency)
                    }
                    UserDictionaryLayer::Permanent => {
                        entry.frequency.is_some()
                            || entry.last_sequence.is_some()
                            || entry.source.is_some()
                            || entry.effective_frequency != 0.0
                    }
                }
            {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
            let key = (entry.layer, &entry.code, &entry.text);
            if !keys.insert(key) {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
        }
        let mut unigram_keys = BTreeSet::new();
        for entry in &self.context_unigrams {
            if entry.word.is_empty()
                || entry.word.chars().count() > 256
                || !(0..=DEFAULT_COUNT_LIMIT).contains(&entry.frequency)
                || !(0..=self.event_sequence).contains(&entry.last_sequence)
                || !valid_effective_frequency(entry.effective_frequency)
                || !unigram_keys.insert(&entry.word)
            {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
        }
        let mut bigram_keys = BTreeSet::new();
        for entry in &self.context_bigrams {
            if entry.previous_word.is_empty()
                || entry.previous_word.chars().count() > 256
                || entry.next_word.is_empty()
                || entry.next_word.chars().count() > 256
                || !(0..=DEFAULT_COUNT_LIMIT).contains(&entry.frequency)
                || !(0..=self.event_sequence).contains(&entry.last_sequence)
                || !valid_effective_frequency(entry.effective_frequency)
                || !bigram_keys.insert((&entry.previous_word, &entry.next_word))
            {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
        }
        Ok(())
    }
}

/// Immutable user frequency overlay used by ranking before SQLite catches up.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UserOverlay {
    event_sequence: i64,
    counts: BTreeMap<(String, String), OverlayEntry>,
    permanent_entries: BTreeMap<(String, String), PermanentOverlayEntry>,
    context_unigrams: BTreeMap<String, ContextCount>,
    context_bigrams: BTreeMap<(String, String), ContextCount>,
}

#[derive(Clone, Debug, PartialEq)]
struct OverlayEntry {
    frequency: i64,
    effective_frequency: f64,
    last_sequence: i64,
    source: CandidateSource,
    reading: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PermanentOverlayEntry {
    reading: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct ContextCount {
    frequency: i64,
    effective_frequency: f64,
    last_sequence: i64,
}

#[derive(Clone, Copy, Debug, Default)]
struct OutgoingContext {
    count: f64,
    missing_transition_and_unigram_score_q16: i32,
}

impl Default for OverlayEntry {
    fn default() -> Self {
        Self {
            frequency: 0,
            effective_frequency: 0.0,
            last_sequence: 0,
            source: CandidateSource::Dictionary,
            reading: Vec::new(),
        }
    }
}

impl UserOverlay {
    pub fn increment(&mut self, event: &LearningEvent) {
        self.event_sequence = self.event_sequence.saturating_add(1);
        let sequence = self.event_sequence;
        let observation_weight = event_observation_weight(event);
        let tokens: Vec<_> = event
            .token_path
            .iter()
            .filter(|token| {
                !token.code.is_empty()
                    && token.code.len() <= 256
                    && !token.text.is_empty()
                    && token.text.chars().count() <= 256
            })
            .take(32)
            .collect();
        let reading = authoritative_reading(&tokens);
        let code = learning_phrase_code(&event.code, &reading);
        let count = self
            .counts
            .entry((code.clone(), event.text.clone()))
            .or_default();
        count.effective_frequency = updated_effective_count(
            count.effective_frequency,
            count.last_sequence,
            sequence,
            observation_weight,
        );
        count.frequency = count.frequency.saturating_add(1).min(DEFAULT_COUNT_LIMIT);
        count.last_sequence = sequence;
        count.source = event.source;
        if !reading.is_empty() {
            count.reading = reading;
        }
        if event.permanent {
            self.permanent_entries
                .entry((code, event.text.clone()))
                .or_insert_with(|| PermanentOverlayEntry {
                    reading: authoritative_reading(&tokens),
                });
        }
        for token in &tokens {
            increment_context_count(
                &mut self.context_unigrams,
                token.text.clone(),
                sequence,
                observation_weight,
            );
        }
        for pair in tokens.windows(2) {
            increment_context_count(
                &mut self.context_bigrams,
                (pair[0].text.clone(), pair[1].text.clone()),
                sequence,
                observation_weight,
            );
        }
    }

    pub fn frequency(&self, code: &str, text: &str) -> i64 {
        self.counts
            .get(&(code.to_owned(), text.to_owned()))
            .map_or(0, |entry| entry.frequency)
    }

    /// Returns the frequency weighted by later accepted learning events.
    pub fn ranked_frequency(&self, code: &str, text: &str) -> f64 {
        let Some(entry) = self.counts.get(&(code.to_owned(), text.to_owned())) else {
            return 0.0;
        };
        decayed_effective_count(
            entry.effective_frequency,
            entry.last_sequence,
            self.event_sequence,
        )
    }

    pub fn len(&self) -> usize {
        self.counts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.counts.is_empty()
            && self.permanent_entries.is_empty()
            && self.context_unigrams.is_empty()
            && self.context_bigrams.is_empty()
    }

    fn to_entries(&self) -> Vec<UserDataEntry> {
        let mut entries: Vec<_> = self
            .counts
            .iter()
            .map(|((code, text), entry)| UserDataEntry {
                layer: UserDictionaryLayer::Frequency,
                code: code.clone(),
                text: text.clone(),
                reading: entry.reading.clone(),
                effective_frequency: entry.effective_frequency,
                frequency: Some(entry.frequency),
                last_sequence: Some(entry.last_sequence),
                source: Some(entry.source),
            })
            .collect();
        entries.extend(
            self.permanent_entries
                .iter()
                .map(|((code, text), entry)| UserDataEntry {
                    layer: UserDictionaryLayer::Permanent,
                    code: code.clone(),
                    text: text.clone(),
                    reading: entry.reading.clone(),
                    effective_frequency: 0.0,
                    frequency: None,
                    last_sequence: None,
                    source: None,
                }),
        );
        entries
    }

    fn to_context_unigrams(&self) -> Vec<UserContextUnigram> {
        self.context_unigrams
            .iter()
            .map(|(word, count)| UserContextUnigram {
                word: word.clone(),
                frequency: count.frequency,
                effective_frequency: count.effective_frequency,
                last_sequence: count.last_sequence,
            })
            .collect()
    }

    fn to_context_bigrams(&self) -> Vec<UserContextBigram> {
        self.context_bigrams
            .iter()
            .map(|((previous_word, next_word), count)| UserContextBigram {
                previous_word: previous_word.clone(),
                next_word: next_word.clone(),
                frequency: count.frequency,
                effective_frequency: count.effective_frequency,
                last_sequence: count.last_sequence,
            })
            .collect()
    }

    fn context_snapshot(&self) -> UserContextSnapshot {
        let unigram: BTreeMap<_, _> = self
            .context_unigrams
            .iter()
            .map(|(word, count)| {
                (
                    word.clone(),
                    decayed_effective_count(
                        count.effective_frequency,
                        count.last_sequence,
                        self.event_sequence,
                    ),
                )
            })
            .collect();
        let mut bigram = BTreeMap::<String, BTreeMap<String, f64>>::new();
        for ((previous, next), count) in &self.context_bigrams {
            bigram.entry(previous.clone()).or_default().insert(
                next.clone(),
                decayed_effective_count(
                    count.effective_frequency,
                    count.last_sequence,
                    self.event_sequence,
                ),
            );
        }
        let mut outgoing = BTreeMap::<String, OutgoingContext>::new();
        for (previous, next_counts) in &bigram {
            outgoing.entry(previous.clone()).or_default().count +=
                next_counts.values().sum::<f64>();
        }
        let total_unigrams = unigram.values().sum();
        let vocabulary = unigram.len().max(1) as f64;
        for outgoing_context in outgoing.values_mut() {
            outgoing_context.missing_transition_and_unigram_score_q16 =
                context_score_q16_from_counts(
                    0.0,
                    outgoing_context.count,
                    0.0,
                    vocabulary,
                    total_unigrams,
                );
        }
        let word_preference = self
            .context_unigrams
            .iter()
            .map(|(word, count)| {
                (
                    word.clone(),
                    preference_q16(decayed_effective_count(
                        count.effective_frequency,
                        count.last_sequence,
                        self.event_sequence,
                    )),
                )
            })
            .collect();
        let mut phrase_preference = BTreeMap::<String, BTreeMap<String, i32>>::new();
        for ((code, text), entry) in &self.counts {
            phrase_preference.entry(code.clone()).or_default().insert(
                text.clone(),
                preference_q16(decayed_effective_count(
                    entry.effective_frequency,
                    entry.last_sequence,
                    self.event_sequence,
                )),
            );
        }
        for (code, text) in self.permanent_entries.keys() {
            let preference = phrase_preference
                .entry(code.clone())
                .or_default()
                .entry(text.clone())
                .or_default();
            *preference = (*preference).max(4_096);
        }
        let mut learned = BTreeMap::<(String, String), LearnedWord>::new();
        for ((code, text), entry) in &self.counts {
            learned.insert(
                (code.clone(), text.clone()),
                LearnedWord {
                    code: code.clone(),
                    text: text.clone(),
                    reading: entry.reading.clone(),
                    preference_q16: phrase_preference
                        .get(code)
                        .and_then(|preferences| preferences.get(text))
                        .copied()
                        .unwrap_or_default(),
                    permanent: false,
                },
            );
        }
        for ((code, text), entry) in &self.permanent_entries {
            let phrase = learned
                .entry((code.clone(), text.clone()))
                .or_insert_with(|| LearnedWord {
                    code: code.clone(),
                    text: text.clone(),
                    reading: entry.reading.clone(),
                    preference_q16: 4_096,
                    permanent: true,
                });
            if phrase.reading.is_empty() {
                phrase.reading = entry.reading.clone();
            }
            phrase.preference_q16 = phrase_preference
                .get(code)
                .and_then(|preferences| preferences.get(text))
                .copied()
                .unwrap_or(4_096);
            phrase.permanent = true;
        }
        let learned_word_index = LearnedWordIndex::new(learned.into_values().collect());
        UserContextSnapshot {
            unigram,
            bigram,
            outgoing,
            total_unigrams,
            word_preference,
            phrase_preference,
            learned_word_index,
        }
    }

    /// Captures immutable ranking state from this in-memory overlay.
    pub fn context_score_snapshot(&self) -> Arc<dyn ContextScoreSnapshot> {
        Arc::new(self.context_snapshot())
    }

    fn clear(&mut self) {
        self.event_sequence = 0;
        self.counts.clear();
        self.permanent_entries.clear();
        self.context_unigrams.clear();
        self.context_bigrams.clear();
    }

    fn clear_frequency(&mut self) {
        self.event_sequence = 0;
        self.counts.clear();
        self.context_unigrams.clear();
        self.context_bigrams.clear();
    }

    fn remove_entry(&mut self, layer: UserDictionaryLayer, code: &str, text: &str) {
        match layer {
            UserDictionaryLayer::Frequency => {
                self.counts.remove(&(code.to_owned(), text.to_owned()));
            }
            UserDictionaryLayer::Permanent => {
                self.permanent_entries
                    .remove(&(code.to_owned(), text.to_owned()));
            }
        }
    }
}

fn increment_context_count<K: Ord>(
    counts: &mut BTreeMap<K, ContextCount>,
    key: K,
    sequence: i64,
    observation_weight: f64,
) {
    if !counts.contains_key(&key) && counts.len() >= MAX_CONTEXT_ENTRIES {
        return;
    }
    let count = counts.entry(key).or_default();
    count.effective_frequency = updated_effective_count(
        count.effective_frequency,
        count.last_sequence,
        sequence,
        observation_weight,
    );
    count.frequency = count.frequency.saturating_add(1).min(DEFAULT_COUNT_LIMIT);
    count.last_sequence = sequence;
}

fn decayed_effective_count(effective: f64, last_sequence: i64, current_sequence: i64) -> f64 {
    if current_sequence <= last_sequence {
        return effective.max(0.0);
    }
    let elapsed = current_sequence.saturating_sub(last_sequence) as f64;
    effective.max(0.0) * 2.0_f64.powf(-elapsed / LEARNING_HALF_LIFE_EVENTS as f64)
}

fn updated_effective_count(
    effective: f64,
    last_sequence: i64,
    current_sequence: i64,
    observation_weight: f64,
) -> f64 {
    (decayed_effective_count(effective, last_sequence, current_sequence) + observation_weight)
        .min(DEFAULT_COUNT_LIMIT as f64)
}

fn valid_effective_frequency(value: f64) -> bool {
    value.is_finite() && (0.0..=DEFAULT_COUNT_LIMIT as f64).contains(&value)
}

fn event_observation_weight(event: &LearningEvent) -> f64 {
    if event.selection_signals.is_empty() {
        return DEFAULT_SELECTION_WEIGHT;
    }
    if event
        .selection_signals
        .iter()
        .any(|signal| signal.changed_default)
    {
        CHANGED_DEFAULT_SELECTION_WEIGHT
    } else {
        DEFAULT_SELECTION_WEIGHT
    }
}

fn preference_q16(weighted_frequency: f64) -> i32 {
    ((1.0 + weighted_frequency.max(0.0)).log2() * CONTEXT_Q16_PER_LOG2_POINT)
        .round()
        .clamp(0.0, i32::MAX as f64) as i32
}

fn valid_reading(reading: &[String]) -> bool {
    reading.len() <= 256
        && reading.iter().map(String::len).sum::<usize>() <= 1_024
        && reading
            .iter()
            .all(|syllable| !syllable.is_empty() && syllable.len() <= 64)
}

fn authoritative_reading(tokens: &[&LearningToken]) -> Vec<String> {
    if tokens.is_empty() || tokens.iter().any(|token| token.reading.is_empty()) {
        return Vec::new();
    }
    let reading: Vec<_> = tokens
        .iter()
        .flat_map(|token| token.reading.iter().cloned())
        .collect();
    if valid_reading(&reading) {
        reading
    } else {
        Vec::new()
    }
}

fn learning_phrase_code(raw_code: &str, reading: &[String]) -> String {
    let canonical_code = reading.concat();
    if !canonical_code.is_empty() && canonical_code.len() <= 256 {
        canonical_code
    } else {
        raw_code.to_owned()
    }
}

#[derive(Clone, Debug, Default)]
struct UserContextSnapshot {
    unigram: BTreeMap<String, f64>,
    bigram: BTreeMap<String, BTreeMap<String, f64>>,
    outgoing: BTreeMap<String, OutgoingContext>,
    total_unigrams: f64,
    word_preference: BTreeMap<String, i32>,
    phrase_preference: BTreeMap<String, BTreeMap<String, i32>>,
    learned_word_index: LearnedWordIndex,
}

impl ContextScoreSnapshot for UserContextSnapshot {
    fn has_ranking_data(&self) -> bool {
        !self.unigram.is_empty()
            || !self.bigram.is_empty()
            || !self.outgoing.is_empty()
            || self.total_unigrams != 0.0
            || !self.word_preference.is_empty()
            || !self.phrase_preference.is_empty()
            || !self.learned_word_index.is_empty()
    }

    fn context_history_window(&self, history: &[String]) -> Option<usize> {
        let Some(previous_word) = history.last() else {
            return Some(0);
        };
        if previous_word.is_empty()
            || self.bigram.is_empty()
            || !self.outgoing.contains_key(previous_word)
        {
            Some(0)
        } else {
            Some(1)
        }
    }

    fn score_q16(&self, previous_word: &str, next_word: &str) -> i32 {
        if previous_word.is_empty() || self.bigram.is_empty() {
            return 0;
        }
        let Some(outgoing) = self.outgoing.get(previous_word) else {
            return 0;
        };
        let vocabulary = self.unigram.len().max(1) as f64;
        let transition = self
            .bigram
            .get(previous_word)
            .and_then(|next_counts| next_counts.get(next_word))
            .copied();
        let unigram = self.unigram.get(next_word).copied();
        match (transition, unigram) {
            (None, None) => outgoing.missing_transition_and_unigram_score_q16,
            (transition, unigram) => context_score_q16_from_counts(
                transition.unwrap_or(0.0),
                outgoing.count,
                unigram.unwrap_or(0.0),
                vocabulary,
                self.total_unigrams,
            ),
        }
    }

    fn word_preference_q16(&self, word: &str) -> i32 {
        self.word_preference.get(word).copied().unwrap_or_default()
    }

    fn phrase_bonus_q16(&self, code: &str, text: &str) -> i32 {
        self.phrase_preference
            .get(code)
            .and_then(|preferences| preferences.get(text))
            .copied()
            .unwrap_or_default()
    }

    fn learned_word_index(&self) -> &LearnedWordIndex {
        &self.learned_word_index
    }
}

fn context_score_q16_from_counts(
    transition: f64,
    outgoing: f64,
    unigram: f64,
    vocabulary: f64,
    total_unigrams: f64,
) -> i32 {
    let conditional_probability = (transition + 1.0) / (outgoing + vocabulary);
    let unigram_probability = (unigram + 1.0) / (total_unigrams + vocabulary);
    let score = (conditional_probability / unigram_probability).log2() * CONTEXT_Q16_PER_LOG2_POINT;
    if !score.is_finite() {
        return 0;
    }
    score.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32
}

type PublishedContextSnapshot = Arc<RwLock<Arc<UserContextSnapshot>>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QueueStats {
    pub accepted: u64,
    pub persisted: u64,
    pub pending: u64,
}

/// Non-blocking learning writer with an in-memory overlay.
pub struct LearningStore {
    overlay: Arc<RwLock<UserOverlay>>,
    context_snapshot: PublishedContextSnapshot,
    sender: SyncSender<WriterMessage>,
    writer: Option<JoinHandle<()>>,
    stats: Arc<QueueCounters>,
    available: Arc<std::sync::atomic::AtomicBool>,
}

/// Adapts a mutable SQLite-backed store to the runtime's thread-safe sink trait.
pub struct LearningSinkAdapter {
    store: Mutex<LearningStore>,
    sender: SyncSender<WriterMessage>,
    overlay: Arc<RwLock<UserOverlay>>,
    context_snapshot: PublishedContextSnapshot,
    stats: Arc<QueueCounters>,
    available: Arc<std::sync::atomic::AtomicBool>,
}

impl LearningSinkAdapter {
    pub fn new(store: LearningStore) -> Arc<Self> {
        let sender = store.sender.clone();
        let overlay = Arc::clone(&store.overlay);
        let context_snapshot = Arc::clone(&store.context_snapshot);
        let stats = Arc::clone(&store.stats);
        let available = Arc::clone(&store.available);
        Arc::new(Self {
            store: Mutex::new(store),
            sender,
            overlay,
            context_snapshot,
            stats,
            available,
        })
    }

    /// Waits for queued events; returns an I/O error if persistence has failed
    /// while events remain pending.
    pub fn flush(&self) -> Result<(), YivacyError> {
        self.store
            .lock()
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            .flush()
    }

    pub fn stats(&self) -> Result<QueueStats, YivacyError> {
        Ok(queue_stats(&self.stats))
    }

    pub fn is_available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }

    pub fn export_json(&self) -> Result<Vec<u8>, YivacyError> {
        self.store
            .lock()
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            .export_json()
    }

    pub fn import_json(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        self.store
            .lock()
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            .import_json(bytes)
    }

    pub fn dictionary_page(
        &self,
        layer: UserDictionaryLayer,
        offset: u64,
        page_size: u8,
    ) -> Result<UserDictionaryPage, YivacyError> {
        self.store
            .lock()
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            .dictionary_page(layer, offset, page_size)
    }

    pub fn delete_dictionary_entry(
        &self,
        layer: UserDictionaryLayer,
        code: String,
        text: String,
    ) -> Result<(), YivacyError> {
        self.store
            .lock()
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            .delete_dictionary_entry(layer, code, text)
    }

    pub fn clear_dictionary(&self, scope: UserDictionaryClearScope) -> Result<(), YivacyError> {
        self.store
            .lock()
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            .clear_dictionary(scope)
    }
}

impl LearningSink for LearningSinkAdapter {
    fn record(&self, event: LearningEvent) -> bool {
        enqueue_learning_event(&self.sender, &self.stats, event)
    }

    fn rank_bonus_q16(&self, code: &str, text: &str) -> i32 {
        let Ok(overlay) = self.overlay.try_read() else {
            return 0;
        };
        preference_q16(overlay.ranked_frequency(code, text))
    }

    fn context_score_snapshot(&self) -> Option<Arc<dyn ContextScoreSnapshot>> {
        let snapshot = self
            .context_snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Some(snapshot)
    }
}

#[derive(Default)]
struct QueueCounters {
    accepted: AtomicU64,
    persisted: AtomicU64,
    pending: AtomicU64,
}

impl LearningStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, YivacyError> {
        let path = path.as_ref().to_path_buf();
        let overlay = Arc::new(RwLock::new(load_overlay(&path)?));
        let context_snapshot = Arc::new(RwLock::new(Arc::new(UserContextSnapshot::default())));
        let stats = Arc::new(QueueCounters::default());
        let available = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (sender, receiver) = mpsc::sync_channel(MAX_PENDING_EVENTS as usize);
        let (ready_sender, ready_receiver) = mpsc::sync_channel(0);
        let writer_path = path.clone();
        let writer_overlay = Arc::clone(&overlay);
        let writer_context_snapshot = Arc::clone(&context_snapshot);
        let writer_stats = Arc::clone(&stats);
        let writer_available = Arc::clone(&available);
        let writer = thread::Builder::new()
            .name("yivacy-user-writer".to_owned())
            .spawn(move || {
                writer_loop(
                    writer_path,
                    receiver,
                    ready_sender,
                    writer_overlay,
                    writer_context_snapshot,
                    writer_stats,
                    writer_available,
                )
            })
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        match ready_receiver.recv() {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                let _ = writer.join();
                return Err(error);
            }
            Err(_) => {
                let _ = writer.join();
                return Err(YivacyError::new(ErrorCode::Internal));
            }
        }
        Ok(Self {
            overlay,
            context_snapshot,
            sender,
            writer: Some(writer),
            stats,
            available,
        })
    }

    pub fn overlay(&self) -> UserOverlay {
        self.overlay
            .read()
            .map(|overlay| overlay.clone())
            .unwrap_or_default()
    }

    /// Tries to admit an event to the in-memory queue without waiting for SQLite.
    /// Returns false at the 8,192-event limit or if the writer channel is full or closed.
    /// Success confirms admission, not persistence.
    pub fn record(&self, event: LearningEvent) -> bool {
        enqueue_learning_event(&self.sender, &self.stats, event)
    }

    pub fn stats(&self) -> QueueStats {
        queue_stats(&self.stats)
    }

    pub fn is_available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }

    /// Exports committed learning rows in a stable JSON document.
    pub fn export_json(&self) -> Result<Vec<u8>, YivacyError> {
        self.flush()?;
        let overlay = self.overlay();
        let export = UserDataExport {
            event_sequence: overlay.event_sequence,
            entries: overlay.to_entries(),
            context_unigrams: overlay.to_context_unigrams(),
            context_bigrams: overlay.to_context_bigrams(),
        };
        serde_json::to_vec_pretty(&export).map_err(|_| YivacyError::new(ErrorCode::Internal))
    }

    /// Validates and atomically replaces all committed learning rows.
    pub fn import_json(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        let export = parse_user_export(bytes)?;
        export.validate()?;
        self.flush()?;
        let (ack_sender, ack_receiver) = mpsc::sync_channel(0);
        self.sender
            .send(WriterMessage::Replace {
                export: export.clone(),
                ack: ack_sender,
            })
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        ack_receiver
            .recv()
            .map_err(|_| YivacyError::new(ErrorCode::Internal))??;
        Ok(())
    }

    /// Waits for queued events; returns an I/O error if persistence has failed
    /// while events remain pending.
    /// Intended for shutdown and tests; input callbacks should only call `record`.
    pub fn flush(&self) -> Result<(), YivacyError> {
        let (ack_sender, ack_receiver) = mpsc::sync_channel(0);
        self.sender
            .send(WriterMessage::Flush(ack_sender))
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        ack_receiver
            .recv()
            .map_err(|_| YivacyError::new(ErrorCode::Io))?
    }

    pub fn dictionary_page(
        &self,
        layer: UserDictionaryLayer,
        offset: u64,
        page_size: u8,
    ) -> Result<UserDictionaryPage, YivacyError> {
        self.flush()?;
        let (ack_sender, ack_receiver) = mpsc::sync_channel(0);
        self.sender
            .send(WriterMessage::Page {
                layer,
                offset,
                page_size,
                ack: ack_sender,
            })
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        ack_receiver
            .recv()
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
    }

    pub fn delete_dictionary_entry(
        &self,
        layer: UserDictionaryLayer,
        code: String,
        text: String,
    ) -> Result<(), YivacyError> {
        self.flush()?;
        let (ack_sender, ack_receiver) = mpsc::sync_channel(0);
        self.sender
            .send(WriterMessage::Delete {
                layer,
                code,
                text,
                ack: ack_sender,
            })
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        ack_receiver
            .recv()
            .map_err(|_| YivacyError::new(ErrorCode::Internal))??;
        Ok(())
    }

    pub fn clear_dictionary(&self, scope: UserDictionaryClearScope) -> Result<(), YivacyError> {
        self.flush()?;
        let (ack_sender, ack_receiver) = mpsc::sync_channel(0);
        self.sender
            .send(WriterMessage::Clear {
                scope,
                ack: ack_sender,
            })
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        ack_receiver
            .recv()
            .map_err(|_| YivacyError::new(ErrorCode::Internal))??;
        Ok(())
    }

    pub fn clear(&self) -> Result<(), YivacyError> {
        self.clear_dictionary(UserDictionaryClearScope::All)
    }
}

impl Drop for LearningStore {
    fn drop(&mut self) {
        let _ = self.sender.send(WriterMessage::Shutdown);
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

enum WriterMessage {
    Event(LearningEvent),
    Flush(SyncSender<Result<(), YivacyError>>),
    Page {
        layer: UserDictionaryLayer,
        offset: u64,
        page_size: u8,
        ack: SyncSender<Result<UserDictionaryPage, YivacyError>>,
    },
    Delete {
        layer: UserDictionaryLayer,
        code: String,
        text: String,
        ack: SyncSender<Result<(), YivacyError>>,
    },
    Clear {
        scope: UserDictionaryClearScope,
        ack: SyncSender<Result<(), YivacyError>>,
    },
    Replace {
        export: UserDataExport,
        ack: SyncSender<Result<(), YivacyError>>,
    },
    Shutdown,
}

fn writer_loop(
    path: PathBuf,
    receiver: mpsc::Receiver<WriterMessage>,
    ready_sender: SyncSender<Result<(), YivacyError>>,
    overlay: Arc<RwLock<UserOverlay>>,
    context_snapshot: PublishedContextSnapshot,
    stats: Arc<QueueCounters>,
    available: Arc<std::sync::atomic::AtomicBool>,
) {
    let mut connection = match open_connection(&path) {
        Ok(connection) => {
            available.store(true, Ordering::Release);
            connection
        }
        Err(error) => {
            let _ = ready_sender.send(Err(error));
            return;
        }
    };
    let mut pending = VecDeque::<(LearningEvent, i64)>::new();
    let mut retry_delay = Duration::from_millis(20);
    let mut retry_at = Instant::now();
    let mut deferred_message = None;
    publish_context_snapshot(&overlay, &context_snapshot);
    let _ = ready_sender.send(Ok(()));
    loop {
        if let Some((event, sequence)) = pending.front() {
            if Instant::now() >= retry_at {
                match write_event(&mut connection, event, *sequence) {
                    Ok(()) => {
                        pending.pop_front();
                        available.store(true, Ordering::Release);
                        stats.persisted.fetch_add(1, Ordering::Relaxed);
                        stats.pending.fetch_sub(1, Ordering::AcqRel);
                        retry_delay = Duration::from_millis(20);
                        retry_at = Instant::now();
                        continue;
                    }
                    Err(_) => {
                        available.store(false, Ordering::Release);
                        retry_at = Instant::now() + retry_delay;
                        retry_delay = (retry_delay * 2).min(Duration::from_secs(1));
                        if let Ok(reopened) = open_connection(&path) {
                            connection = reopened;
                        }
                    }
                }
            }
        }

        let message = if let Some(message) = deferred_message.take() {
            message
        } else if pending.is_empty() {
            match receiver.recv() {
                Ok(message) => message,
                Err(_) => break,
            }
        } else {
            let timeout = retry_at.saturating_duration_since(Instant::now());
            match receiver.recv_timeout(timeout) {
                Ok(message) => message,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        };

        match message {
            WriterMessage::Event(event) => {
                let mut events = Vec::with_capacity(MAX_EVENT_PUBLICATION_BATCH);
                events.push(event);
                while events.len() < MAX_EVENT_PUBLICATION_BATCH {
                    match receiver.try_recv() {
                        Ok(WriterMessage::Event(event)) => events.push(event),
                        Ok(message) => {
                            deferred_message = Some(message);
                            break;
                        }
                        Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => break,
                    }
                }
                {
                    let mut current = overlay
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for event in events {
                        current.increment(&event);
                        pending.push_back((event, current.event_sequence));
                    }
                }
                publish_context_snapshot(&overlay, &context_snapshot);
            }
            WriterMessage::Flush(ack) => {
                let result = if pending.is_empty() {
                    Ok(())
                } else {
                    Err(YivacyError::new(ErrorCode::Io))
                };
                let _ = ack.send(result);
            }
            WriterMessage::Page {
                layer,
                offset,
                page_size,
                ack,
            } => {
                let result = if pending.is_empty() {
                    read_dictionary_page(&connection, layer, offset, page_size)
                } else {
                    Err(YivacyError::new(ErrorCode::Io))
                };
                let _ = ack.send(result);
            }
            WriterMessage::Delete {
                layer,
                code,
                text,
                ack,
            } => {
                let result = if pending.is_empty() {
                    delete_dictionary_entry(&mut connection, layer, &code, &text)
                } else {
                    Err(YivacyError::new(ErrorCode::Io))
                };
                if result.is_ok() {
                    let mut current = overlay
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    current.remove_entry(layer, &code, &text);
                    drop(current);
                    publish_context_snapshot(&overlay, &context_snapshot);
                }
                let _ = ack.send(result);
            }
            WriterMessage::Clear { scope, ack } => {
                let result = if pending.is_empty() {
                    clear_user_rows(&mut connection, scope)
                } else {
                    Err(YivacyError::new(ErrorCode::Io))
                };
                if result.is_ok() {
                    let mut current = overlay
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    match scope {
                        UserDictionaryClearScope::Frequency => current.clear_frequency(),
                        UserDictionaryClearScope::Permanent => current.permanent_entries.clear(),
                        UserDictionaryClearScope::All => current.clear(),
                    }
                    drop(current);
                    publish_context_snapshot(&overlay, &context_snapshot);
                }
                let _ = ack.send(result);
            }
            WriterMessage::Replace { export, ack } => {
                let result = if pending.is_empty() {
                    replace_data(&mut connection, &export)
                } else {
                    Err(YivacyError::new(ErrorCode::Io))
                };
                if result.is_ok() {
                    let mut current = overlay
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    *current = overlay_from_export(&export);
                    drop(current);
                    publish_context_snapshot(&overlay, &context_snapshot);
                }
                let _ = ack.send(result);
            }
            WriterMessage::Shutdown => break,
        }
    }
}

fn publish_context_snapshot(
    overlay: &RwLock<UserOverlay>,
    published: &RwLock<Arc<UserContextSnapshot>>,
) {
    let snapshot = {
        let current = overlay
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::new(current.context_snapshot())
    };
    let mut published = published
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let old_snapshot = std::mem::replace(&mut *published, snapshot);
    drop(published);
    drop(old_snapshot);
}

fn enqueue_learning_event(
    sender: &SyncSender<WriterMessage>,
    stats: &QueueCounters,
    event: LearningEvent,
) -> bool {
    if stats
        .pending
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |pending| {
            (pending < MAX_PENDING_EVENTS).then_some(pending + 1)
        })
        .is_err()
    {
        return false;
    }
    stats.accepted.fetch_add(1, Ordering::AcqRel);
    match sender.try_send(WriterMessage::Event(event)) {
        Ok(()) => true,
        Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
            stats.accepted.fetch_sub(1, Ordering::AcqRel);
            stats.pending.fetch_sub(1, Ordering::AcqRel);
            false
        }
    }
}

fn queue_stats(stats: &QueueCounters) -> QueueStats {
    QueueStats {
        accepted: stats.accepted.load(Ordering::Acquire),
        persisted: stats.persisted.load(Ordering::Acquire),
        pending: stats.pending.load(Ordering::Acquire),
    }
}

#[cfg(test)]
mod tests;
