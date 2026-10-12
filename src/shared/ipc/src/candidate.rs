//! Candidate channel: bridge -> window snapshots, intents, and viewport/action
//! reports.
//!
//! The window owns pagination and the highlight. The bridge publishes the full
//! ordered candidate list plus the live composition and anchor; the window
//! measures each row, decides the page breaks, and reports back the viewport it
//! shows (`page_index`, `visible_ids`, `selected_id`). The bridge only relays
//! navigation intents to the window and resolves commits against the reported
//! viewport, so the host key path never blocks on the window.
//!
//! Transport: one long-lived loopback connection carrying length-prefixed JSON
//! frames. The single-instance window listens; each bridge text service connects.

use crate::ProtocolErrorCode;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

/// Wire version of the candidate channel.
pub const CANDIDATE_PROTOCOL_VERSION: u16 = 2;
/// Maximum number of candidate rows in one snapshot.
pub const MAX_CANDIDATES: usize = 64;
/// Maximum UTF-8 length of one candidate text or annotation.
pub const MAX_CANDIDATE_TEXT_BYTES: usize = 1024;
/// Maximum length of an opaque context identifier.
pub const MAX_CONTEXT_ID_BYTES: usize = 128;
pub const UI_PIPE_NAME: &str = r"\\.\pipe\YivacyIme.Ui.v2";
/// Maximum pixel width of the rendered candidate surface.
///
/// Mirrored in `src/ui/src/candidate/layout.ts` (`SURFACE_MAX_WIDTH`) and
/// `src/ui/src/style.css` (`.candidate-surface { max-width }`); keep the three
/// in step.
pub const CANDIDATE_SURFACE_MAX_WIDTH_PX: u16 = 1024;
/// Bytes of the big-endian length prefix in front of every frame payload.
pub const CANDIDATE_FRAME_HEADER_BYTES: usize = 4;

/// Screen-space anchor supplied by the bridge to the candidate window.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// One candidate row rendered by the candidate window.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateItem {
    pub id: u32,
    pub ordinal: u16,
    pub text: String,
    pub annotation: Option<String>,
}

/// Immutable candidate state for one composition revision.
///
/// `candidates` is the full ordered result set, not a page: the window decides
/// how many of them share a row and which one is highlighted.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateSnapshot {
    pub protocol_version: u16,
    pub context_id: String,
    pub revision: u64,
    /// Window-layer instruction to show the candidate surface.
    ///
    /// Content updates set this from composition state, so a composing session
    /// with an empty `candidates` list still shows the surface. TSF document
    /// focus loss ends the composition and publishes a hidden ended state;
    /// returning to that document does not restore the previous contents.
    pub visible: bool,
    pub anchor: ScreenRect,
    pub candidates: Vec<CandidateItem>,
}

/// One navigation intent the bridge forwards to the window.
///
/// The window owns the page breaks, so it alone can tell whether a move falls
/// off the current page; the bridge only reports the raw key direction.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateNav {
    /// Move the highlight one row (left/up = -1, right/down = +1).
    Move { delta: i8 },
    /// Move one page (PageUp = -1, PageDown = +1).
    Page { delta: i8 },
}

/// One navigation intent bound to the composition revision it belongs to.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateIntent {
    pub context_id: String,
    pub revision: u64,
    pub nav: CandidateNav,
}

/// The viewport the window currently shows, reported back for key resolution.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateViewport {
    pub context_id: String,
    pub revision: u64,
    pub page_index: u16,
    pub page_count: u16,
    /// Candidate ids on the shown page, in display order.
    pub visible_ids: Vec<u32>,
    /// Highlighted candidate id, if the window highlights one.
    pub selected_id: Option<u32>,
}

/// One verdict the window sends that ends or commits a candidate.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CandidateAction {
    Select {
        context_id: String,
        revision: u64,
        candidate_id: u32,
    },
    Cancel {
        context_id: String,
        revision: u64,
    },
}

