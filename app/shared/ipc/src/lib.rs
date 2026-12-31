//! Cross-process wire contracts.
//!
//! This contract is compiled by the Windows TSF bridge (`yivacy-tsf`), the
//! engine server (`yivacy-server`), and the Tauri candidate window. Transport
//! implementations live in `yivacy-winpipe`. This layer owns wire values and
//! the frame-size bound shared by every channel.

pub mod candidate;
mod codec;
pub mod engine;
pub mod key_codes;
pub mod keys;
pub mod tsf_ids;

pub use candidate::{
    CANDIDATES_PER_TRANSFER_PAGE, CandidateIntent, CandidateItem, CandidateNav,
    CandidatePresentation, CandidateSnapshot, CandidateStateUpdate, CandidateTag,
    CandidateViewport, HostCandidateBatch, HostCandidateItem, MAX_CANDIDATES, ScreenRect, UiPush,
};

/// Length prefix byte width shared across all local pipe frames.
pub const FRAME_HEADER_BYTES: usize = 4;
/// Largest accepted single frame on any Yivacy local channel.
///
/// This is the single definition of the cap; `yivacy_winpipe`'s
/// `MAX_FRAME_BYTES` is an alias of this value.
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;

/// Stable numeric error code reported by the engine channel.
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
