//! TSF focus, input-context activation, and engine-session ownership.

use super::super::bridge::{connection_changed, InputMode};
use super::edit_session;
use super::{tsf_debug, tsf_error, CompositionSlot, ContextState, SharedState};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::System::Variant::VT_I4;
use windows::Win32::UI::TextServices::{
    ITfCompartmentMgr, ITfContext, ITfDocumentMgr, GUID_COMPARTMENT_EMPTYCONTEXT,
    GUID_COMPARTMENT_KEYBOARD_DISABLED,
};
use yivacy_ipc::engine::{AttachRequest, EngineRequest, EngineResponse};

pub(super) fn is_disabled(context: &ITfContext) -> bool {
    context
        .cast::<ITfCompartmentMgr>()
        .is_ok_and(|manager| compartments_disable_input(&manager))
}

fn compartments_disable_input(manager: &ITfCompartmentMgr) -> bool {
    [
        GUID_COMPARTMENT_KEYBOARD_DISABLED,
        GUID_COMPARTMENT_EMPTYCONTEXT,
    ]
    .iter()
    .any(|guid| {
        let value = unsafe {
            manager
                .GetCompartment(guid)
                .and_then(|item| item.GetValue())
        };
        // Missing/unset compartments are normal in desktop editors.
        value.is_ok_and(|value| {
            value.vt() == VT_I4 && i32::try_from(&value).is_ok_and(|value| value != 0)
        })
    })
}

impl SharedState {
    pub(super) fn allow_input_context(&self, context: Option<&ITfContext>) -> bool {
        let Some(context) = context else {
            return false;
        };
        if !self.mode.input_open() {
            self.cancel_disabled_input();
            return false;
        }
        if !is_disabled(context) {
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
        // Forget ownership before any COM/IPC call can dispatch a callback.
        let active = self.active_context.borrow_mut().take();
        self.refresh.cancel(self.engine.borrow().as_ref());
        self.presenter.cancel_session(active.is_some());
        let Some(state) = active else {
            return;
        };
        if state.attached {
            if let Some(client) = self.engine.borrow().as_ref() {
                let _ = client.request_until(&EngineRequest::Detach, self.key_request_deadline());
            }
        }
        if let Err(error) = edit_session::request_cancellation(
            &state._context,
            self.thread_id.get(),
            state.composition.clone(),
            self.self_weak.clone(),
            state.key,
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
        self.mode.refresh();
        let generation = self.mode.generation();
        if generation == self.observed_mode_generation.get() {
            return;
        }
        self.observed_mode_generation.set(generation);
        let context_disabled = self
            .active_context
            .borrow()
            .as_ref()
            .map(|state| state._context.clone())
            .is_some_and(|context| is_disabled(&context));
        if self.mode.input_open() && !context_disabled {
            self.degrade_all("input_mode_changed", false);
        } else {
            self.cancel_disabled_input();
        }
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
        }
    }

    /// Drops backend composition state when the host ends the TSF composition.
    pub(super) fn on_composition_terminated(&self, key: usize) {
        if !self.is_active_context(key) {
            return;
        }
        self.presenter.on_composition_terminated();
        self.refresh.cancel(self.engine.borrow().as_ref());
        self.publish_ended_view(key, "host_composition_terminated");
        self.detach_context(key);
        tsf_debug("host terminated the composition; session detached");
    }

    pub(super) fn on_document_focus(&self, focus: Option<&ITfDocumentMgr>) {
        self.reconcile_input_mode();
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
        self.presenter.on_document_focus(matches_active_document);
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
        self.degrade_all("service_focus_lost", true);
    }

    /// Drops one backend session and clears the cached view.
    pub(super) fn detach_context(&self, key: usize) {
        self.detach_context_with_budget(key, false);
    }

    pub(super) fn detach_context_for_key(&self, key: usize) {
        self.detach_context_with_budget(key, true);
    }

    fn detach_context_with_budget(&self, key: usize, key_path: bool) {
        if self.is_active_context(key) {
            self.refresh.cancel(self.engine.borrow().as_ref());
        }
        let attached = self
            .active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.key == key && state.attached);
        if attached {
            if let Some(client) = self.engine.borrow().as_ref() {
                if key_path || self.key_deadline.get().is_some() {
                    let _ =
                        client.request_until(&EngineRequest::Detach, self.key_request_deadline());
                } else {
                    let _ = client.request(&EngineRequest::Detach);
                }
            }
        }
        let mut reset_navigation = false;
        if let Some(state) = self
            .active_context
            .borrow_mut()
            .as_mut()
            .filter(|state| state.key == key)
        {
            state.attached = false;
            state.view = None;
            reset_navigation = true;
        }
        if reset_navigation {
            self.presenter.reset_navigation();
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
            client.request_until(
                &EngineRequest::Attach(AttachRequest {}),
                self.key_request_deadline(),
            )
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
        self.presenter.reset_navigation();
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
        let document_manager = unsafe { context.GetDocumentMgr() }.ok();
        let state = ContextState {
            key,
            _context: context.clone(),
            document_manager: document_manager.clone(),
            attached: false,
            view: None,
            composition,
            anchor,
            cursor_utf16,
            layout_source,
            layout_sink_cookie,
        };
        self.presenter.set_active_context(document_manager);
        self.active_context.borrow_mut().replace(state);
        Ok(())
    }

    /// Drops every backend session and takes the candidate surface off
    /// screen, so a stopped text service cannot leave a window behind.
    pub(super) fn detach_all(&self) {
        self.degrade_all("text_service_detached", true);
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(context);
}
