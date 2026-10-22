//! Physical-key normalization, deferred input, and engine key decisions.

use super::super::bridge::ascii_from_virtual_key;
use super::super::bridge::letter_from_virtual_key;
use super::super::bridge::literal_commit_view;
use super::super::bridge::InputMode;
use super::super::bridge::TsfKeyEvent;
use super::edit_session;
use super::{tsf_debug, tsf_error, SharedState, ViewApplyResult};
use std::rc::Rc;
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardState;
use windows::Win32::UI::Input::KeyboardAndMouse::ToUnicodeEx;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_CAPITAL;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_LWIN;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_MENU;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT;
use windows::Win32::UI::TextServices::ITfContext;
use yivacy_ipc::engine::EngineRequest;
use yivacy_ipc::engine::EngineResponse;
use yivacy_ipc::engine::InputMode as IpcInputMode;
use yivacy_ipc::engine::KeyContext;
use yivacy_ipc::engine::KeyDecisionResponse;
use yivacy_ipc::engine::KeyDisposition;
use yivacy_ipc::engine::KeyEventPhase;
use yivacy_ipc::engine::KeyModifiers;
use yivacy_ipc::engine::KeyRouteRequest;
use yivacy_ipc::engine::KeyStrokeView;

pub(super) fn safe_to_defer_text_key(event: TsfKeyEvent) -> bool {
    event.phase == KeyEventPhase::Down
        && event
            .unicode
            .is_some_and(|character| !character.is_control())
        && !event.modifiers.has_host_shortcut()
}

