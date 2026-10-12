use super::*;

impl ITfTextInputProcessor_Impl for TextService_Impl {
    fn Activate(
        &self,
        thread_manager: Ref<ITfThreadMgr>,
        thread_id: u32,
    ) -> windows::core::Result<()> {
        tsf_debug("Activate entered");
        runtime::runtime_log(&format!("Activate entered thread_id={thread_id}"));
        self.remove_language_bar();
        self.notifier.borrow_mut().take();
        self.transport.borrow_mut().take();
        self.engine.borrow_mut().take();
        self.thread_manager.borrow_mut().take();
        self.active_context.borrow_mut().take();
        self.generation.set(0);
        self.thread_id.set(thread_id);
        self.busy.set(false);
        self.candidate_revision.set(0);
        self.candidate_visibility
            .set(CandidateVisibility::default());
        self.thread_manager_event_cookie.set(None);
        runtime::ensure_runtime_processes();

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
        let focus_sink: ITfThreadMgrEventSink = self.to_interface();
        let focus_sink_unknown: IUnknown = focus_sink.cast()?;
        tsf_result("AdviseKeyEventSink", unsafe {
            keystroke_manager.AdviseKeyEventSink(thread_id, &key_sink, true)
        })?;
        let focus_cookie = match unsafe {
            event_source.AdviseSink(&ITfThreadMgrEventSink::IID, &focus_sink_unknown)
        } {
            Ok(cookie) => cookie,
            Err(error) => {
                let _ = unsafe { keystroke_manager.UnadviseKeyEventSink(thread_id) };
                return Err(error);
            }
        };
        self.thread_manager_event_cookie.set(Some(focus_cookie));
        self.thread_manager.borrow_mut().replace(manager);
        match CandidateTransport::start() {
            Ok(transport) => {
                runtime::runtime_log("candidate transport started");
                self.transport.borrow_mut().replace(transport);
            }
            Err(error) => {
                runtime::runtime_log(&format!(
                    "candidate transport startup failed error={}",
                    error
                ));
                tsf_debug(&format!(
                    "candidate transport startup failed (error {})",
                    error.raw_os_error().unwrap_or_default()
                ));
            }
        }
        // The wake window is what makes a candidate click apply at once: the
        // UI pipe worker posts it, and the host's message pump dispatches the
        // callback on this thread, the only thread allowed to edit the
        // active context this service owns. Without it a click still applies, but
        // only when the next key event drains the queue.
        let state = Rc::clone(&self.state);
        match ThreadNotifier::create(move || state.apply_woken_candidate_actions()) {
            Some(notifier) => {
                let waker = notifier.waker();
                if let Some(transport) = self.transport.borrow().as_ref() {
                    transport.set_action_waker(move || {
                        if !waker.wake() {
                            tsf_debug("candidate wake lost; the click waits for the next key");
                        }
                    });
                }
                self.notifier.borrow_mut().replace(notifier);
                tsf_debug("candidate wake window ready");
            }
            None => tsf_debug("candidate wake window unavailable; clicks wait for a key"),
        }
        match EngineClient::start(self.client_id.clone()) {
            Ok(client) => {
                tsf_debug(&format!(
                    "engine client started for client {}",
                    client.client_id()
                ));
                let connected = client.wait_connected(Duration::from_secs(2));
                tsf_debug(&format!(
                    "engine initial connection {}",
                    if connected { "ready" } else { "pending" }
                ));
                self.engine.borrow_mut().replace(client);
            }
            Err(error) => {
                tsf_debug(&format!(
                    "engine client startup failed (error {})",
                    error.raw_os_error().unwrap_or_default()
                ));
            }
        }
        self.thread_id.set(thread_id);
        tsf_debug("Activate completed");
        runtime::runtime_log("Activate completed");
        Ok(())
    }

