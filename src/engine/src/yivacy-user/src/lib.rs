//! Local user learning storage.
//!
//! The input hot path enqueues learning events without waiting for SQLite. A
//! single writer thread owns SQLite and enables WAL;
//! uncommitted preedit text never enters this crate.

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use yivacy_types::{
    CandidateSource, ContextScoreSnapshot, ErrorCode, LearnedWord, LearningSink, YivacyError,
};
pub use yivacy_types::{LearningEvent, LearningToken};

const SCHEMA_VERSION: i32 = 1;
const LEGACY_SCHEMA_VERSION: i32 = 4;
pub const USER_DATA_FORMAT_VERSION: u16 = 1;
const LEGACY_USER_DATA_FORMAT_VERSION: u16 = 4;
const DEFAULT_COUNT_LIMIT: i64 = 1_000_000;
const MAX_CONTEXT_ENTRIES: usize = 65_536;
const LEARNING_HALF_LIFE_EVENTS: i64 = 1_440;
const CONTEXT_Q16_PER_LOG2_POINT: f64 = 4_096.0;

/// A versioned, explicit user-data export. Export is opt-in and may contain
/// committed text; the runtime never writes this structure to its diagnostics.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UserDataExport {
    pub format_version: u16,
    pub schema_version: i32,
    pub event_sequence: i64,
    pub entries: Vec<UserDataEntry>,
    pub context_unigrams: Vec<UserContextUnigram>,
    pub context_bigrams: Vec<UserContextBigram>,
}

/// One persisted learning row in an export or import document.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UserDataEntry {
    pub layer: UserDictionaryLayer,
    pub code: String,
    pub text: String,
    /// Canonical syllables of the selected token path, when known.
    pub reading: Vec<String>,
    pub frequency: Option<i64>,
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
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UserContextUnigram {
    pub word: String,
    pub frequency: i64,
    pub last_sequence: i64,
}

/// One persisted adjacent-word transition used by the contextual ranker.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UserContextBigram {
    pub previous_word: String,
    pub next_word: String,
    pub frequency: i64,
    pub last_sequence: i64,
}

