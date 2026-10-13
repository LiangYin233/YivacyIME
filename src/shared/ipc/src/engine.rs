//! Engine channel: the only path between the Windows TSF bridge and the
//! algorithm backend process, also used directly by the settings UI.
//!
//! Frames are length-prefixed JSON and bounded by [`MAX_ENGINE_FRAME_BYTES`].
//! A connection starts with [`EngineRequest::Hello`]; the backend answers with
//! [`EngineResponse::Hello`] carrying its own build and protocol version. Every
//! input request is answered by exactly one response on the same connection, so
//! a client thread can use one blocking round trip per key event.
//!
//! The value types here are mirrors of the backend's internal model, not the
//! model itself. Extending them requires bumping [`ENGINE_PROTOCOL_VERSION`],
//! while changing internal `yivacy-types` values must not change this module.

use crate::candidate::{validate_candidates, CandidateItem};
use crate::ProtocolErrorCode;
use serde::{Deserialize, Serialize};

/// Wire version of the engine channel.
pub const ENGINE_PROTOCOL_VERSION: u16 = 5;
pub const ENGINE_PIPE_NAME: &str = r"\\.\pipe\YivacyIme.Engine.v5";
/// Largest accepted JSON frame on the engine Named Pipe.
pub const MAX_ENGINE_FRAME_BYTES: usize = crate::MAX_REQUEST_BYTES;
/// Maximum length of a client identifier or build string.
pub const MAX_CLIENT_ID_BYTES: usize = 64;
/// Maximum length of an engine build string.
pub const MAX_ENGINE_BUILD_BYTES: usize = 64;
/// Maximum UTF-16 length of one pre-edit string.
pub const MAX_PREEDIT_UTF16: usize = 256;
/// Maximum UTF-16 length of one committed string.
pub const MAX_COMMIT_UTF16: usize = 1024;

/// Stable runtime error codes carried by [`EngineResponse::Error`].
///
/// The values mirror `yivacy_types::ErrorCode::as_u32()` for the codes the
/// backend forwards; `yivacy-engine` asserts that mapping in a unit test.
pub mod error_code {
    /// The action refers to a revision the backend session no longer holds.
    pub const STALE_REVISION: u32 = 2001;
    /// There is no active composition to commit.
    pub const NO_COMPOSITION: u32 = 2002;
    /// The requested profile is unknown or unsupported.
    pub const UNSUPPORTED_PROFILE: u32 = 1003;
    /// The candidate ordinal or id is not in the current page.
    pub const CANDIDATE_OUT_OF_RANGE: u32 = 1005;
    /// The action or input is malformed.
    pub const INVALID_INPUT: u32 = 1001;
    /// This connection does not own the active engine session.
    pub const NO_ACTIVE_SESSION: u32 = 3002;
    /// The two ends use different engine protocol versions.
    pub const PROTOCOL_MISMATCH: u32 = 3001;
    /// This connection must greet the current engine before issuing requests.
    pub const HELLO_REQUIRED: u32 = 3003;
    /// A bounded backend limit was exceeded.
    pub const RESOURCE_LIMIT: u32 = 4001;
    /// An unexpected backend failure occurred.
    pub const INTERNAL: u32 = 5001;
}

/// Keyboard modifier bits carried over the engine channel.
///
/// The bit layout matches `yivacy_types::Modifiers`; the backend asserts that
/// equality in a unit test so an internal renumbering cannot silently change
/// host-shortcut behavior.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct KeyModifiers(pub u16);

impl KeyModifiers {
    /// Shift modifier bit.
    pub const SHIFT: u16 = 1 << 0;
    /// Control modifier bit.
    pub const CONTROL: u16 = 1 << 1;
    /// Alt modifier bit.
    pub const ALT: u16 = 1 << 2;
    /// Windows/Command modifier bit.
    pub const SUPER: u16 = 1 << 3;

    /// Returns true when this event carries any modifier that should be passed
    /// to the host instead of the input method.
    pub const fn has_host_shortcut(self) -> bool {
        self.0 & (Self::CONTROL | Self::ALT | Self::SUPER) != 0
    }
}

