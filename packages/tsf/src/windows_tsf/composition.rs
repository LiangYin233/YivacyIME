//! Engine views applied to the host document and composition teardown.

use super::super::bridge::candidate_snapshot;
use super::super::bridge::ended_view;
use super::super::bridge::literal_commit_view;
use super::edit_session;
use super::{tsf_debug, tsf_error, ContextState, SharedState, ViewApplyResult};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use yivacy_ipc::engine::{CandidateUpdateKind, SessionView};
use yivacy_ipc::ScreenRect;

impl SharedState {
    /// Ends every live composition with its current pre-edit text and forgets
    /// the backend sessions, so the next key starts from a clean session.
    pub(super) fn degrade_all(&self, reason: &'static str, clear_context: bool) {
        let (key, attached, composing, preedit_utf16_len, refresh_id) = self
            .active_context
            .borrow()
            .as_ref()
            .map(|state| {
                (
                    Some(state.key),
                    state.attached,
                    state.view.as_ref().is_some_and(|view| view.composing),
                    state
                        .view
                        .as_ref()
                        .map_or(0, |view| view.preedit_utf16.len()),
                    self.candidate_refresh.get().running(),
                )
            })
            .unwrap_or((None, false, false, 0, None));
        tsf_debug(&format!(
            "composition degraded reason={reason} context={key:?} attached={attached} composing={composing} preedit_utf16_len={preedit_utf16_len} refresh_id={refresh_id:?} clear_context={clear_context}"
        ));
        if let Some(key) = key {
            if self.composing(key) {
                self.commit_preedit_literally(key, reason);
            }
            self.publish_ended_view(key, reason);
            self.detach_context(key);
            if clear_context {
                self.active_context.borrow_mut().take();
            }
        }
        let mut visibility = self.candidate_visibility.get();
        visibility.on_service_focus_lost();
        self.candidate_visibility.set(visibility);
    }

    /// Ends one TSF-owned composition by inserting its pending pre-edit verbatim.
    ///
    /// The edit session must reuse the existing composition. If the host has
    /// already terminated it, replaying the cached pre-edit at the caret can
    /// insert the same text a second time.
    pub(super) fn commit_preedit_literally(&self, key: usize, reason: &'static str) {
        let prepared = {
            let mut active = self.active_context.borrow_mut();
            let Some(state) = active.as_mut().filter(|state| state.key == key) else {
                return;
            };
            let Some(view) = state.view.as_ref() else {
                return;
            };
            if !view.composing {
                return;
            }
            let preedit = view.preedit_utf16.clone();
            (
                state._context.clone(),
                Rc::clone(&state.composition),
                Rc::clone(&state.anchor),
                Rc::clone(&state.cursor_utf16),
                preedit,
                view.cursor_utf16,
            )
        };
        let (context, composition, anchor, caret, preedit, cursor) = prepared;
        tsf_debug(&format!(
            "literal preedit commit reason={reason} context={key:#x} preedit_utf16_len={}",
            preedit.len()
        ));
        let update = literal_commit_view(preedit, cursor);
        if let Err(error) = edit_session::request_update(
            &context,
            self.thread_id.get(),
            &update,
            composition,
            anchor,
            caret,
            true,
            self.self_weak.clone(),
            key,
        ) {
            tsf_error("degradation edit session", &error);
        }
    }

    /// Publishes the owning context's ended view so the candidate window
    /// hides with its composition.
    pub(super) fn publish_ended_view(&self, key: usize, reason: &'static str) {
        if !self.is_active_context(key) {
            return;
        }
        let mut snapshot = candidate_snapshot(&ended_view(), ScreenRect::default());
        let mut visibility = self.candidate_visibility.get();
        snapshot.visible = visibility.on_view_update(false);
        self.candidate_visibility.set(visibility);
        tsf_debug(&format!(
            "candidate view hidden reason={reason} context={key:#x} visible={}",
            snapshot.visible
        ));
        self.send_candidate_snapshot(snapshot);
    }

