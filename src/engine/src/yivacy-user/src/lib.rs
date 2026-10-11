//! Local user learning storage.
//!
//! The input hot path only updates an in-memory overlay and performs a bounded
//! non-blocking queue send. A single writer thread owns SQLite and enables WAL;
//! uncommitted preedit text never enters this crate.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use yivacy_types::{
    CandidateSource, CommitResult, ErrorCode, LearningEvent as RuntimeLearningEvent, LearningSink,
    YivacyError,
};

const SCHEMA_VERSION: i32 = 1;
pub const USER_DATA_FORMAT_VERSION: u16 = 1;
const DEFAULT_QUEUE_CAPACITY: usize = 4096;
const DEFAULT_COUNT_LIMIT: i64 = 1_000_000;
const MAX_IMPORTED_ENTRIES: usize = 1_000_000;

/// A versioned, explicit user-data export. Export is opt-in and may contain
/// committed text; the runtime never writes this structure to its diagnostics.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDataExport {
    pub format_version: u16,
    pub schema_version: i32,
    pub entries: Vec<UserDataEntry>,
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

impl UserDataExport {
    fn validate(&self) -> Result<(), YivacyError> {
        if self.format_version != USER_DATA_FORMAT_VERSION
            || self.schema_version != SCHEMA_VERSION
            || self.entries.len() > MAX_IMPORTED_ENTRIES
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
        Ok(())
    }
}

/// One successful explicit commit accepted by the learning layer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LearningEvent {
    pub profile_id: String,
    pub code: String,
    pub text: String,
    pub source: CandidateSource,
    pub timestamp_bucket: i64,
}

impl LearningEvent {
    /// Creates a learning event from a runtime commit result. Callers must only
    /// invoke this after the host accepted the commit.
    pub fn from_commit(
        profile_id: impl Into<String>,
        code: impl Into<String>,
        commit: &CommitResult,
        timestamp_bucket: i64,
    ) -> Self {
        Self {
            profile_id: profile_id.into(),
            code: code.into(),
            text: commit.text.clone(),
            source: commit.source,
            timestamp_bucket,
        }
    }
}

/// Immutable user frequency overlay used by ranking before SQLite catches up.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UserOverlay {
    counts: BTreeMap<(String, String, String), OverlayEntry>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct OverlayEntry {
    frequency: i64,
    last_used: i64,
    source: CandidateSource,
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

    fn clear_profile(&mut self, profile_id: &str) {
        self.counts
            .retain(|(profile, _, _), _| profile != profile_id);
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
    fn record(&self, event: RuntimeLearningEvent) -> bool {
        let event = LearningEvent {
            profile_id: event.profile_id,
            code: event.code,
            text: event.text,
            source: event.source,
            timestamp_bucket: event.timestamp_bucket,
        };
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
                entries: export.entries.clone(),
                ack: ack_sender,
            })
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        ack_receiver
            .recv()
            .map_err(|_| YivacyError::new(ErrorCode::Internal))??;
        self.overlay = overlay_from_entries(&export.entries);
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
        entries: Vec<UserDataEntry>,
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
                let result = connection
                    .execute(
                        "DELETE FROM user_entry WHERE profile_id = ?1",
                        params![profile_id],
                    )
                    .map(|_| ())
                    .map_err(|_| YivacyError::new(ErrorCode::Io));
                let _ = ack.send(result);
            }
            WriterMessage::Replace { entries, ack } => {
                let result = replace_entries(&mut connection, &entries);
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
             );\
             INSERT OR IGNORE INTO schema_meta(key, value) VALUES ('schema_version', 1);",
        )
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    Ok(connection)
}

fn load_overlay(path: &Path) -> Result<UserOverlay, YivacyError> {
    Ok(overlay_from_entries(&load_entries(path)?))
}

fn load_entries(path: &Path) -> Result<Vec<UserDataEntry>, YivacyError> {
    let connection = open_connection(path)?;
    let version = connection
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, i32>(0),
        )
        .optional()
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    if version != Some(SCHEMA_VERSION) {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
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

fn overlay_from_entries(entries: &[UserDataEntry]) -> UserOverlay {
    let mut overlay = UserOverlay::default();
    for entry in entries {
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
    overlay
}

fn replace_entries(
    connection: &mut Connection,
    entries: &[UserDataEntry],
) -> Result<(), YivacyError> {
    let transaction = connection
        .transaction()
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    transaction
        .execute("DELETE FROM user_entry", [])
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    for entry in entries {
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
            .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    }
    transaction
        .commit()
        .map_err(|_| YivacyError::new(ErrorCode::Io))
}

fn source_value(source: CandidateSource) -> i64 {
    match source {
        CandidateSource::Dictionary => 1,
        CandidateSource::Fallback => 2,
    }
}

fn write_event(connection: &mut Connection, event: &LearningEvent) -> Result<(), YivacyError> {
    let source = source_value(event.source);
    connection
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
        .map(|_| ())
        .map_err(|error| {
            #[cfg(test)]
            eprintln!("learning write failed: {error}");
            #[cfg(not(test))]
            let _ = error;
            YivacyError::new(ErrorCode::Io)
        })
}

#[cfg(test)]
mod tests;
