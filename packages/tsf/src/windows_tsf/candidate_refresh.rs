//! Background candidate queries, cancellation, and completion delivery.

use super::super::engine_client::{EngineClient, EngineClientError, EngineRequestHandle};
use super::super::notify::ThreadWaker;
use super::{spawn_background_task, tsf_debug};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use yivacy_ipc::engine::{EngineResponse, SessionView, UpdateResponse};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum RefreshFlight {
    #[default]
    Idle,
    Pending(u64),
    Running {
        running_id: u64,
        current: bool,
    },
    RunningWithPending {
        running_id: u64,
        pending_id: u64,
    },
}

/// Coalesces refresh targets while retaining ownership of a running worker.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct CandidateRefresh {
    next_id: u64,
    flight: RefreshFlight,
}

impl CandidateRefresh {
    pub(super) fn schedule(&mut self) {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.flight = match self.flight {
            RefreshFlight::Idle | RefreshFlight::Pending(_) => RefreshFlight::Pending(id),
            RefreshFlight::Running { running_id, .. }
            | RefreshFlight::RunningWithPending { running_id, .. } => {
                RefreshFlight::RunningWithPending {
                    running_id,
                    pending_id: id,
                }
            }
        };
    }

    pub(super) fn cancel(&mut self) {
        self.flight = match self.flight {
            RefreshFlight::Idle | RefreshFlight::Pending(_) => RefreshFlight::Idle,
            RefreshFlight::Running { running_id, .. }
            | RefreshFlight::RunningWithPending { running_id, .. } => RefreshFlight::Running {
                running_id,
                current: false,
            },
        };
    }

    pub(super) fn pending(&self) -> bool {
        matches!(
            self.flight,
            RefreshFlight::Pending(_)
                | RefreshFlight::Running { current: true, .. }
                | RefreshFlight::RunningWithPending { .. }
        )
    }

    pub(super) fn start(&mut self) -> Option<u64> {
        let RefreshFlight::Pending(id) = self.flight else {
            return None;
        };
        self.flight = RefreshFlight::Running {
            running_id: id,
            current: true,
        };
        Some(id)
    }

    pub(super) fn complete(&mut self, id: u64) -> bool {
        match self.flight {
            RefreshFlight::Running { running_id, .. } if running_id == id => {
                self.flight = RefreshFlight::Idle;
                true
            }
            RefreshFlight::RunningWithPending {
                running_id,
                pending_id,
            } if running_id == id => {
                self.flight = RefreshFlight::Pending(pending_id);
                true
            }
            _ => false,
        }
    }

    pub(super) fn running(&self) -> Option<u64> {
        match self.flight {
            RefreshFlight::Running { running_id, .. }
            | RefreshFlight::RunningWithPending { running_id, .. } => Some(running_id),
            RefreshFlight::Idle | RefreshFlight::Pending(_) => None,
        }
    }

    pub(super) fn matches(&self, id: u64) -> bool {
        match self.flight {
            RefreshFlight::Pending(pending_id)
            | RefreshFlight::RunningWithPending { pending_id, .. } => pending_id == id,
            RefreshFlight::Running {
                running_id,
                current,
            } => current && running_id == id,
            RefreshFlight::Idle => false,
        }
    }

    fn is_result_current(
        &self,
        key: usize,
        target: &RefreshTarget,
        attached: bool,
        current_key: usize,
        view: Option<&SessionView>,
    ) -> bool {
        attached
            && key == current_key
            && self.matches(target.id)
            && view.is_some_and(|view| {
                view.composing
                    && view.preedit_utf16 == target.preedit_utf16
                    && view.cursor_utf16 == target.cursor_utf16
            })
    }
}

#[derive(Clone)]
struct RefreshTarget {
    id: u64,
    preedit_utf16: Vec<u16>,
    cursor_utf16: u32,
}

pub(super) struct RefreshStartTarget {
    pub(super) key: usize,
    pub(super) preedit_utf16: Vec<u16>,
    pub(super) cursor_utf16: u32,
}

pub(super) struct RefreshCompletion {
    pub(super) key: usize,
    refresh: RefreshTarget,
    pub(super) result: Option<Result<EngineResponse, EngineClientError>>,
    pub(super) finished: bool,
}

impl RefreshCompletion {
    pub(super) fn id(&self) -> u64 {
        self.refresh.id
    }

    pub(super) fn preedit_utf16_len(&self) -> usize {
        self.refresh.preedit_utf16.len()
    }

    #[cfg(test)]
    pub(super) fn for_test(key: usize, id: u64, finished: bool) -> Self {
        Self {
            key,
            refresh: RefreshTarget {
                id,
                preedit_utf16: vec![115],
                cursor_utf16: 1,
            },
            result: None,
            finished,
        }
    }
}

