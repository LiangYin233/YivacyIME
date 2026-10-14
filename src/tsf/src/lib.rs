//! Minimal TSF COM service and current-user registration helpers.
//!
//! This boundary implements TSF profile registration, COM class activation,
//! apartment-threaded service lifetime, key routing, and UTF-16 composition
//! updates. It owns no algorithm state: every session lives in the backend
//! process reached over the engine channel, and candidate-window rendering lives
//! in the separate Tauri/WebView2 process. This crate therefore compiles against
//! `yivacy-ipc` only, which is what keeps a backend change from forcing a TSF
//! host restart.

mod bridge;
#[cfg(windows)]
mod data;
mod debug;
#[path = "../../shared/debug_log.rs"]
mod debug_log;
#[path = "../../shared/host_data.rs"]
mod host_data;
#[path = "../../shared/log_timestamp.rs"]
mod log_timestamp;

#[cfg(windows)]
pub mod engine_client;

#[cfg(windows)]
mod notify;

#[cfg(windows)]
mod transport;

pub use bridge::{
    ascii_from_virtual_key, candidate_snapshot, connection_changed, ended_view,
    letter_from_virtual_key, virtual_key, InputMode, TsfKeyEvent,
};
pub use yivacy_ipc::engine::KeyEventPhase;
pub use yivacy_ipc::CandidateNav;

#[cfg(not(windows))]
/// Portable placeholder retained so `cargo test --workspace` can run on CI hosts.
pub fn platform_available() -> bool {
    false
}

#[cfg(windows)]
mod windows_tsf;

#[cfg(windows)]
pub use windows_tsf::{
    activate_current_user, register_current_user, register_current_user_at,
    unregister_current_user, DllCanUnloadNow, DllGetClassObject,
};

/// Reports whether this target was built with the Windows TSF host.
pub fn platform_available_for_build() -> bool {
    cfg!(windows)
}
