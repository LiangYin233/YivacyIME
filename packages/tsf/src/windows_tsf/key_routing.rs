//! Physical-key normalization and engine key decisions.

use super::super::bridge::ascii_from_virtual_key;
use super::super::bridge::letter_from_virtual_key;
use super::super::bridge::InputMode;
use super::super::bridge::TsfKeyEvent;
use super::{tsf_debug, tsf_error, SharedState, ViewApplyResult};
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardState;
use windows::Win32::UI::Input::KeyboardAndMouse::ToUnicodeEx;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_CAPITAL;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_LWIN;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_MENU;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_RWIN;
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

macro_rules! check_virtual_keys {
    ($($name:ident = $value:expr;)*) => {
        $(const _: () = assert!($value == windows::Win32::UI::Input::KeyboardAndMouse::$name.0);)*
    };
}

yivacy_ipc::engine::with_virtual_keys!(check_virtual_keys);

pub(super) fn normalize_key(
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> TsfKeyEvent {
    let message_bits = lparam.0 as u32;
    let virtual_key = u16::try_from(wparam.0).unwrap_or_default();
    let scan_code = ((message_bits >> 16) & 0xff) as u16;
    let extended = message_bits & (1 << 24) != 0;
    let phase = if message_bits & (1 << 31) == 0 {
        KeyEventPhase::Down
    } else {
        KeyEventPhase::Up
    };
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
    if unsafe { GetKeyState(VK_LWIN.0 as i32) } < 0 || unsafe { GetKeyState(VK_RWIN.0 as i32) } < 0
    {
        modifiers |= KeyModifiers::SUPER;
    }
    TsfKeyEvent {
        phase,
        virtual_key,
        scan_code,
        extended,
        repeat: phase == KeyEventPhase::Down && message_bits & (1 << 30) != 0,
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

fn key_candidate_context(
    view: Option<&yivacy_ipc::engine::SessionView>,
    viewport: Option<&yivacy_ipc::CandidateViewport>,
    navigation: &super::super::bridge::CandidateNavigation,
    custom_ui: bool,
) -> (Option<yivacy_ipc::engine::KeyCandidateViewport>, bool) {
    // Retained rows belong to an older input. The engine resolves a candidate-
    // dependent key after refreshing, so neither their IDs nor their navigation
    // wait describe the result that key will use.
    if !view.is_some_and(|view| view.composing && view.candidates_selectable) {
        return (None, false);
    }
    let pending = navigation.pending() || (custom_ui && viewport.is_none());
    let viewport = if navigation.pending() {
        viewport
    } else {
        navigation.current_viewport(viewport)
    };
    (
        viewport.map(|viewport| yivacy_ipc::engine::KeyCandidateViewport {
            visible_ids: viewport.visible_ids.clone(),
            selected_id: viewport.selected_id,
        }),
        pending,
    )
}

impl SharedState {
    pub(super) fn apply_engine_key(
        &self,
        context: &ITfContext,
        key: usize,
        event: TsfKeyEvent,
    ) -> bool {
        if !self.attach_context_for_key(context, key) {
            self.fail_key_event_to_host(key, event.phase, "attach_failed");
            return false;
        }
        let custom_candidate_ui = self.custom_candidate_ui();
        let (viewport, navigation_pending) = self
            .active_context
            .borrow()
            .as_ref()
            .filter(|state| state.key == key)
            .map(|state| {
                key_candidate_context(
                    state.view.as_ref(),
                    state.viewport.as_ref(),
                    &state.navigation,
                    custom_candidate_ui,
                )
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
            .map(|client| client.request_until(&request, self.key_request_deadline()));
        match response {
            Some(Ok(EngineResponse::KeyDecision(decision))) => {
                self.apply_key_decision(key, decision)
            }
            Some(Ok(EngineResponse::Error(error)))
                if error.code == yivacy_ipc::engine::error_code::RESOURCE_LIMIT =>
            {
                event.phase == KeyEventPhase::Down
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
                // apply_view already applied the cached teardown policy,
                // published the ended view, and detached on edit failure.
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
        self.teardown_cached_composition(key, reason);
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
                    match client
                        .request_until(&EngineRequest::ResetKeyState, self.key_request_deadline())
                    {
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
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(key_routing);
}
