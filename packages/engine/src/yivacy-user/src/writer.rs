//! Bounded event admission and the single SQLite writer loop.

use super::data::{
    valid_entry, UserDataExport, UserDictionaryClearScope, UserDictionaryLayer, UserDictionaryPage,
};
use super::learning_store::QueueCounters;
use super::overlay::{
    PreparedDeltaBatch, PublishedContextSnapshot, UserContextSnapshot, UserOverlay,
    DELTA_COMPACTION_THRESHOLD,
};
use super::policy::StoreLimits;
use super::storage::{
    clear_user_rows, delete_dictionary_entry, load_context_counts, load_overlay, merge_data,
    open_connection, overlay_from_export, read_dictionary_page, replace_data, write_events,
    ContextCounts,
};
use rusqlite::Connection;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use yivacy_types::{ErrorCode, LearningEvent, YivacyError};

pub(super) enum WriterMessage {
    Event(LearningEvent),
    Flush(SyncSender<Result<(), YivacyError>>),
    Export(SyncSender<Result<Vec<u8>, YivacyError>>),
    #[cfg(test)]
    Overlay(SyncSender<UserOverlay>),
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
    Merge {
        export: UserDataExport,
        ack: SyncSender<Result<super::UserDataMergeReport, YivacyError>>,
    },
    Shutdown,
}

enum NextMessage {
    Message(WriterMessage),
    RetryDue,
    Disconnected,
}

struct WriterWorker {
    path: PathBuf,
    limits: StoreLimits,
    connection: Connection,
    overlay: UserOverlay,
    context_counts: ContextCounts,
    context_snapshot: PublishedContextSnapshot,
    stats: Arc<QueueCounters>,
    available: Arc<std::sync::atomic::AtomicBool>,
    pending: VecDeque<LearningEvent>,
    retry_delay: Duration,
    retry_at: Instant,
    deferred_message: Option<WriterMessage>,
}

impl WriterWorker {
    fn try_flush_batch(&mut self) -> bool {
        if self.pending.is_empty() || Instant::now() < self.retry_at {
            return false;
        }
        let batch_len = self.pending.len().min(self.limits.event_publication_batch);
        let batch = &self.pending.make_contiguous()[..batch_len];
        match write_events(
            &self.limits,
            &mut self.connection,
            &mut self.context_counts,
            batch,
        ) {
            Ok(()) => {
                self.pending.drain(..batch_len);
                self.available.store(true, Ordering::Release);
                self.stats
                    .persisted
                    .fetch_add(batch_len as u64, Ordering::Relaxed);
                self.stats
                    .pending
                    .fetch_sub(batch_len as u64, Ordering::AcqRel);
                self.retry_delay = Duration::from_millis(self.limits.retry_initial_ms);
                self.retry_at = Instant::now();
                true
            }
            Err(_) => {
                self.available.store(false, Ordering::Release);
                self.retry_at = Instant::now() + self.retry_delay;
                self.retry_delay = self
                    .retry_delay
                    .saturating_mul(self.limits.retry_multiplier)
                    .min(Duration::from_millis(self.limits.retry_max_ms));
                if let Ok(reopened) = open_connection(&self.limits, &self.path) {
                    if let Ok(counts) = load_context_counts(&reopened) {
                        self.context_counts = counts;
                    }
                    self.connection = reopened;
                }
                false
            }
        }
    }

    fn recv_next(&mut self, receiver: &mpsc::Receiver<WriterMessage>) -> NextMessage {
        if let Some(message) = self.deferred_message.take() {
            return NextMessage::Message(message);
        }
        if self.pending.is_empty() {
            return match receiver.recv() {
                Ok(message) => NextMessage::Message(message),
                Err(_) => NextMessage::Disconnected,
            };
        }
        let timeout = self.retry_at.saturating_duration_since(Instant::now());
        match receiver.recv_timeout(timeout) {
            Ok(message) => NextMessage::Message(message),
            Err(mpsc::RecvTimeoutError::Timeout) => NextMessage::RetryDue,
            Err(mpsc::RecvTimeoutError::Disconnected) => NextMessage::Disconnected,
        }
    }