    fn Deactivate(&self) -> windows::core::Result<()> {
        tsf_debug("Deactivate entered");
        // Drop the wake window first, so a message that is already queued
        // cannot apply an action while the transport is being torn down.
        self.notifier.borrow_mut().take();
        self.busy.set(false);
        self.detach_all();
        self.remove_language_bar();
        self.transport.borrow_mut().take();
        self.engine.borrow_mut().take();
        let manager = self.thread_manager.borrow_mut().take();
        let thread_id = self.thread_id.replace(0);
        self.active_context.borrow_mut().take();
        if let Some(manager) = manager {
            let event_unadvise = if let Some(cookie) = self.thread_manager_event_cookie.take() {
                manager
                    .cast::<ITfSource>()
                    .and_then(|event_source| unsafe { event_source.UnadviseSink(cookie) })
            } else {
                Ok(())
            };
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

impl ITfKeyEventSink_Impl for TextService_Impl {
    fn OnSetFocus(&self, foreground: windows::core::BOOL) -> windows::core::Result<()> {
        if !foreground.as_bool() {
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
        // The answer comes from the cached composition state, never from an
        // inter-process round trip. The reconciliation pass only reacts to a
        // backend that went away.
        let _busy = self.enter_callback();
        self.reconcile();
        let Ok(context) = context.ok() else {
            return Ok(false.into());
        };
        let event = normalize_key(wparam, lparam);
        let key = edit_session::context_key(context);
        match route_for_mode(self.mode.mode(), event, self.key_state(key)) {
            KeyRoute::PassThrough => Ok(false.into()),
            KeyRoute::Action(_) if !self.engine_connected() => {
                tsf_debug("engine unavailable; key passed through");
                Ok(false.into())
            }
            KeyRoute::Action(_) => Ok(true.into()),
            KeyRoute::ToggleMode => Ok(true.into()),
            KeyRoute::EndComposition => {
                // A key the profile cannot accept must not leave its
                // composition behind, and only here is the document still
                // ours to end: the TSF contract routes a key refused by
                // `OnTestKeyDown` straight to the host, so `OnKeyDown` is
                // not asked again and the host would otherwise type the
                // character into a live composition. Ending is idempotent -
                // a second call sees no composition - so a host that does
                // re-ask (or never asks here at all) lands on the same
                // state through `OnKeyDown`.
                self.end_composition_for_host(key);
                Ok(false.into())
            }
        }
    }

    fn OnTestKeyUp(
        &self,
        _context: Ref<ITfContext>,
        _wparam: windows::Win32::Foundation::WPARAM,
        _lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        Ok(false.into())
    }

    fn OnKeyDown(
        &self,
        context: Ref<ITfContext>,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        let _busy = self.enter_callback();
        self.reconcile();
        self.apply_pending_candidate_actions();
        let event = normalize_key(wparam, lparam);
        let context = context.ok()?.clone();
        let key = edit_session::context_key(&context);
        match route_for_mode(self.mode.mode(), event, self.key_state(key)) {
            KeyRoute::PassThrough => Ok(false.into()),
            KeyRoute::ToggleMode => {
                if let Err(error) = self.mode.toggle() {
                    tsf_debug(&format!("Shift input mode toggle failed: {error}"));
                } else {
                    self.reconcile_input_mode();
                }
                Ok(true.into())
            }
            KeyRoute::EndComposition => {
                // Hosts that never call `OnTestKeyDown` (wordpad, for one)
                // route the key straight here, and a host that does re-ask
                // after refusing it lands here too; ending an already ended
                // composition is a no-op.
                self.end_composition_for_host(key);
                Ok(false.into())
            }
            KeyRoute::Action(action) => Ok(self.apply_host_action(&context, key, action).into()),
        }
    }

    fn OnKeyUp(
        &self,
        _context: Ref<ITfContext>,
        _wparam: windows::Win32::Foundation::WPARAM,
        _lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        Ok(false.into())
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
        Ok(())
    }

    fn OnPopContext(&self, _context: Ref<ITfContext>) -> windows::core::Result<()> {
        Ok(())
    }
}
