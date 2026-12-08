//! TSF focus, input-context activation, and engine-session ownership.

use super::composition::EndSessionDisposition;
use super::edit_session;
use super::language_bar::{compartment_value, CompartmentWatch};
use super::{connection_changed, tsf_debug, tsf_error, CompositionSlot, ContextState, SharedState};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::TextServices::{
    ITfCompartmentMgr, ITfContext, ITfDocumentMgr, GUID_COMPARTMENT_EMPTYCONTEXT,
    GUID_COMPARTMENT_KEYBOARD_DISABLED,
};
use yivacy_ipc::engine::{EngineRequest, EngineResponse, InputMode};

pub(super) struct ContextDisabledWatch {
    context_key: usize,
    watch: CompartmentWatch<2>,
}

impl ContextDisabledWatch {
    fn is_disabled(&self) -> bool {
        self.watch.value(0).is_some_and(|v| v != 0) || self.watch.value(1).is_some_and(|v| v != 0)
    }
}

fn compartments_disable_input(manager: &ITfCompartmentMgr) -> bool {
    [
        GUID_COMPARTMENT_KEYBOARD_DISABLED,
        GUID_COMPARTMENT_EMPTYCONTEXT,
    ]
    .iter()
    .any(|guid| {
        unsafe { manager.GetCompartment(guid) }
            .ok()
            .and_then(|item| compartment_value(&item))
            .is_some_and(|v| v != 0)
    })
}

impl SharedState {
    pub(super) fn is_context_disabled(&self, context: &ITfContext) -> bool {
        let key = edit_session::com_identity(context);
        let cached = self
            .disabled_watch
            .borrow()
            .as_ref()
            .filter(|watch| watch.context_key == key)
            .map(|watch| (watch.watch.is_event_driven(), watch.is_disabled()));
        if let Some((event_driven, disabled)) = cached {
            if event_driven {
                return disabled;
            }
            return context
                .cast::<ITfCompartmentMgr>()
                .is_ok_and(|manager| compartments_disable_input(&manager));
        }

        // Unadvise old context sinks before attaching to the new context.
        let old_watch = self.disabled_watch.borrow_mut().take();
        drop(old_watch);

        let mut watch = CompartmentWatch::new([
            GUID_COMPARTMENT_KEYBOARD_DISABLED,
            GUID_COMPARTMENT_EMPTYCONTEXT,
        ]);
        if let Ok(manager) = context.cast::<ITfCompartmentMgr>() {
            let disabled_compartment =
                unsafe { manager.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED) }.ok();
            let empty_compartment =
                unsafe { manager.GetCompartment(&GUID_COMPARTMENT_EMPTYCONTEXT) }.ok();
            let weak_state = self.self_weak.clone();
            watch.attach_compartments([disabled_compartment, empty_compartment], move |guid| {
                if let Some(state) = weak_state.upgrade() {
                    state.on_context_compartment_changed(key, guid);
                }
            });
        } else {
            watch.attach_compartments([None, None], |_| {});
        }

