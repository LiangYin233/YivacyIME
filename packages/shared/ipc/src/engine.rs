//! Engine channel: the only path between the Windows TSF bridge and the
//! algorithm backend process, also used directly by the settings UI.
//!
//! Frames are length-prefixed compact binary payloads bounded by
//! [`crate::MAX_REQUEST_BYTES`], multiplexed by `request_id` on one duplex
//! connection. A connection starts with [`EngineRequest::Hello`]; the backend
//! answers with [`EngineResponse::Hello`]. A background candidate query can emit
//! one [`EngineResponse::CandidatePreview`] batch before the terminal
//! [`EngineResponse::Update`].
//!
//! The wire request/response types here stay independent from internal
//! `yivacy-types` values, sharing stable rule types from `yivacy-rules`.

use crate::candidate::CandidateItem;
use crate::ProtocolErrorCode;
use serde::{Deserialize, Serialize};

pub const ENGINE_PIPE_NAME: &str = r"\\.\pipe\YivacyIme.Engine";
/// Maximum entries returned by one user-dictionary page, keeping responses
/// comfortably below the engine frame limit.
pub const MAX_USER_DICTIONARY_PAGE_SIZE: u8 = 8;

/// Stable runtime error codes carried by [`EngineResponse::Error`].
///
/// The values match `yivacy_types::ErrorCode::as_u32()` for the codes forwarded
/// from the engine backend.
pub mod error_code {
    /// This connection does not own the active engine session.
    pub const NO_ACTIVE_SESSION: u32 = 3002;
    /// This connection must greet the current engine before issuing requests.
    pub const HELLO_REQUIRED: u32 = 3003;
    /// A bounded backend limit was exceeded.
    pub const RESOURCE_LIMIT: u32 = 4001;
    /// An unexpected backend failure occurred.
    pub const INTERNAL: u32 = 5001;
}

pub use yivacy_rules::{
    key_codes, with_virtual_keys, ExtensionConfig, InputMode, KeyCandidateViewport, KeyDisposition,
    KeyEffect, KeyEventPhase, KeyMapping, KeyMappingTrigger, KeyModifiers, KeyOutput, KeyPattern,
    KeyPreflightConsume, KeyPreflightRule, KeyStrokeMatch, TeardownPolicy,
    UserDictionaryClearScope, UserDictionaryLayer, UserDictionaryRow as UserDictionaryEntry,
};

fn is_zero_u16(value: &u16) -> bool {
    *value == 0
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

fn is_empty_modifiers(value: &KeyModifiers) -> bool {
    value.0 == 0
}

/// One normalized platform key-down event; key-up is routed only for a key whose release the engine awaits.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyStrokeView {
    /// Native virtual-key code when available.
    #[serde(default, skip_serializing_if = "is_zero_u16")]
    pub virtual_key: u16,
    /// Hardware scan code from the key message's lParam.
    #[serde(default, skip_serializing_if = "is_zero_u16")]
    pub scan_code: u16,
    /// Extended-key bit from the key message's lParam.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub extended: bool,
    /// True when Windows marked this key-down as an autorepeat.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repeat: bool,
    /// CapsLock toggle state observed for this key-down.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub caps_lock: bool,
    /// Unicode scalar associated with this key, if it is printable text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unicode: Option<char>,
    /// Platform modifier flags.
    #[serde(default, skip_serializing_if = "is_empty_modifiers")]
    pub modifiers: KeyModifiers,
}

/// Engine-side context required to resolve a key against the shown page.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyContext {
    pub input_mode: InputMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport: Option<KeyCandidateViewport>,
    /// True when the host saw another key press while awaiting this tap release.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tap_chorded: bool,
    /// True when the immediately preceding host key event inserted an unmodified ASCII digit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preceded_by_digit: bool,
}

/// One synchronous physical key event routing request from the TSF callback.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyRouteRequest {
    pub stroke: KeyStrokeView,
    pub phase: KeyEventPhase,
    pub context: KeyContext,
}

/// Requests one bounded page from a user dictionary layer.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDictionaryPageRequest {
    pub layer: UserDictionaryLayer,
    pub offset: u64,
    pub page_size: u8,
}

/// Identifies one word for deletion from a user dictionary layer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDictionaryDeleteRequest {
    pub layer: UserDictionaryLayer,
    pub code: String,
    pub text: String,
}

/// Clears one or both user dictionary layers.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDictionaryClearRequest {
    pub scope: UserDictionaryClearScope,
}

/// Writes the complete learning export to a path selected by the settings UI.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDataExportRequest {
    pub path: String,
}

/// One request from a bridge or tool connection.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum EngineRequest {
    Hello {
        client_id: String,
    },
    Attach,
    Detach,
    Cancel,
    CommitCandidate {
        candidate_id: u32,
    },
    /// A complete key-down or key-up event for engine-side routing.
    RouteKeyEvent(KeyRouteRequest),
    /// Background query for the active session owned by this main client.
    QueryCandidates {
        client_id: String,
        refresh_id: u64,
    },
    /// Returns a bounded page and the current total for one dictionary layer.
    UserDictionaryPage(UserDictionaryPageRequest),
    /// Deletes one word from one dictionary layer.
    UserDictionaryDelete(UserDictionaryDeleteRequest),
    /// Clears one or both dictionary layers.
    UserDictionaryClear(UserDictionaryClearRequest),
    /// Writes a complete learning export to a caller-selected file.
    UserDataExport(UserDataExportRequest),
    Status,
    Shutdown,
}