/// One normalized platform key event.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyStrokeView {
    /// Native virtual-key code when available.
    #[serde(default)]
    pub virtual_key: u16,
    /// Unicode scalar associated with this key, if it is printable text.
    #[serde(default)]
    pub unicode: Option<char>,
    /// Platform modifier flags.
    #[serde(default)]
    pub modifiers: KeyModifiers,
    /// Monotonic platform timestamp in milliseconds.
    #[serde(default)]
    pub timestamp_ms: u64,
}

impl KeyStrokeView {
    /// Creates a text-only key stroke for tests and portable hosts.
    pub const fn text(unicode: char) -> Self {
        Self {
            virtual_key: 0,
            unicode: Some(unicode),
            modifiers: KeyModifiers(0),
            timestamp_ms: 0,
        }
    }
}

/// One action applied to a backend session.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineAction {
    Key(KeyStrokeView),
    Backspace,
    Delete,
    Cancel,
    Commit,
    CommitCandidateId { candidate_id: u32 },
}

/// An input edit that updates the composition before candidate ranking runs.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EditAction {
    Key(KeyStrokeView),
    Backspace,
    Delete,
}

/// One request from a bridge or tool connection.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum EngineRequest {
    Hello(HelloRequest),
    Attach(AttachRequest),
    Detach,
    Input(InputRequest),
    Edit(EditRequest),
    RefreshCandidates(RevisionRequest),
    Apply(RuntimeConfig),
    Status,
    Shutdown,
}

/// Settings applied by the server. The server assigns the configuration generation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeConfig {
    pub profile_id: String,
    pub dictionary_ids: Vec<String>,
    pub learning_enabled: bool,
    pub max_correction_edits: u8,
    pub log_level: String,
}

