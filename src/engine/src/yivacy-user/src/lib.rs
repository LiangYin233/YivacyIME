//! Local user learning storage.
//!
//! The input hot path only updates an in-memory overlay and performs a bounded
//! non-blocking queue send. A single writer thread owns SQLite and enables WAL;
//! uncommitted preedit text never enters this crate.

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use yivacy_types::{CandidateSource, ContextScoreSnapshot, ErrorCode, LearningSink, YivacyError};
pub use yivacy_types::{LearningEvent, LearningToken};

const SCHEMA_VERSION: i32 = 2;
pub const USER_DATA_FORMAT_VERSION: u16 = 2;
const DEFAULT_QUEUE_CAPACITY: usize = 4096;
const DEFAULT_COUNT_LIMIT: i64 = 1_000_000;
const MAX_IMPORTED_ENTRIES: usize = 1_000_000;
const MAX_CONTEXT_ENTRIES: usize = 65_536;
const CONTEXT_HALF_LIFE_BUCKETS: i64 = 1_440;
const CONTEXT_Q16_PER_LOG2_POINT: f64 = 4_096.0;

/// A versioned, explicit user-data export. Export is opt-in and may contain
/// committed text; the runtime never writes this structure to its diagnostics.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDataExport {
    pub format_version: u16,
    pub schema_version: i32,
    pub entries: Vec<UserDataEntry>,
    #[serde(default)]
    pub context_unigrams: Vec<UserContextUnigram>,
    #[serde(default)]
    pub context_bigrams: Vec<UserContextBigram>,
}

/// One persisted learning row in an export or import document.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDataEntry {
    pub profile_id: String,
    pub code: String,
    pub text: String,
    pub frequency: i64,
    pub last_used: i64,
    pub source: CandidateSource,
}

/// One persisted word count used by the contextual ranker.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserContextUnigram {
    pub profile_id: String,
    pub word: String,
    pub frequency: i64,
    pub last_used: i64,
}

/// One persisted adjacent-word transition used by the contextual ranker.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserContextBigram {
    pub profile_id: String,
    pub previous_word: String,
    pub next_word: String,
    pub frequency: i64,
    pub last_used: i64,
}

