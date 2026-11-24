use super::*;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use yivacy_ipc::engine::{KeyEventPhase, KeyStrokeView, TeardownPolicy};

impl SharedState {
    fn ensure_connections(&self) {
        if self.engine.borrow().is_none() {
            match EngineClient::start(self.client_id.clone()) {
                Ok(client) => {
                    tsf_debug(&format!(
                        "engine client started for client {}",
                        client.client_id()
                    ));
                    client.set_connection_waker(self.action_waker.get());
                    self.engine.borrow_mut().replace(client);
                }
                Err(error) => {
                    tsf_debug(&format!(
                        "engine client startup failed (error {})",
                        error.raw_os_error().unwrap_or_default()
                    ));
                }
            }
        }
        self.presenter.ensure_transport_started(&self.client_id);
    }

    /// Common entry of every key callback; `None` when the context takes no
    /// input.
    fn enter_key_callback(&self, context: &Ref<ITfContext>) -> Option<CallbackGuard<'_>> {
        let busy = self.enter_callback();
        self.ensure_connections();
        self.reconcile();
        self.allow_input_context(context.ok().ok()).then_some(busy)
    }

    /// True when the engine waits for the release of this key.
    pub(super) fn awaits_release(&self, wparam: WPARAM, lparam: LPARAM) -> bool {
        self.tap_release
            .get()
            .is_some_and(|tap| tap.identity == key_identity(wparam, lparam))
    }

    /// Consumes the awaited tap state if this release matches it.
    pub(super) fn take_awaited_release(
        &self,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<TapRelease> {
        let tap = self.tap_release.get()?;
        if tap.identity == key_identity(wparam, lparam) {
            self.tap_release.set(None);
            Some(tap)
        } else {
            None
        }
    }

    /// Records that another key press intervened while awaiting a tap release.
    pub(super) fn mark_tap_chorded(&self, identity: KeyIdentity, repeat: bool) {
        if let Some(mut tap) = self.tap_release.get() {
            if tap.identity != identity || repeat {
                tap.chorded = true;
                self.tap_release.set(Some(tap));
            }
        }
    }

    /// Classifies a key-down with the local preflight without IPC.
    fn test_key_down(&self, context: &ITfContext, wparam: WPARAM, lparam: LPARAM) -> PreparedKey {
        let context_key = edit_session::context_key(context);
        let (stroke, phase) = normalize_key(wparam, lparam);
        let identity = KeyIdentity::from(&stroke);
        let offer = self.offers_key_to_engine(context_key, &stroke);
        if !offer {
            let composing = self
                .active_context
                .borrow()
                .as_ref()
                .filter(|state| state.key == context_key)
                .is_some_and(ContextState::composing);
            self.note_unclaimed_key_down(&stroke, composing);
            self.mark_tap_chorded(identity, stroke.repeat);
        }
        PreparedKey {
            identity,
            context_key,
            stroke: offer.then_some((stroke, phase)),
        }
    }

    /// The key-down half of the engine decision, answered without IPC.
    fn offers_key_to_engine(&self, key: usize, stroke: &KeyStrokeView) -> bool {
        let (composing, extension_mode) = self
            .active_context
            .borrow()
            .as_ref()
            .filter(|state| state.key == key)
            .and_then(|state| state.view.as_ref())
            .map_or((false, false), |view| {
                (
                    view.composing,
                    view.teardown_policy == TeardownPolicy::CancelComposition,
                )
            });
        self.preflight
            .borrow()
            .eats(stroke, self.mode.mode(), composing, extension_mode)
    }

    fn route_key_release(
        &self,
        context: Ref<ITfContext>,
        stroke: KeyStrokeView,
        phase: KeyEventPhase,
        tap_chorded: bool,
    ) -> windows::core::Result<windows::core::BOOL> {
        let Some(_busy) = self.enter_key_callback(&context) else {
            return Ok(false.into());
        };
        self.apply_pending_candidate_actions();
        let context = context.ok()?.clone();
        let key = edit_session::context_key(&context);
        Ok(self
            .apply_engine_key(&context, key, stroke, phase, tap_chorded)
            .into())
    }

    /// Re-reads the context stack after the host pushes or pops a context.
    fn on_context_stack_changed(&self) {
        self.reconcile();
        self.allow_input_context(self.focused_context().as_ref());
    }
}

