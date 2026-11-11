//! Bounded cross-process wire contracts.
//!
//! This contract is compiled by the Windows TSF bridge (`yivacy-tsf`), the
//! engine server (`yivacy-server`), and the Tauri candidate window. Transport
//! implementations live in `yivacy-winpipe`. This layer owns wire values and
//! payload validation.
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
use serde::{Deserialize, Serialize};

pub mod candidate;
pub mod engine;
pub mod ui;

pub use candidate::{
    CandidateAction, CandidateIntent, CandidateItem, CandidateMessage, CandidateNav,
    CandidateSnapshot, CandidateStateUpdate, CandidateViewport, ScreenRect,
    CANDIDATES_PER_TRANSFER_PAGE, CANDIDATE_SURFACE_MAX_WIDTH_PX, MAX_CANDIDATES, UI_PIPE_NAME,
};
pub use ui::{decode_ui_message, encode_ui_message, UiMessage};

/// Largest accepted single frame on any Yivacy local channel.
///
/// This is the single definition of the cap; [`engine::MAX_ENGINE_FRAME_BYTES`]
/// and `yivacy_winpipe`'s `MAX_FRAME_BYTES` are aliases of this value.
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;
/// Maximum length of a bounded request identifier.
pub const MAX_REQUEST_ID_BYTES: usize = 64;

/// Stable numeric error code shared by every channel envelope.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[repr(u32)]
pub enum ProtocolErrorCode {
    InvalidJson = 4101,
    InvalidRequest = 4103,
    RequestTooLarge = 4104,
    CandidatePayloadTooLarge = 4108,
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

/// One validated JSON payload carried inside a length-prefixed frame.
///
/// Every channel converts the same way — validate, encode or decode, bound the
/// payload — so the sequence lives here. A channel supplies only the error it
/// reports for an unusable payload and the limit it accepts.
pub(crate) trait WireMessage: Sized + Serialize + DeserializeOwned {
    /// Reported when the payload cannot be represented or parsed.
    const INVALID_MESSAGE: ProtocolErrorCode;
    /// Largest accepted payload on this channel.
    const FRAME_LIMIT: usize;

    fn validate(&self) -> Result<(), ProtocolErrorCode>;
}

pub(crate) fn encode_message<M: WireMessage>(message: &M) -> Result<Vec<u8>, ProtocolErrorCode> {
    message.validate()?;
    let bytes = serde_json::to_vec(message).map_err(|_| M::INVALID_MESSAGE)?;
    check_frame_size::<M>(&bytes)?;
    Ok(bytes)
}

pub(crate) fn decode_message<M: WireMessage>(bytes: &[u8]) -> Result<M, ProtocolErrorCode> {
    check_frame_size::<M>(bytes)?;
    let message: M = serde_json::from_slice(bytes).map_err(|_| M::INVALID_MESSAGE)?;
    message.validate()?;
    Ok(message)
}

fn check_frame_size<M: WireMessage>(bytes: &[u8]) -> Result<(), ProtocolErrorCode> {
    if bytes.len() > M::FRAME_LIMIT {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    Ok(())
}
