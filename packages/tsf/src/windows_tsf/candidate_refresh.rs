//! Background candidate queries, cancellation, and completion delivery.

use super::super::bridge::CandidateRefresh;
use super::super::engine_client::EngineClient;
use super::super::engine_client::EngineClientError;
use super::super::notify::ThreadWaker;
use super::{tsf_debug, SharedState};
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
use std::thread;
use yivacy_ipc::engine::EngineResponse;
use yivacy_ipc::engine::SessionView;

#[derive(Clone)]
pub(super) struct RefreshTarget {
    pub(super) id: u64,
    pub(super) preedit_utf16: Vec<u16>,
    pub(super) cursor_utf16: u32,
}

pub(super) struct RefreshCompletion {
    pub(super) key: usize,
    pub(super) refresh: RefreshTarget,
    pub(super) result: Option<Result<EngineResponse, EngineClientError>>,
    pub(super) finished: bool,
}

#[derive(Default)]
pub(super) struct RefreshMailbox {
    pub(super) completion: Option<RefreshCompletion>,
    pub(super) waker: Option<ThreadWaker>,
}

pub(super) fn publish_refresh_completion(
    mailbox: &Mutex<RefreshMailbox>,
    completion: RefreshCompletion,
) {
    let waker = if let Ok(mut mailbox) = mailbox.lock() {
        mailbox.completion = Some(completion);
        mailbox.waker
    } else {
        return;
    };
    if let Some(waker) = waker {
        let _ = waker.wake();
    }
}

pub(super) fn refresh_result_is_current(
    key: usize,
    refresh: &RefreshTarget,
    attached: bool,
    current_key: usize,
    refresh_state: &CandidateRefresh,
    view: Option<&SessionView>,
) -> bool {
    attached
        && key == current_key
        && refresh_state.matches(refresh.id)
        && view.is_some_and(|view| {
            view.composing
                && view.preedit_utf16 == refresh.preedit_utf16
                && view.cursor_utf16 == refresh.cursor_utf16
        })
}

impl SharedState {
    pub(super) fn clear_candidate_refresh(&self) {
        self.pending_confirmation.borrow_mut().take();
        let mut refresh = self.candidate_refresh.get();
        refresh.cancel();
        self.candidate_refresh.set(refresh);
        if let Some(cancellation) = self.refresh_cancellation.borrow().as_ref() {
            cancellation.store(true, Ordering::Release);
        }
        if let Some(engine) = self.engine.borrow().as_ref() {
            engine.cancel_query();
        }
    }

