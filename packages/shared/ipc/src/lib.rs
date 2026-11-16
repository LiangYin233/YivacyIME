//! Cross-process wire contracts.
//!
//! This contract is compiled by the Windows TSF bridge (`yivacy-tsf`), the
//! engine server (`yivacy-server`), and the Tauri candidate window. Transport
//! implementations live in `yivacy-winpipe`. This layer owns wire values and
//! the frame-size bound shared by every channel.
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
//! Communication endpoints use stable names. Ship producers and consumers as
//! one coordinated runtime when changing a message shape.

use serde::de::DeserializeOwned;
use serde::Serialize;

pub mod candidate;
pub mod engine;

pub use candidate::{
    decode_ui_message, encode_ui_message, CandidateAction, CandidateIntent, CandidateItem,
    CandidateMessage, CandidateNav, CandidateSnapshot, CandidateStateUpdate, CandidateViewport,
    ScreenRect, UiMessage, CANDIDATES_PER_TRANSFER_PAGE, CANDIDATE_SURFACE_MAX_WIDTH_PX,
    MAX_CANDIDATES, UI_PIPE_NAME,
};

/// Largest accepted single frame on any Yivacy local channel.
///
/// This is the single definition of the cap; `yivacy_winpipe`'s
/// `MAX_FRAME_BYTES` is an alias of this value.
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;
/// Maximum length of a bounded request identifier.
pub const MAX_REQUEST_ID_BYTES: usize = 64;

/// Stable numeric error code reported by both channels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum ProtocolErrorCode {
    InvalidPayload = 4110,
    RequestTooLarge = 4104,
}

impl ProtocolErrorCode {
    /// Returns the stable numeric value reported with contract failures.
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

/// Encodes one JSON payload without its length prefix.
pub(crate) fn encode_message<M: Serialize>(message: &M) -> Result<Vec<u8>, ProtocolErrorCode> {
    serde_json::to_vec(message).map_err(|_| ProtocolErrorCode::InvalidPayload)
}

/// Decodes one JSON payload inside the shared frame bound.
pub(crate) fn decode_message<M: DeserializeOwned>(bytes: &[u8]) -> Result<M, ProtocolErrorCode> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    serde_json::from_slice(bytes).map_err(|_| ProtocolErrorCode::InvalidPayload)
}
