//! Bounded event admission and the single SQLite writer loop.

use super::learning_store::QueueCounters;
use super::overlay::{EventMutation, PublishedIndex, UserOverlay};
use super::policy::{StoreLimits, is_admissible_event};
use super::storage::{load_overlay, open_connection, write_mutations};
use rusqlite::Connection;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use yivacy_types::{ErrorCode, LearningEvent, YivacyError};

pub(super) struct WriterSync<'a> {
    pub(super) connection: &'a mut Connection,
    pub(super) limits: StoreLimits,
    pub(super) published: &'a PublishedIndex,
}

pub(super) type SyncTask = Box<dyn FnOnce(Result<WriterSync<'_>, YivacyError>) + Send>;

pub(super) enum WriterMessage {
    Event(LearningEvent),
    Sync(SyncTask),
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
    published: PublishedIndex,
    stats: Arc<QueueCounters>,
    available: Arc<std::sync::atomic::AtomicBool>,
    pending: VecDeque<EventMutation>,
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
        match write_mutations(&mut self.connection, &self.limits, batch) {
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
        let mutations = publish_event_batch(&self.published, &events);
        debug_assert_eq!(mutations.len(), events.len());
        self.pending.extend(mutations);
    }
}

pub(super) fn writer_loop(
    path: PathBuf,
    limits: StoreLimits,
    receiver: mpsc::Receiver<WriterMessage>,
    ready_sender: SyncSender<Result<(), YivacyError>>,
    published: PublishedIndex,
    stats: Arc<QueueCounters>,
    available: Arc<std::sync::atomic::AtomicBool>,
) {
    let connection = match open_connection(&limits, &path).and_then(|connection| {
        let overlay = load_overlay(&connection, limits)?;
        drop(replace_published(&published, Arc::new(overlay)));
        Ok(connection)
    }) {
        Ok(connection) => {
            available.store(true, Ordering::Release);
            connection
        }
        Err(error) => {
            let _ = ready_sender.send(Err(error));
            return;
        }
    };
    let mut worker = WriterWorker {
        path,
        limits,
        connection,
        published,
        stats,
        available,
        pending: VecDeque::new(),
        retry_delay: Duration::from_millis(limits.retry_initial_ms),
        retry_at: Instant::now(),
        deferred_message: None,
    };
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
        match message {
            WriterMessage::Event(event) => worker.handle_event_batch(event, &receiver),
            WriterMessage::Sync(task) => {
                if worker.pending.is_empty() {
                    task(Ok(WriterSync {
                        connection: &mut worker.connection,
                        limits: worker.limits,
                        published: &worker.published,
                    }));
                } else {
                    task(Err(YivacyError::new(ErrorCode::Io)));
                }
            }
            WriterMessage::Shutdown => break,
        }
    }
}

pub(super) fn mutate_published<R>(
    published: &RwLock<Arc<UserOverlay>>,
    mutate: impl FnOnce(&mut UserOverlay) -> R,
) -> R {
    let mut guard = published
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(index) = Arc::get_mut(&mut *guard) {
        return mutate(index);
    }
    let current = Arc::clone(&*guard);
    drop(guard);
    let mut next = (*current).clone();
    let result = mutate(&mut next);
    let previous = replace_published(published, Arc::new(next));
    drop(previous);
    result
}

pub(super) fn publish_event_batch(
    published: &RwLock<Arc<UserOverlay>>,
    events: &[LearningEvent],
) -> Vec<EventMutation> {
    mutate_published(published, |index| {
        let mut mutations = Vec::with_capacity(events.len());
        for event in events {
            if let Some(mutation) = index.apply_event(event) {
                mutations.push(mutation);
            }
        }
        mutations
    })
}

/// Replaces the published index and returns the previous snapshot so the
/// caller drops it outside the lock.
pub(super) fn replace_published(
    published: &RwLock<Arc<UserOverlay>>,
    next: Arc<UserOverlay>,
) -> Arc<UserOverlay> {
    let mut guard = published
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::mem::replace(&mut *guard, next)
}

pub(super) fn enqueue_learning_event(
    sender: &SyncSender<WriterMessage>,
    stats: &QueueCounters,
    event: LearningEvent,
) -> bool {
    if !is_admissible_event(&event) {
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
