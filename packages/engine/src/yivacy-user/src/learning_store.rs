//! Public learning store and non-blocking engine sink adapter.

use super::context::{PublishedContextSnapshot, UserContextSnapshot};
use super::data::{
    UserDataExport, UserDictionaryClearScope, UserDictionaryLayer, UserDictionaryPage,
};
use super::overlay::UserOverlay;
use super::storage::{load_overlay, parse_user_export};
use super::writer::{enqueue_learning_event, writer_loop, WriterMessage};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::thread::JoinHandle;
use yivacy_types::{ContextScoreSnapshot, ErrorCode, LearningEvent, LearningSink, YivacyError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QueueStats {
    pub accepted: u64,
    pub persisted: u64,
    pub pending: u64,
}

/// Non-blocking learning writer with an in-memory overlay.
pub struct LearningStore {
    parameters: Arc<yivacy_rules::LearningParameters>,
    pub(super) overlay: Arc<RwLock<UserOverlay>>,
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
    context_snapshot: PublishedContextSnapshot,
    stats: Arc<QueueCounters>,
    available: Arc<std::sync::atomic::AtomicBool>,
}

impl LearningSinkAdapter {
    pub fn new(store: LearningStore) -> Arc<Self> {
        let sender = store.sender.clone();
        let context_snapshot = Arc::clone(&store.context_snapshot);
        let stats = Arc::clone(&store.stats);
        let available = Arc::clone(&store.available);
        Arc::new(Self {
            store: Mutex::new(store),
            sender,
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

    pub fn merge_json(&self, bytes: &[u8]) -> Result<super::UserDataMergeReport, YivacyError> {
        self.store
            .lock()
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            .merge_json(bytes)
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
pub(super) struct QueueCounters {
    pub(super) limit: u64,
    pub(super) accepted: AtomicU64,
    pub(super) persisted: AtomicU64,
    pub(super) pending: AtomicU64,
}

impl LearningStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, YivacyError> {
        Self::open_with_parameters(path, yivacy_rules::LearningParameters::default())
    }
    pub fn open_with_parameters(
        path: impl AsRef<Path>,
        parameters: yivacy_rules::LearningParameters,
    ) -> Result<Self, YivacyError> {
        yivacy_rules::EngineParameters {
            learning: parameters.clone(),
            ..Default::default()
        }
        .validate()
        .map_err(|_| YivacyError::new(ErrorCode::InvalidInput))?;
        let parameters = Arc::new(parameters);
        let path = path.as_ref().to_path_buf();
        let overlay = Arc::new(RwLock::new(load_overlay(&path, Arc::clone(&parameters))?));
        let context_snapshot = Arc::new(RwLock::new(Arc::new(UserContextSnapshot::default())));
        let stats = Arc::new(QueueCounters {
            limit: parameters.max_pending_events as u64,
            ..QueueCounters::default()
        });
        let available = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (sender, receiver) = mpsc::sync_channel(parameters.max_pending_events);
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
            parameters,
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
    /// Returns false at the configured pending-event limit or if the writer channel is full or closed.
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
        export.validate_with_parameters(&self.parameters)?;
        send_writer_request(&self.sender, ErrorCode::Internal, |ack| {
            WriterMessage::Replace { export, ack }
        })?;
        Ok(())
    }

    /// Waits for queued events; returns an I/O error if persistence has failed
    /// while events remain pending.
    /// Intended for shutdown and tests; input callbacks should only call `record`.
    pub fn flush(&self) -> Result<(), YivacyError> {
        send_writer_request(&self.sender, ErrorCode::Io, WriterMessage::Flush)
    }

    pub fn dictionary_page(
        &self,
        layer: UserDictionaryLayer,
        offset: u64,
        page_size: u8,
    ) -> Result<UserDictionaryPage, YivacyError> {
        send_writer_request(&self.sender, ErrorCode::Internal, |ack| {
            WriterMessage::Page {
                layer,
                offset,
                page_size,
                ack,
            }
        })
    }

    pub fn delete_dictionary_entry(
        &self,
        layer: UserDictionaryLayer,
        code: String,
        text: String,
    ) -> Result<(), YivacyError> {
        send_writer_request(&self.sender, ErrorCode::Internal, |ack| {
            WriterMessage::Delete {
                layer,
                code,
                text,
                ack,
            }
        })?;
        Ok(())
    }

    pub fn clear_dictionary(&self, scope: UserDictionaryClearScope) -> Result<(), YivacyError> {
        send_writer_request(&self.sender, ErrorCode::Internal, |ack| {
            WriterMessage::Clear { scope, ack }
        })?;
        Ok(())
    }

    pub fn clear(&self) -> Result<(), YivacyError> {
        self.clear_dictionary(UserDictionaryClearScope::All)
    }

    /// Atomically unions a validated backup with the committed local data.
    pub fn merge_json(&self, bytes: &[u8]) -> Result<super::UserDataMergeReport, YivacyError> {
        let export = parse_user_export(bytes)?;
        export.validate_with_parameters(&self.parameters)?;
        send_writer_request(&self.sender, ErrorCode::Io, |ack| WriterMessage::Merge {
            export,
            ack,
        })
    }
}

fn send_writer_request<T>(
    sender: &SyncSender<WriterMessage>,
    disconnected_code: ErrorCode,
    build_message: impl FnOnce(SyncSender<Result<T, YivacyError>>) -> WriterMessage,
) -> Result<T, YivacyError> {
    let (ack_sender, ack_receiver) = mpsc::sync_channel(0);
    sender
        .send(build_message(ack_sender))
        .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
    ack_receiver
        .recv()
        .map_err(|_| YivacyError::new(disconnected_code))?
}

impl Drop for LearningStore {
    fn drop(&mut self) {
        let _ = self.sender.send(WriterMessage::Shutdown);
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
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
