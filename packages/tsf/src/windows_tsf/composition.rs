//! Engine views applied to the host document and composition teardown.

use super::super::bridge::candidate_snapshot;
use super::super::bridge::ended_view;
use super::super::bridge::literal_commit_view;
use super::edit_session;
use super::{tsf_debug, tsf_error, ContextState, SharedState, ViewApplyResult};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use yivacy_ipc::engine::{CandidateUpdateKind, SessionView, TeardownPolicy};
use yivacy_ipc::ScreenRect;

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
    /// Ends every live composition according to the last engine view and
    /// forgets the backend sessions, so the next key starts cleanly.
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
            self.teardown_cached_composition(key, reason);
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

    /// Ends the active host composition using its view's teardown policy.
    pub(super) fn teardown_cached_composition(&self, key: usize, reason: &'static str) {
        let update = {
            let active = self.active_context.borrow();
            let Some(view) = active
                .as_ref()
                .filter(|state| state.key == key)
                .and_then(|state| state.view.as_ref())
            else {
                return;
            };
            if !view.composing {
                return;
            }
            teardown_update(view)
        };
        self.request_teardown_update(key, reason, update);
    }

    /// Requests one write-locked teardown for cached, failed, and focus-loss
    /// paths. Requiring the existing composition prevents replay after TSF has
    /// already ended it during a partially successful edit session.
    fn request_teardown_update(&self, key: usize, reason: &'static str, update: SessionView) {
        let prepared = {
            let active = self.active_context.borrow();
            let Some(state) = active.as_ref().filter(|state| state.key == key) else {
                return;
            };
            (
                state._context.clone(),
                Rc::clone(&state.composition),
                Rc::clone(&state.anchor),
                Rc::clone(&state.cursor_utf16),
            )
        };
        let (context, composition, anchor, cursor) = prepared;
        let action = if update.commit_utf16.is_some() {
            "literal preedit commit"
        } else {
            "composition cancellation"
        };
        tsf_debug(&format!(
            "{action} reason={reason} context={key:#x} preedit_utf16_len={}",
            update.preedit_utf16.len()
        ));
        if let Err(error) = edit_session::request_update(
            &context,
            self.thread_id.get(),
            &update,
            composition,
            anchor,
            cursor,
            true,
            self.self_weak.clone(),
            key,
            true,
        ) {
            tsf_error("composition teardown edit session", &error);
        }
    }

    pub(super) fn complete_async_edit<'view>(
        &self,
        key: usize,
        composition: &Rc<RefCell<super::CompositionSlot>>,
        generation: u64,
        update: &'view SessionView,
        anchor: windows::Win32::Foundation::RECT,
        succeeded: bool,
    ) -> Option<&'view [u16]> {
        let current = {
            let active = self.active_context.borrow();
            let Some(state) = active
                .as_ref()
                .filter(|state| state.key == key && Rc::ptr_eq(&state.composition, composition))
            else {
                return None;
            };
            if composition.borrow().generation != generation {
                return None;
            }
            let Some(current) = state.view.as_ref() else {
                return None;
            };
            current.clone()
        };
        let same_update = same_text_update(&current, update);

        if succeeded {
            if same_update && current.composing {
                self.send_candidate_anchor_if_current(key, anchor);
            }
            return None;
        }

        if !same_update {
            if update.commit_utf16.is_some() && composition.borrow().composition.is_some() {
                return update.commit_utf16.as_deref();
            }
            return None;
        }

        if let Some(teardown) = failed_update_teardown(Some(&current), update.clone()) {
            self.request_teardown_update(key, "asynchronous_edit_session_failed", teardown);
        }
        self.publish_ended_view(key, "asynchronous_edit_session_failed");
        self.detach_context_for_key(key);
        None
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
                force_async,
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
                let teardown = {
                    let active = self.active_context.borrow();
                    let previous = active
                        .as_ref()
                        .filter(|state| state.key == key)
                        .and_then(|state| state.view.as_ref());
                    failed_update_teardown(previous, view)
                };
                if let Some(teardown) = teardown {
                    self.request_teardown_update(key, "request_edit_session_failed", teardown);
                }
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
