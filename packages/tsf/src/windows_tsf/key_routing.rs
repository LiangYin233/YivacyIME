//! Physical-key normalization and engine key decisions.

use super::composition::EndSessionDisposition;
use super::{tsf_debug, tsf_error, SharedState, TapRelease, ViewApplyResult};
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardState;
use windows::Win32::UI::Input::KeyboardAndMouse::ToUnicodeEx;
use windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_CAPITAL;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_LCONTROL;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_LMENU;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_LSHIFT;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_LWIN;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_MENU;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_RCONTROL;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_RMENU;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_RSHIFT;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_RWIN;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT;
use windows::Win32::UI::TextServices::ITfContext;
use yivacy_ipc::engine::key_codes::{VK_0, VK_9, VK_A, VK_Z};
use yivacy_ipc::engine::EngineRequest;
use yivacy_ipc::engine::EngineResponse;
use yivacy_ipc::engine::KeyDecisionResponse;
use yivacy_ipc::engine::KeyDisposition;
use yivacy_ipc::engine::KeyEventPhase;
use yivacy_ipc::engine::KeyIdentity;
use yivacy_ipc::engine::KeyModifiers;
use yivacy_ipc::engine::KeyRouteRequest;
use yivacy_ipc::engine::KeyRoutingContext;
use yivacy_ipc::engine::KeyStroke;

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

