//! Minimal TSF COM service and current-user registration helpers.
//!
//! This boundary implements TSF profile registration, COM class activation,
//! apartment-threaded service lifetime, key routing, and UTF-16 composition
//! updates. It owns no algorithm state: every session lives in the backend
//! process reached over the engine channel. Candidate rendering is negotiated
//! with the TSF host; the custom surface lives in the Tauri/WebView2 process.
//! Engine communication uses `yivacy-ipc`; host configuration and diagnostics
//! use `yivacy-host`. Backend algorithm changes stay outside this binary.

use yivacy_host::{debug_log, log_timestamp};

/// NUL-terminated UTF-16 copy of one string for Win32 and registry calls.
#[cfg(windows)]
pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// Reports whether the hosting process runs inside a Windows AppContainer.
#[cfg(windows)]
pub(crate) fn is_app_container() -> bool {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::sync::OnceLock;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Security::{GetTokenInformation, TokenIsAppContainer, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    static APP_CONTAINER: OnceLock<bool> = OnceLock::new();
    *APP_CONTAINER.get_or_init(|| {
        let mut token = HANDLE::default();
        // SAFETY: `GetCurrentProcess()` returns a pseudo-handle and `token` receives a new handle.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
            return false;
        }
        // SAFETY: `OpenProcessToken` succeeded and returned an owned handle.
        let token = unsafe { OwnedHandle::from_raw_handle(token.0) };
        let mut is_app_container = 0u32;
        let mut bytes = 0u32;
        // SAFETY: `is_app_container` is a `u32` matching `TokenIsAppContainer`.
        unsafe {
            GetTokenInformation(
                HANDLE(token.as_raw_handle()),
                TokenIsAppContainer,
                Some((&mut is_app_container as *mut u32).cast()),
                std::mem::size_of::<u32>() as u32,
                &mut bytes,
            )
        }
        .is_ok()
            && is_app_container != 0
    })
}

#[cfg(not(windows))]
pub(crate) fn is_app_container() -> bool {
    false
}

mod bridge;
mod debug;

#[cfg(windows)]
pub mod engine_client;

#[cfg(windows)]
mod notify;

#[cfg(windows)]
mod transport;

pub use bridge::{
    ascii_from_virtual_key, candidate_snapshot, connection_changed, ended_view,
    letter_from_virtual_key, InputMode, TsfKeyEvent,
};
pub use yivacy_ipc::engine::KeyEventPhase;
pub use yivacy_ipc::CandidateNav;

#[cfg(windows)]
mod windows_tsf;

#[cfg(windows)]
pub use windows_tsf::{
    activate_current_user, enable_current_user, register_current_user, register_current_user_at,
    register_privileged_profile_and_categories, register_user_class, registered_dll,
    unregister_current_user, unregister_privileged_profile_and_categories, unregister_user_class,
    DllCanUnloadNow, DllGetClassObject,
};