impl UserDataExport {
    fn validate(&self) -> Result<(), YivacyError> {
        if (self.format_version, self.schema_version) != (USER_DATA_FORMAT_VERSION, SCHEMA_VERSION)
            || self.event_sequence < 0
            || self.context_unigrams.len() > MAX_CONTEXT_ENTRIES
            || self.context_bigrams.len() > MAX_CONTEXT_ENTRIES
        {
            return Err(YivacyError::new(ErrorCode::UnsupportedPack));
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
                    }
                    UserDictionaryLayer::Permanent => {
                        entry.frequency.is_some()
                            || entry.last_sequence.is_some()
                            || entry.source.is_some()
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
                || !bigram_keys.insert((&entry.previous_word, &entry.next_word))
            {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
        }
        Ok(())
    }
}

/// Immutable user frequency overlay used by ranking before SQLite catches up.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UserOverlay {
    event_sequence: i64,
    counts: BTreeMap<(String, String), OverlayEntry>,
    permanent_entries: BTreeMap<(String, String), PermanentOverlayEntry>,
    context_unigrams: BTreeMap<String, ContextCount>,
    context_bigrams: BTreeMap<(String, String), ContextCount>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct OverlayEntry {
    frequency: i64,
    last_sequence: i64,
    source: CandidateSource,
    reading: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PermanentOverlayEntry {
    reading: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct ContextCount {
    frequency: i64,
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
            increment_context_count(&mut self.context_unigrams, token.text.clone(), sequence);
        }
        for pair in tokens.windows(2) {
            increment_context_count(
                &mut self.context_bigrams,
                (pair[0].text.clone(), pair[1].text.clone()),
                sequence,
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
        event_weighted_count(entry.frequency, entry.last_sequence, self.event_sequence)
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
                    event_weighted_count(count.frequency, count.last_sequence, self.event_sequence),
                )
            })
            .collect();
        let mut bigram = BTreeMap::<String, BTreeMap<String, f64>>::new();
        for ((previous, next), count) in &self.context_bigrams {
            bigram.entry(previous.clone()).or_default().insert(
                next.clone(),
                event_weighted_count(count.frequency, count.last_sequence, self.event_sequence),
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
                    preference_q16(event_weighted_count(
                        count.frequency,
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
                preference_q16(event_weighted_count(
                    entry.frequency,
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
                });
            if phrase.reading.is_empty() {
                phrase.reading = entry.reading.clone();
            }
            phrase.preference_q16 = phrase_preference
                .get(code)
                .and_then(|preferences| preferences.get(text))
                .copied()
                .unwrap_or(4_096);
        }
        let learned_words = learned.into_values().collect();
        UserContextSnapshot {
            unigram,
            bigram,
            outgoing,
            total_unigrams,
            word_preference,
            phrase_preference,
            learned_words,
        }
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

fn increment_context_count<K: Ord>(counts: &mut BTreeMap<K, ContextCount>, key: K, sequence: i64) {
    if !counts.contains_key(&key) && counts.len() >= MAX_CONTEXT_ENTRIES {
        return;
    }
    let count = counts.entry(key).or_default();
    count.frequency = count.frequency.saturating_add(1).min(DEFAULT_COUNT_LIMIT);
    count.last_sequence = sequence;
}

fn event_weighted_count(frequency: i64, last_sequence: i64, current_sequence: i64) -> f64 {
    if current_sequence <= last_sequence {
        return frequency.max(0) as f64;
    }
    let elapsed = current_sequence.saturating_sub(last_sequence) as f64;
    (frequency.max(0) as f64) * 2.0_f64.powf(-elapsed / LEARNING_HALF_LIFE_EVENTS as f64)
}

fn preference_q16(weighted_frequency: f64) -> i32 {
    (weighted_frequency * 4_096.0)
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
    learned_words: Vec<LearnedWord>,
}

impl ContextScoreSnapshot for UserContextSnapshot {
    fn has_ranking_data(&self) -> bool {
        !self.unigram.is_empty()
            || !self.bigram.is_empty()
            || !self.outgoing.is_empty()
            || self.total_unigrams != 0.0
            || !self.word_preference.is_empty()
            || !self.phrase_preference.is_empty()
            || !self.learned_words.is_empty()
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

    fn learned_words(&self) -> &[LearnedWord] {
        &self.learned_words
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

type ContextSnapshotCache = Arc<Mutex<Option<Arc<UserContextSnapshot>>>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QueueStats {
    pub accepted: u64,
    pub persisted: u64,
    pub pending: u64,
}

/// Non-blocking learning writer with an in-memory overlay.
pub struct LearningStore {
    overlay: Arc<RwLock<UserOverlay>>,
    context_cache: ContextSnapshotCache,
    sender: Sender<WriterMessage>,
    writer: Option<JoinHandle<()>>,
    stats: Arc<QueueCounters>,
    available: Arc<std::sync::atomic::AtomicBool>,
}

/// Adapts a mutable SQLite-backed store to the runtime's thread-safe sink trait.
pub struct LearningSinkAdapter {
    store: Mutex<LearningStore>,
    sender: Sender<WriterMessage>,
    overlay: Arc<RwLock<UserOverlay>>,
    context_cache: ContextSnapshotCache,
    stats: Arc<QueueCounters>,
    available: Arc<std::sync::atomic::AtomicBool>,
}

impl LearningSinkAdapter {
    pub fn new(store: LearningStore) -> Arc<Self> {
        let sender = store.sender.clone();
        let overlay = Arc::clone(&store.overlay);
        let context_cache = Arc::clone(&store.context_cache);
        let stats = Arc::clone(&store.stats);
        let available = Arc::clone(&store.available);
        Arc::new(Self {
            store: Mutex::new(store),
            sender,
            overlay,
            context_cache,
            stats,
            available,
        })
    }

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
        let weighted = overlay.ranked_frequency(code, text);
        (weighted * 4_096.0).round().clamp(0.0, i32::MAX as f64) as i32
    }

    fn context_score_snapshot(&self) -> Option<Arc<dyn ContextScoreSnapshot>> {
        let mut cache = self.context_cache.try_lock().ok()?;
        if let Some(snapshot) = cache.as_ref() {
            let snapshot: Arc<dyn ContextScoreSnapshot> = snapshot.clone();
            return Some(snapshot);
        }
        let overlay = self.overlay.try_read().ok()?;
        let snapshot = Arc::new(overlay.context_snapshot());
        *cache = Some(Arc::clone(&snapshot));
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
        let context_cache = Arc::new(Mutex::new(None));
        let stats = Arc::new(QueueCounters::default());
        let available = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (sender, receiver) = mpsc::channel();
        let (ready_sender, ready_receiver) = mpsc::sync_channel(0);
        let writer_path = path.clone();
        let writer_overlay = Arc::clone(&overlay);
        let writer_context_cache = Arc::clone(&context_cache);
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
                    writer_context_cache,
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
            context_cache,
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

    pub fn record(&self, event: LearningEvent) -> bool {
        enqueue_learning_event(&self.sender, &self.stats, event)
    }

    pub fn stats(&self) -> QueueStats {
        queue_stats(&self.stats)
    }

    pub fn is_available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }

    /// Exports committed learning rows in a stable, versioned JSON document.
    pub fn export_json(&self) -> Result<Vec<u8>, YivacyError> {
        self.flush()?;
        let overlay = self.overlay();
        let export = UserDataExport {
            format_version: USER_DATA_FORMAT_VERSION,
            schema_version: SCHEMA_VERSION,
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

    /// Waits for the writer to flush all queued events. Intended for shutdown
    /// and tests; input callbacks should only call `record`.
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
    context_cache: ContextSnapshotCache,
    stats: Arc<QueueCounters>,
    available: Arc<std::sync::atomic::AtomicBool>,
) {
    let mut connection = match open_connection(&path) {
        Ok(connection) => {
            available.store(true, Ordering::Release);
            let _ = ready_sender.send(Ok(()));
            connection
        }
        Err(error) => {
            let _ = ready_sender.send(Err(error));
            return;
        }
    };
    while let Ok(message) = receiver.recv() {
        match message {
            WriterMessage::Event(event) => {
                let event_sequence = {
                    let mut context_cache = context_cache
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let mut current = overlay
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    current.increment(&event);
                    *context_cache = None;
                    current.event_sequence
                };
                let mut retry_delay = Duration::from_millis(20);
                loop {
                    match write_event(&mut connection, &event, event_sequence) {
                        Ok(()) => {
                            available.store(true, Ordering::Release);
                            stats.persisted.fetch_add(1, Ordering::Relaxed);
                            stats.pending.fetch_sub(1, Ordering::Relaxed);
                            break;
                        }
                        Err(_) => {
                            available.store(false, Ordering::Release);
                            thread::sleep(retry_delay);
                            retry_delay = (retry_delay * 2).min(Duration::from_secs(1));
                            if let Ok(reopened) = open_connection(&path) {
                                connection = reopened;
                            }
                        }
                    }
                }
            }
            WriterMessage::Flush(ack) => {
                let _ = ack.send(Ok(()));
            }
            WriterMessage::Page {
                layer,
                offset,
                page_size,
                ack,
            } => {
                let _ = ack.send(read_dictionary_page(&connection, layer, offset, page_size));
            }
            WriterMessage::Delete {
                layer,
                code,
                text,
                ack,
            } => {
                let result = delete_dictionary_entry(&mut connection, layer, &code, &text);
                if result.is_ok() {
                    let mut context_cache = context_cache
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let mut current = overlay
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    current.remove_entry(layer, &code, &text);
                    *context_cache = None;
                }
                let _ = ack.send(result);
            }
            WriterMessage::Clear { scope, ack } => {
                let result = clear_user_rows(&mut connection, scope);
                if result.is_ok() {
                    let mut context_cache = context_cache
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let mut current = overlay
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    match scope {
                        UserDictionaryClearScope::Frequency => current.clear_frequency(),
                        UserDictionaryClearScope::Permanent => current.permanent_entries.clear(),
                        UserDictionaryClearScope::All => current.clear(),
                    }
                    *context_cache = None;
                }
                let _ = ack.send(result);
            }
            WriterMessage::Replace { export, ack } => {
                let result = replace_data(&mut connection, &export);
                if result.is_ok() {
                    let mut context_cache = context_cache
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Ok(mut current) = overlay.write() {
                        *current = overlay_from_export(&export);
                        *context_cache = None;
                    }
                }
                let _ = ack.send(result);
            }
            WriterMessage::Shutdown => break,
        }
    }
}

fn enqueue_learning_event(
    sender: &Sender<WriterMessage>,
    stats: &QueueCounters,
    event: LearningEvent,
) -> bool {
    stats.accepted.fetch_add(1, Ordering::AcqRel);
    stats.pending.fetch_add(1, Ordering::AcqRel);
    match sender.send(WriterMessage::Event(event)) {
        Ok(()) => true,
        Err(_) => {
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

fn parse_user_export(bytes: &[u8]) -> Result<UserDataExport, YivacyError> {
    let mut export: UserDataExport =
        serde_json::from_slice(bytes).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
    if (export.format_version, export.schema_version)
        == (LEGACY_USER_DATA_FORMAT_VERSION, LEGACY_SCHEMA_VERSION)
    {
        export.format_version = USER_DATA_FORMAT_VERSION;
        export.schema_version = SCHEMA_VERSION;
    }
    Ok(export)
}

fn open_connection(path: &Path) -> Result<Connection, YivacyError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|_| YivacyError::new(ErrorCode::Io))?;
    }
    let connection = Connection::open(path).map_err(|_| YivacyError::new(ErrorCode::Io))?;
    connection
        .busy_timeout(Duration::from_millis(100))
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);",
        )
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let version = connection
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, i32>(0),
        )
        .optional()
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    match version {
        None => {
            create_user_tables(&connection)?;
            connection
                .execute(
                    "INSERT INTO schema_meta(key, value) VALUES ('schema_version', ?1)",
                    params![SCHEMA_VERSION],
                )
                .map_err(|_| YivacyError::new(ErrorCode::Io))?;
        }
        Some(SCHEMA_VERSION) => create_user_tables(&connection)?,
        Some(LEGACY_SCHEMA_VERSION) => {
            create_user_tables(&connection)?;
            connection
                .execute(
                    "UPDATE schema_meta SET value = ?1 WHERE key = 'schema_version'",
                    params![SCHEMA_VERSION],
                )
                .map_err(|_| YivacyError::new(ErrorCode::Io))?;
        }
        Some(_) => return Err(YivacyError::new(ErrorCode::UnsupportedPack)),
    }
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    Ok(connection)
}

fn create_user_tables(connection: &Connection) -> Result<(), YivacyError> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS user_entry (\
               code TEXT NOT NULL, text TEXT NOT NULL, frequency INTEGER NOT NULL,\
               last_sequence INTEGER NOT NULL, source INTEGER NOT NULL,\
               reading_json TEXT NOT NULL DEFAULT '[]', PRIMARY KEY(code, text)\
             );\
             CREATE TABLE IF NOT EXISTS user_permanent_entry (\
               code TEXT NOT NULL, text TEXT NOT NULL, reading_json TEXT NOT NULL,\
               PRIMARY KEY(code, text)\
             );\
             CREATE TABLE IF NOT EXISTS user_context_unigram (\
               word TEXT PRIMARY KEY, frequency INTEGER NOT NULL, last_sequence INTEGER NOT NULL\
             );\
             CREATE TABLE IF NOT EXISTS user_context_bigram (\
               previous_word TEXT NOT NULL, next_word TEXT NOT NULL,\
               frequency INTEGER NOT NULL, last_sequence INTEGER NOT NULL,\
               PRIMARY KEY(previous_word, next_word)\
             );\
             CREATE TABLE IF NOT EXISTS learning_state (\
               singleton INTEGER PRIMARY KEY CHECK(singleton = 1),\
               event_sequence INTEGER NOT NULL\
             );\
             INSERT OR IGNORE INTO learning_state(singleton, event_sequence) VALUES (1, 0);",
        )
        .map_err(|_| YivacyError::new(ErrorCode::Io))
}

fn load_overlay(path: &Path) -> Result<UserOverlay, YivacyError> {
    let connection = open_connection(path)?;
    Ok(overlay_from_export(&UserDataExport {
        format_version: USER_DATA_FORMAT_VERSION,
        schema_version: SCHEMA_VERSION,
        event_sequence: read_event_sequence(&connection)?,
        entries: read_entries(&connection)?,
        context_unigrams: read_context_unigrams(&connection)?,
        context_bigrams: read_context_bigrams(&connection)?,
    }))
}

fn read_entries(connection: &Connection) -> Result<Vec<UserDataEntry>, YivacyError> {
    let mut statement = connection
        .prepare(
            "SELECT layer, code, text, frequency, last_sequence, source, reading_json FROM ( \
               SELECT 0 AS layer, code, text, frequency, last_sequence, source, reading_json FROM user_entry \
               UNION ALL \
               SELECT 1 AS layer, code, text, NULL, NULL, NULL, reading_json FROM user_permanent_entry \
             ) ORDER BY layer, code, text",
        )
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let rows = statement
        .query_map([], |row| {
            let layer = match row.get::<_, i64>(0)? {
                0 => UserDictionaryLayer::Frequency,
                1 => UserDictionaryLayer::Permanent,
                _ => return Err(rusqlite::Error::InvalidQuery),
            };
            let source = match row.get::<_, Option<i64>>(5)? {
                Some(1) => Some(CandidateSource::Dictionary),
                Some(2) => Some(CandidateSource::Fallback),
                Some(_) => return Err(rusqlite::Error::InvalidQuery),
                None => None,
            };
            let reading_json = row.get::<_, String>(6)?;
            let reading =
                serde_json::from_str(&reading_json).map_err(|_| rusqlite::Error::InvalidQuery)?;
            Ok(UserDataEntry {
                layer,
                code: row.get(1)?,
                text: row.get(2)?,
                reading,
                frequency: row.get(3)?,
                last_sequence: row.get(4)?,
                source,
            })
        })
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    rows.map(|row| row.map_err(|_| YivacyError::new(ErrorCode::Io)))
        .collect()
}

fn read_context_unigrams(connection: &Connection) -> Result<Vec<UserContextUnigram>, YivacyError> {
    let mut statement = connection
        .prepare("SELECT word, frequency, last_sequence FROM user_context_unigram ORDER BY word")
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let rows = statement
        .query_map([], |row| {
            Ok(UserContextUnigram {
                word: row.get(0)?,
                frequency: row.get(1)?,
                last_sequence: row.get(2)?,
            })
        })
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    rows.map(|row| row.map_err(|_| YivacyError::new(ErrorCode::Io)))
        .collect()
}

fn read_context_bigrams(connection: &Connection) -> Result<Vec<UserContextBigram>, YivacyError> {
    let mut statement = connection
        .prepare("SELECT previous_word, next_word, frequency, last_sequence FROM user_context_bigram ORDER BY previous_word, next_word")
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let rows = statement
        .query_map([], |row| {
            Ok(UserContextBigram {
                previous_word: row.get(0)?,
                next_word: row.get(1)?,
                frequency: row.get(2)?,
                last_sequence: row.get(3)?,
            })
        })
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    rows.map(|row| row.map_err(|_| YivacyError::new(ErrorCode::Io)))
        .collect()
}

fn read_event_sequence(connection: &Connection) -> Result<i64, YivacyError> {
    connection
        .query_row(
            "SELECT event_sequence FROM learning_state WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .map_err(|_| YivacyError::new(ErrorCode::Io))
}

fn overlay_from_export(export: &UserDataExport) -> UserOverlay {
    let mut overlay = UserOverlay {
        event_sequence: export.event_sequence,
        ..UserOverlay::default()
    };
    for entry in &export.entries {
        match entry.layer {
            UserDictionaryLayer::Frequency => {
                overlay.counts.insert(
                    (entry.code.clone(), entry.text.clone()),
                    OverlayEntry {
                        frequency: entry.frequency.unwrap().clamp(0, DEFAULT_COUNT_LIMIT),
                        last_sequence: entry.last_sequence.unwrap(),
                        source: entry.source.unwrap(),
                        reading: entry.reading.clone(),
                    },
                );
            }
            UserDictionaryLayer::Permanent => {
                overlay.permanent_entries.insert(
                    (entry.code.clone(), entry.text.clone()),
                    PermanentOverlayEntry {
                        reading: entry.reading.clone(),
                    },
                );
            }
        }
    }
    for entry in export.context_unigrams.iter().take(MAX_CONTEXT_ENTRIES) {
        overlay.context_unigrams.insert(
            entry.word.clone(),
            ContextCount {
                frequency: entry.frequency.clamp(0, DEFAULT_COUNT_LIMIT),
                last_sequence: entry.last_sequence,
            },
        );
    }
    for entry in export.context_bigrams.iter().take(MAX_CONTEXT_ENTRIES) {
        overlay.context_bigrams.insert(
            (entry.previous_word.clone(), entry.next_word.clone()),
            ContextCount {
                frequency: entry.frequency.clamp(0, DEFAULT_COUNT_LIMIT),
                last_sequence: entry.last_sequence,
            },
        );
    }
    overlay
}

fn replace_data(connection: &mut Connection, export: &UserDataExport) -> Result<(), YivacyError> {
    let transaction = connection
        .transaction()
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    transaction
        .execute("DELETE FROM user_entry", [])
        .map_err(map_io)?;
    transaction
        .execute("DELETE FROM user_permanent_entry", [])
        .map_err(map_io)?;
    transaction
        .execute("DELETE FROM user_context_unigram", [])
        .map_err(map_io)?;
    transaction
        .execute("DELETE FROM user_context_bigram", [])
        .map_err(map_io)?;
    for entry in &export.entries {
        let reading_json = serde_json::to_string(&entry.reading)
            .map_err(|_| YivacyError::new(ErrorCode::Parse))?;
        match entry.layer {
            UserDictionaryLayer::Frequency => {
                transaction
                    .execute(
                        "INSERT INTO user_entry(code, text, frequency, last_sequence, source, reading_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![
                            entry.code,
                            entry.text,
                            entry.frequency.unwrap(),
                            entry.last_sequence.unwrap(),
                            source_value(entry.source.unwrap()),
                            reading_json,
                        ],
                    )
                    .map_err(map_io)?;
            }
            UserDictionaryLayer::Permanent => {
                transaction
                    .execute(
                        "INSERT INTO user_permanent_entry(code, text, reading_json) VALUES (?1, ?2, ?3)",
                        params![entry.code, entry.text, reading_json],
                    )
                    .map_err(map_io)?;
            }
        }
    }
    for entry in &export.context_unigrams {
        transaction
            .execute(
                "INSERT INTO user_context_unigram(word, frequency, last_sequence) VALUES (?1, ?2, ?3)",
                params![entry.word, entry.frequency, entry.last_sequence],
            )
            .map_err(map_io)?;
    }
    for entry in &export.context_bigrams {
        transaction
            .execute(
                "INSERT INTO user_context_bigram(previous_word, next_word, frequency, last_sequence) VALUES (?1, ?2, ?3, ?4)",
                params![
                    entry.previous_word,
                    entry.next_word,
                    entry.frequency,
                    entry.last_sequence,
                ],
            )
            .map_err(map_io)?;
    }
    transaction
        .execute(
            "UPDATE learning_state SET event_sequence = ?1 WHERE singleton = 1",
            params![export.event_sequence],
        )
        .map_err(map_io)?;
    transaction.commit().map_err(map_io)
}

fn clear_user_rows(
    connection: &mut Connection,
    scope: UserDictionaryClearScope,
) -> Result<(), YivacyError> {
    let transaction = connection
        .transaction()
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    match scope {
        UserDictionaryClearScope::Frequency => {
            transaction
                .execute("DELETE FROM user_entry", [])
                .map_err(map_io)?;
            transaction
                .execute("DELETE FROM user_context_unigram", [])
                .map_err(map_io)?;
            transaction
                .execute("DELETE FROM user_context_bigram", [])
                .map_err(map_io)?;
            transaction
                .execute(
                    "UPDATE learning_state SET event_sequence = 0 WHERE singleton = 1",
                    [],
                )
                .map_err(map_io)?;
        }
        UserDictionaryClearScope::Permanent => {
            transaction
                .execute("DELETE FROM user_permanent_entry", [])
                .map_err(map_io)?;
        }
        UserDictionaryClearScope::All => {
            for table in [
                "user_entry",
                "user_permanent_entry",
                "user_context_unigram",
                "user_context_bigram",
            ] {
                let statement = format!("DELETE FROM {table}");
                transaction.execute(&statement, []).map_err(map_io)?;
            }
            transaction
                .execute(
                    "UPDATE learning_state SET event_sequence = 0 WHERE singleton = 1",
                    [],
                )
                .map_err(map_io)?;
        }
    }
    transaction.commit().map_err(map_io)
}

fn read_dictionary_page(
    connection: &Connection,
    layer: UserDictionaryLayer,
    offset: u64,
    page_size: u8,
) -> Result<UserDictionaryPage, YivacyError> {
    let offset = i64::try_from(offset).map_err(|_| YivacyError::new(ErrorCode::InvalidInput))?;
    let (table, columns) = match layer {
        UserDictionaryLayer::Frequency => ("user_entry", "code, text, frequency"),
        UserDictionaryLayer::Permanent => ("user_permanent_entry", "code, text, NULL"),
    };
    let total_count: i64 = connection
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .map_err(map_io)?;
    let mut statement = connection
        .prepare(&format!(
            "SELECT {columns} FROM {table} ORDER BY code, text LIMIT ?1 OFFSET ?2"
        ))
        .map_err(map_io)?;
    let rows = statement
        .query_map(params![i64::from(page_size), offset], |row| {
            let frequency = row.get::<_, Option<i64>>(2)?.map(|value| value as u64);
            Ok(UserDictionaryRow {
                code: row.get(0)?,
                text: row.get(1)?,
                frequency,
            })
        })
        .map_err(map_io)?;
    let entries = rows
        .map(|row| row.map_err(map_io))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(UserDictionaryPage {
        total_count: total_count as u64,
        entries,
    })
}

fn delete_dictionary_entry(
    connection: &mut Connection,
    layer: UserDictionaryLayer,
    code: &str,
    text: &str,
) -> Result<(), YivacyError> {
    let table = match layer {
        UserDictionaryLayer::Frequency => "user_entry",
        UserDictionaryLayer::Permanent => "user_permanent_entry",
    };
    let transaction = connection.transaction().map_err(map_io)?;
    transaction
        .execute(
            &format!("DELETE FROM {table} WHERE code = ?1 AND text = ?2"),
            params![code, text],
        )
        .map_err(map_io)?;
    transaction.commit().map_err(map_io)
}

fn source_value(source: CandidateSource) -> i64 {
    match source {
        CandidateSource::Dictionary => 1,
        CandidateSource::Fallback => 2,
    }
}

fn write_event(
    connection: &mut Connection,
    event: &LearningEvent,
    event_sequence: i64,
) -> Result<(), YivacyError> {
    let source = source_value(event.source);
    let transaction = connection.transaction().map_err(map_io)?;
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
    let reading_json =
        serde_json::to_string(&reading).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
    transaction
        .execute(
            "INSERT INTO user_entry(code, text, frequency, last_sequence, source, reading_json) \
             VALUES (?1, ?2, 1, ?3, ?4, ?5) \
             ON CONFLICT(code, text) DO UPDATE SET \
               frequency = MIN(frequency + 1, ?6), \
               last_sequence = excluded.last_sequence, source = excluded.source, \
               reading_json = CASE WHEN excluded.reading_json != '[]' \
                                   THEN excluded.reading_json ELSE user_entry.reading_json END",
            params![
                code,
                event.text,
                event_sequence,
                source,
                reading_json,
                DEFAULT_COUNT_LIMIT,
            ],
        )
        .map_err(map_io)?;
    if event.permanent {
        transaction
            .execute(
                "INSERT INTO user_permanent_entry(code, text, reading_json) \
                 VALUES (?1, ?2, ?3) ON CONFLICT(code, text) DO NOTHING",
                params![code, event.text, reading_json],
            )
            .map_err(map_io)?;
    }
    for token in &tokens {
        write_context_unigram(&transaction, &token.text, event_sequence)?;
    }
    for pair in tokens.windows(2) {
        write_context_bigram(&transaction, &pair[0].text, &pair[1].text, event_sequence)?;
    }
    transaction
        .execute(
            "UPDATE learning_state SET event_sequence = ?1 WHERE singleton = 1",
            params![event_sequence],
        )
        .map_err(map_io)?;
    transaction.commit().map_err(map_io)
}

fn write_context_unigram(
    transaction: &Transaction<'_>,
    word: &str,
    event_sequence: i64,
) -> Result<(), YivacyError> {
    let exists = transaction
        .query_row(
            "SELECT 1 FROM user_context_unigram WHERE word = ?1",
            params![word],
            |_| Ok(()),
        )
        .optional()
        .map_err(map_io)?
        .is_some();
    if !exists {
        let count: i64 = transaction
            .query_row("SELECT COUNT(*) FROM user_context_unigram", [], |row| {
                row.get(0)
            })
            .map_err(map_io)?;
        if count >= MAX_CONTEXT_ENTRIES as i64 {
            return Ok(());
        }
    }
    transaction
        .execute(
            "INSERT INTO user_context_unigram(word, frequency, last_sequence) \
             VALUES (?1, 1, ?2) \
             ON CONFLICT(word) DO UPDATE SET \
               frequency = MIN(frequency + 1, ?3), last_sequence = excluded.last_sequence",
            params![word, event_sequence, DEFAULT_COUNT_LIMIT],
        )
        .map(|_| ())
        .map_err(map_io)
}

fn write_context_bigram(
    transaction: &Transaction<'_>,
    previous_word: &str,
    next_word: &str,
    event_sequence: i64,
) -> Result<(), YivacyError> {
    let exists = transaction
        .query_row(
            "SELECT 1 FROM user_context_bigram WHERE previous_word = ?1 AND next_word = ?2",
            params![previous_word, next_word],
            |_| Ok(()),
        )
        .optional()
        .map_err(map_io)?
        .is_some();
    if !exists {
        let count: i64 = transaction
            .query_row("SELECT COUNT(*) FROM user_context_bigram", [], |row| {
                row.get(0)
            })
            .map_err(map_io)?;
        if count >= MAX_CONTEXT_ENTRIES as i64 {
            return Ok(());
        }
    }
    transaction
        .execute(
            "INSERT INTO user_context_bigram(previous_word, next_word, frequency, last_sequence) \
             VALUES (?1, ?2, 1, ?3) \
             ON CONFLICT(previous_word, next_word) DO UPDATE SET \
               frequency = MIN(frequency + 1, ?4), last_sequence = excluded.last_sequence",
            params![
                previous_word,
                next_word,
                event_sequence,
                DEFAULT_COUNT_LIMIT,
            ],
        )
        .map(|_| ())
        .map_err(map_io)
}

fn map_io(error: rusqlite::Error) -> YivacyError {
    #[cfg(test)]
    eprintln!("learning write failed: {error}");
    #[cfg(not(test))]
    let _ = error;
    YivacyError::new(ErrorCode::Io)
}

#[cfg(test)]
mod tests;