    pub(super) fn store_view(
        &self,
        key: usize,
        view: SessionView,
    ) -> Option<Vec<yivacy_ipc::CandidateItem>> {
        let mut appended = None;
        if let Some(state) = self
            .active_context
            .borrow_mut()
            .as_mut()
            .filter(|state| state.key == key)
        {
            state.attached = true;
            let mut view = view;
            let candidate_update = view.candidate_update;
            match candidate_update {
                CandidateUpdateKind::Keep => {
                    let current = state
                        .view
                        .as_mut()
                        .expect("a Keep update follows the session's full Attach view");
                    view.candidates = std::mem::take(&mut current.candidates);
                    view.candidate_update = CandidateUpdateKind::Replace;
                }
                CandidateUpdateKind::Append => {
                    let current = state
                        .view
                        .as_mut()
                        .expect("an Append update follows a candidate Replace");
                    let tail = std::mem::take(&mut view.candidates);
                    view.candidates = std::mem::take(&mut current.candidates);
                    if !tail.is_empty() {
                        view.candidates.extend(tail.iter().cloned());
                        appended = Some(tail);
                        state.viewport = None;
                        let navigation_id = state.navigation.navigation_id;
                        let _ = state.navigation.acknowledge(navigation_id);
                    }
                    view.candidate_update = CandidateUpdateKind::Replace;
                }
                CandidateUpdateKind::Replace => {
                    state.viewport = None;
                    state.navigation.reset_view();
                }
            }
            state.view = Some(view);
        }
        appended
    }

    pub(super) fn composing(&self, key: usize) -> bool {
        self.active_context
            .borrow()
            .as_ref()
            .filter(|state| state.key == key)
            .is_some_and(ContextState::composing)
    }

    /// Applies one backend view to the host composition and the candidate window.
    pub(super) fn apply_view(&self, key: usize, view: SessionView) -> ViewApplyResult {
        self.apply_view_with_query(key, view, false)
    }

    pub(super) fn apply_view_with_query(
        &self,
        key: usize,
        view: SessionView,
        query_pending: bool,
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
            edit_session::request_update(
                &context,
                self.thread_id.get(),
                &view,
                composition,
                anchor,
                cursor,
                false,
                self.self_weak.clone(),
                key,
            )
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
                let _ = self.store_view(key, view);
                self.commit_preedit_literally(key, "request_edit_session_failed");
                self.publish_ended_view(key, "request_edit_session_failed");
                self.detach_context_for_key(key);
                return ViewApplyResult::RequestEditSessionFailed;
            }
        };
        let anchor = ScreenRect {
            left: anchor.left,
            top: anchor.top,
            right: anchor.right,
            bottom: anchor.bottom,
        };
        let composing = view.composing;
        let preedit_utf16_len = view.preedit_utf16.len();
        let candidate_refresh_pending = composing && !view.candidates_selectable;
        let update_kind = view.candidate_update;
        let candidate_count = view.candidates.len();
        let selectable = view.candidates_selectable;
        let snapshot = (update_kind == CandidateUpdateKind::Replace)
            .then(|| candidate_snapshot(&view, anchor));
        let appended = self.store_view(key, view);
        let mut refresh = self.candidate_refresh.get();
        if candidate_refresh_pending {
            if input_changed || !refresh.pending() {
                refresh.schedule();
            }
        } else if !query_pending {
            refresh.cancel();
        }
        self.candidate_refresh.set(refresh);
        if !query_pending && (input_changed || !candidate_refresh_pending) {
            if let Some(cancellation) = self.refresh_cancellation.borrow().as_ref() {
                cancellation.store(true, Ordering::Release);
            }
            if let Some(engine) = self.engine.borrow().as_ref() {
                engine.cancel_query();
            }
        }
        let mut visibility = self.candidate_visibility.get();
        let visible = visibility.on_view_update(composing);
        self.candidate_visibility.set(visibility);
        tsf_debug(&format!(
            "candidate view update context={key:#x} visible={visible} composing={composing} selectable={selectable} candidates={} preedit_utf16_len={}",
            candidate_count,
            preedit_utf16_len
        ));
        if let Some(mut snapshot) = snapshot {
            snapshot.visible = visible;
            self.send_candidate_snapshot(snapshot);
        } else {
            self.send_candidate_state_update(yivacy_ipc::CandidateStateUpdate {
                visible,
                selectable,
                anchor,
            });
            if let Some(appended) = appended.filter(|candidates| !candidates.is_empty()) {
                self.append_candidate_ui(appended);
            }
        }
        if candidate_refresh_pending {
            self.wake_candidate_actions();
        }
        ViewApplyResult::Applied
    }
}
