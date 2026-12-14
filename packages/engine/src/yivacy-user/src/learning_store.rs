//! Shared learning store and non-blocking engine sink.

use super::data::{UserDictionaryClearScope, UserDictionaryLayer, UserDictionaryPage};
use super::merge::merge_export;
use super::overlay::{PublishedIndex, UserOverlay};
use super::policy::StoreLimits;
use super::storage::{
    adjust_dictionary_frequency, clear_overrides, clear_user_rows, delete_dictionary_entry,
    delete_override, export_json, import_permanent_dictionary, parse_user_export,
    read_dictionary_page, read_override_page, read_permanent_dictionary, upsert_override,
};
use super::writer::{
    enqueue_learning_event, replace_published, writer_loop, WriterMessage, WriterSync,
};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::mpsc::SyncSender;
use std::sync::Arc;
use std::thread;
use std::thread::JoinHandle;
use yivacy_rules::{
    CandidateOverride, CandidateOverridePage, UserDictionaryImportBatch,
    UserDictionaryImportReport, UserDictionarySort,
};
use yivacy_types::{ContextScoreSnapshot, ErrorCode, LearningEvent, LearningSink, YivacyError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QueueStats {
    pub accepted: u64,
    pub persisted: u64,
    pub pending: u64,
}

/// Non-blocking learning writer with a single in-memory ranking index.
pub struct LearningStore {
    limits: StoreLimits,
    published: PublishedIndex,
    sender: SyncSender<WriterMessage>,
    writer: Option<JoinHandle<()>>,
    stats: Arc<QueueCounters>,
    available: Arc<std::sync::atomic::AtomicBool>,
}

impl LearningSink for LearningStore {
    fn record(&self, event: LearningEvent) -> bool {
        Self::record(self, event)
    }

    fn context_score_snapshot(&self) -> Option<Arc<dyn ContextScoreSnapshot>> {
        let snapshot = self
            .published
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        Some(snapshot)
    }

    fn set_candidate_override(
        &self,
        code: &str,
        text: &str,
        candidate_override: CandidateOverride,
    ) -> Result<(), YivacyError> {
        self.set_override(code.to_owned(), text.to_owned(), candidate_override)
    }

    fn clear_candidate_override(&self, code: &str, text: &str) -> Result<(), YivacyError> {
        self.clear_override(code.to_owned(), text.to_owned())
    }

    fn delete_user_entry(&self, code: &str, text: &str) -> Result<u64, YivacyError> {
        self.delete_dictionary_entry(
            UserDictionaryLayer::Permanent,
            code.to_owned(),
            text.to_owned(),
        )
    }

    fn adjust_candidate_count(
        &self,
        code: &str,
        text: &str,
        permanent: bool,
        delta: i64,
    ) -> Result<(), YivacyError> {
        let layer = if permanent {
            UserDictionaryLayer::Permanent
        } else {
            UserDictionaryLayer::Frequency
        };
        self.adjust_dictionary_frequency(layer, code.to_owned(), text.to_owned(), delta)
    }
}

#[derive(Default)]
pub(super) struct QueueCounters {
    pub(super) limit: u64,
    pub(super) accepted: AtomicU64,
    pub(super) persisted: AtomicU64,
    pub(super) pending: AtomicU64,
}

impl LearningStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, YivacyError> {
        Self::open_with_limits(path, StoreLimits::DEFAULT)
    }

    pub(super) fn open_with_limits(
        path: impl AsRef<Path>,
        limits: StoreLimits,
    ) -> Result<Self, YivacyError> {
        let path = path.as_ref().to_path_buf();
        let published = PublishedIndex::default();
        let stats = Arc::new(QueueCounters {
            limit: limits.max_pending_events as u64,
            ..QueueCounters::default()
        });
        let available = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (sender, receiver) = mpsc::sync_channel(limits.max_pending_events);
        let (ready_sender, ready_receiver) = mpsc::sync_channel(0);
        let writer_published = Arc::clone(&published);
        let writer_stats = Arc::clone(&stats);
        let writer_available = Arc::clone(&available);
        let writer = thread::Builder::new()
            .name("yivacy-user-writer".to_owned())
            .spawn(move || {
                writer_loop(
                    path,
                    limits,
                    receiver,
                    ready_sender,
                    writer_published,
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
            limits,
            published,
            sender,
            writer: Some(writer),
            stats,
            available,
        })
    }

    #[cfg(test)]
    pub fn overlay(&self) -> UserOverlay {
        let _ = self.flush();
        let guard = self
            .published
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (**guard).clone()
    }

    /// Tries to admit an event to the in-memory queue without waiting for SQLite.
    /// Returns false for an invalid entry, at the pending-event limit, or if the channel is full or closed.
    /// Success confirms admission, not persistence.
    pub fn record(&self, event: LearningEvent) -> bool {
        enqueue_learning_event(&self.sender, &self.stats, event)
    }

    pub fn stats(&self) -> QueueStats {
        QueueStats {
            accepted: self.stats.accepted.load(Ordering::Acquire),
            persisted: self.stats.persisted.load(Ordering::Acquire),
            pending: self.stats.pending.load(Ordering::Acquire),
        }
    }

    pub fn is_available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }

    /// Exports committed learning rows in a stable JSON document.
    pub fn export_json(&self) -> Result<Vec<u8>, YivacyError> {
        self.sync(ErrorCode::Io, |sync| {
            export_json(sync.connection, &sync.limits)
        })
    }

    /// Waits for queued events; returns an I/O error if persistence has failed
    /// while events remain pending.
    /// Intended for shutdown and tests; input callbacks should only call `record`.
    pub fn flush(&self) -> Result<(), YivacyError> {
        self.sync(ErrorCode::Io, |_| Ok(()))
    }

    pub fn bigram_page(
        &self,
        offset: u64,
        page_size: u8,
        sort: UserDictionarySort,
        search: String,
    ) -> Result<super::UserContextBigramPage, YivacyError> {
        self.sync(ErrorCode::Internal, move |sync| {
            super::storage::read_bigram_page(sync.connection, offset, page_size, sort, &search)
        })
    }

    pub fn delete_bigram(
        &self,
        previous_word: String,
        next_word: String,
    ) -> Result<u64, YivacyError> {
        self.sync_and_reload(ErrorCode::Internal, move |sync| {
            super::storage::delete_bigram(sync.connection, sync.limits, &previous_word, &next_word)
        })
    }

    pub fn dictionary_page(
        &self,
        layer: UserDictionaryLayer,
        offset: u64,
        page_size: u8,
        sort: UserDictionarySort,
        search: String,
    ) -> Result<UserDictionaryPage, YivacyError> {
        self.sync(ErrorCode::Internal, move |sync| {
            read_dictionary_page(sync.connection, layer, offset, page_size, sort, &search)
        })
    }

    /// Removes one entry from `layer` and returns the deleted row count.
    pub fn delete_dictionary_entry(
        &self,
        layer: UserDictionaryLayer,
        code: String,
        text: String,
    ) -> Result<u64, YivacyError> {
        self.sync_and_reload(ErrorCode::Internal, move |sync| {
            delete_dictionary_entry(sync.connection, sync.limits, layer, &code, &text)
        })
    }

    /// Changes the stored usage count of one row in `layer` by `delta`.
    pub fn adjust_dictionary_frequency(
        &self,
        layer: UserDictionaryLayer,
        code: String,
        text: String,
        delta: i64,
    ) -> Result<(), YivacyError> {
        self.sync_and_reload(ErrorCode::Internal, move |sync| {
            let reloaded = adjust_dictionary_frequency(
                sync.connection,
                sync.limits,
                layer,
                &code,
                &text,
                delta,
            )?;
            Ok(((), reloaded))
        })
    }

    /// Records or replaces the override stored for one canonical reading and text.
    pub fn set_override(
        &self,
        code: String,
        text: String,
        candidate_override: CandidateOverride,
    ) -> Result<(), YivacyError> {
        self.sync_and_reload(ErrorCode::Internal, move |sync| {
            let reloaded = upsert_override(
                sync.connection,
                sync.limits,
                &code,
                &text,
                candidate_override,
            )?;
            Ok(((), reloaded))
        })
    }

    /// Removes the override stored for one canonical reading and text.
    pub fn clear_override(&self, code: String, text: String) -> Result<(), YivacyError> {
        self.sync_and_reload(ErrorCode::Internal, move |sync| {
            let reloaded = delete_override(sync.connection, sync.limits, &code, &text)?;
            Ok(((), reloaded))
        })
    }

    /// Removes every stored candidate override.
    pub fn clear_all_overrides(&self) -> Result<(), YivacyError> {
        self.sync_and_reload(ErrorCode::Internal, move |sync| {
            let reloaded = clear_overrides(sync.connection, sync.limits)?;
            Ok(((), reloaded))
        })
    }

    /// Lists one bounded page of stored candidate overrides.
    pub fn override_page(
        &self,
        offset: u64,
        page_size: u8,
    ) -> Result<CandidateOverridePage, YivacyError> {
        self.sync(ErrorCode::Internal, move |sync| {
            read_override_page(sync.connection, offset, page_size)
        })
    }

    pub fn clear_dictionary(&self, scope: UserDictionaryClearScope) -> Result<(), YivacyError> {
        self.sync_and_reload(ErrorCode::Internal, move |sync| {
            let reloaded = clear_user_rows(sync.connection, sync.limits, scope)?;
            Ok(((), reloaded))
        })
    }

    /// Serializes a consistent snapshot of the permanent dictionary for file conversion.
    pub fn export_permanent_dictionary(&self) -> Result<Vec<u8>, YivacyError> {
        let entries = self.sync(ErrorCode::Io, |sync| {
            read_permanent_dictionary(sync.connection)
        })?;
        serde_json::to_vec(&entries).map_err(|_| YivacyError::new(ErrorCode::Internal))
    }

    /// Inserts new entries and adds their weights to frequency for exact static dictionary pairs.
    pub fn import_permanent_dictionary(
        &self,
        bytes: &[u8],
        in_dictionary: impl Fn(&str, &str) -> bool + Send + 'static,
    ) -> Result<UserDictionaryImportReport, YivacyError> {
        let batch: UserDictionaryImportBatch =
            serde_json::from_slice(bytes).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
        self.sync(ErrorCode::Io, move |sync| {
            let (report, overlay) =
                import_permanent_dictionary(sync.connection, &sync.limits, batch, in_dictionary)?;
            if let Some(overlay) = overlay {
                drop(replace_published(sync.published, Arc::new(overlay)));
            }
            Ok(report)
        })
    }

    /// Atomically unions a validated backup with the committed local data.
    pub fn merge_json(&self, bytes: &[u8]) -> Result<super::UserDataMergeReport, YivacyError> {
        let export = parse_user_export(bytes)?;
        export.validate_with_limits(&self.limits)?;
        self.sync_and_reload(ErrorCode::Io, move |sync| {
            merge_export(sync.connection, export, &sync.limits)
        })
    }

    fn sync_and_reload<T: Send + 'static>(
        &self,
        disconnected_code: ErrorCode,
        op: impl FnOnce(&mut WriterSync<'_>) -> Result<(T, UserOverlay), YivacyError> + Send + 'static,
    ) -> Result<T, YivacyError> {
        self.sync(disconnected_code, move |mut sync| {
            let (value, reloaded) = op(&mut sync)?;
            drop(replace_published(sync.published, Arc::new(reloaded)));
            Ok(value)
        })
    }

    fn sync<T: Send + 'static>(
        &self,
        disconnected_code: ErrorCode,
        op: impl FnOnce(WriterSync<'_>) -> Result<T, YivacyError> + Send + 'static,
    ) -> Result<T, YivacyError> {
        let (ack_sender, ack_receiver) = mpsc::sync_channel(0);
        self.sender
            .send(WriterMessage::Sync(Box::new(move |ready| {
                let _ = ack_sender.send(ready.and_then(op));
            })))
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        ack_receiver
            .recv()
            .map_err(|_| YivacyError::new(disconnected_code))?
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(learning_store);
}