        let entry = ContextDisabledWatch {
            context_key: key,
            watch,
        };
        let disabled = entry.is_disabled();
        super::replace_slot(&self.disabled_watch, Some(entry));
        disabled
    }

    fn on_context_compartment_changed(&self, context_key: usize, guid: windows::core::GUID) {
        let refresh = {
            let slot = self.disabled_watch.borrow();
            let Some(entry) = slot.as_ref().filter(|w| w.context_key == context_key) else {
                return;
            };
            entry.watch.prepare_refresh(Some(guid))
        };
        let values = refresh.read();
        let now_disabled = {
            let mut slot = self.disabled_watch.borrow_mut();
            let Some(entry) = slot.as_mut().filter(|w| w.context_key == context_key) else {
                return;
            };
            entry.watch.apply_refresh(values);
            entry.is_disabled()
        };
        if now_disabled {
            self.request_disabled_input_cancellation();
        }
    }

    pub(super) fn request_disabled_input_cancellation(&self) {
        if self.busy.get() {
            self.pending_disabled_cancellation.set(true);
        } else {
            self.cancel_disabled_input();
        }
    }

    pub(super) fn allow_input_context(&self, context: Option<&ITfContext>) -> bool {
        let Some(context) = context else {
            return false;
        };
        if !self.mode.input_open() {
            self.cancel_disabled_input();
            return false;
        }
        if !self.is_context_disabled(context) {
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
        self.end_session(
            None,
            EndSessionDisposition::CancelComposition,
            true,
            "disabled_input",
        );
    }

    pub(super) fn is_active_context(&self, key: usize) -> bool {
        self.active_context
            .borrow()
            .as_ref()
            .is_some_and(|state| state.key == key)
    }

    pub(super) fn reconcile_input_mode(&self) {
        if !self.mode.is_event_driven() {
            self.mode.refresh();
        }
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
            .is_some_and(|context| self.is_context_disabled(&context));
        if self.mode.input_open() && !context_disabled {
            self.end_session(
                None,
                EndSessionDisposition::TeardownCached,
                false,
                "input_mode_changed",
            );
        } else {
            self.cancel_disabled_input();
        }
        tsf_debug!(
            "input mode changed to {}",
            match self.mode.mode() {
                InputMode::Chinese => "chinese",
                InputMode::English => "english",
            }
        );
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
            let next_generation = if health.connected {
                tsf_debug!(
                    "engine connection changed (generation {} -> {})",
                    self.generation.get(),
                    health.generation
                );
                self.preflight.replace(client.preflight_rules());
                self.needs_dictionary_guide
                    .set(client.needs_dictionary_guide());
                health.generation
            } else {
                tsf_debug!(
                    "engine connection lost (generation {} -> 0)",
                    self.generation.get()
                );
                self.preflight.replace(Arc::from([]));
                self.needs_dictionary_guide.set(false);
                0
            };
            drop(engine);
            self.end_session(
                None,
                EndSessionDisposition::TeardownCached,
                false,
                "engine_connection_changed",
            );
            self.generation.set(next_generation);
        }
    }

    /// Drops backend composition state when the host ends the TSF composition.
    pub(super) fn on_composition_terminated(&self, key: usize) {
        self.end_session(
            Some(key),
            EndSessionDisposition::None,
            false,
            "host_composition_terminated",
        );
    }

    pub(super) fn on_document_focus(&self, focus: Option<&ITfDocumentMgr>) {
        self.reconcile_input_mode();
        let context = focus.and_then(|document| unsafe { document.GetTop() }.ok());
        if context.is_some() && !self.allow_input_context(context.as_ref()) {
            return;
        }
        let active = self.active_context.borrow().as_ref().map(|state| {
            (
                state.key,
                state
                    .document_manager
                    .as_ref()
                    .zip(focus)
                    .is_some_and(|(candidate, focused)| {
                        edit_session::com_identity(candidate) == edit_session::com_identity(focused)
                    }),
            )
        });
        match active {
            Some((key, matches_active_document)) => {
                tsf_debug!(
                    "document focus changed active_context={key:#x} matches_active_document={matches_active_document}"
                );
                // `end_session` performs the single candidate-surface clear when
                // the focused document no longer matches the active context.
                if !matches_active_document {
                    self.end_session(
                        Some(key),
                        EndSessionDisposition::TeardownCached,
                        true,
                        "document_focus_left",
                    );
                }
            }
            // No active context to end, so take the candidate surface off screen
            // directly instead of relying on `end_session`.
            None => self.presenter.clear(),
        }
    }

    pub(super) fn on_service_focus_lost(&self) {
        let old_watch = self.disabled_watch.borrow_mut().take();
        drop(old_watch);
        self.end_session(
            None,
            EndSessionDisposition::TeardownCached,
            true,
            "service_focus_lost",
        );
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
            client.request(&EngineRequest::Attach)
        };
        match response {
            Ok(EngineResponse::Update(edit)) => {
                let _ = self.store_edit(key, edit);
                true
            }
            Ok(EngineResponse::Error { code }) => {
                tsf_debug!("attach rejected ({code})");
                false
            }
            Ok(_) => false,
            Err(error) => {
                tsf_debug!("attach failed: {error}");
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
            self.end_session(
                None,
                EndSessionDisposition::TeardownCached,
                true,
                "context_identity_changed",
            );
        } else {
            self.presenter.clear();
        }
        let composition = Rc::new(RefCell::new(CompositionSlot::default()));
        let anchor = Rc::new(RefCell::new(RECT::default()));
        let cursor_utf16 = Rc::new(Cell::new(0));
        let (layout_source, layout_sink_cookie, edit_sink_cookie) =
            edit_session::advise_layout_sink(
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
            session: None,
            last_presentation: None,
            composition,
            anchor,
            cursor_utf16,
            layout_source,
            layout_sink_cookie,
            edit_sink_cookie,
        };
        self.presenter.set_active_context(document_manager);
        super::replace_slot(&self.active_context, Some(state));
        Ok(())
    }

    /// Drops every backend session and takes the candidate surface off
    /// screen, so a stopped text service cannot leave a window behind.
    pub(super) fn detach_all(&self) {
        self.end_session(
            None,
            EndSessionDisposition::TeardownCached,
            true,
            "text_service_detached",
        );
    }
}
