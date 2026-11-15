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
/// Largest accepted JSON frame on the engine Named Pipe. This is an alias for
/// [`crate::MAX_REQUEST_BYTES`], the single definition of the 1 MiB cap.
pub use crate::MAX_REQUEST_BYTES as MAX_ENGINE_FRAME_BYTES;
/// Maximum length of a client identifier.
pub const MAX_CLIENT_ID_BYTES: usize = 64;
/// Maximum UTF-16 length of one pre-edit string.
pub const MAX_PREEDIT_UTF16: usize = 256;
/// Maximum UTF-16 length of one committed string.
pub const MAX_COMMIT_UTF16: usize = 1024;
/// Maximum encoded key mappings carried in a runtime configuration.
pub const MAX_KEY_MAPPINGS_JSON_BYTES: usize = 32 * 1024;
/// Maximum entries returned by one user-dictionary page, keeping responses
/// comfortably below the engine frame limit.
pub const MAX_USER_DICTIONARY_PAGE_SIZE: u8 = 8;
/// Longest accepted caller-selected export or merge path, in bytes.
const MAX_PATH_BYTES: usize = 32 * 1024;

/// Stable runtime error codes carried by [`EngineResponse::Error`].
///
/// The values match `yivacy_types::ErrorCode::as_u32()` for the codes forwarded
/// from the engine backend.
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
    pub const MAINTENANCE_BUSY: u32 = 4006;
}

pub use yivacy_rules::{
    key_codes, with_virtual_keys, ExtensionConfig, InputMode, KeyEventPhase, KeyMapping,
    KeyMappingTrigger, KeyModifiers, KeyOutput, KeyPattern, TeardownPolicy,
};

/// Display labels for named virtual keys shared by settings and key-mapping views.
pub const VIRTUAL_KEY_LABELS: &[(u16, &str)] = &[
    (key_codes::VK_BACK, "Backspace"),
    (key_codes::VK_TAB, "Tab"),
    (key_codes::VK_RETURN, "Enter"),
    (key_codes::VK_SHIFT, "Shift"),
    (key_codes::VK_CONTROL, "Ctrl"),
    (key_codes::VK_MENU, "Alt"),
    (key_codes::VK_CAPITAL, "Caps Lock"),
    (key_codes::VK_ESCAPE, "Esc"),
    (key_codes::VK_SPACE, "Space"),
    (key_codes::VK_PRIOR, "Page Up"),
    (key_codes::VK_NEXT, "Page Down"),
    (key_codes::VK_END, "End"),
    (key_codes::VK_HOME, "Home"),
    (key_codes::VK_LEFT, "←"),
    (key_codes::VK_UP, "↑"),
    (key_codes::VK_RIGHT, "→"),
    (key_codes::VK_DOWN, "↓"),
    (key_codes::VK_SNAPSHOT, "Print Screen"),
    (key_codes::VK_INSERT, "Insert"),
    (key_codes::VK_DELETE, "Delete"),
    (key_codes::VK_LWIN, "Win"),
    (key_codes::VK_RWIN, "Win"),
    (key_codes::VK_LSHIFT, "左 Shift"),
    (key_codes::VK_RSHIFT, "右 Shift"),
    (key_codes::VK_LCONTROL, "左 Ctrl"),
    (key_codes::VK_RCONTROL, "右 Ctrl"),
    (key_codes::VK_LMENU, "左 Alt"),
    (key_codes::VK_RMENU, "右 Alt"),
    (key_codes::VK_OEM_1, ";"),
    (key_codes::VK_OEM_PLUS, "="),
    (key_codes::VK_OEM_COMMA, ","),
    (key_codes::VK_OEM_MINUS, "-"),
    (key_codes::VK_OEM_PERIOD, "."),
    (key_codes::VK_OEM_2, "/"),
    (key_codes::VK_OEM_3, "`"),
    (key_codes::VK_OEM_4, "["),
    (key_codes::VK_OEM_5, "\\"),
    (key_codes::VK_OEM_6, "]"),
    (key_codes::VK_OEM_7, "'"),
];

/// Display order and labels for key modifier bits.
pub const KEY_MODIFIER_LABELS: &[(u16, &str)] = &[
    (KeyModifiers::CONTROL, "Ctrl"),
    (KeyModifiers::ALT, "Alt"),
    (KeyModifiers::SHIFT, "Shift"),
    (KeyModifiers::SUPER, "Win"),
];

