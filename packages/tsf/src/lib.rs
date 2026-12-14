//! Minimal TSF COM service.
//!
//! This boundary implements COM class activation, apartment-threaded service
//! lifetime, key routing, and UTF-16 composition updates. It owns no algorithm
//! state: every session lives in the backend process reached over the engine
//! channel. Candidate rendering is negotiated with the TSF host; the custom
//! surface lives in the Tauri/WebView2 process. Engine communication uses
//! `yivacy-ipc` over `yivacy-winpipe`. Backend algorithm and configuration
//! management stay outside this binary.

/// NUL-terminated UTF-16 copy of one string for Win32 and registry calls.
#[cfg(windows)]
pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

mod debug;

#[cfg(windows)]
mod engine_client;

#[cfg(windows)]
mod notify;

#[cfg(windows)]
mod windows_tsf;

#[cfg(windows)]
pub use windows_tsf::{DllCanUnloadNow, DllGetClassObject};
