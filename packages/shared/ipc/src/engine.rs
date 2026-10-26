//! Engine channel: the only path between the Windows TSF bridge and the
//! algorithm backend process, also used directly by the settings UI.
//!
//! Frames are length-prefixed JSON and bounded by [`MAX_ENGINE_FRAME_BYTES`].
//! A connection starts with [`EngineRequest::Hello`]; the backend answers with
//! [`EngineResponse::Hello`]. A session-view response can be preceded by bounded
//! candidate pages; clients assemble them under the same request lock and see
//! one logical response.
//!
//! The value types here are mirrors of the backend's internal model, not the
//! model itself. Keep this projection independent from internal
//! `yivacy-types` values.

use crate::candidate::CandidateItem;
use crate::ProtocolErrorCode;
use serde::{Deserialize, Serialize};

pub const ENGINE_PIPE_NAME: &str = r"\\.\pipe\YivacyIme.Engine";
/// Largest accepted JSON frame on the engine Named Pipe.
pub const MAX_ENGINE_FRAME_BYTES: usize = crate::MAX_REQUEST_BYTES;
/// Maximum length of a client identifier.
pub const MAX_CLIENT_ID_BYTES: usize = 64;
/// Maximum UTF-16 length of one pre-edit string.
pub const MAX_PREEDIT_UTF16: usize = 256;
/// Maximum UTF-16 length of one committed string.
pub const MAX_COMMIT_UTF16: usize = 1024;
/// Leaves ample room in the 64 KiB engine frame for routing/config metadata.
pub const MAX_KEY_MAPPINGS_JSON_BYTES: usize = 32 * 1024;
/// Maximum entries returned by one user-dictionary page, keeping responses
/// comfortably below the engine frame limit.
pub const MAX_USER_DICTIONARY_PAGE_SIZE: u8 = 8;

/// Stable runtime error codes carried by [`EngineResponse::Error`].
///
/// The values mirror `yivacy_types::ErrorCode::as_u32()` for the codes the
/// backend forwards; `yivacy-engine` asserts that mapping in a unit test.
pub mod error_code {
    /// There is no active composition to commit.
    pub const NO_COMPOSITION: u32 = 2002;
    /// The candidate ordinal or id is not in the current page.
    pub const CANDIDATE_OUT_OF_RANGE: u32 = 1005;
    /// The action or input is malformed.
    pub const INVALID_INPUT: u32 = 1001;
    /// This connection does not own the active engine session.
    pub const NO_ACTIVE_SESSION: u32 = 3002;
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

/// One normalized platform key-down event. Key-up remains with the host.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyStrokeView {
    /// Native virtual-key code when available.
    #[serde(default)]
    pub virtual_key: u16,
    /// Hardware scan code from the key message's lParam.
    #[serde(default)]
    pub scan_code: u16,
    /// Extended-key bit from the key message's lParam.
    #[serde(default)]
    pub extended: bool,
    /// True when Windows marked this key-down as an autorepeat.
    #[serde(default)]
    pub repeat: bool,
    /// CapsLock toggle state observed for this key-down.
    #[serde(default)]
    pub caps_lock: bool,
    /// Unicode scalar associated with this key, if it is printable text.
    #[serde(default)]
    pub unicode: Option<char>,
    /// Platform modifier flags.
    #[serde(default)]
    pub modifiers: KeyModifiers,
}

impl KeyStrokeView {
    /// Creates a text-only key stroke for tests and portable hosts.
    pub const fn text(unicode: char) -> Self {
        Self {
            virtual_key: 0,
            scan_code: 0,
            extended: false,
            repeat: false,
            caps_lock: false,
            unicode: Some(unicode),
            modifiers: KeyModifiers(0),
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

/// Input mode supplied by the TSF bridge for one key decision.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    #[default]
    Chinese,
    English,
}

/// Key identity used by user-authored runtime mappings.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyPattern {
    pub virtual_key: u16,
    #[serde(default)]
    pub scan_code: Option<u16>,
    #[serde(default)]
    pub extended: Option<bool>,
    #[serde(default)]
    pub unicode: Option<char>,
    #[serde(default)]
    pub modifiers: KeyModifiers,
    #[serde(default)]
    pub input_mode: Option<InputMode>,
    /// Limits this mapping to an active or idle preedit; None matches both.
    #[serde(default)]
    pub when_composing: Option<bool>,
}

/// A key mapping and its engine-side effect.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyMapping {
    pub key: KeyPattern,
    #[serde(default, skip_serializing_if = "is_default_key_mapping_trigger")]
    pub trigger: KeyMappingTrigger,
    pub output: KeyOutput,
}