/// Formats one non-zero virtual-key code using the shared display table.
pub fn virtual_key_label(virtual_key: u16) -> std::borrow::Cow<'static, str> {
    if matches!(
        virtual_key,
        key_codes::VK_0..=key_codes::VK_9 | key_codes::VK_A..=key_codes::VK_Z
    ) {
        return std::borrow::Cow::Owned((virtual_key as u8 as char).to_string());
    }
    if matches!(virtual_key, key_codes::VK_F1..=key_codes::VK_F24) {
        return std::borrow::Cow::Owned(format!("F{}", virtual_key - key_codes::VK_F1 + 1));
    }
    if let Some((_, label)) = VIRTUAL_KEY_LABELS
        .iter()
        .find(|(code, _)| *code == virtual_key)
    {
        return std::borrow::Cow::Borrowed(label);
    }
    std::borrow::Cow::Owned(format!("VK {:02X}", virtual_key))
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

/// Engine-side context required to resolve a key against the shown page.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyContext {
    pub input_mode: InputMode,
    #[serde(default)]
    pub viewport: Option<KeyCandidateViewport>,
    pub navigation_pending: bool,
}

/// One synchronous physical key event routing request from the TSF callback.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyRouteRequest {
    pub stroke: KeyStrokeView,
    pub phase: KeyEventPhase,
    pub context: KeyContext,
}

/// Only the shown candidate identities are needed by engine key routing.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyCandidateViewport {
    pub visible_ids: Vec<u32>,
    pub selected_id: Option<u32>,
}

