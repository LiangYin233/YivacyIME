//! Versioned, bounded settings IPC values.
//!
//! The Windows/Tauri transport is deliberately outside this crate. This layer
//! owns the wire contract and rejects malformed or unsafe requests before any
//! filesystem, profile, or user-data operation is scheduled.

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
pub const MAX_REQUEST_ID_BYTES: usize = 64;
pub const MAX_PATH_ALIAS_BYTES: usize = 4096;
pub const MAX_DEADLINE_MS: u32 = 60_000;
pub const MAX_CANDIDATES: usize = 64;
pub const MAX_CANDIDATE_TEXT_BYTES: usize = 1024;
pub const MAX_CONTEXT_ID_BYTES: usize = 128;
pub const CANDIDATE_PIPE_NAME: &str = r"\\.\pipe\YivacyIME-Candidate-v1";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[repr(u32)]
pub enum ProtocolErrorCode {
    InvalidJson = 4101,
    ProtocolMismatch = 4102,
    InvalidRequest = 4103,
    RequestTooLarge = 4104,
    UnsafePath = 4105,
    DeadlineOutOfRange = 4106,
    InvalidCandidateSnapshot = 4107,
    CandidatePayloadTooLarge = 4108,
    InvalidCandidateAction = 4109,
}

/// Screen-space anchor supplied by TSF to the Tauri candidate window.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// One candidate row rendered by the Tauri window.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateItem {
    pub id: u32,
    pub ordinal: u16,
    pub text: String,
    pub annotation: Option<String>,
}

/// Immutable candidate-window state. The revision is echoed on every action.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateSnapshot {
    pub protocol_version: u16,
    pub context_id: String,
    pub revision: u64,
    pub visible: bool,
    pub page_index: u16,
    pub page_count: u16,
    pub selected_candidate_id: Option<u32>,
    pub anchor: ScreenRect,
    pub candidates: Vec<CandidateItem>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CandidateAction {
    Select {
        context_id: String,
        revision: u64,
        candidate_id: u32,
    },
    Page {
        context_id: String,
        revision: u64,
        delta: i8,
    },
    Cancel {
        context_id: String,
        revision: u64,
    },
}

/// Messages exchanged by the TSF transport and the Tauri candidate process.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum CandidateWireMessage {
    Snapshot(CandidateSnapshot),
    Action(CandidateAction),
}

impl CandidateSnapshot {
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        if self.protocol_version != PROTOCOL_VERSION
            || self.context_id.is_empty()
            || self.context_id.len() > MAX_CONTEXT_ID_BYTES
            || !self
                .context_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
            || self.candidates.len() > MAX_CANDIDATES
        {
            return Err(ProtocolErrorCode::InvalidCandidateSnapshot);
        }
        for (index, candidate) in self.candidates.iter().enumerate() {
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
}

impl CandidateAction {
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        let (context_id, revision) = match self {
            Self::Select {
                context_id,
                revision,
                ..
            }
            | Self::Page {
                context_id,
                revision,
                ..
            }
            | Self::Cancel {
                context_id,
                revision,
            } => (context_id, revision),
        };
        if context_id.is_empty()
            || context_id.len() > MAX_CONTEXT_ID_BYTES
            || !context_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
        {
            return Err(ProtocolErrorCode::InvalidCandidateAction);
        }
        if *revision == 0 {
            return Err(ProtocolErrorCode::InvalidCandidateAction);
        }
        if let Self::Page { delta, .. } = self {
            if *delta == 0 {
                return Err(ProtocolErrorCode::InvalidCandidateAction);
            }
        }
        Ok(())
    }
}

pub fn encode_candidate_snapshot(
    snapshot: &CandidateSnapshot,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    snapshot.validate()?;
    let bytes =
        serde_json::to_vec(snapshot).map_err(|_| ProtocolErrorCode::InvalidCandidateSnapshot)?;
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::CandidatePayloadTooLarge);
    }
    Ok(bytes)
}

pub fn decode_candidate_snapshot(bytes: &[u8]) -> Result<CandidateSnapshot, ProtocolErrorCode> {
    if bytes.len() > MAX_REQUEST_BYTES {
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
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::CandidatePayloadTooLarge);
    }
    let action: CandidateAction =
        serde_json::from_slice(bytes).map_err(|_| ProtocolErrorCode::InvalidCandidateAction)?;
    action.validate()?;
    Ok(action)
}

