//! Engine views applied to the host document and composition teardown.

use super::super::engine_client::EngineClientError;
use super::candidate_presenter::{CandidatePresentation, LocalCandidateAction};
use super::candidate_refresh::RefreshStartTarget;
use super::edit_session;
use super::{
    candidate_snapshot_from, tsf_debug, tsf_error, SessionMeta, SharedState, TextEdit,
    ViewApplyResult,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use windows::Win32::Foundation::RECT;
use yivacy_ipc::engine::{CandidateUpdateKind, EngineRequest, EngineResponse, SessionView};
use yivacy_ipc::{CandidateSnapshot, ScreenRect};

pub(super) enum EndSessionDisposition {
    None,
    TeardownCached,
    CancelComposition,
    ExplicitTeardown(TextEdit),
}

fn screen_rect(rect: RECT) -> ScreenRect {
    ScreenRect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

/// Chooses the composition text to preserve if applying an engine view fails.
/// A committing update is authoritative; otherwise the incoming edit describes
/// the live composition, while an ended update falls back to the cached one.
pub(super) fn failed_update_teardown(
    previous: Option<&TextEdit>,
    incoming: &TextEdit,
) -> Option<TextEdit> {
    if let Some(commit) = &incoming.commit {
        return Some(TextEdit::literal_commit(
            commit.clone(),
            incoming.cursor_utf16,
        ));
    }
    if incoming.composing {
        Some(incoming.teardown())
    } else {
        previous.map(TextEdit::teardown)
    }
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
        self.last_key_was_digit.set(false);

        let (cleared_state, target) = {
            let mut active = self.active_context.borrow_mut();
            let extracted = active.as_mut().map(|state| {
                let attached = state.attached;
                let session = state.session.take();
                state.attached = false;
                (
                    state.key,
                    attached,
                    session,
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

        self.refresh.cancel();
        self.presenter.reset_navigation();
        self.presenter.drain_transport_queues();
        self.presenter.hide();
        if clear_context {
            self.presenter.set_active_context(None);
        }

        let Some((target_key, attached, cached_session, context, composition, anchor, cursor)) =
            target
        else {
            return;
        };

        tsf_debug!(
            "session ended reason={reason} context={target_key:#x} attached={attached} composing={} preedit_utf16_len={} clear_context={clear_context}",
            cached_session
                .as_ref()
                .is_some_and(|session| session.text.composing),
            cached_session
                .as_ref()
                .map_or(0, |session| session.text.preedit.encode_utf16().count())
        );

        let visible = self
            .presenter
            .present(CandidatePresentation::Replace(Arc::new(
                CandidateSnapshot::default(),
            )));
        tsf_debug!(
            "candidate view hidden reason={reason} context={target_key:#x} visible={visible}"
        );

        if attached {
            if let Some(client) = self.engine.borrow().as_ref() {
                let _ = client.request(&EngineRequest::Detach);
            }
        }

        let has_composition = composition.borrow().composition.is_some();
        let teardown_edit = match disposition {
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
            EndSessionDisposition::TeardownCached => cached_session
                .as_ref()
                .filter(|session| session.text.composing)
                .map(|session| session.text.teardown()),
            EndSessionDisposition::ExplicitTeardown(edit) => Some(edit),
        };
        if let Some(edit) = teardown_edit {
            tsf_debug!(
                "{} reason={reason} context={target_key:#x} preedit_utf16_len={}",
                if edit.commit.is_some() {
                    "literal preedit commit"
                } else {
                    "composition cancellation"
                },
                edit.preedit.encode_utf16().count()
            );
            if let Err(error) = edit_session::request_update(edit_session::UpdateSession {
                context: &context,
                edit,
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
        edit: &TextEdit,
        anchor: windows::Win32::Foundation::RECT,
        succeeded: bool,
    ) {
        let current = {
            let active = self.active_context.borrow();
            active
                .as_ref()
                .filter(|state| state.key == key && Rc::ptr_eq(&state.composition, composition))
                .filter(|_| composition.borrow().generation == generation)
                .and_then(|state| state.session.as_ref())
                .map(|session| {
                    (
                        session.text.same_text(edit),
                        session.text.composing,
                        session.text.clone(),
                    )
                })
        };
        let Some((same_update, current_composing, current_text)) = current else {
            return;
        };

        if succeeded {
            if same_update && current_composing {
                self.send_candidate_anchor_if_current(key, anchor);
            }
            return;
        }

        if !same_update {
            return;
        }

        let disposition = failed_update_teardown(Some(&current_text), edit).map_or(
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
        view: SessionView,
        anchor: ScreenRect,
    ) -> Option<CandidatePresentation> {
        let text = TextEdit::from_view(&view);
        self.store_view_with_text(key, text, view, anchor)
    }

    fn store_view_with_text(
        &self,
        key: usize,
        text: TextEdit,
        mut view: SessionView,
        anchor: ScreenRect,
    ) -> Option<CandidatePresentation> {
        let mut active = self.active_context.borrow_mut();
        let state = active.as_mut().filter(|state| state.key == key)?;
        state.attached = true;
        let composing = view.composing;
        let selectable = view.candidates_selectable;
        let generation = view.generation;
        let presentation = match view.candidate_update {
            CandidateUpdateKind::Keep => {
                debug_assert!(
                    state.session.is_some(),
                    "a Keep update follows the session's full Attach view"
                );
                CandidatePresentation::State {
                    composing,
                    selectable,
                    anchor,
                    appended: Arc::from([]),
                }
            }
            CandidateUpdateKind::Append => {
                debug_assert!(
                    state.session.is_some(),
                    "an Append update follows a candidate Replace"
                );
                let appended: Arc<[yivacy_ipc::CandidateItem]> =
                    Arc::from(std::mem::take(&mut view.candidates));
                CandidatePresentation::State {
                    composing,
                    selectable,
                    anchor,
                    appended,
                }
            }
            CandidateUpdateKind::Replace => {
                CandidatePresentation::Replace(Arc::new(candidate_snapshot_from(&mut view, anchor)))
            }
        };
        state.session = Some(SessionMeta {
            text,
            candidates_selectable: selectable,
            generation,
        });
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
        let text_edit = TextEdit::from_view(&view);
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
                state.session.as_ref().is_none_or(|previous| {
                    previous.text.composing != text_edit.composing
                        || previous.text.preedit != text_edit.preedit
                        || previous.text.cursor_utf16 != text_edit.cursor_utf16
                }),
            )
        };
        let (context, composition, anchor, cursor, input_changed) = prepared;
        let needs_edit = input_changed || text_edit.commit.is_some() || text_edit.end_composition;
        let anchor = match if needs_edit {
            edit_session::request_update(edit_session::UpdateSession {
                context: &context,
                edit: text_edit.clone(),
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
                tsf_debug!(
                    "candidate view apply failed context={key:#x} composing={} selectable={} candidates={} preedit_utf16_len={} reason=request_edit_session_failed",
                    view.composing,
                    view.candidates_selectable,
                    view.candidates.len(),
                    text_edit.preedit.encode_utf16().count()
                );
                let teardown = {
                    let active = self.active_context.borrow();
                    let previous = active
                        .as_ref()
                        .filter(|state| state.key == key)
                        .and_then(|state| state.session.as_ref())
                        .map(|session| &session.text);
                    failed_update_teardown(previous, &text_edit)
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
        let candidate_refresh_pending = composing && !view.candidates_selectable;
        let candidate_count = view.candidates.len();
        let selectable = view.candidates_selectable;
        let preedit_utf16_len = if crate::debug::is_enabled() {
            text_edit.preedit.encode_utf16().count()
        } else {
            0
        };
        let Some(presentation) = self.store_view_with_text(key, text_edit, view, anchor) else {
            return ViewApplyResult::StaleContext;
        };
        if candidate_refresh_pending {
            self.refresh
                .schedule(input_changed, !query_pending && input_changed);
        } else if !query_pending {
            self.refresh.cancel();
        }
        if composing {
            self.presenter.ensure_transport_started(&self.client_id);
        }
        let visible = self.presenter.present(presentation);
        tsf_debug!(
            "candidate view update context={key:#x} visible={visible} composing={composing} selectable={selectable} candidates={candidate_count} preedit_utf16_len={preedit_utf16_len}"
        );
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
            .and_then(|state| state.session.as_ref())
            .is_some_and(|session| session.candidates_selectable);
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

    fn apply_candidate_action(&self, action: &LocalCandidateAction) {
        let selected_id = match *action {
            LocalCandidateAction::Select { candidate_id } => Some(candidate_id),
            LocalCandidateAction::Cancel => None,
        };
        // Actions from the active pipe apply to the current composition. A
        // select still has to name a candidate in its current selectable list.
        let target = {
            let active = self.active_context.borrow();
            active.as_ref().and_then(|state| {
                let current = state.attached
                    && state.session.as_ref().is_some_and(|session| {
                        session.text.composing
                            && match selected_id {
                                Some(candidate_id) => {
                                    session.candidates_selectable
                                        && self.presenter.contains_candidate(candidate_id)
                                }
                                None => true,
                            }
                    });
                current.then_some(state.key)
            })
        };
        let Some(key) = target else {
            tsf_debug!("candidate action dropped; it is not valid for the current composition");
            return;
        };
        let response = {
            let engine = self.engine.borrow();
            let Some(client) = engine.as_ref() else {
                return;
            };
            let request = match selected_id {
                Some(candidate_id) => EngineRequest::CommitCandidate { candidate_id },
                None => EngineRequest::Cancel,
            };
            client.request(&request)
        };
        match response {
            Ok(EngineResponse::Update(view)) => {
                let _ = self.apply_view_with_query(key, view, false);
            }
            Ok(EngineResponse::Error { code }) => {
                tsf_debug!("candidate action rejected ({code})");
            }
            Ok(_) | Err(EngineClientError::NotConnected) => {}
            Err(error) => tsf_debug!("candidate action failed: {error}"),
        }
    }

    pub(super) fn start_candidate_refresh(&self) {
        let target = self.active_context.borrow().as_ref().and_then(|state| {
            let session = state.session.as_ref()?;
            (state.attached && session.text.composing && !session.candidates_selectable).then(
                || RefreshStartTarget {
                    key: state.key,
                    preedit: session.text.preedit.clone(),
                    cursor_utf16: session.text.cursor_utf16,
                },
            )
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
            let current = self.active_context.borrow().as_ref().is_some_and(|state| {
                self.refresh.is_result_current(
                    &completion,
                    state.attached,
                    state.key,
                    state.session.as_ref(),
                )
            });
            if !current {
                tsf_debug!(
                    "candidate refresh completion discarded as stale refresh_id={refresh_id} context={:#x} preedit_utf16_len={}",
                    completion.key,
                    completion.preedit_utf16_len()
                );
                return;
            }
            match completion.result {
                Some(Ok(EngineResponse::Update(view))) if view.candidates_selectable => {
                    tsf_debug!(
                        "candidate refresh completed refresh_id={refresh_id} context={:#x} composing={} selectable={} candidates={} preedit_utf16_len={}",
                        completion.key,
                        view.composing,
                        view.candidates_selectable,
                        view.candidates.len(),
                        view.preedit.encode_utf16().count()
                    );
                    let _ = self.apply_view_with_query(
                        completion.key,
                        view,
                        !completion.finished,
                    );
                }
                Some(Ok(EngineResponse::Update(view))) => {
                    tsf_debug!(
                        "candidate refresh returned nonselectable view refresh_id={refresh_id} context={:#x} composing={} candidates={} preedit_utf16_len={}",
                        completion.key,
                        view.composing,
                        view.candidates.len(),
                        view.preedit.encode_utf16().count()
                    );
                }
                Some(Ok(EngineResponse::Error { code })) => {
                    tsf_debug!(
                        "candidate refresh rejected refresh_id={refresh_id} context={:#x} code={}",
                        completion.key,
                        code
                    );
                    self.end_session(
                        None,
                        EndSessionDisposition::TeardownCached,
                        false,
                        "candidate_refresh_rejected",
                    );
                }
                Some(Ok(_)) => {
                    tsf_debug!(
                        "candidate refresh returned unexpected response refresh_id={refresh_id} context={:#x}",
                        completion.key
                    );
                    self.end_session(
                        None,
                        EndSessionDisposition::TeardownCached,
                        false,
                        "candidate_refresh_unexpected_response",
                    );
                }
                Some(Err(error)) => {
                    tsf_debug!(
                        "candidate refresh failed refresh_id={refresh_id} context={:#x}: {error}",
                        completion.key
                    );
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