#[derive(Default)]
pub(super) struct RefreshMailbox {
    completions: VecDeque<RefreshCompletion>,
    waker: Option<ThreadWaker>,
}

impl RefreshMailbox {
    fn publish(mailbox: &Mutex<Self>, completion: RefreshCompletion) {
        let waker = if let Ok(mut mailbox) = mailbox.lock() {
            mailbox.completions.push_back(completion);
            mailbox.waker
        } else {
            return;
        };
        if let Some(waker) = waker {
            let _ = waker.wake();
        }
    }
}

struct RefreshWorkerTask {
    key: usize,
    refresh: RefreshTarget,
    handle: EngineRequestHandle,
    cancellation: Arc<AtomicBool>,
    mailbox: Arc<Mutex<RefreshMailbox>>,
}

impl RefreshWorkerTask {
    fn run(self) {
        let Self {
            key,
            refresh,
            handle,
            cancellation,
            mailbox,
        } = self;
        let result = (!cancellation.load(Ordering::Acquire)).then(|| {
            handle.query_candidates_with_preview(refresh.id, |view| {
                if !cancellation.load(Ordering::Acquire) {
                    RefreshMailbox::publish(
                        &mailbox,
                        RefreshCompletion {
                            key,
                            refresh: refresh.clone(),
                            result: Some(Ok(EngineResponse::Update(UpdateResponse { view }))),
                            finished: false,
                        },
                    );
                }
            })
        });
        RefreshMailbox::publish(
            &mailbox,
            RefreshCompletion {
                key,
                refresh,
                result,
                finished: true,
            },
        );
    }
}

/// Coordinates background candidate refresh scheduling, cancellation, and result delivery.
#[derive(Default)]
pub(super) struct CandidateRefreshCoordinator {
    scheduler: Cell<CandidateRefresh>,
    cancellation: RefCell<Option<Arc<AtomicBool>>>,
    mailbox: Arc<Mutex<RefreshMailbox>>,
    worker_tx: RefCell<Option<Sender<RefreshWorkerTask>>>,
}

impl CandidateRefreshCoordinator {
    pub(super) fn set_waker(&self, waker: Option<ThreadWaker>) -> bool {
        if waker.is_none() {
            self.worker_tx.borrow_mut().take();
        }
        if let Ok(mut mailbox) = self.mailbox.lock() {
            mailbox.waker = waker;
            waker.is_some() && !mailbox.completions.is_empty()
        } else {
            false
        }
    }

    pub(super) fn is_result_current(
        &self,
        completion: &RefreshCompletion,
        attached: bool,
        current_key: usize,
        view: Option<&SessionView>,
    ) -> bool {
        self.scheduler.get().is_result_current(
            completion.key,
            &completion.refresh,
            attached,
            current_key,
            view,
        )
    }

    pub(super) fn cancel(&self, engine: Option<&EngineClient>) {
        let mut refresh = self.scheduler.get();
        refresh.cancel();
        self.scheduler.set(refresh);
        self.cancel_inflight(engine);
    }

    pub(super) fn schedule(
        &self,
        force_reschedule: bool,
        cancel_inflight: bool,
        engine: Option<&EngineClient>,
    ) {
        let mut refresh = self.scheduler.get();
        if force_reschedule || !refresh.pending() {
            refresh.schedule();
        }
        self.scheduler.set(refresh);
        if cancel_inflight {
            self.cancel_inflight(engine);
        }
    }