pub fn encode_candidate_message(
    message: &CandidateWireMessage,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    let bytes = match message {
        CandidateWireMessage::Snapshot(snapshot) => encode_candidate_snapshot(snapshot)?,
        CandidateWireMessage::Action(action) => encode_candidate_action(action)?,
    };
    let message = serde_json::to_vec(message).map_err(|_| ProtocolErrorCode::InvalidJson)?;
    if message.len() > MAX_REQUEST_BYTES || bytes.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::CandidatePayloadTooLarge);
    }
    Ok(message)
}

pub fn decode_candidate_message(bytes: &[u8]) -> Result<CandidateWireMessage, ProtocolErrorCode> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::CandidatePayloadTooLarge);
    }
    let message: CandidateWireMessage =
        serde_json::from_slice(bytes).map_err(|_| ProtocolErrorCode::InvalidJson)?;
    match &message {
        CandidateWireMessage::Snapshot(snapshot) => snapshot.validate()?,
        CandidateWireMessage::Action(action) => action.validate()?,
    }
    Ok(message)
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Json,
    Tsv,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum SettingsCommand {
    GetState,
    ValidateProfile {
        profile_id: String,
    },
    ImportDictionary {
        path_alias: String,
    },
    ActivatePack {
        pack_id: String,
    },
    ResetUserData {
        profile_id: String,
    },
    ExportUserData {
        profile_id: String,
        format: ExportFormat,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SettingsRequest {
    pub protocol_version: u16,
    pub request_id: String,
    pub deadline_ms: u32,
    #[serde(flatten)]
    pub command: SettingsCommand,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SettingsResponse<T> {
    pub protocol_version: u16,
    pub request_id: String,
    pub result: Result<T, ProtocolErrorCode>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StateSnapshot {
    pub profile_id: String,
    pub pack_id: Option<String>,
    pub learning_enabled: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct OperationResult {
    pub operation_id: String,
    pub accepted: bool,
}

impl SettingsRequest {
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        if self.protocol_version != PROTOCOL_VERSION {
            return Err(ProtocolErrorCode::ProtocolMismatch);
        }
        if self.request_id.is_empty()
            || self.request_id.len() > MAX_REQUEST_ID_BYTES
            || !self
                .request_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
        {
            return Err(ProtocolErrorCode::InvalidRequest);
        }
        if self.deadline_ms == 0 || self.deadline_ms > MAX_DEADLINE_MS {
            return Err(ProtocolErrorCode::DeadlineOutOfRange);
        }
        match &self.command {
            SettingsCommand::GetState => Ok(()),
            SettingsCommand::ValidateProfile { profile_id }
            | SettingsCommand::ActivatePack {
                pack_id: profile_id,
            }
            | SettingsCommand::ResetUserData { profile_id } => validate_identifier(profile_id),
            SettingsCommand::ImportDictionary { path_alias } => validate_path_alias(path_alias),
            SettingsCommand::ExportUserData { profile_id, .. } => validate_identifier(profile_id),
        }
    }
}

pub fn decode_request(bytes: &[u8]) -> Result<SettingsRequest, ProtocolErrorCode> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    let request: SettingsRequest =
        serde_json::from_slice(bytes).map_err(|_| ProtocolErrorCode::InvalidJson)?;
    request.validate()?;
    Ok(request)
}

pub fn encode_request(request: &SettingsRequest) -> Result<Vec<u8>, ProtocolErrorCode> {
    request.validate()?;
    let bytes = serde_json::to_vec(request).map_err(|_| ProtocolErrorCode::InvalidRequest)?;
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    Ok(bytes)
}

fn validate_identifier(value: &str) -> Result<(), ProtocolErrorCode> {
    if value.is_empty()
        || value.len() > MAX_REQUEST_ID_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte))
    {
        return Err(ProtocolErrorCode::InvalidRequest);
    }
    Ok(())
}

fn validate_path_alias(value: &str) -> Result<(), ProtocolErrorCode> {
    if value.is_empty()
        || value.len() > MAX_PATH_ALIAS_BYTES
        || value.chars().any(|ch| ch.is_control())
        || value.starts_with('/')
        || value.starts_with('\\')
        || value.contains(':')
        || value.split(['/', '\\']).any(|part| part == "..")
    {
        return Err(ProtocolErrorCode::UnsafePath);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(command: SettingsCommand) -> SettingsRequest {
        SettingsRequest {
            protocol_version: PROTOCOL_VERSION,
            request_id: "req-01".to_owned(),
            deadline_ms: 5000,
            command,
        }
    }

    #[test]
    fn request_round_trip_is_stable_and_bounded() {
        let request = request(SettingsCommand::ImportDictionary {
            path_alias: "imports/base.yaml".to_owned(),
        });
        let encoded = encode_request(&request).expect("request should encode");
        assert_eq!(
            decode_request(&encoded).expect("request should decode"),
            request
        );
    }

    #[test]
    fn rejects_version_deadline_and_path_violations() {
        let mut request = request(SettingsCommand::GetState);
        request.protocol_version = PROTOCOL_VERSION + 1;
        assert_eq!(request.validate(), Err(ProtocolErrorCode::ProtocolMismatch));
        request.protocol_version = PROTOCOL_VERSION;
        request.deadline_ms = MAX_DEADLINE_MS + 1;
        assert_eq!(
            request.validate(),
            Err(ProtocolErrorCode::DeadlineOutOfRange)
        );
        request.deadline_ms = 5000;
        request.command = SettingsCommand::ImportDictionary {
            path_alias: "../outside.yvp".to_owned(),
        };
        assert_eq!(request.validate(), Err(ProtocolErrorCode::UnsafePath));
    }

    #[test]
    fn oversized_wire_payload_is_rejected_before_deserialization() {
        let bytes = vec![b' '; MAX_REQUEST_BYTES + 1];
        assert_eq!(
            decode_request(&bytes),
            Err(ProtocolErrorCode::RequestTooLarge)
        );
    }

    #[test]
    fn candidate_snapshot_and_action_round_trip_with_revision() {
        let snapshot = CandidateSnapshot {
            protocol_version: PROTOCOL_VERSION,
            context_id: "ctx-1".to_owned(),
            revision: 7,
            visible: true,
            page_index: 0,
            page_count: 1,
            selected_candidate_id: None,
            anchor: ScreenRect {
                left: 10,
                top: 20,
                right: 30,
                bottom: 40,
            },
            candidates: vec![CandidateItem {
                id: 42,
                ordinal: 1,
                text: "书".to_owned(),
                annotation: Some("user".to_owned()),
            }],
        };
        let encoded = encode_candidate_snapshot(&snapshot).expect("snapshot should encode");
        assert_eq!(decode_candidate_snapshot(&encoded).unwrap(), snapshot);
        let action = CandidateAction::Select {
            context_id: "ctx-1".to_owned(),
            revision: 7,
            candidate_id: 42,
        };
        let encoded = encode_candidate_action(&action).expect("action should encode");
        assert_eq!(decode_candidate_action(&encoded).unwrap(), action);
    }

    #[test]
    fn candidate_protocol_rejects_bad_ordinals_and_zero_revisions() {
        let action = CandidateAction::Cancel {
            context_id: "ctx-1".to_owned(),
            revision: 0,
        };
        assert_eq!(
            action.validate(),
            Err(ProtocolErrorCode::InvalidCandidateAction)
        );
        let snapshot = CandidateSnapshot {
            protocol_version: PROTOCOL_VERSION,
            context_id: "ctx-1".to_owned(),
            revision: 1,
            visible: true,
            page_index: 0,
            page_count: 1,
            selected_candidate_id: None,
            anchor: ScreenRect::default(),
            candidates: vec![CandidateItem {
                id: 1,
                ordinal: 2,
                text: "x".to_owned(),
                annotation: None,
            }],
        };
        assert_eq!(
            snapshot.validate(),
            Err(ProtocolErrorCode::InvalidCandidateSnapshot)
        );
    }

    #[test]
    fn candidate_wire_message_round_trips_and_reuses_validation() {
        let message = CandidateWireMessage::Action(CandidateAction::Cancel {
            context_id: "ctx-1".to_owned(),
            revision: 3,
        });
        let bytes = encode_candidate_message(&message).expect("wire message should encode");
        assert_eq!(decode_candidate_message(&bytes).unwrap(), message);
    }
}