pub(super) fn normalize_key(
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> TsfKeyEvent {
    let virtual_key = u16::try_from(wparam.0).unwrap_or_default();
    let message_bits = lparam.0 as u32;
    let scan_code = ((message_bits >> 16) & 0xff) as u16;
    let extended = message_bits & (1 << 24) != 0;
    let repeat = message_bits & (1 << 30) != 0;
    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
    // The low-order bit of VK_CAPITAL is the toggle state, not the key state.
    let capital = unsafe { GetKeyState(VK_CAPITAL.0 as i32) } & 1 != 0;
    // The event reports the character the key actually types: only a
    // lowercase letter is a code character, and CapsLock alone decides
    // whether a letter starts a composition at all.
    let unicode = layout_character(virtual_key, scan_code, extended)
        .or_else(|| letter_from_virtual_key(virtual_key, shift, capital))
        .or_else(|| ascii_from_virtual_key(virtual_key));
    let mut modifiers = 0u16;
    if shift {
        modifiers |= KeyModifiers::SHIFT;
    }
    if unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0 {
        modifiers |= KeyModifiers::CONTROL;
    }
    if unsafe { GetKeyState(VK_MENU.0 as i32) } < 0 {
        modifiers |= KeyModifiers::ALT;
    }
    if unsafe { GetKeyState(VK_LWIN.0 as i32) } < 0 {
        modifiers |= KeyModifiers::SUPER;
    }
    TsfKeyEvent {
        phase: KeyEventPhase::Down,
        virtual_key,
        scan_code,
        extended,
        repeat,
        unicode,
        modifiers: KeyModifiers(modifiers),
        caps_lock: capital,
    }
}

pub(super) fn layout_character(virtual_key: u16, scan_code: u16, extended: bool) -> Option<char> {
    let mut keyboard_state = [0u8; 256];
    unsafe { GetKeyboardState(&mut keyboard_state) }.ok()?;
    let mut output = [0u16; 8];
    let scan = u32::from(scan_code) | (u32::from(extended) << 8);
    // Flag 0x4 asks Windows 10 and later to translate without mutating the
    // keyboard's dead-key state.
    let count = unsafe {
        ToUnicodeEx(
            u32::from(virtual_key),
            scan,
            &keyboard_state,
            &mut output,
            0x4,
            Some(GetKeyboardLayout(0)),
        )
    };
    if count <= 0 {
        return None;
    }
    char::decode_utf16(output[..usize::try_from(count).ok()?].iter().copied()).find_map(Result::ok)
}

impl SharedState {
    pub(super) fn defer_navigation_key(&self, key: usize, event: TsfKeyEvent) -> bool {
        if !self.navigation_pending(key) {
            return false;
        }
        let should_defer = self
            .active_context
            .borrow()
            .as_ref()
            .filter(|state| state.key == key)
            .is_some_and(|state| {
                safe_to_defer_text_key(event)
                    || (event.phase == KeyEventPhase::Up
                        && (state.navigation.has_queued_key_down(event)
                            || (matches!(event.virtual_key, 0x10 | 0xa0 | 0xa1)
                                && state.navigation.has_queued_shifted_key_down())))
            });
        if !should_defer {
            return false;
        }
        let queued = self
            .active_context
            .borrow_mut()
            .as_mut()
            .is_some_and(|state| state.navigation.push(event));
        if queued {
            true
        } else {
            self.degrade_all("navigation_key_queue_failed", false);
            false
        }
    }

    pub(super) fn apply_engine_key(
        &self,
        context: &ITfContext,
        key: usize,
        event: TsfKeyEvent,
    ) -> bool {
        if self.defer_navigation_key(key, event) {
            return true;
        }
        if !self.attach_context_for_key(context, key) {
            self.fail_key_event_to_host(key, event.phase, "attach_failed");
            return false;
        }
        let (viewport, navigation_pending) = self
            .active_context
            .borrow()
            .as_ref()
            .filter(|state| state.key == key)
            .map(|state| {
                let navigation_pending = state.navigation.pending();
                if state.navigation.pending() {
                    // This is still the last viewport the UI acknowledged.
                    (state.viewport.clone(), navigation_pending)
                } else {
                    (
                        state
                            .navigation
                            .current_viewport(state.viewport.as_ref())
                            .cloned(),
                        navigation_pending,
                    )
                }
            })
            .unwrap_or((None, false));
        let input_mode = match self.mode.mode() {
            InputMode::Chinese => IpcInputMode::Chinese,
            InputMode::English => IpcInputMode::English,
        };
        let stroke = KeyStrokeView {
            virtual_key: event.virtual_key,
            scan_code: event.scan_code,
            extended: event.extended,
            repeat: event.repeat,
            caps_lock: event.caps_lock,
            unicode: event.unicode,
            modifiers: event.modifiers,
        };
        self.interrupt_candidate_refresh(key, event, stroke, input_mode);
        let request = EngineRequest::RouteKeyEvent(KeyRouteRequest {
            stroke,
            phase: event.phase,
            context: KeyContext {
                input_mode,
                viewport,
                navigation_pending,
            },
        });
        self.route_key_event(key, event, request)
    }

    pub(super) fn route_key_event(
        &self,
        key: usize,
        event: TsfKeyEvent,
        request: EngineRequest,
    ) -> bool {
        let response = self
            .engine
            .borrow()
            .as_ref()
            .map(|client| client.route_key(&request));
        match response {
            Some(Ok(EngineResponse::KeyDecision(decision))) => {
                self.apply_key_decision(key, decision)
            }
            Some(Ok(EngineResponse::Error(error))) => {
                tsf_debug(&format!(
                    "key routing rejected context={key:#x} phase={:?} virtual_key={} code={}",
                    event.phase, event.virtual_key, error.code
                ));
                self.fail_key_event_to_host(key, event.phase, "key_routing_rejected");
                false
            }
            Some(Ok(_)) => {
                tsf_debug(&format!(
                    "key routing returned unexpected response context={key:#x} phase={:?} virtual_key={}",
                    event.phase, event.virtual_key
                ));
                self.fail_key_event_to_host(key, event.phase, "key_routing_unexpected_response");
                false
            }
            Some(Err(error)) => {
                tsf_debug(&format!(
                    "key routing failed context={key:#x} phase={:?} virtual_key={}: {error}",
                    event.phase, event.virtual_key
                ));
                self.fail_key_event_to_host(key, event.phase, "key_routing_transport_failed");
                false
            }
            None => {
                tsf_debug(&format!(
                    "key routing skipped without engine client context={key:#x} phase={:?} virtual_key={}",
                    event.phase, event.virtual_key
                ));
                self.fail_key_event_to_host(key, event.phase, "engine_client_unavailable");
                false
            }
        }
    }

    pub(super) fn apply_key_decision(&self, key: usize, decision: KeyDecisionResponse) -> bool {
        if let Some(view) = decision.view {
            match self.apply_view(key, view) {
                ViewApplyResult::Applied => {}
                ViewApplyResult::StaleContext => {
                    self.fail_key_to_host(key, "key_view_apply_failed");
                    return false;
                }
                // apply_view already committed the literal preedit, published
                // the ended view, and detached after RequestEditSession failed.
                ViewApplyResult::RequestEditSessionFailed => return false,
            }
        }
        match decision.effect {
            Some(yivacy_ipc::engine::KeyEffect::ToggleInputMode) => {
                if let Err(error) = self.mode.toggle() {
                    tsf_error("engine input mode toggle", &error);
                } else {
                    self.reconcile_input_mode();
                }
            }
            Some(yivacy_ipc::engine::KeyEffect::Navigate { nav }) => {
                self.forward_intent(key, nav);
            }
            None => {}
        }
        decision.disposition == KeyDisposition::Consume
    }

    pub(super) fn fail_key_to_host(&self, key: usize, reason: &'static str) {
        let composing = self.composing(key);
        let preedit_utf16_len = self
            .active_context
            .borrow()
            .as_ref()
            .filter(|state| state.key == key)
            .and_then(|state| state.view.as_ref())
            .map_or(0, |view| view.preedit_utf16.len());
        tsf_debug(&format!(
            "key passed through to host reason={reason} context={key:#x} composing={composing} preedit_utf16_len={preedit_utf16_len}"
        ));
        if composing {
            self.commit_preedit_literally(key, reason);
        }
        self.publish_ended_view(key, reason);
        self.detach_context_for_key(key);
    }

    pub(super) fn fail_key_event_to_host(
        &self,
        key: usize,
        phase: KeyEventPhase,
        reason: &'static str,
    ) {
        tsf_debug(&format!(
            "key event fallback reason={reason} phase={phase:?} context={key:#x}"
        ));
        match phase {
            KeyEventPhase::Down => self.fail_key_to_host(key, reason),
            KeyEventPhase::Up => {
                if let Some(client) = self.engine.borrow().as_ref() {
                    match client.request_key_path(&EngineRequest::ResetKeyState) {
                        Ok(EngineResponse::Ack) => {}
                        Ok(EngineResponse::Error(error)) => {
                            tsf_debug(&format!("key state reset rejected ({})", error.code))
                        }
                        Ok(_) => tsf_debug("key state reset returned an unexpected response"),
                        Err(error) => tsf_debug(&format!("key state reset failed: {error}")),
                    }
                }
            }
        }
    }

    pub(super) fn apply_deferred_keys(&self) {
        let prepared = {
            let mut active = self.active_context.borrow_mut();
            active.as_mut().map(|state| {
                (
                    state._context.clone(),
                    state.key,
                    state.navigation.take_ready_keys(),
                )
            })
        };
        let Some((context, key, events)) = prepared else {
            return;
        };
        for event in events {
            if !self.is_active_context(key) {
                break;
            }
            if !self.apply_engine_key(&context, key, event) {
                // Only unmodified text keys are deferred. If the engine passes
                // one through after acknowledgement, its normalized Unicode is
                // the exact text Windows would have inserted for this key-down.
                if let Some(ch) = (event.phase == KeyEventPhase::Down)
                    .then_some(event.unicode)
                    .flatten()
                    .filter(|ch| !ch.is_control() && !event.modifiers.has_host_shortcut())
                {
                    let update = literal_commit_view(ch.encode_utf16(&mut [0; 2]).to_vec(), 0);
                    let composition = self.active_context.borrow().as_ref().map(|state| {
                        (
                            Rc::clone(&state.composition),
                            Rc::clone(&state.anchor),
                            Rc::clone(&state.cursor_utf16),
                        )
                    });
                    if let Some((composition, anchor, caret)) = composition {
                        if let Err(error) = edit_session::request_update(
                            &context,
                            self.thread_id.get(),
                            &update,
                            composition,
                            anchor,
                            caret,
                            false,
                            self.self_weak.clone(),
                            key,
                        ) {
                            tsf_error("deferred host text", &error);
                        }
                    }
                }
            }
        }
    }
}