impl RuntimeConfig {
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        if self.profile_id != "pinyin"
            || self.dictionary_ids.len() > 64
            || self.max_correction_edits > 2
            || self
                .dictionary_ids
                .iter()
                .any(|id| !crate::validate_identifier(id))
            || !matches!(self.log_level.as_str(), "error" | "warn" | "info")
        {
            return Err(ProtocolErrorCode::InvalidEngineMessage);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HelloRequest {
    pub protocol_version: u16,
    pub client_id: String,
    pub client_build: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AttachRequest {
    pub profile_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InputRequest {
    pub revision: u64,
    pub action: EngineAction,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EditRequest {
    pub revision: u64,
    pub action: EditAction,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RevisionRequest {
    pub revision: u64,
}

/// One response for exactly one request on the same connection.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum EngineResponse {
    Hello(HelloResponse),
    Update(UpdateResponse),
    Error(ErrorResponse),
    Status(StatusResponse),
    Applied {
        generation: u64,
    },
    /// The request changed backend state without producing a session view.
    Ack,
    Shutdown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HelloResponse {
    pub protocol_version: u16,
    pub engine_build: String,
    pub started_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UpdateResponse {
    pub view: SessionView,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ErrorResponse {
    /// Stable numeric code, see [`error_code`].
    pub code: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StatusResponse {
    pub status: EngineStatus,
}

/// Immutable projection of one backend session revision.
///
/// The bridge consumes this directly: it supplies the UTF-16 composition units
/// for the TSF edit session and the candidate page for the candidate window, so
/// the bridge never computes lengths or re-derives candidates from internal
/// state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SessionView {
    pub revision: u64,
    /// True while the session holds an uncommitted code buffer.
    pub composing: bool,
    /// Pre-edit text as UTF-16 code units.
    pub preedit_utf16: Vec<u16>,
    /// Caret offset inside the pre-edit, in UTF-16 code units.
    pub cursor_utf16: u32,
    /// Text to insert when this revision committed, as UTF-16 code units.
    #[serde(default)]
    pub commit_utf16: Option<Vec<u16>>,
    /// True when the host composition must be ended by this update.
    pub end_composition: bool,
    /// False while candidates describe an earlier composition revision.
    pub candidates_selectable: bool,
    /// Full ordered candidate result set; the window paginates it.
    pub candidates: Vec<CandidateItem>,
}

/// Backend health and identity, returned for [`EngineRequest::Status`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EngineStatus {
    pub engine_build: String,
    pub started_ms: u64,
    pub protocol_version: u16,
    pub config_generation: u64,
    pub profile_id: String,
    #[serde(default)]
    pub pack_id: Option<String>,
    pub dictionary_size: usize,
    pub session_count: usize,
    pub clients: Vec<ClientStatus>,
}

/// One connected client as reported by the backend.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ClientStatus {
    pub client_id: String,
    pub client_build: String,
}

impl KeyModifiers {
    /// Validates that only known modifier bits are set.
    pub const fn is_valid(self) -> bool {
        self.0 & !(Self::SHIFT | Self::CONTROL | Self::ALT | Self::SUPER) == 0
    }
}

impl SessionView {
    /// Validates bounds, ordinals, and UTF-16 lengths before a bridge uses it.
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        if self.preedit_utf16.len() > MAX_PREEDIT_UTF16
            || self
                .commit_utf16
                .as_ref()
                .is_some_and(|commit| commit.len() > MAX_COMMIT_UTF16)
            || usize::try_from(self.cursor_utf16).unwrap_or(usize::MAX) > self.preedit_utf16.len()
        {
            return Err(ProtocolErrorCode::InvalidEngineMessage);
        }
        validate_candidates(&self.candidates)
    }
}

impl EngineRequest {
    /// Validates field bounds before the backend acts on a decoded request.
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        match self {
            Self::Hello(hello) => {
                if !validate_build(&hello.client_build) || !validate_client_id(&hello.client_id) {
                    return Err(ProtocolErrorCode::InvalidEngineMessage);
                }
                Ok(())
            }
            Self::Attach(attach) => {
                if !crate::validate_identifier(&attach.profile_id) {
                    return Err(ProtocolErrorCode::InvalidEngineMessage);
                }
                Ok(())
            }
            Self::Input(input) => {
                if matches!(input.action, EngineAction::Key(stroke) if !stroke.modifiers.is_valid())
                {
                    return Err(ProtocolErrorCode::InvalidEngineMessage);
                }
                Ok(())
            }
            Self::Edit(edit) => {
                if matches!(edit.action, EditAction::Key(stroke) if !stroke.modifiers.is_valid()) {
                    return Err(ProtocolErrorCode::InvalidEngineMessage);
                }
                Ok(())
            }
            Self::RefreshCandidates(_) => Ok(()),
            Self::Apply(config) => config.validate(),
            Self::Detach | Self::Status | Self::Shutdown => Ok(()),
        }
    }
}

/// Returns true when a client or engine build string is bounded and printable.
pub fn validate_build(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ENGINE_BUILD_BYTES
        && !value.chars().any(char::is_control)
}

/// Returns true when a client identifier is bounded and path-safe.
pub fn validate_client_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CLIENT_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

fn check_frame_size(bytes: &[u8]) -> Result<(), ProtocolErrorCode> {
    if bytes.len() > MAX_ENGINE_FRAME_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    Ok(())
}

/// Encodes one JSON payload without its length prefix.
pub fn encode_engine_request(request: &EngineRequest) -> Result<Vec<u8>, ProtocolErrorCode> {
    request.validate()?;
    let bytes = serde_json::to_vec(request).map_err(|_| ProtocolErrorCode::InvalidEngineMessage)?;
    check_frame_size(&bytes)?;
    Ok(bytes)
}

/// Encodes one JSON payload without its length prefix.
pub fn encode_engine_response(response: &EngineResponse) -> Result<Vec<u8>, ProtocolErrorCode> {
    let bytes =
        serde_json::to_vec(response).map_err(|_| ProtocolErrorCode::InvalidEngineMessage)?;
    check_frame_size(&bytes)?;
    Ok(bytes)
}

/// Decodes and validates one request frame.
pub fn decode_engine_request(bytes: &[u8]) -> Result<EngineRequest, ProtocolErrorCode> {
    check_frame_size(bytes)?;
    let request: EngineRequest =
        serde_json::from_slice(bytes).map_err(|_| ProtocolErrorCode::InvalidEngineMessage)?;
    request.validate()?;
    Ok(request)
}

/// Decodes and validates one response frame.
pub fn decode_engine_response(bytes: &[u8]) -> Result<EngineResponse, ProtocolErrorCode> {
    check_frame_size(bytes)?;
    let response: EngineResponse =
        serde_json::from_slice(bytes).map_err(|_| ProtocolErrorCode::InvalidEngineMessage)?;
    if let EngineResponse::Update(update) = &response {
        update.view.validate()?;
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(engine);
}
