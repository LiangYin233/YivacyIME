use super::*;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use yivacy_ipc::engine::{KeyStroke, TeardownPolicy};

// A Ctrl+click or Ctrl+wheel may finish before Ctrl is released. Watch only
// the current host thread, and only for the duration of an armed Ctrl tap.
thread_local! {
    static MOUSE_CHORDED: Cell<bool> = const { Cell::new(false) };
}

pub(super) struct CtrlMouseWatch(windows::Win32::UI::WindowsAndMessaging::HHOOK);

impl CtrlMouseWatch {
    fn start() -> windows::core::Result<Self> {
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{SetWindowsHookExW, WH_MOUSE};
        MOUSE_CHORDED.set(false);
        unsafe { SetWindowsHookExW(WH_MOUSE, Some(mouse_event), None, GetCurrentThreadId()) }
            .map(Self)
    }
}

impl Drop for CtrlMouseWatch {
    fn drop(&mut self) {
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::UnhookWindowsHookEx(self.0) };
    }
}

unsafe extern "system" fn mouse_event(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEWHEEL,
        WM_RBUTTONDOWN, WM_XBUTTONDOWN,
    };
    if code >= 0
        && matches!(
            wparam.0 as u32,
            WM_LBUTTONDOWN
                | WM_RBUTTONDOWN
                | WM_MBUTTONDOWN
                | WM_XBUTTONDOWN
                | WM_MOUSEWHEEL
                | WM_MOUSEHWHEEL
        )
    {
        MOUSE_CHORDED.set(true);
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

impl SharedState {
    fn ensure_connections(&self) {
        if self.engine.borrow().is_none() {
            match EngineClient::start() {
                Ok(client) => {
                    tsf_log!(Debug, "engine client started");
                    client.set_action_waker(self.action_waker.get());
                    self.engine.borrow_mut().replace(client);
                }
                Err(error) => {
                    tsf_log!(
                        Error,
                        "failed to start engine client os_error={}",
                        error.raw_os_error().unwrap_or_default()
                    );
                }
            }
        }
    }

    /// Common entry of every key callback; `None` when the context takes no
    /// input.
    fn enter_key_callback(&self, context: &Ref<ITfContext>) -> Option<CallbackGuard<'_>> {
        let busy = self.enter_callback();
        self.ensure_connections();
        self.reconcile();
        self.allow_input_context(context.ok().ok()).then_some(busy)
    }

    /// Consumes an armed local toggle when this release matches it.
    fn take_local_toggle_release(&self, wparam: WPARAM, lparam: LPARAM) -> bool {
        if self.tap_release.get() != Some(key_identity(wparam, lparam)) {
            return false;
        }
        let chorded = self.ctrl_mouse.take().is_some() && MOUSE_CHORDED.get();
        self.tap_release.set(None);
        !chorded
    }

    pub(super) fn cancel_local_toggle(&self) {
        self.ctrl_mouse.set(None);
        self.tap_release.set(None);
    }

    fn arm_local_toggle(&self, identity: KeyIdentity) {
        if own_modifier_mask(identity.virtual_key) == yivacy_ipc::engine::KeyModifiers::CONTROL {
            match CtrlMouseWatch::start() {
                Ok(watch) => self.ctrl_mouse.set(Some(watch)),
                Err(error) => {
                    tsf_error("Ctrl mouse watch", &error);
                    return;
                }
            }
        }
        self.tap_release.set(Some(identity));
    }

    /// Cancels an armed local toggle on repeat or another key.
    pub(super) fn mark_tap_chorded(&self, identity: KeyIdentity, repeat: bool) {
        if self
            .tap_release
            .get()
            .is_some_and(|armed| armed != identity || repeat)
        {
            self.cancel_local_toggle();
        }
    }

    fn complete_local_toggle(&self, context: &Ref<ITfContext>) {
        if let Some(_busy) = self.enter_key_callback(context) {
            self.toggle_input_mode_local();
        }
    }

    /// Classifies a key-down with the local preflight without IPC.
    fn test_key_down(&self, context: &ITfContext, wparam: WPARAM, lparam: LPARAM) -> PreparedKey {
        let context_key = edit_session::com_identity(context);
        let stroke = normalize_key(wparam, lparam);
        let identity = KeyIdentity::from(&stroke);
        let action = match self.classify_key_for_engine(context_key, &stroke) {
            KeyPreflightAction::TapToggle => {
                let other_modifiers =
                    (stroke.modifiers.0 & !own_modifier_mask(stroke.virtual_key)) != 0;
                if !stroke.repeat && !other_modifiers && self.tap_release.get().is_none() {
                    self.arm_local_toggle(identity);
                } else {
                    self.mark_tap_chorded(identity, stroke.repeat);
                }
                None
            }
            KeyPreflightAction::ProbeEmptyPair => {
                self.mark_tap_chorded(identity, stroke.repeat);
                self.note_unclaimed_key_down(&stroke, false);
                edit_session::probe_empty_pair(self, context).map(PreparedAction::DeletePair)
            }
            KeyPreflightAction::Consume => {
                self.mark_tap_chorded(identity, stroke.repeat);
                Some(PreparedAction::Engine {
                    stroke,
                    symbol: None,
                })
            }
            KeyPreflightAction::PairedSymbol(symbol) => {
                self.mark_tap_chorded(identity, stroke.repeat);
                Some(PreparedAction::Engine {
                    stroke,
                    symbol: Some(symbol),
                })
            }
            KeyPreflightAction::PassThrough => {
                let composing = self
                    .active_context
                    .borrow()
                    .as_ref()
                    .filter(|state| state.key == context_key)
                    .is_some_and(ContextState::composing);
                self.note_unclaimed_key_down(&stroke, composing);
                self.mark_tap_chorded(identity, stroke.repeat);
                None
            }
        };
        PreparedKey {
            identity,
            context_key,
            action,
        }
    }

    /// The key-down half of the engine decision, answered without IPC.
    fn classify_key_for_engine(&self, key: usize, stroke: &KeyStroke) -> KeyPreflightAction {
        let (composing, num_extension_mode) = self
            .active_context
            .borrow()
            .as_ref()
            .filter(|state| state.key == key)
            .and_then(|state| state.session.as_ref())
            .map_or((false, false), |edit| {
                let num_extension_mode = edit.teardown_policy == TeardownPolicy::CancelComposition
                    && edit
                        .preedit
                        .get(..4)
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("uusz"));
                (edit.composing, num_extension_mode)
            });
        classify_preflight(
            self.preflight.borrow().as_ref(),
            stroke,
            self.mode.mode(),
            composing,
            num_extension_mode,
        )
    }

    /// Re-reads the context stack after the host pushes or pops a context.
    fn on_context_stack_changed(&self) {
        self.reconcile();
        self.allow_input_context(self.focused_context().as_ref());
    }
}

