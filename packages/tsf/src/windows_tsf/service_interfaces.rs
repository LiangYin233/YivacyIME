use super::*;
use windows::Win32::UI::TextServices::{
    TF_MOD_IGNORE_ALL_MODIFIER, TF_MOD_ON_KEYUP, TF_PRESERVEDKEY,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PreservedKey {
    virtual_key: u16,
    phase: KeyEventPhase,
}

impl PreservedKey {
    fn guid(self) -> GUID {
        const NAMESPACE: u128 = 0x939cbbfd_29be_4ad9_a9ea_0f7f78b00000;
        GUID::from_u128(
            NAMESPACE
                | (u128::from(self.virtual_key) << 1)
                | u128::from(self.phase == KeyEventPhase::Up),
        )
    }

    fn key(self) -> TF_PRESERVEDKEY {
        TF_PRESERVEDKEY {
            uVKey: u32::from(self.virtual_key),
            // The engine resolves modifiers, mapping conditions and outputs.
            uModifiers: TF_MOD_IGNORE_ALL_MODIFIER
                | if self.phase == KeyEventPhase::Up {
                    TF_MOD_ON_KEYUP
                } else {
                    0
                },
        }
    }
}

fn all_preserved_keys() -> impl Iterator<Item = PreservedKey> {
    (1..=0xff).flat_map(|virtual_key| {
        [KeyEventPhase::Down, KeyEventPhase::Up].map(|phase| PreservedKey { virtual_key, phase })
    })
}

impl SharedState {
    fn take_preserved_key(&self, guid: &GUID) -> Option<(WPARAM, LPARAM)> {
        let phase = self
            .preserved_keys
            .borrow()
            .iter()
            .find(|key| key.guid() == *guid)?
            .phase;
        self.traced_key.take().filter(|(_, lparam)| {
            (lparam.0 as u32 & (1 << 31) != 0) == (phase == KeyEventPhase::Up)
        })
    }

    fn preserve_keys(&self, manager: &ITfKeystrokeMgr) -> windows::core::Result<()> {
        for key in all_preserved_keys() {
            unsafe {
                manager.PreserveKey(self.thread_id.get(), &key.guid(), &key.key(), &[])?;
            }
            self.preserved_keys.borrow_mut().push(key);
        }
        Ok(())
    }

    fn unpreserve_keys(&self, manager: &ITfKeystrokeMgr) -> windows::core::Result<()> {
        let mut result = Ok(());
        for key in self.preserved_keys.take() {
            if let Err(error) = unsafe { manager.UnpreserveKey(&key.guid(), &key.key()) } {
                result = Err(error);
            }
        }
        result
    }

    fn route_key_message(
        &self,
        context: Ref<ITfContext>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        self.traced_key.set(None);
        let _busy = self.enter_callback();
        if !self.allow_input_context(context.ok().ok()) {
            return Ok(false.into());
        }
        self.reconcile();
        self.apply_pending_candidate_actions();
        let event = normalize_key(wparam, lparam);
        let context = context.ok()?.clone();
        let key = edit_session::context_key(&context);
        Ok(self.apply_engine_key(&context, key, event).into())
    }
}

impl ITfTextInputProcessor_Impl for TextService_Impl {
    fn Activate(
        &self,
        thread_manager: Ref<ITfThreadMgr>,
        thread_id: u32,
    ) -> windows::core::Result<()> {
        tsf_debug("Activate entered");
        self.clear_candidate_refresh();
        self.wake_pending.set(false);
        runtime::runtime_log(&format!("Activate entered thread_id={thread_id}"));
        self.end_candidate_ui();
        self.remove_language_bar();
        self.notifier.borrow_mut().take();
        self.set_action_waker(None);
        self.transport.borrow_mut().take();
        self.engine.borrow_mut().take();
        self.thread_manager.borrow_mut().take();
        self.active_context.borrow_mut().take();
        self.generation.set(0);
        self.traced_key.set(None);
        self.thread_id.set(thread_id);
        self.busy.set(false);
        self.candidate_visibility
            .set(CandidateVisibility::default());
        self.thread_manager_event_cookies.set([None; 2]);
        let lifetime = ObjectLifetime::new();
        std::thread::Builder::new()
            .name("yivacy-runtime-start".into())
            .spawn(move || {
                let _lifetime = lifetime;
                runtime::ensure_runtime_processes();
            })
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
        let mut cookies = [None; 2];
        let registration = (|| {
            for (index, iid) in [ITfThreadMgrEventSink::IID, ITfKeyTraceEventSink::IID]
                .into_iter()
                .enumerate()
            {
                cookies[index] = Some(unsafe { event_source.AdviseSink(&iid, &event_sink)? });
            }
            self.preserve_keys(&keystroke_manager)
        })();
        if let Err(error) = registration {
            let _ = self.unpreserve_keys(&keystroke_manager);
            for cookie in cookies.into_iter().flatten() {
                let _ = unsafe { event_source.UnadviseSink(cookie) };
            }
            let _ = unsafe { keystroke_manager.UnadviseKeyEventSink(thread_id) };
            return Err(error);
        }
        self.thread_manager_event_cookies.set(cookies);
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
                self.set_action_waker(Some(waker));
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
                if let Some(waker) = self.action_waker() {
                    client.set_connection_waker(move || {
                        let _ = waker.wake();
                    });
                }
                self.engine.borrow_mut().replace(client);
            }
            Err(error) => {
                tsf_debug(&format!(
                    "engine client startup failed (error {})",
                    error.raw_os_error().unwrap_or_default()
                ));
            }
        }
        self.reconcile();
        tsf_debug("Activate completed");
        runtime::runtime_log("Activate completed");
        Ok(())
    }

    fn Deactivate(&self) -> windows::core::Result<()> {
        tsf_debug("Deactivate entered");
        self.clear_candidate_refresh();
        self.wake_pending.set(false);
        // Drop the wake window first, so a message that is already queued
        // cannot apply an action while the transport is being torn down.
        self.notifier.borrow_mut().take();
        self.set_action_waker(None);
        self.busy.set(false);
        self.detach_all();
        self.traced_key.set(None);
        self.end_candidate_ui();
        self.remove_language_bar();
        self.transport.borrow_mut().take();
        self.engine.borrow_mut().take();
        let manager = self.thread_manager.borrow_mut().take();
        let thread_id = self.thread_id.replace(0);
        self.active_context.borrow_mut().take();
        if let Some(manager) = manager {
            let event_unadvise = manager.cast::<ITfSource>().and_then(|event_source| {
                let mut result = Ok(());
                for cookie in self
                    .thread_manager_event_cookies
                    .take()
                    .into_iter()
                    .flatten()
                {
                    if let Err(error) = unsafe { event_source.UnadviseSink(cookie) } {
                        result = Err(error);
                    }
                }
                result
            });
            let key_unadvise =
                manager
                    .cast::<ITfKeystrokeMgr>()
                    .and_then(|keystroke_manager| unsafe {
                        let unpreserve = self.unpreserve_keys(&keystroke_manager);
                        let unadvise = keystroke_manager.UnadviseKeyEventSink(thread_id);
                        unpreserve?;
                        unadvise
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
        // Route enabled-context keys in OnKeyDown without probing the engine here.
        let _busy = self.enter_callback();
        if !self.allow_input_context(context.ok().ok()) {
            return Ok(false.into());
        }
        self.reconcile();
        let _ = (wparam, lparam);
        Ok(true.into())
    }

    fn OnTestKeyUp(
        &self,
        context: Ref<ITfContext>,
        _wparam: windows::Win32::Foundation::WPARAM,
        _lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        let _busy = self.enter_callback();
        Ok(self.allow_input_context(context.ok().ok()).into())
    }

    fn OnKeyDown(
        &self,
        context: Ref<ITfContext>,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        self.route_key_message(context, wparam, lparam)
    }

    fn OnKeyUp(
        &self,
        context: Ref<ITfContext>,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        self.route_key_message(context, wparam, lparam)
    }

    fn OnPreservedKey(
        &self,
        context: Ref<ITfContext>,
        guid: *const GUID,
    ) -> windows::core::Result<windows::core::BOOL> {
        let Some((wparam, lparam)) = self.take_preserved_key(unsafe { &*guid }) else {
            return Ok(false.into());
        };
        self.route_key_message(context, wparam, lparam)
    }
}

impl ITfKeyTraceEventSink_Impl for TextService_Impl {
    fn OnKeyTraceDown(&self, wparam: WPARAM, lparam: LPARAM) -> windows::core::Result<()> {
        self.traced_key.set(Some((wparam, lparam)));
        Ok(())
    }

    fn OnKeyTraceUp(&self, wparam: WPARAM, lparam: LPARAM) -> windows::core::Result<()> {
        self.traced_key.set(Some((wparam, lparam)));
        Ok(())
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
        self.allow_input_context(self.focused_context().as_ref());
        Ok(())
    }

    fn OnPopContext(&self, _context: Ref<ITfContext>) -> windows::core::Result<()> {
        self.allow_input_context(self.focused_context().as_ref());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(service_interfaces);
}
