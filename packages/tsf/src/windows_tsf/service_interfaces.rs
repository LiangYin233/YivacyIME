use super::*;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use yivacy_ipc::engine::{KeyEventPhase, KeyStroke, TeardownPolicy};

impl SharedState {
    fn ensure_connections(&self) {
        if self.engine.borrow().is_none() {
            match EngineClient::start(self.client_id.clone()) {
                Ok(client) => {
                    tsf_debug!("engine client started for client {}", client.client_id());
                    client.set_action_waker(self.action_waker.get());
                    self.engine.borrow_mut().replace(client);
                }
                Err(error) => {
                    tsf_debug!(
                        "engine client startup failed (error {})",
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

    /// True when the engine awaits the release of this key.
    pub(super) fn awaits_release(&self, wparam: WPARAM, lparam: LPARAM) -> bool {
        matches!(
            self.tap_release.get(),
            Some(TapRelease::Engine { identity, .. }) if identity == key_identity(wparam, lparam)
        )
    }

    /// Consumes the awaited tap state if this release matches it.
    pub(super) fn take_awaited_release(
        &self,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<TapRelease> {
        let tap = self.tap_release.get()?;
        if tap.identity() == key_identity(wparam, lparam) {
            self.tap_release.set(None);
            Some(tap)
        } else {
            None
        }
    }

    /// Marks a non-local tap gesture as chorded, or cancels an armed local toggle.
    pub(super) fn mark_tap_chorded(&self, identity: KeyIdentity, repeat: bool) {
        match self.tap_release.get() {
            Some(TapRelease::LocalToggle { identity: armed }) if armed != identity || repeat => {
                self.tap_release.set(None);
            }
            Some(TapRelease::Engine {
                identity: armed,
                chorded: false,
            }) if armed != identity || repeat => {
                self.tap_release.set(Some(TapRelease::Engine {
                    identity: armed,
                    chorded: true,
                }));
            }
            _ => {}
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
        let (stroke, phase) = normalize_key(wparam, lparam);
        let identity = KeyIdentity::from(&stroke);
        let action = self.classify_key_for_engine(context_key, &stroke);
        let offer = action == KeyPreflightAction::Consume;
        match action {
            KeyPreflightAction::TapToggle => {
                let other_modifiers =
                    (stroke.modifiers.0 & !own_modifier_mask(stroke.virtual_key)) != 0;
                if !stroke.repeat && !other_modifiers && self.tap_release.get().is_none() {
                    self.tap_release
                        .set(Some(TapRelease::LocalToggle { identity }));
                } else {
                    self.mark_tap_chorded(identity, stroke.repeat);
                }
            }
            KeyPreflightAction::Consume => {
                self.mark_tap_chorded(identity, stroke.repeat);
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
            }
        }
        PreparedKey {
            identity,
            context_key,
            stroke: offer.then_some((stroke, phase)),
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
                        .split_once('\\')
                        .is_some_and(|(command, _)| command.eq_ignore_ascii_case("num"));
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

    fn route_key_release(
        &self,
        context: Ref<ITfContext>,
        stroke: KeyStroke,
        phase: KeyEventPhase,
        tap_chorded: bool,
    ) -> windows::core::Result<windows::core::BOOL> {
        let Some(_busy) = self.enter_key_callback(&context) else {
            return Ok(false.into());
        };
        self.apply_pending_candidate_actions();
        let context = context.ok()?.clone();
        let key = edit_session::com_identity(&context);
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
        guard_com("TextService::Activate", || {
            tsf_debug!("Activate entered thread_id={thread_id}");
            self.wake_pending.set(false);
            self.remove_language_bar();
            clear_slot(&self.notifier);
            self.set_action_waker(None);
            self.presenter.deactivate();
            clear_slot(&self.engine);
            clear_slot(&self.thread_manager);
            clear_slot(&self.active_context);
            clear_slot(&self.disabled_watch);
            self.tap_release.set(None);
            self.prepared_key.set(None);
            self.last_key_was_digit.set(false);
            self.preflight.replace(Arc::from([]));
            self.generation.set(0);
            self.thread_id.set(thread_id);
            self.busy.set(false);
            self.pending_disabled_cancellation.set(false);
            self.thread_manager_event_cookie.set(None);
            self.thread_focus_cookie.set(None);
            runtime::schedule_runtime_start()
                .map_err(|_| windows::core::Error::from_hresult(E_FAIL))?;

            let manager = thread_manager.ok()?.clone();
            let event_source: ITfSource = manager.cast()?;
            if let Err(error) = self.install_language_bar(&manager, thread_id) {
                crate::debug::runtime_log(&format!(
                    "language bar install failed hresult=0x{:08x}",
                    error.code().0 as u32
                ));
                tsf_error("language bar AddItem", &error);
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
            // The wake window is what makes a candidate click apply at once: the
            // engine pipe reader thread posts it, and the host's message pump dispatches the
            // callback on this thread, the only thread allowed to edit the
            // active context this service owns. Without it a click still applies, but
            // only when the next key event drains the queue.
            let state = Rc::clone(&self.state);
            match ThreadNotifier::create(move || state.apply_woken_candidate_actions()) {
                Some(notifier) => {
                    let waker = notifier.waker();
                    self.set_action_waker(Some(waker));
                    replace_slot(&self.notifier, Some(notifier));
                    tsf_debug!("candidate wake window ready");
                }
                None => tsf_debug!("candidate wake window unavailable; clicks wait for a key"),
            }
            self.reconcile();
            tsf_debug!("Activate completed");
            Ok(())
        })
    }

    fn Deactivate(&self) -> windows::core::Result<()> {
        guard_com("TextService::Deactivate", || {
            tsf_debug!("Deactivate entered");
            self.wake_pending.set(false);
            // Drop the wake window first, so a message that is already queued
            // cannot apply an action while the transport is being torn down.
            clear_slot(&self.notifier);
            self.set_action_waker(None);
            self.busy.set(false);
            self.pending_disabled_cancellation.set(false);
            self.prepared_key.set(None);
            self.last_key_was_digit.set(false);
            self.detach_all();
            self.presenter.deactivate();
            self.remove_language_bar();
            clear_slot(&self.engine);
            let manager = self.thread_manager.borrow_mut().take();
            let thread_id = self.thread_id.replace(0);
            clear_slot(&self.active_context);
            clear_slot(&self.disabled_watch);
            if let Some(manager) = manager {
                let source = manager.cast::<ITfSource>();
                let unadvise = |cookie: Option<u32>| -> windows::core::Result<()> {
                    let Some(cookie) = cookie else {
                        return Ok(());
                    };
                    let event_source = source.as_ref().map_err(Clone::clone)?;
                    unsafe { event_source.UnadviseSink(cookie) }
                };
                let thread_focus_unadvise = unadvise(self.thread_focus_cookie.take());
                let event_unadvise = unadvise(self.thread_manager_event_cookie.take());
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
            tsf_debug!("ActivateEx flags={flags:#x}");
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
            let offer = prepared.stroke.is_some();
            self.prepared_key.set(Some(prepared));
            Ok(offer.into())
        })
    }

    /// Only the release of a non-toggle tap key the engine awaits is offered to `OnKeyUp`.
    fn OnTestKeyUp(
        &self,
        context: Ref<ITfContext>,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        guard_com("TextService::OnTestKeyUp", || {
            let Some(tap) = self.tap_release.get() else {
                return Ok(false.into());
            };
            if tap.identity() != key_identity(wparam, lparam) {
                return Ok(false.into());
            }
            if matches!(tap, TapRelease::LocalToggle { .. }) {
                self.tap_release.set(None);
                self.complete_local_toggle(&context);
                return Ok(false.into());
            }
            let Some(_busy) = self.enter_key_callback(&context) else {
                return Ok(false.into());
            };
            Ok(self.awaits_release(wparam, lparam).into())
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
            let stroke =
                match self.prepared_key.take().filter(|prepared| {
                    prepared.identity == identity && prepared.context_key == ctx_key
                }) {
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
        })
    }

    fn OnKeyUp(
        &self,
        context: Ref<ITfContext>,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        guard_com("TextService::OnKeyUp", || {
            let Some(tap) = self.take_awaited_release(wparam, lparam) else {
                return Ok(false.into());
            };
            let chorded = match tap {
                TapRelease::LocalToggle { .. } => {
                    self.complete_local_toggle(&context);
                    return Ok(false.into());
                }
                TapRelease::Engine { chorded, .. } => chorded,
            };
            let (stroke, phase) = normalize_key(wparam, lparam);
            self.route_key_release(context, stroke, phase, chorded)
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
