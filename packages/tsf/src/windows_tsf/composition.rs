//! Engine views applied to the host document and composition teardown.

use super::super::engine_client::EngineClientError;
use super::candidate_presenter::CandidatePresentation;
use super::candidate_refresh::RefreshStartTarget;
use super::edit_session;
use super::{
    candidate_snapshot, ended_view, literal_commit_view, tsf_debug, tsf_error, SharedState,
    ViewApplyResult,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use windows::Win32::Foundation::RECT;
use yivacy_ipc::engine::{
    CandidateUpdateKind, EngineAction, EngineRequest, EngineResponse, InputRequest, SessionView,
    TeardownPolicy,
};
use yivacy_ipc::{CandidateAction, ScreenRect};

pub(super) enum EndSessionDisposition {
    None,
    TeardownCached,
    CancelComposition,
    ExplicitTeardown(SessionView),
}

fn screen_rect(rect: RECT) -> ScreenRect {
    ScreenRect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

fn teardown_update(view: &SessionView) -> SessionView {
    match view.teardown_policy {
        TeardownPolicy::CommitPreedit => {
            literal_commit_view(view.preedit_utf16.clone(), view.cursor_utf16)
        }
        TeardownPolicy::CancelComposition => ended_view(),
    }
}

fn same_text_update(left: &SessionView, right: &SessionView) -> bool {
    left.composing == right.composing
        && left.preedit_utf16 == right.preedit_utf16
        && left.cursor_utf16 == right.cursor_utf16
        && left.commit_utf16 == right.commit_utf16
        && left.end_composition == right.end_composition
}

/// Chooses the composition text to preserve if applying an engine view fails.
/// A committing update is authoritative; otherwise the incoming view describes
/// the live composition, while an ended update falls back to the cached one.
pub(super) fn failed_update_teardown(
    previous: Option<&SessionView>,
    mut incoming: SessionView,
) -> Option<SessionView> {
    if let Some(commit_utf16) = incoming.commit_utf16.take() {
        return Some(literal_commit_view(commit_utf16, incoming.cursor_utf16));
    }
    let view = if incoming.composing {
        &incoming
    } else {
        previous?
    };
    Some(teardown_update(view))
}

impl SharedState {
    /// Ends every live composition according to `disposition` and cleans up
    /// cached session, presenter, and refresh state.
    pub(super) fn end_session(
        &self,
        key: Option<usize>,
        disposition: EndSessionDisposition,
        clear_context: bool,
        reason: &'static str,
    ) {
        if key.is_some_and(|expected| !self.is_active_context(expected)) {
            return;
        }

        self.tap_release.set(None);
        self.prepared_key.set(None);

        let (cleared_state, target) = {
            let mut active = self.active_context.borrow_mut();
            let extracted = active.as_mut().map(|state| {
                let attached = state.attached;
                let view = state.view.take();
                state.attached = false;
                (
                    state.key,
                    attached,
                    view,
                    state._context.clone(),
                    Rc::clone(&state.composition),
                    Rc::clone(&state.anchor),
                    Rc::clone(&state.cursor_utf16),
                )
            });
            let cleared = if clear_context && extracted.is_some() {
                active.take()
            } else {
                None
            };
            (cleared, extracted)
        };
        drop(cleared_state);

        self.refresh.cancel(self.engine.borrow().as_ref());
        self.presenter.reset_navigation();
        self.presenter.drain_transport_queues();
        self.presenter.hide();
        if clear_context {
            self.presenter.set_active_context(None);
        }

        let Some((target_key, attached, cached_view, context, composition, anchor, cursor)) =
            target
        else {
            return;
        };

        let composing = cached_view.as_ref().is_some_and(|view| view.composing);
        let preedit_utf16_len = cached_view
            .as_ref()
            .map_or(0, |view| view.preedit_utf16.len());
        tsf_debug(&format!(
            "session ended reason={reason} context={target_key:#x} attached={attached} composing={composing} preedit_utf16_len={preedit_utf16_len} clear_context={clear_context}"
        ));

        let visible = self
            .presenter
            .present(CandidatePresentation::Replace(Arc::new(
                candidate_snapshot(&ended_view(), ScreenRect::default()),
            )));
        tsf_debug(&format!(
            "candidate view hidden reason={reason} context={target_key:#x} visible={visible}"
        ));

        if attached {
            if let Some(client) = self.engine.borrow().as_ref() {
                let _ = client.request(&EngineRequest::Detach);
            }
        }

        let has_composition = composition.borrow().composition.is_some();
        let teardown_view = match disposition {
            EndSessionDisposition::None => None,
            EndSessionDisposition::CancelComposition => {
                if has_composition {
                    if let Err(error) = edit_session::request_cancellation(
                        &context,
                        composition.clone(),
                        self.self_weak.clone(),
                        target_key,
                    ) {
                        tsf_error("disabled context composition cancellation", &error);
                    }
                }
                None
            }
            EndSessionDisposition::TeardownCached => cached_view
                .as_ref()
                .filter(|view| view.composing)
                .map(teardown_update),
            EndSessionDisposition::ExplicitTeardown(update) => Some(update),
        };
        if let Some(update) = teardown_view {
            let action = if update.commit_utf16.is_some() {
                "literal preedit commit"
            } else {
                "composition cancellation"
            };
            tsf_debug(&format!(
                "{action} reason={reason} context={target_key:#x} preedit_utf16_len={}",
                update.preedit_utf16.len()
            ));
            if let Err(error) = edit_session::request_update(edit_session::UpdateSession {
                context: &context,
                update: &update,
                composition,
                anchor,
                cursor,
                is_teardown: true,
                state: self.self_weak.clone(),
                context_key: target_key,
                force_async: true,
            }) {
                tsf_error("composition teardown edit session", &error);
            }
        }
    }

    pub(super) fn complete_async_edit(
        &self,
        key: usize,
        composition: &Rc<RefCell<super::CompositionSlot>>,
        generation: u64,
        update: &SessionView,
        anchor: windows::Win32::Foundation::RECT,
        succeeded: bool,
    ) {
        let Some(current) = ({
            let active = self.active_context.borrow();
            active
                .as_ref()
                .filter(|state| state.key == key && Rc::ptr_eq(&state.composition, composition))
                .filter(|_| composition.borrow().generation == generation)
                .and_then(|state| state.view.clone())
        }) else {
            return;
        };
        let same_update = same_text_update(&current, update);

        if succeeded {
            if same_update && current.composing {
                self.send_candidate_anchor_if_current(key, anchor);
            }
            return;
        }

        if !same_update {
            return;
        }

        let disposition = failed_update_teardown(Some(&current), update.clone()).map_or(
            EndSessionDisposition::None,
            EndSessionDisposition::ExplicitTeardown,
        );
        self.end_session(
            Some(key),
            disposition,
            false,
            "asynchronous_edit_session_failed",
        );
    }

    pub(super) fn store_view(
        &self,
        key: usize,
        mut view: SessionView,
        anchor: ScreenRect,
    ) -> Option<CandidatePresentation> {
        let mut active = self.active_context.borrow_mut();
        let state = active.as_mut().filter(|state| state.key == key)?;
        state.attached = true;
        let composing = view.composing;
        let selectable = view.candidates_selectable;
        let presentation = match view.candidate_update {
            CandidateUpdateKind::Keep => {
                let current = state
                    .view
                    .as_mut()
                    .expect("a Keep update follows the session's full Attach view");
                view.candidates = std::mem::take(&mut current.candidates);
                view.candidate_update = CandidateUpdateKind::Replace;
                CandidatePresentation::State {
                    composing,
                    selectable,
                    anchor,
                    appended: Vec::new(),
                }
            }
            CandidateUpdateKind::Append => {
                let current = state
                    .view
                    .as_mut()
                    .expect("an Append update follows a candidate Replace");
                let appended = std::mem::take(&mut view.candidates);
                view.candidates = std::mem::take(&mut current.candidates);
                if !appended.is_empty() {
                    view.candidates.extend(appended.iter().cloned());
                }
                view.candidate_update = CandidateUpdateKind::Replace;
                CandidatePresentation::State {
                    composing,
                    selectable,
                    anchor,
                    appended,
                }
            }
            CandidateUpdateKind::Replace => {
                CandidatePresentation::Replace(Arc::new(candidate_snapshot(&view, anchor)))
            }
        };
        state.view = Some(view);
        Some(presentation)
    }

    /// Applies one backend view to the host composition and the candidate window.
    pub(super) fn apply_view(&self, key: usize, view: SessionView) -> ViewApplyResult {
        self.apply_view_with_schedule(key, view, false, false)
    }

    pub(super) fn apply_view_with_query(
        &self,
        key: usize,
        view: SessionView,
        query_pending: bool,
    ) -> ViewApplyResult {
        self.apply_view_with_schedule(key, view, query_pending, true)
    }

    fn apply_view_with_schedule(
        &self,
        key: usize,
        view: SessionView,
        query_pending: bool,
        force_async: bool,
    ) -> ViewApplyResult {
        let prepared = {
            let active = self.active_context.borrow();
            let Some(state) = active.as_ref().filter(|state| state.key == key) else {
                return ViewApplyResult::StaleContext;
            };
            (
                state._context.clone(),
                Rc::clone(&state.composition),
                Rc::clone(&state.anchor),
                Rc::clone(&state.cursor_utf16),
                state.view.as_ref().is_none_or(|previous| {
                    previous.composing != view.composing
                        || previous.preedit_utf16 != view.preedit_utf16
                        || previous.cursor_utf16 != view.cursor_utf16
                }),
            )
        };
        let (context, composition, anchor, cursor, input_changed) = prepared;
        let needs_edit = input_changed || view.commit_utf16.is_some() || view.end_composition;
        let anchor = match if needs_edit {
            edit_session::request_update(edit_session::UpdateSession {
                context: &context,
                update: &view,
                composition,
                anchor,
                cursor,
                is_teardown: false,
                state: self.self_weak.clone(),
                context_key: key,
                force_async,
            })
        } else {
            Ok(*anchor.borrow())
        } {
            Ok(anchor) => anchor,
            Err(error) => {
                tsf_error("RequestEditSession", &error);
                tsf_debug(&format!(
                    "candidate view apply failed context={key:#x} composing={} selectable={} candidates={} preedit_utf16_len={} reason=request_edit_session_failed",
                    view.composing,
                    view.candidates_selectable,
                    view.candidates.len(),
                    view.preedit_utf16.len()
                ));
                let teardown = {
                    let active = self.active_context.borrow();
                    let previous = active
                        .as_ref()
                        .filter(|state| state.key == key)
                        .and_then(|state| state.view.as_ref());
                    failed_update_teardown(previous, view)
                };
                self.end_session(
                    Some(key),
                    teardown.map_or(
                        EndSessionDisposition::None,
                        EndSessionDisposition::ExplicitTeardown,
                    ),
                    false,
                    "request_edit_session_failed",
                );
                return ViewApplyResult::RequestEditSessionFailed;
            }
        };
        let anchor = screen_rect(anchor);
        let composing = view.composing;
        let preedit_utf16_len = view.preedit_utf16.len();
        let candidate_refresh_pending = composing && !view.candidates_selectable;
        let candidate_count = view.candidates.len();
        let selectable = view.candidates_selectable;
        let Some(presentation) = self.store_view(key, view, anchor) else {
            return ViewApplyResult::StaleContext;
        };
        if candidate_refresh_pending {
            self.refresh.schedule(
                input_changed,
                !query_pending && input_changed,
                self.engine.borrow().as_ref(),
            );
        } else if !query_pending {
            self.refresh.cancel(self.engine.borrow().as_ref());
        }
        let visible = self.presenter.present(presentation);
        tsf_debug(&format!(
            "candidate view update context={key:#x} visible={visible} composing={composing} selectable={selectable} candidates={candidate_count} preedit_utf16_len={preedit_utf16_len}"
        ));
        if candidate_refresh_pending {
            self.start_candidate_refresh();
        }
        ViewApplyResult::Applied
    }

    pub(super) fn send_candidate_anchor_if_current(&self, key: usize, anchor: RECT) {
        let is_current = self
            .active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.key == key && state.composing());
        if !is_current {
            return;
        }
        self.presenter.update_anchor(screen_rect(anchor));
    }

    /// Applies candidate-window actions and background refresh results on the
    /// TSF thread that owns the composition.
    pub(super) fn apply_pending_candidate_actions(&self) {
        self.apply_refresh_completion();
        let selectable = self
            .active_context
            .borrow()
            .as_ref()
            .and_then(|state| state.view.as_ref())
            .is_some_and(|view| view.candidates_selectable);
        for action in self.presenter.collect_pending_actions(selectable) {
            self.apply_candidate_action(&action);
        }
    }

    /// Applies queued candidate actions for the wake window.
    ///
    /// Work is skipped while this thread is already inside a callback: a
    /// message the host dispatches from inside a key callback must not start
    /// a second edit session. Those actions stay queued for the next drain.
    pub(super) fn apply_woken_candidate_actions(&self) {
        if self.busy.get() {
            self.wake_pending.set(true);
            return;
        }
        let _busy = self.enter_callback();
        self.reconcile();
        if !self.allow_input_context(self.focused_context().as_ref()) {
            self.refresh.discard();
            return;
        }
        self.apply_pending_candidate_actions();
        self.start_candidate_refresh();
    }

    fn apply_candidate_action(&self, action: &CandidateAction) {
        let is_select = matches!(action, CandidateAction::Select { .. });
        let engine_action = match *action {
            CandidateAction::Select { candidate_id } => {
                EngineAction::CommitCandidateId { candidate_id }
            }
            CandidateAction::Cancel => EngineAction::Cancel,
        };
        // Actions from the active pipe apply to the current composition. A
        // select still has to name a candidate in its current selectable list.
        let target = {
            let active = self.active_context.borrow();
            active.as_ref().and_then(|state| {
                let current = state.attached
                    && state.view.as_ref().is_some_and(|view| {
                        view.composing
                            && (!is_select
                                || (view.candidates_selectable
                                    && match engine_action {
                                        EngineAction::CommitCandidateId { candidate_id } => view
                                            .candidates
                                            .iter()
                                            .any(|candidate| candidate.id == candidate_id),
                                        _ => false,
                                    }))
                    });
                current.then_some(state.key)
            })
        };
        let Some(key) = target else {
            tsf_debug("candidate action dropped; it is not valid for the current composition");
            return;
        };
        let response = {
            let engine = self.engine.borrow();
            let Some(client) = engine.as_ref() else {
                return;
            };
            let request = EngineRequest::Input(InputRequest {
                action: engine_action,
            });
            client.request(&request)
        };
        match response {
            Ok(EngineResponse::Update(update)) => {
                let _ = self.apply_view_with_query(key, update.view, false);
            }
            Ok(EngineResponse::Error(error)) => {
                tsf_debug(&format!("candidate action rejected ({})", error.code));
            }
            Ok(_) | Err(EngineClientError::NotConnected) => {}
            Err(error) => tsf_debug(&format!("candidate action failed: {error}")),
        }
    }

    pub(super) fn start_candidate_refresh(&self) {
        let target = self.active_context.borrow().as_ref().and_then(|state| {
            let view = state.view.as_ref()?;
            (state.attached && view.composing && !view.candidates_selectable).then(|| {
                RefreshStartTarget {
                    key: state.key,
                    preedit_utf16: view.preedit_utf16.clone(),
                    cursor_utf16: view.cursor_utf16,
                }
            })
        });
        let result = self
            .refresh
            .start_pending(target, self.engine.borrow().as_ref());
        if let Err(reason) = result {
            self.end_session(None, EndSessionDisposition::TeardownCached, false, reason);
        }
    }

    pub(super) fn apply_refresh_completion(&self) {
        self.refresh.drain(|completion| {
            let refresh_id = completion.id();
            let preedit_utf16_len = completion.preedit_utf16_len();
            let current = self.active_context.borrow().as_ref().is_some_and(|state| {
                self.refresh.is_result_current(
                    &completion,
                    state.attached,
                    state.key,
                    state.view.as_ref(),
                )
            });
            if !current {
                tsf_debug(&format!(
                    "candidate refresh completion discarded as stale refresh_id={refresh_id} context={:#x} preedit_utf16_len={preedit_utf16_len}",
                    completion.key
                ));
                return;
            }
            match completion.result {
                Some(Ok(EngineResponse::Update(update))) if update.view.candidates_selectable => {
                    tsf_debug(&format!(
                        "candidate refresh completed refresh_id={refresh_id} context={:#x} composing={} selectable={} candidates={} preedit_utf16_len={}",
                        completion.key,
                        update.view.composing,
                        update.view.candidates_selectable,
                        update.view.candidates.len(),
                        update.view.preedit_utf16.len()
                    ));
                    let _ = self.apply_view_with_query(
                        completion.key,
                        update.view,
                        !completion.finished,
                    );
                }
                Some(Ok(EngineResponse::Update(update))) => {
                    tsf_debug(&format!(
                        "candidate refresh returned nonselectable view refresh_id={refresh_id} context={:#x} composing={} candidates={} preedit_utf16_len={}",
                        completion.key,
                        update.view.composing,
                        update.view.candidates.len(),
                        update.view.preedit_utf16.len()
                    ));
                }
                Some(Ok(EngineResponse::Error(error))) => {
                    tsf_debug(&format!(
                        "candidate refresh rejected refresh_id={refresh_id} context={:#x} code={}",
                        completion.key, error.code
                    ));
                    self.end_session(
                        None,
                        EndSessionDisposition::TeardownCached,
                        false,
                        "candidate_refresh_rejected",
                    );
                }
                Some(Ok(_)) => {
                    tsf_debug(&format!(
                        "candidate refresh returned unexpected response refresh_id={refresh_id} context={:#x}",
                        completion.key
                    ));
                    self.end_session(
                        None,
                        EndSessionDisposition::TeardownCached,
                        false,
                        "candidate_refresh_unexpected_response",
                    );
                }
                Some(Err(error)) => {
                    tsf_debug(&format!(
                        "candidate refresh failed refresh_id={refresh_id} context={:#x}: {error}",
                        completion.key
                    ));
                    self.end_session(
                        None,
                        EndSessionDisposition::TeardownCached,
                        false,
                        "candidate_refresh_transport_failed",
                    );
                }
                None => {}
            }
        });
    }
}