impl KeyCandidateViewport {
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        crate::candidate::validate_visible_selection(&self.visible_ids, self.selected_id)
    }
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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDataMergeRequest {
    pub database_path: String,
    pub input_path: String,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct MergeCounts {
    pub added: u64,
    pub updated: u64,
    pub unchanged: u64,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDataMergeReport {
    pub permanent: MergeCounts,
    pub frequency: MergeCounts,
    pub context_unigrams: MergeCounts,
    pub context_bigrams: MergeCounts,
    pub reading_conflicts: u64,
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
    /// Returns a bounded page and the current total for one dictionary layer.
    UserDictionaryPage(UserDictionaryPageRequest),
    /// Deletes one word from one dictionary layer.
    UserDictionaryDelete(UserDictionaryDeleteRequest),
    /// Clears one or both dictionary layers.
    UserDictionaryClear(UserDictionaryClearRequest),
    /// Writes a complete learning export to a caller-selected file.
    UserDataExport(UserDataExportRequest),
    UserDataMerge(UserDataMergeRequest),
    Status,
    Shutdown,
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
    /// First selectable candidate batch; the terminal Update follows.
    CandidatePreview(UpdateResponse),
    /// One page of candidates preceding the terminal response for a session
    /// view. The client reads pages while holding the request connection lock.
    CandidatePage(CandidatePageResponse),
    Update(UpdateResponse),
    KeyDecision(KeyDecisionResponse),
    Error(ErrorResponse),
    Status(StatusResponse),
    /// The request changed backend state without producing a session view.
    Ack,
    /// One bounded user dictionary page.
    UserDictionaryPage(UserDictionaryPageResponse),
    UserDataMerged(UserDataMergeReport),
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
    /// Pre-edit text as UTF-16 code units.
    pub preedit_utf16: Vec<u16>,
    /// Caret offset inside the pre-edit, in UTF-16 code units.
    pub cursor_utf16: u32,
    /// Text to insert when this action committed, as UTF-16 code units.
    #[serde(default)]
    pub commit_utf16: Option<Vec<u16>>,
    /// True when the host composition must be ended by this update.
    pub end_composition: bool,
    /// How the host should finish this composition if an update fails.
    pub teardown_policy: TeardownPolicy,
    /// False while candidates describe an earlier composition state.
    pub candidates_selectable: bool,
    /// How this message changes the receiver's candidate contents.
    pub candidate_update: CandidateUpdateKind,
    /// Ordered result set; CandidatePreview carries its first transfer batch.
    pub candidates: Vec<CandidateItem>,
}

/// Backend health and identity, returned for [`EngineRequest::Status`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EngineStatus {
    pub engine_version: String,
    pub engine_commit: String,
    pub started_ms: u64,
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

/// Returns true when a caller-selected export or merge path is bounded and
/// contains no interior NUL.
fn valid_transfer_path(path: &str) -> bool {
    !path.is_empty() && path.len() <= MAX_PATH_BYTES && !path.contains('\0')
}

impl crate::WireMessage for EngineRequest {
    const INVALID_MESSAGE: ProtocolErrorCode = ProtocolErrorCode::InvalidEngineMessage;
    const FRAME_LIMIT: usize = MAX_ENGINE_FRAME_BYTES;

    /// Validates field bounds before the backend acts on a decoded request.
    fn validate(&self) -> Result<(), ProtocolErrorCode> {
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
                if !valid_transfer_path(&export.path) {
                    Err(ProtocolErrorCode::InvalidEngineMessage)
                } else {
                    Ok(())
                }
            }
            Self::UserDataMerge(merge) => {
                if !valid_transfer_path(&merge.database_path)
                    || !valid_transfer_path(&merge.input_path)
                {
                    Err(ProtocolErrorCode::InvalidEngineMessage)
                } else {
                    Ok(())
                }
            }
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
            || mappings[..index].iter().any(|prior| {
                key_patterns_overlap(&prior.key, &key)
                    && !identical_modifier_alias_mappings(prior, mapping)
            })
        {
            return false;
        }
        match &mapping.output {
            KeyOutput::InsertCode { text }
            | KeyOutput::CommitText { text }
            | KeyOutput::CommitTextAfterComposition { text }
            | KeyOutput::EnterExtensionOrCommitText { text } => {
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
    use key_codes::*;
    let modifier_overlap = [
        (VK_SHIFT, SC_LSHIFT, false),
        (VK_SHIFT, SC_RSHIFT, false),
        (VK_CONTROL, SC_CONTROL, false),
        (VK_CONTROL, SC_CONTROL, true),
        (VK_MENU, SC_ALT, false),
        (VK_MENU, SC_ALT, true),
    ]
    .into_iter()
    .any(|(virtual_key, scan_code, extended)| {
        yivacy_rules::virtual_key_matches(left.virtual_key, virtual_key, scan_code, extended)
            && yivacy_rules::virtual_key_matches(
                right.virtual_key,
                virtual_key,
                scan_code,
                extended,
            )
            && left.scan_code.is_none_or(|value| value == scan_code)
            && right.scan_code.is_none_or(|value| value == scan_code)
            && left.extended.is_none_or(|value| value == extended)
            && right.extended.is_none_or(|value| value == extended)
    });

    (left.virtual_key == right.virtual_key || modifier_overlap)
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

fn identical_modifier_alias_mappings(left: &KeyMapping, right: &KeyMapping) -> bool {
    let mut left_key = left.key;
    left_key.virtual_key = right.key.virtual_key;
    left.key.virtual_key != right.key.virtual_key
        && left_key == right.key
        && left.trigger == right.trigger
        && left.output == right.output
}

/// Returns true when a client identifier is bounded and path-safe.
pub fn validate_client_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CLIENT_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

impl crate::WireMessage for EngineResponse {
    const INVALID_MESSAGE: ProtocolErrorCode = ProtocolErrorCode::InvalidEngineMessage;
    const FRAME_LIMIT: usize = MAX_ENGINE_FRAME_BYTES;

    // The inherent `validate` stays for cross-crate callers such as
    // `yivacy-server`; this trait impl only serves in-crate encode/decode.
    fn validate(&self) -> Result<(), ProtocolErrorCode> {
        EngineResponse::validate(self)
    }
}

/// Encodes one JSON payload without its length prefix.
pub fn encode_engine_request(request: &EngineRequest) -> Result<Vec<u8>, ProtocolErrorCode> {
    crate::encode_message(request)
}

/// Encodes one JSON payload without its length prefix.
pub fn encode_engine_response(response: &EngineResponse) -> Result<Vec<u8>, ProtocolErrorCode> {
    crate::encode_message(response)
}

/// Decodes and validates one request frame.
pub fn decode_engine_request(bytes: &[u8]) -> Result<EngineRequest, ProtocolErrorCode> {
    crate::decode_message(bytes)
}

/// Decodes and validates one response frame.
pub fn decode_engine_response(bytes: &[u8]) -> Result<EngineResponse, ProtocolErrorCode> {
    crate::decode_message(bytes)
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
