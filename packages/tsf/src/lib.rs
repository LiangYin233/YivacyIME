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
