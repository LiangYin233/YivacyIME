//! Bounded event admission and the single SQLite writer loop.

use super::context::{PublishedContextSnapshot, UserContextSnapshot};
use super::data::{
    valid_entry, UserDataExport, UserDictionaryClearScope, UserDictionaryLayer, UserDictionaryPage,
};
use super::learning_store::QueueCounters;
use super::overlay::UserOverlay;
use super::storage::{
    clear_user_rows, delete_dictionary_entry, merge_data, open_connection, overlay_from_export,
    read_dictionary_page, replace_data, write_event,
};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use yivacy_types::{ErrorCode, LearningEvent, YivacyError};

#[cfg(test)]
pub(super) const MAX_EVENT_PUBLICATION_BATCH: usize = 128;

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

pub(super) fn writer_loop(
    path: PathBuf,
    receiver: mpsc::Receiver<WriterMessage>,
    ready_sender: SyncSender<Result<(), YivacyError>>,
    mut overlay: UserOverlay,
    context_snapshot: PublishedContextSnapshot,
    stats: Arc<QueueCounters>,
    available: Arc<std::sync::atomic::AtomicBool>,
) {
    let parameters = Arc::clone(&overlay.parameters);
    let mut connection = match open_connection(&parameters, &path) {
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
    let mut retry_delay = Duration::from_millis(parameters.retry_initial_ms);
    let mut retry_at = Instant::now();
    let mut deferred_message = None;
    publish_context_snapshot(&overlay, &context_snapshot);
    let _ = ready_sender.send(Ok(()));
    loop {
        if let Some((event, sequence)) = pending.front() {
            if Instant::now() >= retry_at {
                match write_event(&parameters, &mut connection, event, *sequence) {
                    Ok(()) => {
                        pending.pop_front();
                        available.store(true, Ordering::Release);
                        stats.persisted.fetch_add(1, Ordering::Relaxed);
                        stats.pending.fetch_sub(1, Ordering::AcqRel);
                        retry_delay = Duration::from_millis(parameters.retry_initial_ms);
                        retry_at = Instant::now();
                        continue;
                    }
                    Err(_) => {
                        available.store(false, Ordering::Release);
                        retry_at = Instant::now() + retry_delay;
                        retry_delay = retry_delay
                            .saturating_mul(parameters.retry_multiplier)
                            .min(Duration::from_millis(parameters.retry_max_ms));
                        if let Ok(reopened) = open_connection(&parameters, &path) {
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
                let mut events = Vec::with_capacity(parameters.event_publication_batch);
                events.push(event);
                while events.len() < parameters.event_publication_batch {
                    match receiver.try_recv() {
                        Ok(WriterMessage::Event(event)) => events.push(event),
                        Ok(message) => {
                            deferred_message = Some(message);
                            break;
                        }
                        Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => break,
                    }
                }
                for event in events {
                    overlay.increment(&event);
                    pending.push_back((event, overlay.event_sequence));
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
            WriterMessage::Export(ack) => {
                let result = if pending.is_empty() {
                    export_overlay(&overlay)
                } else {
                    Err(YivacyError::new(ErrorCode::Io))
                };
                let _ = ack.send(result);
            }
            #[cfg(test)]
            WriterMessage::Overlay(ack) => {
                let _ = ack.send(overlay.clone());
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
                    overlay.remove_entry(layer, &code, &text);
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
                    match scope {
                        UserDictionaryClearScope::Frequency => overlay.clear_frequency(),
                        UserDictionaryClearScope::Permanent => overlay.permanent_entries.clear(),
                        UserDictionaryClearScope::All => overlay.clear(),
                    }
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
                    overlay = overlay_from_export(&export, Arc::clone(&parameters));
                    publish_context_snapshot(&overlay, &context_snapshot);
                }
                let _ = ack.send(result);
            }
            WriterMessage::Merge { export, ack } => {
                let result = (|| {
                    if !pending.is_empty() {
                        return Err(YivacyError::new(ErrorCode::Io));
                    }
                    let local = overlay.clone();
                    let (merged, report) = super::merge::prepare_merge(&local, export)?;
                    // Allocate both publications before committing SQLite.
                    let snapshot = Arc::new(merged.context_snapshot());
                    merge_data(&mut connection, &local, &merged)?;
                    let previous = std::mem::replace(&mut overlay, merged);
                    let previous_context = publish_snapshot(&context_snapshot, snapshot);
                    drop(previous);
                    drop(previous_context);
                    Ok(report)
                })();
                let _ = ack.send(result);
            }
            WriterMessage::Shutdown => break,
        }
    }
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
        event_sequence: overlay.event_sequence,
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
