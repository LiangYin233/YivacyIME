//! Engine channel: the single path connecting the TSF bridge, candidate/settings UI,
//! and CLI/installer tools to the engine server process.
//!
//! Frames are length-prefixed compact binary payloads bounded by
//! [`crate::MAX_REQUEST_BYTES`], multiplexed by `request_id` on one duplex
//! connection. `request_id >= 1` carries request/response pairs; `request_id == 0`
//! carries fire-and-forget async notifications and server pushes.

use crate::candidate::{CandidateViewport, HostCandidateBatch, ScreenRect, UiPush};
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
    UserDictionaryClearScope, UserDictionaryImportBatch, UserDictionaryImportReport,
    UserDictionaryLayer, UserDictionaryRow as UserDictionaryEntry, UserDictionaryTransferRow,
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

/// Role declared by a client connection during [`EngineRequest::Hello`].
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientRole {
    #[default]
    Tsf,
    Ui,
    Control,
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
    /// Present only when the TSF host renders candidates itself (`custom_ui == false`).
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

/// Minimal document edit payload carried between engine server and TSF without candidate arrays.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TextEdit {
    pub composing: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preedit: String,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub cursor_utf16: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub end_composition: bool,
    pub teardown_policy: TeardownPolicy,
}

impl TextEdit {
    pub fn ended() -> Self {
        Self {
            composing: false,
            preedit: String::new(),
            cursor_utf16: 0,
            commit: None,
            end_composition: true,
            teardown_policy: TeardownPolicy::CommitPreedit,
        }
    }

    pub fn literal_commit(preedit: String, cursor_utf16: u32) -> Self {
        let utf16_len = preedit.encode_utf16().count() as u32;
        Self {
            composing: false,
            cursor_utf16: cursor_utf16.min(utf16_len),
            commit: Some(preedit.clone()),
            preedit,
            end_composition: true,
            teardown_policy: TeardownPolicy::CommitPreedit,
        }
    }

    pub fn same_text(&self, other: &Self) -> bool {
        self.composing == other.composing
            && self.preedit == other.preedit
            && self.cursor_utf16 == other.cursor_utf16
            && self.commit == other.commit
            && self.end_composition == other.end_composition
    }

    pub fn teardown(&self) -> Self {
        match self.teardown_policy {
            TeardownPolicy::CommitPreedit => {
                Self::literal_commit(self.preedit.clone(), self.cursor_utf16)
            }
            TeardownPolicy::CancelComposition => Self::ended(),
        }
    }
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

/// One request or one-way notification (`request_id == 0`) sent to the engine server.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum EngineRequest {
    Hello {
        client_id: String,
        #[serde(default)]
        role: ClientRole,
    },
    Attach,
    Detach,
    Cancel,
    CommitCandidate {
        candidate_id: u32,
    },
    /// A complete key-down or key-up event for engine-side routing.
    RouteKeyEvent(KeyRouteRequest),
    /// One-way TSF update reporting caret anchor and whether custom UI is active (`request_id == 0`).
    UpdatePresentation {
        anchor: ScreenRect,
        custom_ui: bool,
    },
    /// Language-bar request to open the Settings window.
    OpenSettings,
    /// One-way UI candidate selection notification (`request_id == 0`).
    UiSelect {
        candidate_id: u32,
        snapshot_revision: u64,
    },
    /// One-way UI viewport measurement notification (`request_id == 0`).
    UiViewport(CandidateViewport),
    /// Returns a bounded page and the current total for one dictionary layer.
    UserDictionaryPage(UserDictionaryPageRequest),
    /// Deletes one word from one dictionary layer.
    UserDictionaryDelete(UserDictionaryDeleteRequest),
    /// Clears one or both dictionary layers.
    UserDictionaryClear(UserDictionaryClearRequest),
    /// Writes a complete learning export to a caller-selected file.
    UserDataExport(UserDataExportRequest),
    Status,
    Shutdown {
        #[serde(default)]
        include_ui: bool,
    },
    /// Imports normalized permanent entries from a staging directory.
    UserDictionaryImport {
        stage: String,
    },
    /// Writes a permanent dictionary snapshot to a staging directory.
    UserDictionaryExport {
        stage: String,
    },
}