pub(super) fn key_identity(
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> KeyIdentity {
    let message_bits = lparam.0 as u32;
    KeyIdentity {
        virtual_key: u16::try_from(wparam.0).unwrap_or_default(),
        scan_code: ((message_bits >> 16) & 0xff) as u16,
        extended: message_bits & (1 << 24) != 0,
    }
}

/// The modifier bit a modifier key sets in its own key-down.
pub(super) fn own_modifier_mask(virtual_key: u16) -> u16 {
    match VIRTUAL_KEY(virtual_key) {
        VK_SHIFT | VK_LSHIFT | VK_RSHIFT => KeyModifiers::SHIFT,
        VK_CONTROL | VK_LCONTROL | VK_RCONTROL => KeyModifiers::CONTROL,
        VK_MENU | VK_LMENU | VK_RMENU => KeyModifiers::ALT,
        VK_LWIN | VK_RWIN => KeyModifiers::SUPER,
        _ => 0,
    }
}

/// Modifier keys type no character, so they skip the layout translation.
pub(super) fn is_modifier_key(virtual_key: u16) -> bool {
    matches!(
        VIRTUAL_KEY(virtual_key),
        VK_SHIFT
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_CONTROL
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_MENU
            | VK_LMENU
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
    )
}

pub(super) fn letter_from_virtual_key(
    virtual_key: u16,
    shift: bool,
    capital: bool,
) -> Option<char> {
    if !(VK_A..=VK_Z).contains(&virtual_key) {
        return None;
    }
    let lowercase = char::from_u32(u32::from(virtual_key) + 32)?;
    Some(if shift != capital {
        lowercase.to_ascii_uppercase()
    } else {
        lowercase
    })
}

pub(super) fn digit_from_virtual_key(virtual_key: u16) -> Option<char> {
    (VK_0..=VK_9)
        .contains(&virtual_key)
        .then(|| char::from_u32(u32::from(virtual_key)))
        .flatten()
}

pub(super) fn normalize_key(
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> (KeyStroke, KeyEventPhase) {
    let message_bits = lparam.0 as u32;
    let KeyIdentity {
        virtual_key,
        scan_code,
        extended,
    } = key_identity(wparam, lparam);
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
    let unicode = if is_modifier_key(virtual_key) {
        None
    } else {
        layout_character(virtual_key, scan_code, extended)
            .or_else(|| letter_from_virtual_key(virtual_key, shift, capital))
            .or_else(|| digit_from_virtual_key(virtual_key))
    };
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
        KeyStroke {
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
        stroke: KeyStroke,
        phase: KeyEventPhase,
        tap_chorded: bool,
    ) -> bool {
        if !self.attach_context_for_key(context, key) {
            self.fail_key_event_to_host(key, phase, "attach_failed");
            return false;
        }
        self.drain_engine_pushes();
        let composing = self
            .active_context
            .borrow()
            .as_ref()
            .filter(|state| state.key == key)
            .is_some_and(super::ContextState::composing);
        let viewport = self.presenter.host_key_context(composing);
        let input_mode = self.mode.mode();
        if phase == KeyEventPhase::Down
            && !composing
            && input_mode == yivacy_ipc::engine::InputMode::Chinese
            && self.needs_dictionary_guide.get()
        {
            super::runtime::allow_foreground_window();
        }
        let preceded_by_digit = phase == KeyEventPhase::Down && self.last_key_was_digit.get();
        let left_context = (phase == KeyEventPhase::Down
            && !composing
            && input_mode == yivacy_ipc::engine::InputMode::Chinese
            && stroke.modifiers.0 == 0
            && stroke.unicode.is_some_and(|ch| ch.is_ascii_alphabetic())
            && std::env::var_os("YIVACY_TSF_SURROUNDING_TEXT").is_some_and(|value| value == "1"))
        .then(|| super::edit_session::read_surrounding_prefix(self, context, key));
        let consumed = self.route_key_event(
            key,
            KeyRouteRequest {
                stroke,
                phase,
                left_context,
                context: KeyRoutingContext {
                    input_mode,
                    viewport,
                    tap_chorded,
                    preceded_by_digit,
                },
            },
        );
        if phase == KeyEventPhase::Down {
            if consumed {
                self.last_key_was_digit.set(false);
            } else {
                self.note_unclaimed_key_down(&stroke, composing);
            }
        }
        consumed
    }

    pub(super) fn route_key_event(&self, key: usize, route: KeyRouteRequest) -> bool {
        let phase = route.phase;
        let identity = KeyIdentity::from(&route.stroke);
        let virtual_key = route.stroke.virtual_key;
        let request = EngineRequest::RouteKeyEvent(route);
        let response = self
            .engine
            .borrow()
            .as_ref()
            .map(|client| client.request(&request));
        self.drain_engine_pushes();
        let (reason, detail) = match response {
            Some(Ok(EngineResponse::KeyDecision(decision))) => {
                if phase == KeyEventPhase::Down && decision.awaits_release {
                    self.tap_release.set(Some(TapRelease::Engine {
                        identity,
                        chorded: false,
                    }));
                }
                return self.apply_key_decision(key, decision);
            }
            Some(Ok(EngineResponse::Error { code }))
                if code == yivacy_ipc::engine::error_code::RESOURCE_LIMIT =>
            {
                return phase == KeyEventPhase::Down;
            }
            Some(Ok(EngineResponse::Error { code })) => {
                ("key_routing_rejected", Some(format!("code={code}")))
            }
            Some(Ok(_)) => ("key_routing_unexpected_response", None),
            Some(Err(error)) => ("key_routing_transport_failed", Some(error.to_string())),
            None => ("engine_client_unavailable", None),
        };
        if crate::debug::is_enabled() {
            let suffix = detail
                .as_deref()
                .map_or(String::new(), |text| format!(" {text}"));
            tsf_debug!(
                "key routing failed reason={reason} context={key:#x} phase={phase:?} virtual_key={virtual_key}{suffix}"
            );
        }
        self.fail_key_event_to_host(key, phase, reason);
        false
    }

    pub(super) fn toggle_input_mode_local(&self) {
        if let Err(error) = self.mode.toggle() {
            tsf_error("engine input mode toggle", &error);
        } else {
            self.reconcile_input_mode();
        }
    }

    pub(super) fn apply_key_decision(&self, key: usize, decision: KeyDecisionResponse) -> bool {
        if decision.guide_triggered {
            self.needs_dictionary_guide.set(false);
        }
        if let Some(edit) = decision.edit {
            match self.apply_edit(key, edit, false) {
                ViewApplyResult::Applied => {}
                ViewApplyResult::StaleContext => {
                    self.end_session(
                        Some(key),
                        EndSessionDisposition::TeardownCached,
                        false,
                        "key_edit_apply_failed",
                    );
                    return false;
                }
                ViewApplyResult::RequestEditSessionFailed => return false,
            }
        }
        match decision.effect {
            Some(yivacy_ipc::engine::KeyEffect::ToggleInputMode) => {
                self.toggle_input_mode_local();
            }
            Some(yivacy_ipc::engine::KeyEffect::Navigate { nav }) => {
                let _ = self.presenter.navigate_host(nav);
            }
            None => {}
        }
        decision.disposition == KeyDisposition::Consume
    }

    /// Falls back to the host after a failed key route. A release changed
    /// nothing in the session, so only a key-down tears the composition down.
    pub(super) fn fail_key_event_to_host(
        &self,
        key: usize,
        phase: KeyEventPhase,
        reason: &'static str,
    ) {
        if phase == KeyEventPhase::Up {
            return;
        }
        self.end_session(
            Some(key),
            EndSessionDisposition::TeardownCached,
            false,
            reason,
        );
        if self
            .engine
            .borrow()
            .as_ref()
            .is_some_and(|client| !client.health().connected)
        {
            super::runtime::schedule_runtime_start_on_demand();
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(key_routing);
}