/// One frame on the candidate channel.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CandidateMessage {
    /// Bridge -> window: the current composition and full candidate list.
    Snapshot { snapshot: CandidateSnapshot },
    /// Bridge -> window: one navigation key the window must apply.
    Intent { intent: CandidateIntent },
    /// Bridge -> window: the settings surface was asked for.
    SettingsOpen,
    /// Window -> bridge: a commit or cancel verdict.
    Action { action: CandidateAction },
    /// Window -> bridge: the page and highlight the window shows.
    Viewport { viewport: CandidateViewport },
}

impl CandidateIntent {
    /// Builds one intent.
    pub fn new(context_id: String, revision: u64, nav: CandidateNav) -> Self {
        Self {
            context_id,
            revision,
            nav,
        }
    }
}

/// Returns true when an opaque identifier is bounded and path-safe.
pub fn validate_context_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CONTEXT_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

/// Validates one ordered candidate list, including the 1-based ordinals.
pub fn validate_candidates(candidates: &[CandidateItem]) -> Result<(), ProtocolErrorCode> {
    if candidates.len() > MAX_CANDIDATES {
        return Err(ProtocolErrorCode::InvalidCandidateSnapshot);
    }
    for (index, candidate) in candidates.iter().enumerate() {
        if candidate.ordinal != u16::try_from(index + 1).unwrap_or(u16::MAX)
            || candidate.text.is_empty()
            || candidate.text.len() > MAX_CANDIDATE_TEXT_BYTES
            || candidate.text.chars().any(|ch| ch.is_control())
            || candidate
                .annotation
                .as_ref()
                .is_some_and(|text| text.len() > MAX_CANDIDATE_TEXT_BYTES)
        {
            return Err(ProtocolErrorCode::InvalidCandidateSnapshot);
        }
    }
    Ok(())
}

impl CandidateSnapshot {
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        if self.protocol_version != CANDIDATE_PROTOCOL_VERSION
            || !validate_context_id(&self.context_id)
            || self.candidates.len() > MAX_CANDIDATES
        {
            return Err(ProtocolErrorCode::InvalidCandidateSnapshot);
        }
        validate_candidates(&self.candidates)
    }
}

impl CandidateNav {
    /// Returns false when the intent would move nowhere.
    pub const fn is_valid(self) -> bool {
        let delta = match self {
            Self::Move { delta } | Self::Page { delta } => delta,
        };
        delta != 0
    }
}

impl CandidateViewport {
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        if !validate_context_id(&self.context_id)
            || self.revision == 0
            || self.visible_ids.len() > MAX_CANDIDATES
            || (self.page_count == 0) != self.visible_ids.is_empty()
            || (self.page_count != 0 && self.page_index >= self.page_count)
            || self
                .selected_id
                .is_some_and(|id| !self.visible_ids.contains(&id))
        {
            return Err(ProtocolErrorCode::InvalidCandidateViewport);
        }
        Ok(())
    }
}

impl CandidateAction {
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        let (context_id, revision) = match self {
            Self::Select {
                context_id,
                revision,
                ..
            }
            | Self::Cancel {
                context_id,
                revision,
            } => (context_id, revision),
        };
        if !validate_context_id(context_id) || *revision == 0 {
            return Err(ProtocolErrorCode::InvalidCandidateAction);
        }
        Ok(())
    }
}

impl CandidateMessage {
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        match self {
            Self::Snapshot { snapshot } => snapshot.validate(),
            Self::Intent { intent } => {
                if intent.revision == 0
                    || !intent.nav.is_valid()
                    || !validate_context_id(&intent.context_id)
                {
                    return Err(ProtocolErrorCode::InvalidCandidateMessage);
                }
                Ok(())
            }
            Self::SettingsOpen => Ok(()),
            Self::Action { action } => action.validate(),
            Self::Viewport { viewport } => viewport.validate(),
        }
    }
}