impl ITfTextInputProcessor_Impl for TextService_Impl {
    fn Activate(
        &self,
        thread_manager: Ref<ITfThreadMgr>,
        thread_id: u32,
    ) -> windows::core::Result<()> {
        tsf_debug("Activate entered");
        self.refresh.cancel(self.engine.borrow().as_ref());
        self.wake_pending.set(false);
        runtime::runtime_log(&format!("Activate entered thread_id={thread_id}"));
        self.remove_language_bar();
        self.notifier.borrow_mut().take();
        self.set_action_waker(None);
        self.presenter.deactivate();
        self.engine.borrow_mut().take();
        self.thread_manager.borrow_mut().take();
        self.active_context.borrow_mut().take();
        self.tap_release.set(None);
        self.prepared_key.set(None);
        self.last_key_was_digit.set(false);
        self.preflight.replace(KeyPreflight::load());
        self.generation.set(0);
        self.thread_id.set(thread_id);
        self.busy.set(false);
        self.thread_manager_event_cookie.set(None);
        runtime::schedule_runtime_start()
            .map_err(|_| windows::core::Error::from_hresult(E_FAIL))?;

        let manager = thread_manager.ok()?.clone();
        let event_source: ITfSource = manager.cast()?;
        if let Err(error) = self.install_language_bar(&manager, thread_id) {
            runtime::runtime_log(&format!(
                "language bar install failed hresult=0x{:08x}",
                error.code().0 as u32
            ));
            tsf_error("language bar AddItem", &error);
        } else {
            runtime::runtime_log("language bar item registered");
        }
        let key_sink: ITfKeyEventSink = self.to_interface();
        let keystroke_manager: ITfKeystrokeMgr =
            tsf_result("QueryInterface(ITfKeystrokeMgr)", manager.cast())?;
        let event_sink: IUnknown = key_sink.cast()?;
        tsf_result("AdviseKeyEventSink", unsafe {
            keystroke_manager.AdviseKeyEventSink(thread_id, &key_sink, true)
        })?;
        let focus_cookie =
            match unsafe { event_source.AdviseSink(&ITfThreadMgrEventSink::IID, &event_sink) } {
                Ok(cookie) => cookie,
                Err(error) => {
                    let _ = unsafe { keystroke_manager.UnadviseKeyEventSink(thread_id) };
                    return Err(error);
                }
            };
        self.thread_manager_event_cookie.set(Some(focus_cookie));
        self.presenter.activate(&manager);
        self.thread_manager.borrow_mut().replace(manager);
        // The wake window is what makes a candidate click apply at once: the
        // UI pipe worker posts it, and the host's message pump dispatches the
        // callback on this thread, the only thread allowed to edit the
        // active context this service owns. Without it a click still applies, but
        // only when the next key event drains the queue.
        let state = Rc::clone(&self.state);
        match ThreadNotifier::create(move || state.apply_woken_candidate_actions()) {
            Some(notifier) => {
                let waker = notifier.waker();
                self.set_action_waker(Some(waker));
                self.notifier.borrow_mut().replace(notifier);
                tsf_debug("candidate wake window ready");
            }
            None => tsf_debug("candidate wake window unavailable; clicks wait for a key"),
        }
        self.reconcile();
        tsf_debug("Activate completed");
        runtime::runtime_log("Activate completed");
        Ok(())
    }

    fn Deactivate(&self) -> windows::core::Result<()> {
        tsf_debug("Deactivate entered");
        self.refresh.cancel(self.engine.borrow().as_ref());
        self.wake_pending.set(false);
        // Drop the wake window first, so a message that is already queued
        // cannot apply an action while the transport is being torn down.
        self.notifier.borrow_mut().take();
        self.set_action_waker(None);
        self.busy.set(false);
        self.prepared_key.set(None);
        self.last_key_was_digit.set(false);
        self.detach_all();
        self.presenter.deactivate();
        self.remove_language_bar();
        self.engine.borrow_mut().take();
        let manager = self.thread_manager.borrow_mut().take();
        let thread_id = self.thread_id.replace(0);
        self.active_context.borrow_mut().take();
        if let Some(manager) = manager {
            let event_unadvise = manager.cast::<ITfSource>().and_then(|event_source| {
                self.thread_manager_event_cookie
                    .take()
                    .map_or(Ok(()), |cookie| unsafe {
                        event_source.UnadviseSink(cookie)
                    })
            });
            let key_unadvise =
                manager
                    .cast::<ITfKeystrokeMgr>()
                    .and_then(|keystroke_manager| unsafe {
                        keystroke_manager.UnadviseKeyEventSink(thread_id)
                    });
            event_unadvise?;
            key_unadvise?;
        }
        Ok(())
    }
}