    pub(super) fn start_pending(
        &self,
        target: Option<RefreshStartTarget>,
        engine: Option<&EngineClient>,
    ) -> Result<(), &'static str> {
        let mut refresh_state = self.scheduler.get();
        if refresh_state.running().is_some() || !refresh_state.pending() {
            return Ok(());
        }
        let Some(target) = target else {
            self.cancel(engine);
            return Ok(());
        };
        let Some(handle) = engine.map(EngineClient::request_handle) else {
            return Err("candidate_refresh_client_missing");
        };
        let Some(refresh_id) = refresh_state.start() else {
            return Ok(());
        };
        self.scheduler.set(refresh_state);
        let refresh = RefreshTarget {
            id: refresh_id,
            preedit_utf16: target.preedit_utf16,
            cursor_utf16: target.cursor_utf16,
        };
        let key = target.key;
        tsf_debug(&format!(
            "candidate refresh started refresh_id={refresh_id} context={key:#x} preedit_utf16_len={}",
            refresh.preedit_utf16.len()
        ));
        let cancellation = Arc::new(AtomicBool::new(false));
        self.cancellation.replace(Some(Arc::clone(&cancellation)));
        let task = RefreshWorkerTask {
            key,
            refresh,
            handle,
            cancellation,
            mailbox: Arc::clone(&self.mailbox),
        };
        if let Err(error) = self.submit_worker_task(task) {
            tsf_debug(&format!(
                "candidate refresh worker failed to start: {error}"
            ));
            self.finish(refresh_id);
            return Err("candidate_refresh_worker_failed");
        }
        Ok(())
    }

    fn submit_worker_task(&self, mut task: RefreshWorkerTask) -> std::io::Result<()> {
        let mut slot = self.worker_tx.borrow_mut();
        if let Some(tx) = slot.as_ref() {
            match tx.send(task) {
                Ok(()) => return Ok(()),
                Err(mpsc::SendError(unsent)) => {
                    task = unsent;
                    *slot = None;
                }
            }
        }
        let (tx, rx) = mpsc::channel::<RefreshWorkerTask>();
        spawn_background_task("yivacy-candidate-refresh", move || {
            while let Ok(task) = rx.recv() {
                task.run();
            }
        })?;
        tx.send(task).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "candidate refresh worker exited before receiving task",
            )
        })?;
        *slot = Some(tx);
        Ok(())
    }

    pub(super) fn drain(&self, mut on_completion: impl FnMut(RefreshCompletion)) {
        while let Some(completion) = self.pop_current() {
            let id = completion.refresh.id;
            let finished = completion.finished;
            on_completion(completion);
            if finished {
                self.finish(id);
            }
        }
    }

    pub(super) fn discard(&self) {
        while let Some(completion) = self.pop_current() {
            if completion.finished {
                self.finish(completion.refresh.id);
            }
        }
    }

    fn cancel_inflight(&self, engine: Option<&EngineClient>) {
        if let Some(cancellation) = self.cancellation.borrow().as_ref() {
            cancellation.store(true, Ordering::Release);
        }
        if let Some(engine) = engine {
            engine.cancel_query();
        }
    }

    fn finish(&self, id: u64) {
        let mut state = self.scheduler.get();
        if state.complete(id) {
            self.scheduler.set(state);
            self.cancellation.borrow_mut().take();
        }
    }

    fn pop_current(&self) -> Option<RefreshCompletion> {
        loop {
            let (completion, superseded_preview) = {
                let mut mailbox = self.mailbox.lock().ok()?;
                let completion = mailbox.completions.pop_front()?;
                let superseded_preview = !completion.finished
                    && mailbox
                        .completions
                        .iter()
                        .any(|later| later.refresh.id == completion.refresh.id && later.finished);
                (completion, superseded_preview)
            };
            if superseded_preview {
                continue;
            }
            if self.scheduler.get().matches(completion.refresh.id) {
                return Some(completion);
            }
            // Cancellation can leave an obsolete preview ahead of a newer
            // completion. Drop stale entries and release their worker token
            // when the terminal entry arrives, then continue draining.
            if completion.finished {
                self.finish(completion.refresh.id);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn scheduler(&self) -> CandidateRefresh {
        self.scheduler.get()
    }

    #[cfg(test)]
    pub(super) fn set_scheduler(&self, scheduler: CandidateRefresh) {
        self.scheduler.set(scheduler);
    }

    #[cfg(test)]
    pub(super) fn mailbox(&self) -> &Arc<Mutex<RefreshMailbox>> {
        &self.mailbox
    }

    #[cfg(test)]
    pub(super) fn set_cancellation(&self, token: Option<Arc<AtomicBool>>) {
        self.cancellation.replace(token);
    }

    #[cfg(test)]
    pub(super) fn cancellation(&self) -> Option<Arc<AtomicBool>> {
        self.cancellation.borrow().clone()
    }

    #[cfg(test)]
    pub(super) fn publish_test_completion(mailbox: &Mutex<RefreshMailbox>, key: usize, id: u64) {
        RefreshMailbox::publish(mailbox, RefreshCompletion::for_test(key, id, true));
    }

    #[cfg(test)]
    pub(super) fn push_test_completion(&self, key: usize, id: u64) {
        if let Ok(mut mailbox) = self.mailbox.lock() {
            mailbox
                .completions
                .push_back(RefreshCompletion::for_test(key, id, true));
        }
    }

    #[cfg(test)]
    pub(super) fn clear_mailbox_for_test(&self) {
        if let Ok(mut mailbox) = self.mailbox.lock() {
            mailbox.completions.clear();
        }
    }

    #[cfg(test)]
    pub(super) fn pop_current_for_test(&self) -> Option<RefreshCompletion> {
        self.pop_current()
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(candidate_refresh);
}