impl UserDataExport {
    fn validate(&self) -> Result<(), YivacyError> {
        let supported_version = matches!(
            (self.format_version, self.schema_version),
            (1, 1) | (USER_DATA_FORMAT_VERSION, SCHEMA_VERSION)
        );
        if !supported_version
            || self.entries.len() > MAX_IMPORTED_ENTRIES
            || self.context_unigrams.len() > MAX_CONTEXT_ENTRIES
            || self.context_bigrams.len() > MAX_CONTEXT_ENTRIES
            || self
                .entries
                .len()
                .saturating_add(self.context_unigrams.len())
                .saturating_add(self.context_bigrams.len())
                > MAX_IMPORTED_ENTRIES
            || (self.format_version == 1
                && (!self.context_unigrams.is_empty() || !self.context_bigrams.is_empty()))
        {
            return Err(YivacyError::new(ErrorCode::UnsupportedPack));
        }
        let mut keys = std::collections::HashSet::with_capacity(self.entries.len());
        for entry in &self.entries {
            if entry.profile_id.is_empty()
                || entry.profile_id.len() > 64
                || entry.code.is_empty()
                || entry.code.len() > 256
                || entry.text.is_empty()
                || entry.text.chars().count() > 256
                || !(0..=DEFAULT_COUNT_LIMIT).contains(&entry.frequency)
            {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
            let key = (&entry.profile_id, &entry.code, &entry.text);
            if !keys.insert(key) {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
        }
        let mut unigram_keys = BTreeSet::new();
        for entry in &self.context_unigrams {
            if entry.profile_id.is_empty()
                || entry.profile_id.len() > 64
                || entry.word.is_empty()
                || entry.word.chars().count() > 256
                || !(0..=DEFAULT_COUNT_LIMIT).contains(&entry.frequency)
                || !unigram_keys.insert((&entry.profile_id, &entry.word))
            {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
        }
        let mut bigram_keys = BTreeSet::new();
        for entry in &self.context_bigrams {
            if entry.profile_id.is_empty()
                || entry.profile_id.len() > 64
                || entry.previous_word.is_empty()
                || entry.previous_word.chars().count() > 256
                || entry.next_word.is_empty()
                || entry.next_word.chars().count() > 256
                || !(0..=DEFAULT_COUNT_LIMIT).contains(&entry.frequency)
                || !bigram_keys.insert((&entry.profile_id, &entry.previous_word, &entry.next_word))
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
    counts: BTreeMap<(String, String, String), OverlayEntry>,
    context_unigrams: BTreeMap<(String, String), ContextCount>,
    context_bigrams: BTreeMap<(String, String, String), ContextCount>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct OverlayEntry {
    frequency: i64,
    last_used: i64,
    source: CandidateSource,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct ContextCount {
    frequency: i64,
    last_used: i64,
}

impl Default for OverlayEntry {
    fn default() -> Self {
        Self {
            frequency: 0,
            last_used: 0,
            source: CandidateSource::Dictionary,
        }
    }
}

impl UserOverlay {
    pub fn increment(&mut self, event: &LearningEvent) {
        let key = (
            event.profile_id.clone(),
            event.code.clone(),
            event.text.clone(),
        );
        let count = self.counts.entry(key).or_default();
        count.frequency = count.frequency.saturating_add(1).min(DEFAULT_COUNT_LIMIT);
        count.last_used = event.timestamp_bucket;
        count.source = event.source;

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
        for token in &tokens {
            increment_context_count(
                &mut self.context_unigrams,
                (event.profile_id.clone(), token.text.clone()),
                event.timestamp_bucket,
            );
        }
        for pair in tokens.windows(2) {
            increment_context_count(
                &mut self.context_bigrams,
                (
                    event.profile_id.clone(),
                    pair[0].text.clone(),
                    pair[1].text.clone(),
                ),
                event.timestamp_bucket,
            );
        }
    }

    pub fn frequency(&self, profile_id: &str, code: &str, text: &str) -> i64 {
        self.counts
            .get(&(profile_id.to_owned(), code.to_owned(), text.to_owned()))
            .map_or(0, |entry| entry.frequency)
    }

    /// Returns a deterministic exponentially decayed frequency for ranking.
    /// The query is outside the input callback and therefore may use floating
    /// point arithmetic; persisted values remain integer counts.
    pub fn decayed_frequency(
        &self,
        profile_id: &str,
        code: &str,
        text: &str,
        now_bucket: i64,
        half_life_buckets: i64,
    ) -> f64 {
        let Some(entry) =
            self.counts
                .get(&(profile_id.to_owned(), code.to_owned(), text.to_owned()))
        else {
            return 0.0;
        };
        if half_life_buckets <= 0 || now_bucket <= entry.last_used {
            return entry.frequency as f64;
        }
        let elapsed = (now_bucket - entry.last_used) as f64;
        (entry.frequency as f64) * 2.0_f64.powf(-elapsed / half_life_buckets as f64)
    }

    pub fn len(&self) -> usize {
        self.counts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.counts.is_empty()
            && self.context_unigrams.is_empty()
            && self.context_bigrams.is_empty()
    }

    fn to_entries(&self) -> Vec<UserDataEntry> {
        self.counts
            .iter()
            .map(|((profile_id, code, text), entry)| UserDataEntry {
                profile_id: profile_id.clone(),
                code: code.clone(),
                text: text.clone(),
                frequency: entry.frequency,
                last_used: entry.last_used,
                source: entry.source,
            })
            .collect()
    }

    fn to_context_unigrams(&self) -> Vec<UserContextUnigram> {
        self.context_unigrams
            .iter()
            .map(|((profile_id, word), count)| UserContextUnigram {
                profile_id: profile_id.clone(),
                word: word.clone(),
                frequency: count.frequency,
                last_used: count.last_used,
            })
            .collect()
    }

    fn to_context_bigrams(&self) -> Vec<UserContextBigram> {
        self.context_bigrams
            .iter()
            .map(
                |((profile_id, previous_word, next_word), count)| UserContextBigram {
                    profile_id: profile_id.clone(),
                    previous_word: previous_word.clone(),
                    next_word: next_word.clone(),
                    frequency: count.frequency,
                    last_used: count.last_used,
                },
            )
            .collect()
    }

    fn context_snapshot(&self, profile_id: &str, now_bucket: i64) -> UserContextSnapshot {
        let unigram: BTreeMap<_, _> = self
            .context_unigrams
            .iter()
            .filter(|((profile, _), _)| profile == profile_id)
            .map(|((_, word), count)| {
                (
                    word.clone(),
                    decayed_count(count.frequency, count.last_used, now_bucket),
                )
            })
            .collect();
        let mut bigram = BTreeMap::<String, BTreeMap<String, f64>>::new();
        for ((profile, previous, next), count) in &self.context_bigrams {
            if profile == profile_id {
                bigram.entry(previous.clone()).or_default().insert(
                    next.clone(),
                    decayed_count(count.frequency, count.last_used, now_bucket),
                );
            }
        }
        let mut outgoing = BTreeMap::<String, f64>::new();
        for (previous, next_counts) in &bigram {
            *outgoing.entry(previous.clone()).or_default() += next_counts.values().sum::<f64>();
        }
        let total_unigrams = unigram.values().sum();
        UserContextSnapshot {
            unigram,
            bigram,
            outgoing,
            total_unigrams,
        }
    }

    fn clear_profile(&mut self, profile_id: &str) {
        self.counts
            .retain(|(profile, _, _), _| profile != profile_id);
        self.context_unigrams
            .retain(|(profile, _), _| profile != profile_id);
        self.context_bigrams
            .retain(|(profile, _, _), _| profile != profile_id);
    }
}

fn increment_context_count<K: Ord>(
    counts: &mut BTreeMap<K, ContextCount>,
    key: K,
    timestamp_bucket: i64,
) {
    if !counts.contains_key(&key) && counts.len() >= MAX_CONTEXT_ENTRIES {
        return;
    }
    let count = counts.entry(key).or_default();
    count.frequency = count.frequency.saturating_add(1).min(DEFAULT_COUNT_LIMIT);
    count.last_used = timestamp_bucket;
}

fn decayed_count(frequency: i64, last_used: i64, now_bucket: i64) -> f64 {
    if now_bucket <= last_used {
        return frequency.max(0) as f64;
    }
    let elapsed = now_bucket.saturating_sub(last_used) as f64;
    (frequency.max(0) as f64) * 2.0_f64.powf(-elapsed / CONTEXT_HALF_LIFE_BUCKETS as f64)
}

#[derive(Clone, Debug, Default)]
struct UserContextSnapshot {
    unigram: BTreeMap<String, f64>,
    bigram: BTreeMap<String, BTreeMap<String, f64>>,
    outgoing: BTreeMap<String, f64>,
    total_unigrams: f64,
}

impl ContextScoreSnapshot for UserContextSnapshot {
    fn score_q16(&self, previous_word: &str, next_word: &str) -> i32 {
        if previous_word.is_empty() || self.bigram.is_empty() {
            return 0;
        }
        let Some(outgoing) = self.outgoing.get(previous_word).copied() else {
            return 0;
        };
        let vocabulary = self.unigram.len().max(1) as f64;
        let transition = self
            .bigram
            .get(previous_word)
            .and_then(|next_counts| next_counts.get(next_word))
            .copied()
            .unwrap_or(0.0);
        let unigram = self.unigram.get(next_word).copied().unwrap_or(0.0);
        let conditional_probability = (transition + 1.0) / (outgoing + vocabulary);
        let unigram_probability = (unigram + 1.0) / (self.total_unigrams + vocabulary);
        let score =
            (conditional_probability / unigram_probability).log2() * CONTEXT_Q16_PER_LOG2_POINT;
        if !score.is_finite() {
            return 0;
        }
        score.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QueueStats {
    pub accepted: u64,
    pub dropped: u64,
}

/// Non-blocking learning writer with an in-memory overlay.
pub struct LearningStore {
    overlay: UserOverlay,
    sender: SyncSender<WriterMessage>,
    writer: Option<JoinHandle<()>>,
    stats: QueueCounters,
}

/// Adapts a mutable SQLite-backed store to the runtime's thread-safe sink trait.
pub struct LearningSinkAdapter {
    store: Mutex<LearningStore>,
}

impl LearningSinkAdapter {
    pub fn new(store: LearningStore) -> Arc<Self> {
        Arc::new(Self {
            store: Mutex::new(store),
        })
    }

    pub fn flush(&self) -> Result<(), YivacyError> {
        self.store
            .lock()
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            .flush()
    }

    pub fn stats(&self) -> Result<QueueStats, YivacyError> {
        Ok(self
            .store
            .lock()
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            .stats())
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
}

impl LearningSink for LearningSinkAdapter {
    fn record(&self, event: LearningEvent) -> bool {
        self.store
            .try_lock()
            .map(|mut store| store.record(event))
            .unwrap_or(false)
    }

    fn rank_bonus_q16(
        &self,
        profile_id: &str,
        code: &str,
        text: &str,
        timestamp_bucket: i64,
    ) -> i32 {
        let Ok(store) = self.store.try_lock() else {
            return 0;
        };
        let decayed =
            store
                .overlay()
                .decayed_frequency(profile_id, code, text, timestamp_bucket, 1_440);
        (decayed * 4_096.0).round().clamp(0.0, i32::MAX as f64) as i32
    }

    fn context_score_snapshot(
        &self,
        profile_id: &str,
        timestamp_bucket: i64,
    ) -> Option<Arc<dyn ContextScoreSnapshot>> {
        let store = self.store.try_lock().ok()?;
        Some(Arc::new(
            store
                .overlay()
                .context_snapshot(profile_id, timestamp_bucket),
        ))
    }
}

#[derive(Default)]
struct QueueCounters {
    accepted: AtomicU64,
    dropped: AtomicU64,
}

impl LearningStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, YivacyError> {
        Self::open_with_capacity(path, DEFAULT_QUEUE_CAPACITY)
    }

    pub fn open_with_capacity(
        path: impl AsRef<Path>,
        capacity: usize,
    ) -> Result<Self, YivacyError> {
        if capacity == 0 {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        let path = path.as_ref().to_path_buf();
        let overlay = load_overlay(&path)?;
        let (sender, receiver) = mpsc::sync_channel(capacity);
        let (ready_sender, ready_receiver) = mpsc::sync_channel(0);
        let writer_path = path.clone();
        let writer = thread::Builder::new()
            .name("yivacy-user-writer".to_owned())
            .spawn(move || writer_loop(writer_path, receiver, ready_sender))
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
            sender,
            writer: Some(writer),
            stats: QueueCounters::default(),
        })
    }

    pub fn overlay(&self) -> &UserOverlay {
        &self.overlay
    }

    pub fn record(&mut self, event: LearningEvent) -> bool {
        self.overlay.increment(&event);
        match self.sender.try_send(WriterMessage::Event(event)) {
            Ok(()) => {
                self.stats.accepted.fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(TrySendError::Full(_)) => {
                self.stats.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
            Err(TrySendError::Disconnected(_)) => {
                self.stats.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    pub fn stats(&self) -> QueueStats {
        QueueStats {
            accepted: self.stats.accepted.load(Ordering::Relaxed),
            dropped: self.stats.dropped.load(Ordering::Relaxed),
        }
    }

    /// Exports committed learning rows in a stable, versioned JSON document.
    pub fn export_json(&mut self) -> Result<Vec<u8>, YivacyError> {
        self.flush()?;
        let export = UserDataExport {
            format_version: USER_DATA_FORMAT_VERSION,
            schema_version: SCHEMA_VERSION,
            entries: self.overlay.to_entries(),
            context_unigrams: self.overlay.to_context_unigrams(),
            context_bigrams: self.overlay.to_context_bigrams(),
        };
        serde_json::to_vec_pretty(&export).map_err(|_| YivacyError::new(ErrorCode::Internal))
    }

    /// Validates and atomically replaces all committed learning rows.
    pub fn import_json(&mut self, bytes: &[u8]) -> Result<(), YivacyError> {
        let export: UserDataExport =
            serde_json::from_slice(bytes).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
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
        self.overlay = overlay_from_export(&export);
        Ok(())
    }

    /// Waits for the writer to flush all queued events. Intended for shutdown
    /// and tests; input callbacks should only call `record`.
    pub fn flush(&mut self) -> Result<(), YivacyError> {
        let (ack_sender, ack_receiver) = mpsc::sync_channel(0);
        self.sender
            .send(WriterMessage::Flush(ack_sender))
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        ack_receiver
            .recv()
            .map_err(|_| YivacyError::new(ErrorCode::Io))?
    }

    pub fn clear_profile(&mut self, profile_id: &str) -> Result<(), YivacyError> {
        self.flush()?;
        let (ack_sender, ack_receiver) = mpsc::sync_channel(0);
        self.sender
            .send(WriterMessage::Clear {
                profile_id: profile_id.to_owned(),
                ack: ack_sender,
            })
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        ack_receiver
            .recv()
            .map_err(|_| YivacyError::new(ErrorCode::Internal))??;
        self.overlay.clear_profile(profile_id);
        Ok(())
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
    Clear {
        profile_id: String,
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
) {
    let mut connection = match open_connection(&path) {
        Ok(connection) => {
            let _ = ready_sender.send(Ok(()));
            connection
        }
        Err(error) => {
            let _ = ready_sender.send(Err(error));
            return;
        }
    };
    let mut last_error = None;
    while let Ok(message) = receiver.recv() {
        match message {
            WriterMessage::Event(event) => {
                if let Err(error) = write_event(&mut connection, &event) {
                    last_error = Some(error);
                }
            }
            WriterMessage::Flush(ack) => {
                let result = last_error.take().map_or(Ok(()), Err);
                let _ = ack.send(result);
            }
            WriterMessage::Clear { profile_id, ack } => {
                let result = clear_profile_rows(&mut connection, &profile_id);
                let _ = ack.send(result);
            }
            WriterMessage::Replace { export, ack } => {
                let result = replace_data(&mut connection, &export);
                let _ = ack.send(result);
            }
            WriterMessage::Shutdown => break,
        }
    }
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
        .pragma_update(None, "journal_mode", "WAL")
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);\
             CREATE TABLE IF NOT EXISTS user_entry (\
               profile_id TEXT NOT NULL, code TEXT NOT NULL, text TEXT NOT NULL,\
               frequency INTEGER NOT NULL, last_used INTEGER NOT NULL, source INTEGER NOT NULL,\
               PRIMARY KEY(profile_id, code, text)\
             );",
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
            create_context_tables(&connection)?;
            connection
                .execute(
                    "INSERT INTO schema_meta(key, value) VALUES ('schema_version', ?1)",
                    params![SCHEMA_VERSION],
                )
                .map_err(|_| YivacyError::new(ErrorCode::Io))?;
        }
        Some(1) => {
            connection
                .execute_batch(
                    "BEGIN IMMEDIATE;\
                     CREATE TABLE IF NOT EXISTS user_context_unigram (\
                       profile_id TEXT NOT NULL, word TEXT NOT NULL, frequency INTEGER NOT NULL,\
                       last_used INTEGER NOT NULL, PRIMARY KEY(profile_id, word)\
                     );\
                     CREATE TABLE IF NOT EXISTS user_context_bigram (\
                       profile_id TEXT NOT NULL, previous_word TEXT NOT NULL, next_word TEXT NOT NULL,\
                       frequency INTEGER NOT NULL, last_used INTEGER NOT NULL,\
                       PRIMARY KEY(profile_id, previous_word, next_word)\
                     );\
                     UPDATE schema_meta SET value = 2 WHERE key = 'schema_version';\
                     COMMIT;",
                )
                .map_err(|_| YivacyError::new(ErrorCode::Io))?;
        }
        Some(SCHEMA_VERSION) => create_context_tables(&connection)?,
        Some(_) => return Err(YivacyError::new(ErrorCode::UnsupportedPack)),
    }
    Ok(connection)
}

fn create_context_tables(connection: &Connection) -> Result<(), YivacyError> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS user_context_unigram (\
               profile_id TEXT NOT NULL, word TEXT NOT NULL, frequency INTEGER NOT NULL,\
               last_used INTEGER NOT NULL, PRIMARY KEY(profile_id, word)\
             );\
             CREATE TABLE IF NOT EXISTS user_context_bigram (\
               profile_id TEXT NOT NULL, previous_word TEXT NOT NULL, next_word TEXT NOT NULL,\
               frequency INTEGER NOT NULL, last_used INTEGER NOT NULL,\
               PRIMARY KEY(profile_id, previous_word, next_word)\
             );",
        )
        .map_err(|_| YivacyError::new(ErrorCode::Io))
}

fn load_overlay(path: &Path) -> Result<UserOverlay, YivacyError> {
    let connection = open_connection(path)?;
    Ok(overlay_from_export(&UserDataExport {
        format_version: USER_DATA_FORMAT_VERSION,
        schema_version: SCHEMA_VERSION,
        entries: read_entries(&connection)?,
        context_unigrams: read_context_unigrams(&connection)?,
        context_bigrams: read_context_bigrams(&connection)?,
    }))
}

fn read_entries(connection: &Connection) -> Result<Vec<UserDataEntry>, YivacyError> {
    let mut statement = connection
        .prepare("SELECT profile_id, code, text, frequency, last_used, source FROM user_entry ORDER BY profile_id, code, text")
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let rows = statement
        .query_map([], |row| {
            let source = match row.get::<_, i64>(5)? {
                1 => CandidateSource::Dictionary,
                2 => CandidateSource::Fallback,
                _ => return Err(rusqlite::Error::InvalidQuery),
            };
            Ok(UserDataEntry {
                profile_id: row.get(0)?,
                code: row.get(1)?,
                text: row.get(2)?,
                frequency: row.get(3)?,
                last_used: row.get(4)?,
                source,
            })
        })
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    rows.map(|row| row.map_err(|_| YivacyError::new(ErrorCode::Io)))
        .collect()
}

fn read_context_unigrams(connection: &Connection) -> Result<Vec<UserContextUnigram>, YivacyError> {
    let mut statement = connection
        .prepare("SELECT profile_id, word, frequency, last_used FROM user_context_unigram ORDER BY profile_id, word")
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let rows = statement
        .query_map([], |row| {
            Ok(UserContextUnigram {
                profile_id: row.get(0)?,
                word: row.get(1)?,
                frequency: row.get(2)?,
                last_used: row.get(3)?,
            })
        })
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    rows.map(|row| row.map_err(|_| YivacyError::new(ErrorCode::Io)))
        .collect()
}

fn read_context_bigrams(connection: &Connection) -> Result<Vec<UserContextBigram>, YivacyError> {
    let mut statement = connection
        .prepare("SELECT profile_id, previous_word, next_word, frequency, last_used FROM user_context_bigram ORDER BY profile_id, previous_word, next_word")
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let rows = statement
        .query_map([], |row| {
            Ok(UserContextBigram {
                profile_id: row.get(0)?,
                previous_word: row.get(1)?,
                next_word: row.get(2)?,
                frequency: row.get(3)?,
                last_used: row.get(4)?,
            })
        })
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    rows.map(|row| row.map_err(|_| YivacyError::new(ErrorCode::Io)))
        .collect()
}

fn overlay_from_export(export: &UserDataExport) -> UserOverlay {
    let mut overlay = UserOverlay::default();
    for entry in &export.entries {
        overlay.counts.insert(
            (
                entry.profile_id.clone(),
                entry.code.clone(),
                entry.text.clone(),
            ),
            OverlayEntry {
                frequency: entry.frequency.clamp(0, DEFAULT_COUNT_LIMIT),
                last_used: entry.last_used,
                source: entry.source,
            },
        );
    }
    for entry in export.context_unigrams.iter().take(MAX_CONTEXT_ENTRIES) {
        overlay.context_unigrams.insert(
            (entry.profile_id.clone(), entry.word.clone()),
            ContextCount {
                frequency: entry.frequency.clamp(0, DEFAULT_COUNT_LIMIT),
                last_used: entry.last_used,
            },
        );
    }
    for entry in export.context_bigrams.iter().take(MAX_CONTEXT_ENTRIES) {
        overlay.context_bigrams.insert(
            (
                entry.profile_id.clone(),
                entry.previous_word.clone(),
                entry.next_word.clone(),
            ),
            ContextCount {
                frequency: entry.frequency.clamp(0, DEFAULT_COUNT_LIMIT),
                last_used: entry.last_used,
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
        .execute("DELETE FROM user_context_unigram", [])
        .map_err(map_io)?;
    transaction
        .execute("DELETE FROM user_context_bigram", [])
        .map_err(map_io)?;
    for entry in &export.entries {
        transaction
            .execute(
                "INSERT INTO user_entry(profile_id, code, text, frequency, last_used, source) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    entry.profile_id,
                    entry.code,
                    entry.text,
                    entry.frequency,
                    entry.last_used,
                    source_value(entry.source),
                ],
            )
            .map_err(map_io)?;
    }
    for entry in &export.context_unigrams {
        transaction
            .execute(
                "INSERT INTO user_context_unigram(profile_id, word, frequency, last_used) VALUES (?1, ?2, ?3, ?4)",
                params![entry.profile_id, entry.word, entry.frequency, entry.last_used],
            )
            .map_err(map_io)?;
    }
    for entry in &export.context_bigrams {
        transaction
            .execute(
                "INSERT INTO user_context_bigram(profile_id, previous_word, next_word, frequency, last_used) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    entry.profile_id,
                    entry.previous_word,
                    entry.next_word,
                    entry.frequency,
                    entry.last_used,
                ],
            )
            .map_err(map_io)?;
    }
    transaction.commit().map_err(map_io)
}

fn clear_profile_rows(connection: &mut Connection, profile_id: &str) -> Result<(), YivacyError> {
    let transaction = connection
        .transaction()
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    for table in ["user_entry", "user_context_unigram", "user_context_bigram"] {
        let statement = format!("DELETE FROM {table} WHERE profile_id = ?1");
        transaction
            .execute(&statement, params![profile_id])
            .map_err(map_io)?;
    }
    transaction.commit().map_err(map_io)
}

fn source_value(source: CandidateSource) -> i64 {
    match source {
        CandidateSource::Dictionary => 1,
        CandidateSource::Fallback => 2,
    }
}

fn write_event(connection: &mut Connection, event: &LearningEvent) -> Result<(), YivacyError> {
    let source = source_value(event.source);
    let transaction = connection.transaction().map_err(map_io)?;
    transaction
        .execute(
            "INSERT INTO user_entry(profile_id, code, text, frequency, last_used, source) \
             VALUES (?1, ?2, ?3, 1, ?4, ?5) \
             ON CONFLICT(profile_id, code, text) DO UPDATE SET \
               frequency = MIN(frequency + 1, ?6), \
               last_used = excluded.last_used, source = excluded.source",
            params![
                event.profile_id,
                event.code,
                event.text,
                event.timestamp_bucket,
                source,
                DEFAULT_COUNT_LIMIT
            ],
        )
        .map_err(map_io)?;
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
    for token in &tokens {
        write_context_unigram(
            &transaction,
            &event.profile_id,
            &token.text,
            event.timestamp_bucket,
        )?;
    }
    for pair in tokens.windows(2) {
        write_context_bigram(
            &transaction,
            &event.profile_id,
            &pair[0].text,
            &pair[1].text,
            event.timestamp_bucket,
        )?;
    }
    transaction.commit().map_err(map_io)
}

fn write_context_unigram(
    transaction: &Transaction<'_>,
    profile_id: &str,
    word: &str,
    timestamp_bucket: i64,
) -> Result<(), YivacyError> {
    let exists = transaction
        .query_row(
            "SELECT 1 FROM user_context_unigram WHERE profile_id = ?1 AND word = ?2",
            params![profile_id, word],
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
            "INSERT INTO user_context_unigram(profile_id, word, frequency, last_used) \
             VALUES (?1, ?2, 1, ?3) \
             ON CONFLICT(profile_id, word) DO UPDATE SET \
               frequency = MIN(frequency + 1, ?4), last_used = excluded.last_used",
            params![profile_id, word, timestamp_bucket, DEFAULT_COUNT_LIMIT],
        )
        .map(|_| ())
        .map_err(map_io)
}

fn write_context_bigram(
    transaction: &Transaction<'_>,
    profile_id: &str,
    previous_word: &str,
    next_word: &str,
    timestamp_bucket: i64,
) -> Result<(), YivacyError> {
    let exists = transaction
        .query_row(
            "SELECT 1 FROM user_context_bigram WHERE profile_id = ?1 AND previous_word = ?2 AND next_word = ?3",
            params![profile_id, previous_word, next_word],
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
            "INSERT INTO user_context_bigram(profile_id, previous_word, next_word, frequency, last_used) \
             VALUES (?1, ?2, ?3, 1, ?4) \
             ON CONFLICT(profile_id, previous_word, next_word) DO UPDATE SET \
               frequency = MIN(frequency + 1, ?5), last_used = excluded.last_used",
            params![
                profile_id,
                previous_word,
                next_word,
                timestamp_bucket,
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
