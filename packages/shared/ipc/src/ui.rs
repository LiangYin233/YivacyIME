//! Candidate-window channel between the TSF bridge and UI.

use crate::candidate::CandidateMessage;
use crate::ProtocolErrorCode;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "channel", content = "payload", rename_all = "snake_case")]
pub enum UiMessage {
    Hello { client_id: String },
    Candidate(CandidateMessage),
}

impl UiMessage {
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        match self {
            Self::Hello { client_id } => {
                if !crate::validate_identifier(client_id) {
                    return Err(ProtocolErrorCode::InvalidRequest);
                }
                Ok(())
            }
            Self::Candidate(message) => message.validate(),
        }
    }
}

impl crate::WireMessage for UiMessage {
    const INVALID_MESSAGE: ProtocolErrorCode = ProtocolErrorCode::InvalidJson;
    const FRAME_LIMIT: usize = crate::MAX_REQUEST_BYTES;

    fn validate(&self) -> Result<(), ProtocolErrorCode> {
        UiMessage::validate(self)
    }
}

pub fn encode_ui_message(message: &UiMessage) -> Result<Vec<u8>, ProtocolErrorCode> {
    crate::encode_message(message)
}

pub fn decode_ui_message(bytes: &[u8]) -> Result<UiMessage, ProtocolErrorCode> {
    crate::decode_message(bytes)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(ui);
}