/// Greeting configuration pushed by the backend on [`EngineRequest::Hello`].
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct EngineHello {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub debug_logging: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_dictionary_guide: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_preflight: Vec<KeyPreflightRule>,
}

/// One response frame (`request_id >= 1`) or async server push (`request_id == 0`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum EngineResponse {
    /// Greeting reply carrying server-owned debug and key-preflight state.
    Hello(EngineHello),
    /// Minimal document edit returned for Attach/Cancel/CommitCandidate.
    Update(TextEdit),
    KeyDecision(KeyDecisionResponse),
    /// Async document edit pushed to TSF when the UI commits a candidate (`request_id == 0`).
    PushEdit(TextEdit),
    /// Async candidate list pushed to TSF only in UIless mode (`custom_ui == false`, `request_id == 0`).
    PushHostCandidates(HostCandidateBatch),
    /// Async UI update pushed to the subscribed UI process (`request_id == 0`).
    UiPush(UiPush),
    Error {
        /// Stable numeric code, see [`error_code`].
        code: u32,
    },
    Status(EngineStatus),
    /// The request completed without returning a document edit.
    Ack,
    /// One bounded user dictionary page.
    UserDictionaryPage(UserDictionaryPageResponse),
    Shutdown,
    /// Counts from a completed permanent dictionary import.
    UserDictionaryImported(UserDictionaryImportReport),
}

/// A bounded page from one user dictionary layer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDictionaryPageResponse {
    pub layer: UserDictionaryLayer,
    pub offset: u64,
    pub total_count: u64,
    pub entries: Vec<UserDictionaryEntry>,
}

/// Result of routing one key. A pass-through result may carry a `TextEdit` that
/// commits the current raw pre-edit before Windows receives the original key.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyDecisionResponse {
    pub disposition: KeyDisposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<KeyEffect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<TextEdit>,
    /// True when the engine waits for this key's release (a tap mapping), so
    /// the host routes that release with `KeyEventPhase::Up`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub awaits_release: bool,
    /// True when this keystroke triggered the empty-dictionary usage guide.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guide_triggered: bool,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_pid: Option<u32>,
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
    encode_framed_engine_request_into, encode_framed_engine_response_into,
    encode_framed_ui_push_append_into, encode_framed_ui_push_snapshot_into,
};

/// Decodes one multiplexed request envelope.
pub fn decode_engine_request_envelope(
    bytes: &[u8],
) -> Result<EngineRequestEnvelope, ProtocolErrorCode> {
    crate::codec::decode_engine_request_envelope_bytes(bytes)
}

/// Decodes one multiplexed response envelope.
pub fn decode_engine_response_envelope(
    bytes: &[u8],
) -> Result<EngineResponseEnvelope, ProtocolErrorCode> {
    crate::codec::decode_engine_response_envelope_bytes(bytes)
}

#[cfg(test)]
pub(crate) fn encode_engine_request(request: &EngineRequest) -> Result<Vec<u8>, ProtocolErrorCode> {
    crate::codec::encode_payload_bytes(request)
}

#[cfg(test)]
pub(crate) fn encode_engine_response(
    response: &EngineResponse,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    crate::codec::encode_payload_bytes(response)
}

#[cfg(test)]
pub(crate) fn decode_engine_request(bytes: &[u8]) -> Result<EngineRequest, ProtocolErrorCode> {
    crate::codec::decode_payload_bytes(bytes)
}

#[cfg(test)]
pub(crate) fn decode_engine_response(bytes: &[u8]) -> Result<EngineResponse, ProtocolErrorCode> {
    crate::codec::decode_payload_bytes(bytes)
}

#[cfg(test)]
pub(crate) fn encode_engine_request_envelope(
    envelope: &EngineRequestEnvelope,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    crate::codec::encode_engine_request_envelope_bytes(envelope)
}

#[cfg(test)]
pub(crate) fn encode_engine_response_envelope(
    envelope: &EngineResponseEnvelope,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    crate::codec::encode_engine_response_envelope_bytes(envelope)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(engine);
}
