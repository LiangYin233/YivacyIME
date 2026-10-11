//! Versioned control messages sent by the settings UI to the TSF runtime supervisor.
use crate::{validate_identifier, ProtocolErrorCode, MAX_REQUEST_BYTES, MAX_REQUEST_ID_BYTES};
use serde::{Deserialize, Serialize};

pub const CONTROL_PROTOCOL_VERSION: u16 = 1;
/// Local HTTP endpoint owned by the TSF runtime supervisor.
pub const CONTROL_HTTP_ADDR: &str = "127.0.0.1:27992";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RuntimeConfig {
    pub generation: u64,
    pub profile_id: String,
    pub dictionary_ids: Vec<String>,
    pub learning_enabled: bool,
    pub log_level: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum ControlCommand {
    Apply {
        request_id: String,
        config: RuntimeConfig,
    },
    Status {
        request_id: String,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ControlRequest {
    pub protocol_version: u16,
    #[serde(flatten)]
    pub command: ControlCommand,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ControlResponse {
    pub protocol_version: u16,
    pub request_id: String,
    pub status: ControlStatus,
    pub operation_id: Option<String>,
    pub generation: u64,
    pub error: Option<ProtocolErrorCode>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlStatus {
    Accepted,
    Starting,
    Ready,
    RolledBack,
    Failed,
}

impl RuntimeConfig {
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        if self.profile_id != "pinyin"
            || self.dictionary_ids.len() > 64
            || self
                .dictionary_ids
                .iter()
                .any(|id| !validate_identifier(id))
            || !matches!(self.log_level.as_str(), "error" | "warn" | "info")
        {
            return Err(ProtocolErrorCode::InvalidRequest);
        }
        Ok(())
    }
}

impl ControlRequest {
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        if self.protocol_version != CONTROL_PROTOCOL_VERSION {
            return Err(ProtocolErrorCode::ProtocolMismatch);
        }
        let request_id = match &self.command {
            ControlCommand::Apply { request_id, .. } | ControlCommand::Status { request_id } => {
                request_id
            }
        };
        if request_id.is_empty()
            || request_id.len() > MAX_REQUEST_ID_BYTES
            || !validate_identifier(request_id)
        {
            return Err(ProtocolErrorCode::InvalidRequest);
        }
        if let ControlCommand::Apply { config, .. } = &self.command {
            config.validate()?;
        }
        Ok(())
    }
}

pub fn encode_request(request: &ControlRequest) -> Result<Vec<u8>, ProtocolErrorCode> {
    request.validate()?;
    let bytes = serde_json::to_vec(request).map_err(|_| ProtocolErrorCode::InvalidRequest)?;
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    Ok(bytes)
}

pub fn decode_request(bytes: &[u8]) -> Result<ControlRequest, ProtocolErrorCode> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    let request: ControlRequest =
        serde_json::from_slice(bytes).map_err(|_| ProtocolErrorCode::InvalidJson)?;
    request.validate()?;
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn runtime_control_endpoint_is_separate_from_candidate_channel() {
        assert_ne!(CONTROL_HTTP_ADDR, crate::CANDIDATE_SOCKET_ADDR);
    }
    #[test]
    fn apply_round_trip_is_bounded() {
        let request = ControlRequest {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            command: ControlCommand::Apply {
                request_id: "req-1".into(),
                config: RuntimeConfig {
                    generation: 2,
                    profile_id: "pinyin".into(),
                    dictionary_ids: vec!["custom-1".into()],
                    learning_enabled: true,
                    log_level: "warn".into(),
                },
            },
        };
        let bytes = encode_request(&request).unwrap();
        assert_eq!(decode_request(&bytes).unwrap(), request);
    }
}
