//! Candidate-window channel between the TSF bridge and UI.

use crate::candidate::CandidateMessage;
use crate::ProtocolErrorCode;
use serde::{Deserialize, Serialize};

pub const UI_PROTOCOL_VERSION: u16 = 6;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "channel", content = "payload", rename_all = "snake_case")]
pub enum UiMessage {
    Hello {
        protocol_version: u16,
        client_id: String,
    },
    Candidate(CandidateMessage),
}

impl UiMessage {
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        match self {
            Self::Hello {
                protocol_version,
                client_id,
            } => {
                if *protocol_version != UI_PROTOCOL_VERSION
                    || client_id.is_empty()
                    || client_id.len() > crate::MAX_REQUEST_ID_BYTES
                    || !crate::validate_identifier(client_id)
                {
                    return Err(ProtocolErrorCode::InvalidRequest);
                }
                Ok(())
            }
            Self::Candidate(message) => message.validate(),
        }
    }
}

pub fn encode_ui_message(message: &UiMessage) -> Result<Vec<u8>, ProtocolErrorCode> {
    message.validate()?;
    let bytes = serde_json::to_vec(message).map_err(|_| ProtocolErrorCode::InvalidJson)?;
    if bytes.len() > crate::MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    Ok(bytes)
}

pub fn decode_ui_message(bytes: &[u8]) -> Result<UiMessage, ProtocolErrorCode> {
    if bytes.len() > crate::MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::RequestTooLarge);
    }
    let message: UiMessage =
        serde_json::from_slice(bytes).map_err(|_| ProtocolErrorCode::InvalidJson)?;
    message.validate()?;
    Ok(message)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(ui);
}