/// When a configured key mapping should run.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyMappingTrigger {
    #[default]
    Down,
    Tap,
}

fn is_default_key_mapping_trigger(trigger: &KeyMappingTrigger) -> bool {
    *trigger == KeyMappingTrigger::Down
}

/// Supported key mapping outputs. Candidate navigation remains a UI intent so
/// page layout and acknowledgement stay owned by the candidate window.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KeyOutput {
    InsertCode { text: String },
    CommitText { text: String },
    CommitTextAfterComposition { text: String },
    AlternateTextAfterComposition { first: String, second: String },
    MoveCursor { delta: i32 },
    Backspace,
    Delete,
    Cancel,
    Commit,
    SelectCandidate,
    SelectCandidateAt { ordinal: u8 },
    Navigate { nav: crate::CandidateNav },
    ToggleInputMode,
    Consume,
    PassThrough,
}

/// Engine-side context required to resolve a key against the shown page.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyContext {
    pub input_mode: InputMode,
    #[serde(default)]
    pub viewport: Option<crate::CandidateViewport>,
    pub navigation_pending: bool,
}

/// Which edge of a physical key press this request reports.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyEventPhase {
    /// The key was pressed.
    #[default]
    Down,
    /// The key was released.
    Up,
}

/// One synchronous physical key event routing request from the TSF callback.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyRouteRequest {
    pub stroke: KeyStrokeView,
    pub phase: KeyEventPhase,
    pub context: KeyContext,
}

/// A sideband notification that one key may invalidate an active candidate refresh.
///
/// The server classifies the key with the current runtime mappings and only
/// interrupts the matching refresh when this key performs an edit independent
/// of the current candidate result.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InputInterruptRequest {
    pub client_id: String,
    pub refresh_id: u64,
    pub stroke: KeyStrokeView,
    pub phase: KeyEventPhase,
    pub input_mode: InputMode,
    /// Composition state in the TSF view before routing this key.
    pub composing: bool,
}

/// One independently managed layer of the user's dictionary.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UserDictionaryLayer {
    Frequency,
    Permanent,
}

/// Scope used when clearing user dictionary data.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UserDictionaryClearScope {
    Frequency,
    Permanent,
    All,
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
    /// Sideband liveness check for an already greeted main client.
    Probe {
        client_id: String,
    },
    Hello(HelloRequest),
    Attach(AttachRequest),
    Detach,
    Input(InputRequest),
    Edit(EditRequest),
    /// A complete key-down or key-up event for engine-side routing.
    RouteKeyEvent(KeyRouteRequest),
    /// Clears pressed-key routing state while preserving the active composition.
    ResetKeyState,
    RefreshCandidates {
        refresh_id: u64,
    },
    /// Background query for the active session owned by this main client.
    QueryCandidates {
        client_id: String,
        refresh_id: u64,
    },
    InputInterrupt(InputInterruptRequest),
    /// Returns a bounded page and the current total for one dictionary layer.
    UserDictionaryPage(UserDictionaryPageRequest),
    /// Deletes one word from one dictionary layer.
    UserDictionaryDelete(UserDictionaryDeleteRequest),
    /// Clears one or both dictionary layers.
    UserDictionaryClear(UserDictionaryClearRequest),
    /// Writes a complete learning export to a caller-selected file.
    UserDataExport(UserDataExportRequest),
    Apply(RuntimeConfig),
    Status,
    Shutdown,
}

