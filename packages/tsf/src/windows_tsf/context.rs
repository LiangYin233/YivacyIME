//! TSF focus, input-context activation, and engine-session ownership.

use super::super::bridge::candidate_snapshot;
use super::super::bridge::connection_changed;
use super::super::bridge::ended_view;
use super::super::bridge::CandidateNavigation;
use super::super::bridge::InputMode;
use super::edit_session;
use super::input_context;
use super::{tsf_debug, tsf_error, CompositionSlot, ContextState, SharedState};
use std::cell::Cell;
use std::cell::RefCell;
use std::rc::Rc;
use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::TextServices::ITfContext;
use windows::Win32::UI::TextServices::ITfDocumentMgr;
use yivacy_ipc::engine::AttachRequest;
use yivacy_ipc::engine::EngineRequest;
use yivacy_ipc::engine::EngineResponse;
use yivacy_ipc::ScreenRect;

impl SharedState {
    pub(super) fn allow_input_context(&self, context: Option<&ITfContext>) -> bool {
        let Some(context) = context else {
            return false;
        };
        if !input_context::is_disabled(context) {
            return true;
        }
        self.cancel_disabled_input();
        false
    }

    pub(super) fn focused_context(&self) -> Option<ITfContext> {
        let manager = self.thread_manager.borrow().clone()?;
        unsafe { manager.GetFocus().and_then(|document| document.GetTop()) }.ok()
    }

    /// Cancels rather than committing pre-edit when the host disables input.
    pub(super) fn cancel_disabled_input(&self) {
        self.pressed_keys.borrow_mut().clear();
        // Forget ownership before any COM/IPC call can dispatch a callback.
        let active = self.active_context.borrow_mut().take();
        self.clear_candidate_refresh();
        if let Some(transport) = self.transport.borrow().as_ref() {
            transport.drain_actions();
            transport.drain_viewports();
        }
        let mut visibility = self.candidate_visibility.get();
        visibility.on_service_focus_lost();
        self.candidate_visibility.set(visibility);
        let Some(state) = active else {
            return;
        };
        self.send_candidate_snapshot(candidate_snapshot(&ended_view(), ScreenRect::default()));
        if state.attached {
            if let Some(client) = self.engine.borrow().as_ref() {
                let _ = client.request_key_path(&EngineRequest::Detach);
            }
        }
        if let Err(error) = edit_session::request_cancellation(
            &state._context,
            self.thread_id.get(),
            state.composition.clone(),
        ) {
            tsf_error("disabled context composition cancellation", &error);
        }
    }

