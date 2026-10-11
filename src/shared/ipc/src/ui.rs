//! Multiplexed UI channel shared by candidate rendering and runtime control.

use crate::candidate::CandidateMessage;
use crate::runtime_control::{ControlRequest, ControlResponse};
use crate::ProtocolErrorCode;
use serde::{Deserialize, Serialize};

pub const UI_PROTOCOL_VERSION: u16 = 1;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "channel", content = "payload", rename_all = "snake_case")]
pub enum UiMessage {
    Hello {
        protocol_version: u16,
        client_id: String,
    },
    Candidate(CandidateMessage),
    Control(ControlRequest),
    ControlResult(ControlResponse),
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
            Self::Control(request) => request.validate(),
            Self::ControlResult(response) => {
                if response.protocol_version != crate::runtime_control::CONTROL_PROTOCOL_VERSION
                    || response.request_id.is_empty()
                    || response.request_id.len() > crate::MAX_REQUEST_ID_BYTES
                    || !crate::validate_identifier(&response.request_id)
                {
                    return Err(ProtocolErrorCode::InvalidRequest);
                }
                Ok(())
            }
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
    use super::{decode_ui_message, encode_ui_message, UiMessage, UI_PROTOCOL_VERSION};

    #[test]
    fn hello_message_round_trips_and_rejects_wrong_version() {
        let message = UiMessage::Hello {
            protocol_version: UI_PROTOCOL_VERSION,
            client_id: "settings-ui".to_owned(),
        };
        let bytes = encode_ui_message(&message).unwrap();
        assert_eq!(decode_ui_message(&bytes).unwrap(), message);
        assert!(encode_ui_message(&UiMessage::Hello {
            protocol_version: UI_PROTOCOL_VERSION + 1,
            client_id: "settings-ui".to_owned(),
        })
        .is_err());
    }
}