/// Settings applied by the server. The server assigns the configuration generation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeConfig {
    pub dictionary_ids: Vec<String>,
    #[serde(default = "default_true")]
    pub default_dictionary_enabled: bool,
    pub learning_enabled: bool,
    pub max_correction_edits: u8,
    pub log_level: String,
    #[serde(default)]
    pub key_mappings: Vec<KeyMapping>,
}

const fn default_true() -> bool {
    true
}

impl RuntimeConfig {
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        if self.dictionary_ids.len() > 64
            || self.max_correction_edits > 2
            || self
                .dictionary_ids
                .iter()
                .any(|id| !crate::validate_identifier(id))
            || !matches!(self.log_level.as_str(), "error" | "warn" | "info" | "debug")
            || !validate_key_mappings(&self.key_mappings)
        {
            return Err(ProtocolErrorCode::InvalidEngineMessage);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HelloRequest {
    pub client_id: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AttachRequest {}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InputRequest {
    pub action: EngineAction,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EditRequest {
    pub action: EditAction,
}

/// One response frame; candidate pages precede the terminal session-view response.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum EngineResponse {
    Hello(HelloResponse),
    /// First selectable candidate batch; the complete Update follows.
    CandidatePreview(UpdateResponse),
    /// One page of candidates preceding the terminal response for a session
    /// view. The client reads pages while holding the request connection lock.
    CandidatePage(CandidatePageResponse),
    Update(UpdateResponse),
    KeyDecision(KeyDecisionResponse),
    Error(ErrorResponse),
    Status(StatusResponse),
    Applied {
        generation: u64,
    },
    /// The request changed backend state without producing a session view.
    Ack,
    /// Result of a sideband input-interrupt request.
    InputInterrupt(InputInterruptResponse),
    /// One bounded user dictionary page.
    UserDictionaryPage(UserDictionaryPageResponse),
    Shutdown,
}

/// One word in a user dictionary page. Frequency is absent for permanent
/// entries because that layer does not maintain a count.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDictionaryEntry {
    pub code: String,
    pub text: String,
    pub frequency: Option<u64>,
}

/// A bounded page from one user dictionary layer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDictionaryPageResponse {
    pub layer: UserDictionaryLayer,
    pub offset: u64,
    pub total_count: u64,
    pub entries: Vec<UserDictionaryEntry>,
}

/// One bounded candidate page carried before an Update or KeyDecision.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidatePageResponse {
    pub candidates: Vec<CandidateItem>,
}

/// Whether a key can invalidate the current refresh and whether it interrupted it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InputInterruptResponse {
    pub invalidates_refresh: bool,
    pub cancellation_requested: bool,
}

/// Whether the host key should be eaten after applying the optional engine view.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyDisposition {
    Consume,
    PassThrough,
}

/// Non-text effect for the TSF adapter, including candidate-window navigation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KeyEffect {
    AwaitViewport,
    ToggleInputMode,
    Navigate { nav: crate::CandidateNav },
}

/// Result of routing one key. A pass-through result may carry a view that
/// commits the current raw pre-edit before Windows receives the original key.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyDecisionResponse {
    pub disposition: KeyDisposition,
    #[serde(default)]
    pub effect: Option<KeyEffect>,
    #[serde(default)]
    pub view: Option<SessionView>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HelloResponse {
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

/// Immutable projection of the current backend session state.
///
/// The bridge consumes this directly: it supplies the UTF-16 composition units
/// for the TSF edit session and the candidate page for the candidate window, so
/// the bridge never computes lengths or re-derives candidates from internal
/// state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SessionView {
    /// True while the session holds an uncommitted code buffer.
    pub composing: bool,
    /// Pre-edit text as UTF-16 code units.
    pub preedit_utf16: Vec<u16>,
    /// Caret offset inside the pre-edit, in UTF-16 code units.
    pub cursor_utf16: u32,
    /// Text to insert when this action committed, as UTF-16 code units.
    #[serde(default)]
    pub commit_utf16: Option<Vec<u16>>,
    /// True when the host composition must be ended by this update.
    pub end_composition: bool,
    /// False while candidates describe an earlier composition state.
    pub candidates_selectable: bool,
    /// Ordered result set; CandidatePreview carries its first transfer batch.
    pub candidates: Vec<CandidateItem>,
}