impl TextService_Impl {
    fn reset_notifier(&self) {
        self.set_action_waker(None);
        clear_slot(&self.notifier);
    }

    fn reset_runtime_state(&self) {
        self.busy.set(false);
        self.pending_disabled_cancellation.set(false);
        self.prepared_key.set(None);
        self.last_key_was_digit.set(false);
    }

    fn reset_context(&self) {
        clear_slot(&self.active_context);
        clear_slot(&self.disabled_watch);
    }
}

impl TextService_Impl {
    fn teardown_active_state(&self, detach_sessions: bool) -> windows::core::Result<()> {
        self.wake_pending.set(false);
        // Drop the wake window first, so a message that is already queued
        // cannot apply an action while the transport is being torn down.
        self.reset_notifier();
        self.reset_runtime_state();
        if detach_sessions {
            self.detach_all();
        }
        self.presenter.deactivate();
        self.remove_language_bar();
        clear_slot(&self.engine);
        let manager = self.thread_manager.borrow_mut().take();
        let thread_id = self.thread_id.replace(0);
        self.reset_context();
        self.cancel_local_toggle();
        self.preflight.replace(Arc::from([]));
        self.needs_dictionary_guide.set(false);
        self.generation.set(0);
        let focus_cookie = self.thread_focus_cookie.take();
        let event_cookie = self.thread_manager_event_cookie.take();
        if let Some(manager) = manager {
            let source = manager.cast::<ITfSource>();
            let unadvise = |cookie: Option<u32>| -> windows::core::Result<()> {
                let Some(cookie) = cookie else {
                    return Ok(());
                };
                let event_source = source.as_ref().map_err(Clone::clone)?;
                unsafe { event_source.UnadviseSink(cookie) }
            };
            let thread_focus_unadvise = unadvise(focus_cookie);
            let event_unadvise = unadvise(event_cookie);
            let key_unadvise =
                manager
                    .cast::<ITfKeystrokeMgr>()
                    .and_then(|keystroke_manager| unsafe {
                        keystroke_manager.UnadviseKeyEventSink(thread_id)
                    });
            thread_focus_unadvise
                .and(event_unadvise)
                .and(key_unadvise)?;
        }
        Ok(())
    }