impl windows::Win32::UI::TextServices::ITfTextInputProcessorEx_Impl for TextService_Impl {
    fn ActivateEx(
        &self,
        manager: Ref<ITfThreadMgr>,
        client_id: u32,
        flags: u32,
    ) -> windows::core::Result<()> {
        tsf_debug(&format!("ActivateEx flags={flags:#x}"));
        ITfTextInputProcessor_Impl::Activate(self, manager, client_id)
    }
}

impl ITfKeyEventSink_Impl for TextService_Impl {
    fn OnSetFocus(&self, foreground: windows::core::BOOL) -> windows::core::Result<()> {
        if foreground.as_bool() {
            self.ensure_connections();
            self.reconcile();
        } else {
            self.on_service_focus_lost();
        }
        Ok(())
    }

    fn OnTestKeyDown(
        &self,
        context: Ref<ITfContext>,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        // Claim only the keys the engine consumes: a host that took a claimed
        // key does not reliably hand it back when OnKeyDown declines it.
        self.prepared_key.set(None);
        let Some(_busy) = self.enter_key_callback(&context) else {
            return Ok(false.into());
        };
        let Ok(raw_context) = context.ok() else {
            return Ok(false.into());
        };
        let prepared = self.test_key_down(raw_context, wparam, lparam);
        let offer = prepared.stroke.is_some();
        self.prepared_key.set(Some(prepared));
        Ok(offer.into())
    }

    /// Only the release of a key the engine awaits is offered to `OnKeyUp`.
    fn OnTestKeyUp(
        &self,
        context: Ref<ITfContext>,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        let Some(_busy) = self.enter_key_callback(&context) else {
            return Ok(false.into());
        };
        Ok(self.awaits_release(wparam, lparam).into())
    }

    fn OnKeyDown(
        &self,
        context: Ref<ITfContext>,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        let Ok(raw_context) = context.ok() else {
            self.prepared_key.set(None);
            return Ok(false.into());
        };
        let identity = key_identity(wparam, lparam);
        let ctx_key = edit_session::context_key(raw_context);
        let Some(_busy) = self.enter_key_callback(&context) else {
            self.prepared_key.set(None);
            return Ok(false.into());
        };
        let stroke = match self
            .prepared_key
            .take()
            .filter(|prepared| prepared.identity == identity && prepared.context_key == ctx_key)
        {
            Some(prepared) => prepared.stroke,
            // Some hosts deliver a key without testing it first.
            None => self.test_key_down(raw_context, wparam, lparam).stroke,
        };
        let Some((stroke, phase)) = stroke else {
            return Ok(false.into());
        };
        self.apply_pending_candidate_actions();
        let owned_context = raw_context.clone();
        Ok(self
            .apply_engine_key(&owned_context, ctx_key, stroke, phase, false)
            .into())
    }

    fn OnKeyUp(
        &self,
        context: Ref<ITfContext>,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        let Some(tap) = self.take_awaited_release(wparam, lparam) else {
            return Ok(false.into());
        };
        let (stroke, phase) = normalize_key(wparam, lparam);
        self.route_key_release(context, stroke, phase, tap.chorded)
    }

    fn OnPreservedKey(
        &self,
        _context: Ref<ITfContext>,
        _guid: *const GUID,
    ) -> windows::core::Result<windows::core::BOOL> {
        Ok(false.into())
    }
}

impl ITfThreadMgrEventSink_Impl for TextService_Impl {
    fn OnInitDocumentMgr(&self, _document: Ref<ITfDocumentMgr>) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnUninitDocumentMgr(&self, _document: Ref<ITfDocumentMgr>) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnSetFocus(
        &self,
        focused_document: Ref<ITfDocumentMgr>,
        _previous_document: Ref<ITfDocumentMgr>,
    ) -> windows::core::Result<()> {
        self.on_document_focus(focused_document.ok().ok());
        Ok(())
    }

    fn OnPushContext(&self, _context: Ref<ITfContext>) -> windows::core::Result<()> {
        self.on_context_stack_changed();
        Ok(())
    }

    fn OnPopContext(&self, _context: Ref<ITfContext>) -> windows::core::Result<()> {
        self.on_context_stack_changed();
        Ok(())
    }
}