/// Backend health and identity, returned for [`EngineRequest::Status`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EngineStatus {
    pub engine_version: String,
    pub engine_commit: String,
    pub started_ms: u64,
    pub config_generation: u64,
    pub learning_available: bool,
    pub learning_accepted: u64,
    pub learning_persisted: u64,
    pub learning_pending: u64,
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
}

impl KeyModifiers {
    /// Validates that only known modifier bits are set.
    pub const fn is_valid(self) -> bool {
        self.0 & !(Self::SHIFT | Self::CONTROL | Self::ALT | Self::SUPER) == 0
    }
}

impl SessionView {
    /// Validates pre-edit and commit bounds and the cursor position before a bridge uses it.
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        if self.preedit_utf16.len() > MAX_PREEDIT_UTF16
            || self
                .commit_utf16
                .as_ref()
                .is_some_and(|commit| commit.len() > MAX_COMMIT_UTF16)
            || self.cursor_utf16 as usize > self.preedit_utf16.len()
        {
            return Err(ProtocolErrorCode::InvalidEngineMessage);
        }
        Ok(())
    }
}

impl EngineRequest {
    /// Validates field bounds before the backend acts on a decoded request.
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        match self {
            Self::Probe { client_id } => {
                if validate_client_id(client_id) {
                    Ok(())
                } else {
                    Err(ProtocolErrorCode::InvalidEngineMessage)
                }
            }
            Self::Hello(hello) => {
                if !validate_client_id(&hello.client_id) {
                    return Err(ProtocolErrorCode::InvalidEngineMessage);
                }
                Ok(())
            }
            Self::Attach(_) => Ok(()),
            Self::Input(input) => {
                if matches!(input.action, EngineAction::Key(stroke) if !stroke.modifiers.is_valid())
                {
                    return Err(ProtocolErrorCode::InvalidEngineMessage);
                }
                Ok(())
            }
            Self::RouteKeyEvent(route) => {
                if !route.stroke.modifiers.is_valid()
                    || route.stroke.virtual_key > 0xff
                    || route.stroke.scan_code > 0xff
                    || (route.stroke.virtual_key == 0 && route.stroke.unicode.is_none())
                    || route
                        .context
                        .viewport
                        .as_ref()
                        .is_some_and(|viewport| viewport.validate().is_err())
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
            Self::RefreshCandidates { refresh_id } => {
                if *refresh_id == 0 {
                    Err(ProtocolErrorCode::InvalidEngineMessage)
                } else {
                    Ok(())
                }
            }
            Self::QueryCandidates {
                client_id,
                refresh_id,
            } => {
                if !validate_client_id(client_id) || *refresh_id == 0 {
                    Err(ProtocolErrorCode::InvalidEngineMessage)
                } else {
                    Ok(())
                }
            }
            Self::InputInterrupt(interrupt) => {
                if !validate_client_id(&interrupt.client_id)
                    || interrupt.refresh_id == 0
                    || !interrupt.stroke.modifiers.is_valid()
                    || interrupt.stroke.virtual_key > 0xff
                    || interrupt.stroke.scan_code > 0xff
                {
                    return Err(ProtocolErrorCode::InvalidEngineMessage);
                }
                Ok(())
            }
            Self::UserDictionaryPage(page) => {
                if page.page_size == 0 || page.page_size > MAX_USER_DICTIONARY_PAGE_SIZE {
                    Err(ProtocolErrorCode::InvalidEngineMessage)
                } else {
                    Ok(())
                }
            }
            Self::UserDictionaryDelete(delete) => {
                if delete.code.is_empty() || delete.text.is_empty() {
                    Err(ProtocolErrorCode::InvalidEngineMessage)
                } else {
                    Ok(())
                }
            }
            Self::UserDataExport(export) => {
                if export.path.is_empty()
                    || export.path.len() > 32 * 1024
                    || export.path.contains('\0')
                {
                    Err(ProtocolErrorCode::InvalidEngineMessage)
                } else {
                    Ok(())
                }
            }
            Self::Apply(config) => config.validate(),
            Self::UserDictionaryClear(_)
            | Self::Detach
            | Self::ResetKeyState
            | Self::Status
            | Self::Shutdown => Ok(()),
        }
    }
}

