//! Candidate-window channel: immutable snapshots and revision-checked actions.
//!
//! The bridge is the only snapshot producer and the window the only action
//! producer. Every displayed snapshot carries a `context_id`, a `revision`, the
//! candidate ids on screen, and the screen anchor; the window echoes the same
//! revision so the bridge and the backend can reject a stale click.

use crate::ProtocolErrorCode;
use serde::{Deserialize, Serialize};

/// Wire version of the candidate channel.
pub const CANDIDATE_PROTOCOL_VERSION: u16 = 1;
/// Maximum number of candidate rows in one snapshot.
pub const MAX_CANDIDATES: usize = 64;
/// Maximum UTF-8 length of one candidate text or annotation.
pub const MAX_CANDIDATE_TEXT_BYTES: usize = 1024;
/// Maximum length of an opaque context identifier.
pub const MAX_CONTEXT_ID_BYTES: usize = 128;
/// Default local endpoint owned by the candidate window process.
pub const CANDIDATE_PIPE_NAME: &str = r"\\.\pipe\YivacyIME-Candidate-v1";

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

/// Messages exchanged by the bridge transport and the candidate process.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum CandidateWireMessage {
    Snapshot(CandidateSnapshot),
    Action(CandidateAction),
}

/// Returns true when an opaque identifier is bounded and path-safe.
pub fn validate_context_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CONTEXT_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

/// Validates one ordered candidate page, including the 1-based ordinals.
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
        if !validate_context_id(context_id) {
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

pub fn encode_candidate_message(
    message: &CandidateWireMessage,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    let bytes = match message {
        CandidateWireMessage::Snapshot(snapshot) => encode_candidate_snapshot(snapshot)?,
        CandidateWireMessage::Action(action) => encode_candidate_action(action)?,
    };
    let message = serde_json::to_vec(message).map_err(|_| ProtocolErrorCode::InvalidJson)?;
    if message.len() > crate::MAX_REQUEST_BYTES || bytes.len() > crate::MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::CandidatePayloadTooLarge);
    }
    Ok(message)
}

pub fn decode_candidate_message(bytes: &[u8]) -> Result<CandidateWireMessage, ProtocolErrorCode> {
    if bytes.len() > crate::MAX_REQUEST_BYTES {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_snapshot_and_action_round_trip_with_revision() {
        let snapshot = CandidateSnapshot {
            protocol_version: CANDIDATE_PROTOCOL_VERSION,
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
            protocol_version: CANDIDATE_PROTOCOL_VERSION,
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

    #[test]
    fn context_ids_reject_path_and_punctuation_bytes() {
        assert!(validate_context_id("ctx-01ab_CD-2"));
        assert!(!validate_context_id(""));
        assert!(!validate_context_id("ctx/1"));
        assert!(!validate_context_id("ctx.1"));
        assert!(!validate_context_id(&"c".repeat(MAX_CONTEXT_ID_BYTES + 1)));
    }

    #[test]
    fn candidate_page_rejects_control_text_and_oversized_annotation() {
        let mut candidates = vec![CandidateItem {
            id: 1,
            ordinal: 1,
            text: "书".to_owned(),
            annotation: None,
        }];
        assert_eq!(validate_candidates(&candidates), Ok(()));
        candidates[0].text = "a\u{7}".to_owned();
        assert_eq!(
            validate_candidates(&candidates),
            Err(ProtocolErrorCode::InvalidCandidateSnapshot)
        );
        candidates[0].text = "书".to_owned();
        candidates[0].annotation = Some("x".repeat(MAX_CANDIDATE_TEXT_BYTES + 1));
        assert_eq!(
            validate_candidates(&candidates),
            Err(ProtocolErrorCode::InvalidCandidateSnapshot)
        );
    }
}