/// Greeting configuration pushed by the backend on [`EngineRequest::Hello`].
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct EngineHello {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub debug_logging: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_preflight: Vec<KeyPreflightRule>,
}

/// One response frame; a preview batch precedes the terminal session-view update.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum EngineResponse {
    /// Greeting reply carrying server-owned debug and key-preflight state.
    Hello(EngineHello),
    /// First selectable candidate batch; the terminal Update follows.
    CandidatePreview(SessionView),
    Update(SessionView),
    KeyDecision(KeyDecisionResponse),
    Error {
        /// Stable numeric code, see [`error_code`].
        code: u32,
    },
    Status(EngineStatus),
    /// The request completed without returning a session view.
    Ack,
    /// One bounded user dictionary page.
    UserDictionaryPage(UserDictionaryPageResponse),
    Shutdown,
}

/// A bounded page from one user dictionary layer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDictionaryPageResponse {
    pub layer: UserDictionaryLayer,
    pub offset: u64,
    pub total_count: u64,
    pub entries: Vec<UserDictionaryEntry>,
}

/// Result of routing one key. A pass-through result may carry a view that
/// commits the current raw pre-edit before Windows receives the original key.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyDecisionResponse {
    pub disposition: KeyDisposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<KeyEffect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<SessionView>,
    /// True when the engine waits for this key's release (a tap mapping), so
    /// the host routes that release with `KeyEventPhase::Up`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub awaits_release: bool,
}

/// How a session update changes the receiver's candidate contents.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateUpdateKind {
    Keep,
    Replace,
    Append,
}

/// Backend composition metadata and an explicit candidate-content update.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SessionView {
    /// True while the session holds an uncommitted code buffer.
    pub composing: bool,
    /// Pre-edit text as UTF-8.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preedit: String,
    /// Caret offset inside the pre-edit, in UTF-16 code units.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub cursor_utf16: u32,
    /// Text to insert when this action committed, as UTF-8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// True when the host composition must be ended by this update.
    pub end_composition: bool,
    /// How the host should finish this composition if an update fails.
    pub teardown_policy: TeardownPolicy,
    /// False while candidates describe an earlier composition state.
    pub candidates_selectable: bool,
    /// Candidate batch these rows belong to; a page reported for an older
    /// generation is resolved against the engine's fresh table instead.
    pub generation: u64,
    /// How this message changes the receiver's candidate contents.
    pub candidate_update: CandidateUpdateKind,
    /// Ordered result set; CandidatePreview carries its first transfer batch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<CandidateItem>,
}

/// Backend health and identity, returned for [`EngineRequest::Status`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EngineStatus {
    pub engine_version: String,
    pub engine_commit: String,
    pub learning_available: bool,
    pub learning_accepted: u64,
    pub learning_persisted: u64,
    pub learning_pending: u64,
    pub dictionary_size: usize,
    pub session_count: usize,
}

/// Multiplexed request envelope carried on the engine pipe.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EngineRequestEnvelope {
    pub request_id: u64,
    pub request: EngineRequest,
}

/// Multiplexed response envelope carried on the engine pipe.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EngineResponseEnvelope {
    pub request_id: u64,
    pub response: EngineResponse,
}

pub use crate::codec::{
    encode_framed_candidate_append_into, encode_framed_candidate_preview_into,
    encode_framed_engine_request_into, encode_framed_engine_response_into,
};

/// Encodes one binary payload without its length prefix.
pub fn encode_engine_request(request: &EngineRequest) -> Result<Vec<u8>, ProtocolErrorCode> {
    crate::codec::encode_engine_request_bytes(request)
}

/// Encodes one binary payload without its length prefix.
pub fn encode_engine_response(response: &EngineResponse) -> Result<Vec<u8>, ProtocolErrorCode> {
    crate::codec::encode_engine_response_bytes(response)
}

/// Decodes one request payload.
pub fn decode_engine_request(bytes: &[u8]) -> Result<EngineRequest, ProtocolErrorCode> {
    crate::codec::decode_engine_request_bytes(bytes)
}

/// Decodes one response payload.
pub fn decode_engine_response(bytes: &[u8]) -> Result<EngineResponse, ProtocolErrorCode> {
    crate::codec::decode_engine_response_bytes(bytes)
}

/// Encodes one multiplexed request envelope without its length prefix.
pub fn encode_engine_request_envelope(
    envelope: &EngineRequestEnvelope,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    crate::codec::encode_engine_request_envelope_bytes(envelope)
}

/// Decodes one multiplexed request envelope.
pub fn decode_engine_request_envelope(
    bytes: &[u8],
) -> Result<EngineRequestEnvelope, ProtocolErrorCode> {
    crate::codec::decode_engine_request_envelope_bytes(bytes)
}

/// Encodes one multiplexed response envelope without its length prefix.
pub fn encode_engine_response_envelope(
    envelope: &EngineResponseEnvelope,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    crate::codec::encode_engine_response_envelope_bytes(envelope)
}

/// Decodes one multiplexed response envelope.
pub fn decode_engine_response_envelope(
    bytes: &[u8],
) -> Result<EngineResponseEnvelope, ProtocolErrorCode> {
    crate::codec::decode_engine_response_envelope_bytes(bytes)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(engine);
}