    fn handle_message(
        &mut self,
        message: WriterMessage,
        receiver: &mpsc::Receiver<WriterMessage>,
    ) -> bool {
        match message {
            WriterMessage::Event(event) => self.handle_event_batch(event, receiver),
            WriterMessage::Flush(ack) => {
                let _ = ack.send(require_idle(self.pending.is_empty()));
            }
            WriterMessage::Export(ack) => {
                let result = require_idle(self.pending.is_empty())
                    .and_then(|()| export_overlay(&self.overlay));
                let _ = ack.send(result);
            }
            #[cfg(test)]
            WriterMessage::Overlay(ack) => {
                let _ = ack.send(self.overlay.clone());
            }
            WriterMessage::Page {
                layer,
                offset,
                page_size,
                ack,
            } => {
                let result = require_idle(self.pending.is_empty()).and_then(|()| {
                    read_dictionary_page(&self.connection, layer, offset, page_size)
                });
                let _ = ack.send(result);
            }
            WriterMessage::Delete {
                layer,
                code,
                text,
                ack,
            } => {
                let result = self.apply_idle_mutation(
                    |connection| delete_dictionary_entry(connection, layer, &code, &text),
                    |overlay| overlay.remove_entry(layer, &code, &text),
                );
                let _ = ack.send(result);
            }
            WriterMessage::Clear { scope, ack } => {
                let result = self.apply_idle_mutation(
                    |connection| clear_user_rows(connection, scope),
                    |overlay| match scope {
                        UserDictionaryClearScope::Frequency => overlay.clear_frequency(),
                        UserDictionaryClearScope::Permanent => overlay.permanent_entries.clear(),
                        UserDictionaryClearScope::All => overlay.clear(),
                    },
                );
                let _ = ack.send(result);
            }
            WriterMessage::Replace { export, ack } => {
                let result = require_idle(self.pending.is_empty()).and_then(|()| {
                    replace_data(&mut self.connection, &export)?;
                    self.overlay = overlay_from_export(export, self.limits);
                    self.context_counts = ContextCounts::from_overlay(&self.overlay);
                    publish_context_snapshot(&self.overlay, &self.context_snapshot);
                    Ok(())
                });
                let _ = ack.send(result);
            }
            WriterMessage::Merge { export, ack } => {
                let _ = ack.send(self.handle_merge(export));
            }
            WriterMessage::Shutdown => return false,
        }
        true
    }

    fn handle_event_batch(
        &mut self,
        first: LearningEvent,
        receiver: &mpsc::Receiver<WriterMessage>,
    ) {
        let mut events = Vec::with_capacity(self.limits.event_publication_batch);
        events.push(first);
        while events.len() < self.limits.event_publication_batch {
            match receiver.try_recv() {
                Ok(WriterMessage::Event(event)) => events.push(event),
                Ok(message) => {
                    self.deferred_message = Some(message);
                    break;
                }
                Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => break,
            }
        }
        for event in &events {
            self.overlay.increment(event);
        }
        publish_event_batch(&self.overlay, &self.context_snapshot, &events);
        self.pending.extend(events);
    }

    fn apply_idle_mutation(
        &mut self,
        write_db: impl FnOnce(&mut Connection) -> Result<(), YivacyError>,
        update_overlay: impl FnOnce(&mut UserOverlay),
    ) -> Result<(), YivacyError> {
        require_idle(self.pending.is_empty())?;
        write_db(&mut self.connection)?;
        update_overlay(&mut self.overlay);
        self.context_counts = ContextCounts::from_overlay(&self.overlay);
        publish_context_snapshot(&self.overlay, &self.context_snapshot);
        Ok(())
    }

    fn handle_merge(
        &mut self,
        export: UserDataExport,
    ) -> Result<super::UserDataMergeReport, YivacyError> {
        require_idle(self.pending.is_empty())?;
        let (merged, report) = super::merge::prepare_merge(&self.overlay, export)?;
        // Allocate both publications before committing SQLite.
        let snapshot = Arc::new(merged.context_snapshot());
        merge_data(&mut self.connection, &self.overlay, &merged)?;
        let previous = std::mem::replace(&mut self.overlay, merged);
        self.context_counts = ContextCounts::from_overlay(&self.overlay);
        let previous_context = publish_snapshot(&self.context_snapshot, snapshot);
        drop(previous);
        drop(previous_context);
        Ok(report)
    }
}