    fn handle_key_up(
        &self,
        context: Ref<ITfContext>,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        // The host may have tested a key without dispatching it. Release
        // its tracked range when the corresponding physical key is released.
        if let Some(prepared) = self.prepared_key.take()
            && prepared.identity != key_identity(wparam, lparam)
        {
            self.prepared_key.set(Some(prepared));
        }
        if self.take_local_toggle_release(wparam, lparam) {
            self.complete_local_toggle(&context);
        }
        Ok(false.into())
    }
}

impl ITfTextInputProcessor_Impl for TextService_Impl {
    fn Activate(
        &self,
        thread_manager: Ref<ITfThreadMgr>,
        thread_id: u32,
    ) -> windows::core::Result<()> {
        guard_com("TextService::Activate", || {
            tsf_log!(Debug, "activating TSF thread_id={thread_id}");
            let _ = self.teardown_active_state(false);
            self.thread_id.set(thread_id);
            runtime::schedule_runtime_start()
                .map_err(|_| windows::core::Error::from_hresult(E_FAIL))?;

            let manager = thread_manager.ok()?.clone();
            let event_source: ITfSource = manager.cast()?;
            if let Err(error) = self.install_language_bar(&manager, thread_id) {
                tsf_log!(
                    Warn,
                    "language bar install failed hresult=0x{:08x}",
                    error.code().0 as u32
                );
            }
            let (event_sink, focus_cookie) = (|| -> windows::core::Result<_> {
                let key_sink: ITfKeyEventSink = self.to_interface();
                let keystroke_manager: ITfKeystrokeMgr =
                    tsf_result("QueryInterface(ITfKeystrokeMgr)", manager.cast())?;
                let event_sink: IUnknown = key_sink.cast()?;
                tsf_result("AdviseKeyEventSink", unsafe {
                    keystroke_manager.AdviseKeyEventSink(thread_id, &key_sink, true)
                })?;
                let focus_cookie =
                    unsafe { event_source.AdviseSink(&ITfThreadMgrEventSink::IID, &event_sink) }
                        .inspect_err(|_| {
                            let _ = unsafe { keystroke_manager.UnadviseKeyEventSink(thread_id) };
                        })?;
                Ok((event_sink, focus_cookie))
            })()
            .inspect_err(|_| self.remove_language_bar())?;
            self.thread_manager_event_cookie.set(Some(focus_cookie));
            if let Ok(thread_focus_cookie) =
                unsafe { event_source.AdviseSink(&ITfThreadFocusSink::IID, &event_sink) }
            {
                self.thread_focus_cookie.set(Some(thread_focus_cookie));
            }
            self.presenter.activate(&manager);
            replace_slot(&self.thread_manager, Some(manager));
            // Only the TSF apartment can edit its context; the wake window lets
            // background pipe pushes dispatch immediately on this thread.
            let state = Rc::clone(&self.state);
            match ThreadNotifier::create(move || state.apply_woken_candidate_actions()) {
                Some(notifier) => {
                    let waker = notifier.waker();
                    self.set_action_waker(Some(waker));
                    replace_slot(&self.notifier, Some(notifier));
                    tsf_log!(Debug, "candidate wake window ready");
                }
                None => tsf_log!(
                    Debug,
                    "candidate wake window unavailable, clicks deferred until next key"
                ),
            }
            self.reconcile();
            tsf_log!(Info, "TSF activated");
            Ok(())
        })
    }

    fn Deactivate(&self) -> windows::core::Result<()> {
        guard_com("TextService::Deactivate", || {
            tsf_log!(Info, "deactivating TSF");
            self.teardown_active_state(true)
        })
    }
}

impl windows::Win32::UI::TextServices::ITfTextInputProcessorEx_Impl for TextService_Impl {
    fn ActivateEx(
        &self,
        manager: Ref<ITfThreadMgr>,
        client_id: u32,
        flags: u32,
    ) -> windows::core::Result<()> {
        guard_com("TextService::ActivateEx", || {
            tsf_log!(Debug, "extended activation flags={flags:#x}");
            ITfTextInputProcessor_Impl::Activate(self, manager, client_id)
        })
    }
}

