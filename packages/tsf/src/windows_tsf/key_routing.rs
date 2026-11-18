//! Physical-key normalization and engine key decisions.

use super::super::bridge::ascii_from_virtual_key;
use super::super::bridge::letter_from_virtual_key;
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

/// True while a virtual key is physically down.
fn key_down(virtual_key: u16) -> bool {
    unsafe { GetKeyState(virtual_key as i32) < 0 }
}

pub(super) fn normalize_key(
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> (KeyStrokeView, KeyEventPhase) {
    let message_bits = lparam.0 as u32;
    let virtual_key = u16::try_from(wparam.0).unwrap_or_default();
    let scan_code = ((message_bits >> 16) & 0xff) as u16;
    let extended = message_bits & (1 << 24) != 0;
    let phase = if message_bits & (1 << 31) == 0 {
        KeyEventPhase::Down
    } else {
        KeyEventPhase::Up
    };
    let shift = key_down(VK_SHIFT.0);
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
    if key_down(VK_CONTROL.0) {
        modifiers |= KeyModifiers::CONTROL;
    }
    if key_down(VK_MENU.0) {
        modifiers |= KeyModifiers::ALT;
    }
    if key_down(VK_LWIN.0) || key_down(VK_RWIN.0) {
        modifiers |= KeyModifiers::SUPER;
    }
    (
        KeyStrokeView {
            virtual_key,
            scan_code,
            extended,
            repeat: phase == KeyEventPhase::Down && message_bits & (1 << 30) != 0,
            caps_lock: capital,
            unicode,
            modifiers: KeyModifiers(modifiers),
        },
        phase,
    )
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
    pub(super) fn apply_engine_key(
        &self,
        context: &ITfContext,
        key: usize,
        stroke: KeyStrokeView,
        phase: KeyEventPhase,
    ) -> bool {
        if !self.attach_context_for_key(context, key) {
            self.fail_key_event_to_host(key, phase, "attach_failed");
            return false;
        }
        let viewport = self
            .active_context
            .borrow()
            .as_ref()
            .filter(|state| state.key == key)
            .and_then(|state| self.presenter.key_context(state.view.as_ref()));
        let input_mode = self.mode.mode();
        let request = EngineRequest::RouteKeyEvent(KeyRouteRequest {
            stroke,
            phase,
            context: KeyContext {
                input_mode,
                viewport,
                navigation_pending: false,
            },
        });
        self.route_key_event(key, request)
    }

    pub(super) fn route_key_event(&self, key: usize, request: EngineRequest) -> bool {
        let (phase, virtual_key) = match &request {
            EngineRequest::RouteKeyEvent(route) => (route.phase, route.stroke.virtual_key),
            _ => (KeyEventPhase::Down, 0),
        };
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
                phase == KeyEventPhase::Down
            }
            Some(Ok(EngineResponse::Error(error))) => {
                tsf_debug(&format!(
                    "key routing rejected context={key:#x} phase={phase:?} virtual_key={virtual_key} code={}",
                    error.code
                ));
                self.fail_key_event_to_host(key, phase, "key_routing_rejected");
                false
            }
            Some(Ok(_)) => {
                tsf_debug(&format!(
                    "key routing returned unexpected response context={key:#x} phase={phase:?} virtual_key={virtual_key}"
                ));
                self.fail_key_event_to_host(key, phase, "key_routing_unexpected_response");
                false
            }
            Some(Err(error)) => {
                tsf_debug(&format!(
                    "key routing failed context={key:#x} phase={phase:?} virtual_key={virtual_key}: {error}"
                ));
                self.fail_key_event_to_host(key, phase, "key_routing_transport_failed");
                false
            }
            None => {
                tsf_debug(&format!(
                    "key routing skipped without engine client context={key:#x} phase={phase:?} virtual_key={virtual_key}"
                ));
                self.fail_key_event_to_host(key, phase, "engine_client_unavailable");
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
                let has_current_view = self
                    .active_context
                    .borrow()
                    .as_ref()
                    .is_some_and(|state| state.key == key && state.view.is_some());
                self.presenter.navigate(nav, has_current_view);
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
            KeyEventPhase::Down => {
                self.fail_key_to_host(key, reason);
                if self
                    .engine
                    .borrow()
                    .as_ref()
                    .is_some_and(|client| !client.health().connected)
                {
                    super::runtime::schedule_runtime_start_on_demand();
                }
            }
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
