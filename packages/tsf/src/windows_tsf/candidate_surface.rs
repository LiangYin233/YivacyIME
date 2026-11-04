//! Candidate publication, navigation acknowledgements, and UI actions.

use super::super::engine_client::EngineClientError;
use super::candidate_ui;
use super::{tsf_debug, SharedState};
use windows::Win32::Foundation::RECT;
use yivacy_ipc::engine::EngineAction;
use yivacy_ipc::engine::EngineRequest;
use yivacy_ipc::engine::EngineResponse;
use yivacy_ipc::engine::InputRequest;
use yivacy_ipc::CandidateAction;
use yivacy_ipc::CandidateIntent;
use yivacy_ipc::CandidateNav;
use yivacy_ipc::CandidateSnapshot;
use yivacy_ipc::CandidateStateUpdate;
use yivacy_ipc::CandidateViewport;
use yivacy_ipc::ScreenRect;

impl SharedState {
    pub(super) fn send_candidate_snapshot(&self, snapshot: CandidateSnapshot) {
        self.update_candidate_ui(snapshot);
        self.send_custom_candidate_snapshot();
    }

    pub(super) fn send_candidate_snapshot_raw(&self, snapshot: CandidateSnapshot) {
        if let Some(transport) = self.transport.borrow().as_ref() {
            let _ = transport.send_snapshot(snapshot);
        }
    }

    /// Publishes composition presentation changes without copying or resending
    /// the candidate rows already held by both candidate surfaces.
    pub(super) fn send_candidate_state_update(&self, state: CandidateStateUpdate) {
        self.update_candidate_ui_state(state);
        if let Some(transport) = self.transport.borrow().as_ref() {
            let _ = transport.send_state(state);
        }
    }

    pub(super) fn send_candidate_anchor_if_current(&self, key: usize, anchor: RECT) {
        let active = self.active_context.borrow();
        if !active
            .as_ref()
            .is_some_and(|state| state.key == key && state.composing())
            || !self.candidate_visibility.get().is_visible()
        {
            return;
        }
        let anchor = ScreenRect {
            left: anchor.left,
            top: anchor.top,
            right: anchor.right,
            bottom: anchor.bottom,
        };
        if !self.update_candidate_anchor(anchor) {
            return;
        }
        if let Some(transport) = self.transport.borrow().as_ref() {
            let _ = transport.send_anchor(anchor);
        }
    }

    /// Pushes one navigation intent to the candidate window.
    pub(super) fn forward_intent(&self, key: usize, nav: CandidateNav) {
        if self.navigate_host_candidates(nav) {
            return;
        }
        let navigation_id = {
            let active = self.active_context.borrow();
            let Some(state) = active.as_ref().filter(|state| state.key == key) else {
                return;
            };
            if state.view.is_none() {
                return;
            }
            let Some(navigation_id) = state.navigation.navigation_id.checked_add(1) else {
                return;
            };
            navigation_id
        };
        let viewport = self.project_candidate_navigation(nav, navigation_id);
        if let Some(state) = self
            .active_context
            .borrow_mut()
            .as_mut()
            .filter(|state| state.key == key)
        {
            state.viewport = Some(viewport.clone());
            state.navigation.navigation_id = navigation_id;
        }
        if let Some(transport) = self.transport.borrow().as_ref() {
            transport.remember_selection(viewport.selected_id);
            if transport.is_connected() {
                transport.send_intent(CandidateIntent::new(navigation_id, nav));
            }
        }
        self.notify_candidate_ui(candidate_ui::VIEWPORT_UPDATED);
    }

    /// Applies candidate-window actions on the TSF thread that owns the
    /// composition, so the host document is only touched from its own thread.
    ///
    /// Runs both from the key callbacks and from the wake window, so a click
    /// lands immediately instead of waiting for the next key press.
    pub(super) fn apply_pending_candidate_actions(&self) {
        self.apply_host_actions();
        self.apply_refresh_completion();
        let reconnected = self
            .transport
            .borrow()
            .as_ref()
            .is_some_and(|transport| transport.take_reconnected());
        if reconnected {
            self.reset_candidate_navigation();
            self.update_host_viewport();
        }
        let (actions, viewports) = {
            let transport = self.transport.borrow();
            match transport.as_ref() {
                Some(transport) => (transport.drain_actions(), transport.drain_viewports()),
                None => (Vec::new(), Vec::new()),
            }
        };
        if self.custom_candidate_ui() {
            for (revision, action) in actions {
                let current = self
                    .transport
                    .borrow()
                    .as_ref()
                    .is_some_and(|transport| transport.is_current_snapshot(revision));
                if current {
                    self.apply_candidate_action(action);
                }
            }
            for viewport in viewports {
                self.apply_viewport(viewport);
            }
        }
    }

    /// Caches the viewport the window reported for the current view.
    ///
    /// A viewport with an old navigation id or candidate id is dropped: the
    /// window reports the page it shows, and only that page can resolve a key.
    pub(super) fn apply_viewport(&self, viewport: CandidateViewport) {
        let selected_id = viewport.selected_id;
        let mut accepted = false;
        if let Some(state) = self.active_context.borrow_mut().as_mut() {
            if state
                .view
                .as_ref()
                .is_some_and(|view| view.candidates_selectable)
                && state.navigation.navigation_id == viewport.navigation_id
                && self.accept_custom_viewport(&viewport)
            {
                state.viewport = Some(viewport);
                accepted = true;
            }
        }
        if accepted {
            if let Some(transport) = self.transport.borrow().as_ref() {
                transport.remember_selection(selected_id);
            }
            self.notify_candidate_ui(candidate_ui::VIEWPORT_UPDATED);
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
            self.discard_refresh_completions();
            return;
        }
        self.apply_pending_candidate_actions();
        self.start_candidate_refresh();
    }

    pub(super) fn apply_candidate_action(&self, action: CandidateAction) {
        let is_select = matches!(&action, CandidateAction::Select { .. });
        let engine_action = match action {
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
            client.request_until(&request, self.key_request_deadline())
        };
        match response {
            Ok(EngineResponse::Update(update)) => {
                let _ = self.apply_view_with_query(key, update.view, false);
            }
            Ok(EngineResponse::Error(error)) => {
                tsf_debug(&format!("candidate action rejected ({})", error.code));
            }
            Ok(_) => {}
            Err(EngineClientError::NotConnected) => {}
            Err(error) => tsf_debug(&format!("candidate action failed: {error}")),
        }
    }
}