impl ITfKeyEventSink_Impl for TextService_Impl {
    fn OnSetFocus(&self, foreground: windows::core::BOOL) -> windows::core::Result<()> {
        guard_com("TextService::OnSetFocus", || {
            if foreground.as_bool() {
                self.ensure_connections();
                self.reconcile();
            } else {
                self.on_service_focus_lost();
            }
            Ok(())
        })
    }

    fn OnTestKeyDown(
        &self,
        context: Ref<ITfContext>,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        guard_com("TextService::OnTestKeyDown", || {
            // Claim only the keys the engine consumes: a host that took a claimed
            // key does not reliably hand it back when OnKeyDown declines it.
            self.prepared_key.set(None);
            let Some(_busy) = self.enter_key_callback(&context) else {
                return Ok(false.into());
            };
            if self.generation.get() == 0 {
                runtime::schedule_runtime_start_on_demand();
                return Ok(false.into());
            }
            let Ok(raw_context) = context.ok() else {
                return Ok(false.into());
            };
            let prepared = self.test_key_down(raw_context, wparam, lparam);
            let offer = prepared.action.is_some();
            self.prepared_key.set(Some(prepared));
            Ok(offer.into())
        })
    }

    /// Only the release of an armed local toggle is handled on key up.
    fn OnTestKeyUp(
        &self,
        context: Ref<ITfContext>,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        guard_com("TextService::OnTestKeyUp", || {
            self.handle_key_up(context, wparam, lparam)
        })
    }

    fn OnKeyDown(
        &self,
        context: Ref<ITfContext>,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        guard_com("TextService::OnKeyDown", || {
            let Ok(raw_context) = context.ok() else {
                self.prepared_key.set(None);
                return Ok(false.into());
            };
            let identity = key_identity(wparam, lparam);
            let ctx_key = edit_session::com_identity(raw_context);
            let Some(_busy) = self.enter_key_callback(&context) else {
                self.prepared_key.set(None);
                return Ok(false.into());
            };
            let prepared =
                match self.prepared_key.take().filter(|prepared| {
                    prepared.identity == identity && prepared.context_key == ctx_key
                }) {
                    Some(prepared) => prepared,
                    // Some hosts deliver a key without testing it first.
                    None => self.test_key_down(raw_context, wparam, lparam),
                };
            let handled = match prepared.action {
                None => false,
                Some(PreparedAction::DeletePair(pair)) => {
                    edit_session::delete_empty_pair(self, raw_context, pair)
                }
                Some(PreparedAction::Engine { stroke, symbol }) => {
                    self.apply_pending_candidate_actions();
                    self.apply_engine_key(raw_context, ctx_key, stroke, symbol)
                }
            };
            Ok(handled.into())
        })
    }

    fn OnKeyUp(
        &self,
        context: Ref<ITfContext>,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        guard_com("TextService::OnKeyUp", || {
            self.handle_key_up(context, wparam, lparam)
        })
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
        guard_com("ITfThreadMgrEventSink::OnSetFocus", || {
            self.on_document_focus(focused_document.ok().ok());
            Ok(())
        })
    }

    fn OnPushContext(&self, _context: Ref<ITfContext>) -> windows::core::Result<()> {
        guard_com("ITfThreadMgrEventSink::OnPushContext", || {
            self.on_context_stack_changed();
            Ok(())
        })
    }

    fn OnPopContext(&self, _context: Ref<ITfContext>) -> windows::core::Result<()> {
        guard_com("ITfThreadMgrEventSink::OnPopContext", || {
            self.on_context_stack_changed();
            Ok(())
        })
    }
}

impl ITfThreadFocusSink_Impl for TextService_Impl {
    fn OnSetThreadFocus(&self) -> windows::core::Result<()> {
        guard_com("ITfThreadFocusSink::OnSetThreadFocus", || {
            self.reconcile();
            Ok(())
        })
    }

    fn OnKillThreadFocus(&self) -> windows::core::Result<()> {
        guard_com("ITfThreadFocusSink::OnKillThreadFocus", || {
            self.on_service_focus_lost();
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(service_interfaces);
}