    pub(super) fn is_active_context(&self, key: usize) -> bool {
        self.active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.key == key)
    }

    pub(super) fn reconcile_input_mode(&self) {
        let generation = self.mode.generation();
        if generation == self.observed_mode_generation.get() {
            return;
        }
        self.observed_mode_generation.set(generation);
        self.degrade_all("input_mode_changed", false);
        tsf_debug(&format!(
            "input mode changed to {}",
            match self.mode.mode() {
                InputMode::Chinese => "chinese",
                InputMode::English => "english",
            }
        ));
    }

    /// Reconciles cached context state with the backend.
    pub(super) fn reconcile(&self) {
        let expired = self
            .active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.navigation.expired());
        if expired {
            self.degrade_all("navigation_expired", false);
        }
        self.reconcile_input_mode();
        let engine = self.engine.borrow();
        let Some(client) = engine.as_ref() else {
            return;
        };
        let health = client.health();
        if connection_changed(self.generation.get(), health.generation, health.connected) {
            if health.connected {
                tsf_debug(&format!(
                    "engine connection changed (generation {} -> {})",
                    self.generation.get(),
                    health.generation
                ));
            }
            self.degrade_all("engine_connection_changed", false);
            self.generation.set(health.generation);
            if health.connected {
                let virtual_keys = client.mapped_virtual_keys();
                drop(engine);
                if let Err(error) = self.sync_preserved_keys(&virtual_keys) {
                    tsf_error("sync mapped preserved keys", &error);
                }
            }
        }
    }

    /// Matches the reference behavior when the host terminates a TSF
    /// composition: a live backend composition keeps its candidate state;
    /// an ended view hides the surface immediately.
    pub(super) fn on_composition_terminated(&self, key: usize) {
        if !self.is_active_context(key) {
            return;
        }
        let composing = self.composing(key);
        let mut visibility = self.candidate_visibility.get();
        visibility.on_composition_terminated(composing);
        self.candidate_visibility.set(visibility);
        if composing {
            return;
        }
        self.publish_ended_view(key, "host_composition_terminated");
        self.detach_context(key);
        tsf_debug("host terminated an inactive composition; session detached");
    }

    pub(super) fn on_document_focus(&self, focus: Option<&ITfDocumentMgr>) {
        self.pressed_keys.borrow_mut().clear();
        let context = focus.and_then(|document| unsafe { document.GetTop() }.ok());
        if context.is_some() && !self.allow_input_context(context.as_ref()) {
            return;
        }
        let active =
            self.active_context.borrow().as_ref().map(|state| {
                (
                    state.key,
                    state.document_manager.as_ref().zip(focus).is_some_and(
                        |(candidate, focused)| {
                            Interface::as_raw(candidate) == Interface::as_raw(focused)
                        },
                    ),
                )
            });
        let matches_active_document = active.is_some_and(|(_, matches)| matches);
        let mut visibility = self.candidate_visibility.get();
        visibility.on_document_focus(matches_active_document);
        self.candidate_visibility.set(visibility);
        if let Some((key, matches_active_document)) = active {
            tsf_debug(&format!(
                "document focus changed active_context={key:#x} matches_active_document={matches_active_document}"
            ));
            if !matches_active_document {
                self.degrade_all("document_focus_left", true);
            }
        }
    }

    pub(super) fn on_service_focus_lost(&self) {
        self.pressed_keys.borrow_mut().clear();
        self.degrade_all("service_focus_lost", true);
    }

    /// Drops one backend session and clears the cached view.
    pub(super) fn detach_context(&self, key: usize) {
        self.detach_context_with_budget(key, false);
    }

    pub(super) fn detach_context_for_key(&self, key: usize) {
        self.detach_context_with_budget(key, true);
    }

    pub(super) fn detach_context_with_budget(&self, key: usize, key_path: bool) {
        self.cancel_candidate_refresh(key);
        let attached = self
            .active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.key == key && state.attached);
        if attached {
            if let Some(client) = self.engine.borrow().as_ref() {
                if key_path {
                    let _ = client.request_key_path(&EngineRequest::Detach);
                } else {
                    let _ = client.request(&EngineRequest::Detach);
                }
            }
        }
        if let Some(state) = self
            .active_context
            .borrow_mut()
            .as_mut()
            .filter(|state| state.key == key)
        {
            state.attached = false;
            state.view = None;
            state.viewport = None;
            state.navigation.clear();
        }
    }

    /// Attaches the one engine session on first use.
    pub(super) fn attach_context_for_key(&self, context: &ITfContext, key: usize) -> bool {
        if let Err(error) = self.ensure_context(context, key) {
            tsf_error("AdviseSink(ITfTextLayoutSink)", &error);
            return false;
        }
        if self
            .active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.attached)
        {
            return true;
        }
        let response = {
            let engine = self.engine.borrow();
            let Some(client) = engine.as_ref() else {
                return false;
            };
            client.request_key_path(&EngineRequest::Attach(AttachRequest {}))
        };
        match response {
            Ok(EngineResponse::Update(update)) => {
                self.store_view(key, update.view);
                true
            }
            Ok(EngineResponse::Error(error)) => {
                tsf_debug(&format!("attach rejected ({})", error.code));
                false
            }
            Ok(_) => false,
            Err(error) => {
                tsf_debug(&format!("attach failed: {error}"));
                false
            }
        }
    }

    /// Replaces the prior TSF context before lazily activating a new one.
    pub(super) fn ensure_context(
        &self,
        context: &ITfContext,
        key: usize,
    ) -> windows::core::Result<()> {
        if self.is_active_context(key) {
            return Ok(());
        }
        if self.active_context.borrow().is_some() {
            self.degrade_all("context_identity_changed", true);
        }
        let composition = Rc::new(RefCell::new(CompositionSlot::default()));
        let anchor = Rc::new(RefCell::new(RECT::default()));
        let cursor_utf16 = Rc::new(Cell::new(0));
        let (layout_source, layout_sink_cookie) = edit_session::advise_layout_sink(
            context,
            Rc::clone(&composition),
            Rc::clone(&anchor),
            Rc::clone(&cursor_utf16),
            self.self_weak.clone(),
            key,
            self.thread_id.get(),
        )?;
        let state = ContextState {
            key,
            _context: context.clone(),
            document_manager: unsafe { context.GetDocumentMgr() }.ok(),
            attached: false,
            view: None,
            viewport: None,
            navigation: CandidateNavigation::default(),
            composition,
            anchor,
            cursor_utf16,
            layout_source,
            layout_sink_cookie,
        };
        self.active_context.borrow_mut().replace(state);
        Ok(())
    }

    /// Drops every backend session and takes the candidate surface off
    /// screen, so a stopped text service cannot leave a window behind.
    pub(super) fn detach_all(&self) {
        self.degrade_all("text_service_detached", true);
    }
}
