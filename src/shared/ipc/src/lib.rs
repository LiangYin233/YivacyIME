//! Versioned, bounded cross-process wire contracts.
//!
//! This contract is compiled by the Windows TSF bridge (`yivacy-tsf`), the
//! engine server (`yivacy-server`), and the Tauri candidate window. Transport
//! implementations live in `yivacy-winpipe`; the optional `transport` feature
//! re-exports that API to hosts which want one dependency for both. This layer
//! owns wire values, channel versions, and payload validation.
//!
//! Channels:
//!
//! - [`candidate`]: bridge -> candidate window snapshots, and window -> bridge
//!   actions.
//! - [`engine`]: bridge input and UI runtime-configuration requests to the backend,
//!   built on deliberately mirrored
//!   value types. The mirror is what keeps an algorithm change from forcing a
//!   bridge rebuild: internal model types (`Snapshot`, `Action`) stay inside the
//!   backend and are projected onto [`engine::SessionView`] by the backend.
//!
//! Protocol change procedure: edit the channel module, bump that channel's
//! version constant, update every producer and consumer of the changed field,
//! then rebuild and restart only the parts that changed.

use serde::{Deserialize, Serialize};

pub mod candidate;
pub mod engine;
#[cfg(feature = "transport")]
pub mod transport;
pub mod ui;

pub use candidate::{
    decode_candidate_action, decode_candidate_message, decode_candidate_snapshot,
    encode_candidate_action, encode_candidate_message, encode_candidate_snapshot,
    read_candidate_frame, validate_candidates, validate_context_id, write_candidate_frame,
    CandidateAction, CandidateIntent, CandidateItem, CandidateMessage, CandidateNav,
    CandidateSnapshot, CandidateViewport, ScreenRect, CANDIDATE_FRAME_HEADER_BYTES,
    CANDIDATE_PROTOCOL_VERSION, CANDIDATE_SURFACE_MAX_WIDTH_PX, MAX_CANDIDATES,
    MAX_CANDIDATE_TEXT_BYTES, MAX_CONTEXT_ID_BYTES, UI_PIPE_NAME,
};
pub use ui::{decode_ui_message, encode_ui_message, UiMessage, UI_PROTOCOL_VERSION};

/// Largest accepted single frame on any Yivacy local channel.
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
/// Maximum length of a bounded request identifier.
pub const MAX_REQUEST_ID_BYTES: usize = 64;

/// Stable numeric error code shared by every channel envelope.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[repr(u32)]
pub enum ProtocolErrorCode {
    InvalidJson = 4101,
    InvalidRequest = 4103,
    RequestTooLarge = 4104,
    InvalidCandidateSnapshot = 4107,
    CandidatePayloadTooLarge = 4108,
    InvalidCandidateAction = 4109,
    InvalidEngineMessage = 4110,
    InvalidCandidateViewport = 4111,
    InvalidCandidateMessage = 4112,
}

impl ProtocolErrorCode {
    /// Returns the stable numeric value carried on the wire.
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

/// Returns true when an opaque identifier is bounded and path-safe.
pub fn validate_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_REQUEST_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte))
}