pub(super) fn writer_loop(
    path: PathBuf,
    limits: StoreLimits,
    receiver: mpsc::Receiver<WriterMessage>,
    ready_sender: SyncSender<Result<(), YivacyError>>,
    context_snapshot: PublishedContextSnapshot,
    stats: Arc<QueueCounters>,
    available: Arc<std::sync::atomic::AtomicBool>,
) {
    let (connection, overlay) = match open_connection(&limits, &path).and_then(|connection| {
        load_overlay(&connection, limits).map(|overlay| (connection, overlay))
    }) {
        Ok(pair) => {
            available.store(true, Ordering::Release);
            pair
        }
        Err(error) => {
            let _ = ready_sender.send(Err(error));
            return;
        }
    };
    let retry_delay = Duration::from_millis(limits.retry_initial_ms);
    let context_counts = ContextCounts::from_overlay(&overlay);
    let mut worker = WriterWorker {
        path,
        limits,
        connection,
        overlay,
        context_counts,
        context_snapshot,
        stats,
        available,
        pending: VecDeque::new(),
        retry_delay,
        retry_at: Instant::now(),
        deferred_message: None,
    };
    publish_context_snapshot(&worker.overlay, &worker.context_snapshot);
    let _ = ready_sender.send(Ok(()));
    loop {
        if worker.try_flush_batch() {
            continue;
        }
        let message = match worker.recv_next(&receiver) {
            NextMessage::Message(message) => message,
            NextMessage::RetryDue => continue,
            NextMessage::Disconnected => break,
        };
        if !worker.handle_message(message, &receiver) {
            break;
        }
    }
}

fn require_idle(pending_is_empty: bool) -> Result<(), YivacyError> {
    if pending_is_empty {
        Ok(())
    } else {
        Err(YivacyError::new(ErrorCode::Io))
    }
}

pub(super) fn publish_event_batch(
    overlay: &UserOverlay,
    published: &RwLock<Arc<UserContextSnapshot>>,
    events: &[LearningEvent],
) {
    let batch = PreparedDeltaBatch::from_events(events);
    if batch.is_empty() {
        return;
    }
    let previous = {
        let mut guard = published
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(snapshot_mut) = Arc::get_mut(&mut *guard) {
            snapshot_mut.apply_prepared_in_place(overlay, &batch);
            if snapshot_mut.delta_entries_len() >= DELTA_COMPACTION_THRESHOLD {
                drop(guard);
                let compacted = Arc::new(overlay.context_snapshot());
                Some(publish_snapshot(published, compacted))
            } else {
                None
            }
        } else {
            let current = Arc::clone(&*guard);
            drop(guard);
            let next = Arc::new(current.apply_prepared(overlay, &batch));
            Some(publish_snapshot(published, next))
        }
    };
    drop(previous);
}

fn publish_context_snapshot(overlay: &UserOverlay, published: &RwLock<Arc<UserContextSnapshot>>) {
    let previous = publish_snapshot(published, Arc::new(overlay.context_snapshot()));
    drop(previous);
}

/// Replaces the published snapshot and hands the previous one back so the
/// caller can drop it after the lock is released.
fn publish_snapshot(
    published: &RwLock<Arc<UserContextSnapshot>>,
    snapshot: Arc<UserContextSnapshot>,
) -> Arc<UserContextSnapshot> {
    let mut published = published
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::mem::replace(&mut *published, snapshot)
}

fn export_overlay(overlay: &UserOverlay) -> Result<Vec<u8>, YivacyError> {
    let export = UserDataExport {
        entries: overlay.to_entries(),
        context_unigrams: overlay.to_context_unigrams(),
        context_bigrams: overlay.to_context_bigrams(),
    };
    serde_json::to_vec_pretty(&export).map_err(|_| YivacyError::new(ErrorCode::Internal))
}

pub(super) fn enqueue_learning_event(
    sender: &SyncSender<WriterMessage>,
    stats: &QueueCounters,
    event: LearningEvent,
) -> bool {
    if !valid_entry(&event.code, &event.text) {
        return false;
    }
    if stats
        .pending
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |pending| {
            (pending < stats.limit).then_some(pending + 1)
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
