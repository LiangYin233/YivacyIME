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

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[repr(u32)]
pub enum ProtocolErrorCode {
    InvalidJson = 4101,
    ProtocolMismatch = 4102,
    InvalidRequest = 4103,
    RequestTooLarge = 4104,
    UnsafePath = 4105,
    DeadlineOutOfRange = 4106,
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
}
