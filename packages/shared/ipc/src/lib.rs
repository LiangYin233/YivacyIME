//! Cross-process wire contracts.
//!
//! This contract is compiled by the Windows TSF bridge (`yivacy-tsf`), the
//! engine server (`yivacy-server`), and the Tauri candidate window. Transport
//! implementations live in `yivacy-winpipe`. This layer owns wire values and
//! the frame-size bound shared by every channel.
//!
//! Channels:
//!
//! - [`candidate`]: bridge -> candidate window snapshots, intents, and
//!   window -> bridge selection/viewport reports.
//! - [`engine`]: bridge input and UI runtime-configuration requests to the backend,
//!   built on deliberately mirrored value types. The mirror keeps algorithm changes
//!   from forcing a bridge rebuild: internal model types (`Snapshot`, `Action`) stay
//!   inside the backend and are projected onto [`engine::SessionView`].
//!
//! Communication endpoints use stable names. Ship producers and consumers as
//! one coordinated runtime when changing a message shape.

use serde::de::DeserializeOwned;
use serde::Serialize;

pub mod candidate;
pub mod engine;

pub use candidate::{
    decode_ui_client_message, decode_ui_server_message, encode_ui_client_message,
    encode_ui_server_message, CandidateIntent, CandidateItem, CandidateNav, CandidateSnapshot,
    CandidateStateUpdate, CandidateViewport, ScreenRect, UiClientMessage, UiServerMessage,
    CANDIDATES_PER_TRANSFER_PAGE, MAX_CANDIDATES, UI_PIPE_NAME,
};

/// Length prefix byte width shared across all local pipe frames.
pub const FRAME_HEADER_BYTES: usize = 4;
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

/// Encodes one message directly into a 4-byte length-prefixed frame buffer.
pub fn encode_framed_message<M: Serialize>(message: &M) -> Result<Vec<u8>, ProtocolErrorCode> {
    let mut frame = Vec::with_capacity(FRAME_HEADER_BYTES + 128);
    frame.extend_from_slice(&[0u8; FRAME_HEADER_BYTES]);
    serde_json::to_writer(&mut frame, message).map_err(|_| ProtocolErrorCode::InvalidPayload)?;
    let payload_len = frame.len() - FRAME_HEADER_BYTES;
    if payload_len == 0 || payload_len > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    let length = u32::try_from(payload_len).map_err(|_| ProtocolErrorCode::RequestTooLarge)?;
    frame[..FRAME_HEADER_BYTES].copy_from_slice(&length.to_be_bytes());
    Ok(frame)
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