pub fn encode_candidate_snapshot(
    snapshot: &CandidateSnapshot,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    snapshot.validate()?;
    let bytes =
        serde_json::to_vec(snapshot).map_err(|_| ProtocolErrorCode::InvalidCandidateSnapshot)?;
    if bytes.len() > crate::MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::CandidatePayloadTooLarge);
    }
    Ok(bytes)
}

pub fn decode_candidate_snapshot(bytes: &[u8]) -> Result<CandidateSnapshot, ProtocolErrorCode> {
    if bytes.len() > crate::MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::CandidatePayloadTooLarge);
    }
    let snapshot: CandidateSnapshot =
        serde_json::from_slice(bytes).map_err(|_| ProtocolErrorCode::InvalidCandidateSnapshot)?;
    snapshot.validate()?;
    Ok(snapshot)
}

pub fn encode_candidate_action(action: &CandidateAction) -> Result<Vec<u8>, ProtocolErrorCode> {
    action.validate()?;
    serde_json::to_vec(action).map_err(|_| ProtocolErrorCode::InvalidCandidateAction)
}

pub fn decode_candidate_action(bytes: &[u8]) -> Result<CandidateAction, ProtocolErrorCode> {
    if bytes.len() > crate::MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::CandidatePayloadTooLarge);
    }
    let action: CandidateAction =
        serde_json::from_slice(bytes).map_err(|_| ProtocolErrorCode::InvalidCandidateAction)?;
    action.validate()?;
    Ok(action)
}

/// Serializes and validates one frame payload.
pub fn encode_candidate_message(message: &CandidateMessage) -> Result<Vec<u8>, ProtocolErrorCode> {
    message.validate()?;
    let bytes = serde_json::to_vec(message).map_err(|_| ProtocolErrorCode::InvalidJson)?;
    if bytes.len() > crate::MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::CandidatePayloadTooLarge);
    }
    Ok(bytes)
}

/// Parses and validates one frame payload.
pub fn decode_candidate_message(bytes: &[u8]) -> Result<CandidateMessage, ProtocolErrorCode> {
    if bytes.len() > crate::MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::CandidatePayloadTooLarge);
    }
    let message: CandidateMessage =
        serde_json::from_slice(bytes).map_err(|_| ProtocolErrorCode::InvalidJson)?;
    message.validate()?;
    Ok(message)
}

/// Writes one length-prefixed frame.
pub fn write_candidate_frame<W: Write>(
    writer: &mut W,
    message: &CandidateMessage,
) -> Result<(), ProtocolErrorCode> {
    let payload = encode_candidate_message(message)?;
    let length =
        u32::try_from(payload.len()).map_err(|_| ProtocolErrorCode::CandidatePayloadTooLarge)?;
    writer
        .write_all(&length.to_be_bytes())
        .and_then(|()| writer.write_all(&payload))
        .and_then(|()| writer.flush())
        .map_err(|_| ProtocolErrorCode::InvalidCandidateMessage)
}

/// Reads one length-prefixed frame. `Ok(None)` means the peer closed cleanly.
pub fn read_candidate_frame<R: Read>(
    reader: &mut R,
) -> Result<Option<CandidateMessage>, ProtocolErrorCode> {
    let mut header = [0u8; CANDIDATE_FRAME_HEADER_BYTES];
    if !read_exact_or_eof(reader, &mut header)? {
        return Ok(None);
    }
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > crate::MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::CandidatePayloadTooLarge);
    }
    let mut payload = vec![0u8; length];
    if !read_exact_or_eof(reader, &mut payload)? {
        return Ok(None);
    }
    Ok(Some(decode_candidate_message(&payload)?))
}

/// Fills `buffer`, reporting `false` when the peer closed before the first byte.
fn read_exact_or_eof<R: Read>(
    reader: &mut R,
    buffer: &mut [u8],
) -> Result<bool, ProtocolErrorCode> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => return Err(ProtocolErrorCode::InvalidCandidateMessage),
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(ProtocolErrorCode::InvalidCandidateMessage),
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(candidate);
}