/// Validates bounded key mappings and rejects patterns that can overlap.
pub fn validate_key_mappings(mappings: &[KeyMapping]) -> bool {
    if mappings.len() > 256
        || serde_json::to_vec(mappings)
            .map_or(true, |bytes| bytes.len() > MAX_KEY_MAPPINGS_JSON_BYTES)
    {
        return false;
    }
    for (index, mapping) in mappings.iter().enumerate() {
        let key = mapping.key;
        if key.virtual_key == 0
            || key.virtual_key > 0xff
            || key.scan_code.is_some_and(|scan| scan > 0xff)
            || !key.modifiers.is_valid()
            || mappings[..index]
                .iter()
                .any(|prior| key_patterns_overlap(&prior.key, &key))
        {
            return false;
        }
        match &mapping.output {
            KeyOutput::InsertCode { text }
            | KeyOutput::CommitText { text }
            | KeyOutput::CommitTextAfterComposition { text } => {
                if !valid_mapped_text(text) {
                    return false;
                }
            }
            KeyOutput::AlternateTextAfterComposition { first, second } => {
                if !valid_mapped_text(first) || !valid_mapped_text(second) {
                    return false;
                }
            }
            KeyOutput::MoveCursor { delta: 0 } => return false,
            KeyOutput::SelectCandidateAt { ordinal: 0 } => return false,
            KeyOutput::Navigate {
                nav: crate::CandidateNav::Move { delta: 0 } | crate::CandidateNav::Page { delta: 0 },
            } => return false,
            _ => {}
        }
    }
    true
}

fn valid_mapped_text(text: &str) -> bool {
    !text.is_empty() && text.chars().count() <= 256 && !text.chars().any(char::is_control)
}

fn key_patterns_overlap(left: &KeyPattern, right: &KeyPattern) -> bool {
    left.virtual_key == right.virtual_key
        && left.modifiers == right.modifiers
        && left
            .scan_code
            .zip(right.scan_code)
            .is_none_or(|(a, b)| a == b)
        && left
            .extended
            .zip(right.extended)
            .is_none_or(|(a, b)| a == b)
        && left.unicode.zip(right.unicode).is_none_or(|(a, b)| a == b)
        && left
            .when_composing
            .zip(right.when_composing)
            .is_none_or(|(a, b)| a == b)
        && left
            .input_mode
            .zip(right.input_mode)
            .is_none_or(|(a, b)| a == b)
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
    response.validate()?;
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
    response.validate()?;
    Ok(response)
}

impl EngineResponse {
    /// Validates one response before it is sent or consumed.
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        match self {
            EngineResponse::CandidatePage(page)
                if page.candidates.is_empty()
                    || page.candidates.len() > crate::CANDIDATES_PER_TRANSFER_PAGE =>
            {
                return Err(ProtocolErrorCode::InvalidEngineMessage);
            }
            EngineResponse::CandidatePreview(update) => {
                update.view.validate()?;
                if update.view.candidates.is_empty()
                    || update.view.candidates.len() > crate::CANDIDATES_PER_TRANSFER_PAGE
                    || !update.view.candidates_selectable
                    || update.view.commit_utf16.is_some()
                {
                    return Err(ProtocolErrorCode::InvalidEngineMessage);
                }
            }
            EngineResponse::Update(update) => update.view.validate()?,
            EngineResponse::KeyDecision(decision) => {
                if let Some(view) = &decision.view {
                    view.validate()?;
                }
                if matches!(
                    decision.effect,
                    Some(KeyEffect::Navigate {
                        nav: crate::CandidateNav::Move { delta: 0 }
                            | crate::CandidateNav::Page { delta: 0 }
                    })
                ) {
                    return Err(ProtocolErrorCode::InvalidEngineMessage);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(engine);
}