    pub(super) fn cancel_candidate_refresh(&self, key: usize) {
        if self
            .active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.key == key)
        {
            self.clear_candidate_refresh();
        }
    }

    pub(super) fn start_candidate_refresh(&self) {
        let mut refresh_state = self.candidate_refresh.get();
        if refresh_state.running().is_some() || !refresh_state.pending() {
            return;
        }
        let target = {
            let active = self.active_context.borrow();
            active.as_ref().and_then(|state| {
                let view = state.view.as_ref()?;
                (state.attached && view.composing && !view.candidates_selectable).then_some((
                    state.key,
                    view.preedit_utf16.clone(),
                    view.cursor_utf16,
                ))
            })
        };
        let Some((key, preedit_utf16, cursor_utf16)) = target else {
            self.clear_candidate_refresh();
            return;
        };
        let handle = self
            .engine
            .borrow()
            .as_ref()
            .map(EngineClient::request_handle);
        let Some(handle) = handle else {
            self.degrade_all("candidate_refresh_client_missing", false);
            return;
        };
        let Some(refresh_id) = refresh_state.start() else {
            return;
        };
        self.candidate_refresh.set(refresh_state);
        let refresh = RefreshTarget {
            id: refresh_id,
            preedit_utf16,
            cursor_utf16,
        };
        tsf_debug(&format!(
            "candidate refresh started refresh_id={refresh_id} context={key:#x} preedit_utf16_len={}",
            refresh.preedit_utf16.len()
        ));
        let cancellation = Arc::new(AtomicBool::new(false));
        self.refresh_cancellation
            .replace(Some(Arc::clone(&cancellation)));
        let mailbox = Arc::clone(&self.refresh_mailbox);
        let spawned = thread::Builder::new()
            .name("yivacy-candidate-refresh".to_owned())
            .spawn(move || {
                let result = (!cancellation.load(Ordering::Acquire)).then(|| {
                    handle.query_candidates_with_preview(refresh.id, |view| {
                        if !cancellation.load(Ordering::Acquire) {
                            publish_refresh_completion(
                                &mailbox,
                                RefreshCompletion {
                                    key,
                                    refresh: refresh.clone(),
                                    result: Some(Ok(EngineResponse::Update(
                                        yivacy_ipc::engine::UpdateResponse { view },
                                    ))),
                                    finished: false,
                                },
                            );
                        }
                    })
                });
                publish_refresh_completion(
                    &mailbox,
                    RefreshCompletion {
                        key,
                        refresh,
                        result,
                        finished: true,
                    },
                );
            });
        if let Err(error) = spawned {
            tsf_debug(&format!(
                "candidate refresh worker failed to start: {error}"
            ));
            refresh_state.complete(refresh_id);
            self.candidate_refresh.set(refresh_state);
            self.refresh_cancellation.borrow_mut().take();
            self.degrade_all("candidate_refresh_worker_failed", false);
        }
    }

    pub(super) fn take_refresh_completion(&self) -> Option<RefreshCompletion> {
        let completion = self.refresh_mailbox.lock().ok()?.completion.take()?;
        let mut refresh_state = self.candidate_refresh.get();
        if completion.finished {
            if !refresh_state.complete(completion.refresh.id) {
                return None;
            }
            self.candidate_refresh.set(refresh_state);
            self.refresh_cancellation.borrow_mut().take();
        } else if !refresh_state.matches(completion.refresh.id) {
            return None;
        }
        Some(completion)
    }

    pub(super) fn apply_refresh_completion(&self) {
        let Some(completion) = self.take_refresh_completion() else {
            return;
        };
        let mut refresh_state = self.candidate_refresh.get();
        let current = self.active_context.borrow().as_ref().is_some_and(|state| {
            refresh_result_is_current(
                completion.key,
                &completion.refresh,
                state.attached,
                state.key,
                &refresh_state,
                state.view.as_ref(),
            )
        });
        if !current {
            tsf_debug(&format!(
                    "candidate refresh completion discarded as stale refresh_id={} context={:#x} preedit_utf16_len={}",
                    completion.refresh.id,
                    completion.key,
                    completion.refresh.preedit_utf16.len()
                ));
            return;
        }
        if completion.finished {
            refresh_state.cancel();
            self.candidate_refresh.set(refresh_state);
        }
        match completion.result {
            Some(Ok(EngineResponse::Update(update))) if update.view.candidates_selectable => {
                tsf_debug(&format!(
                        "candidate refresh completed refresh_id={} context={:#x} composing={} selectable={} candidates={} preedit_utf16_len={}",
                        completion.refresh.id,
                        completion.key,
                        update.view.composing,
                        update.view.candidates_selectable,
                        update.view.candidates.len(),
                        update.view.preedit_utf16.len()
                    ));
                let view = update.view;
                let appended = {
                    let mut active = self.active_context.borrow_mut();
                    active
                        .as_mut()
                        .filter(|state| state.key == completion.key)
                        .and_then(|state| {
                            let previous = state.view.as_ref()?;
                            let previous_len = previous.candidates.len();
                            let extends = previous.candidates_selectable
                                && previous_len > 0
                                && view.candidates.starts_with(&previous.candidates);
                            extends.then(|| {
                                let suffix = view.candidates[previous_len..].to_vec();
                                state.view = Some(view.clone());
                                suffix
                            })
                        })
                };
                if let Some(appended) = appended {
                    if !appended.is_empty() {
                        self.append_candidate_ui(appended);
                    }
                } else {
                    let _ = self.apply_view_with_query(completion.key, view, !completion.finished);
                }
            }
            Some(Ok(EngineResponse::Update(update))) => {
                tsf_debug(&format!(
                        "candidate refresh returned nonselectable view refresh_id={} context={:#x} composing={} candidates={} preedit_utf16_len={}",
                        completion.refresh.id,
                        completion.key,
                        update.view.composing,
                        update.view.candidates.len(),
                        update.view.preedit_utf16.len()
                    ));
            }
            Some(Ok(EngineResponse::Error(error))) => {
                tsf_debug(&format!(
                    "candidate refresh rejected refresh_id={} context={:#x} code={}",
                    completion.refresh.id, completion.key, error.code
                ));
                self.degrade_all("candidate_refresh_rejected", false);
            }
            Some(Ok(_)) => {
                tsf_debug(&format!(
                    "candidate refresh returned unexpected response refresh_id={} context={:#x}",
                    completion.refresh.id, completion.key
                ));
                self.degrade_all("candidate_refresh_unexpected_response", false);
            }
            Some(Err(error)) => {
                tsf_debug(&format!(
                    "candidate refresh failed refresh_id={} context={:#x}: {error}",
                    completion.refresh.id, completion.key
                ));
                self.degrade_all("candidate_refresh_transport_failed", false);
            }
            None => {}
        }
    }
}
