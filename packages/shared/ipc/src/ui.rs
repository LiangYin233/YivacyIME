//! Candidate-window channel between the TSF bridge and UI.

use crate::candidate::CandidateMessage;
use crate::ProtocolErrorCode;
use serde::{Deserialize, Serialize};

pub const MIN_CANDIDATES_PER_PAGE: u8 = 1;
pub const MAX_CANDIDATES_PER_PAGE: u8 = 9;
pub const DEFAULT_CANDIDATES_PER_PAGE: u8 = 7;
pub const MAX_CANDIDATE_ANIMATION_MS: u16 = 2000;
pub const MAX_CANDIDATE_HIGHLIGHT_MS: u16 = 1000;
pub const DEFAULT_CANDIDATE_ENTER_MS: u16 = 100;
pub const DEFAULT_CANDIDATE_EXIT_MS: u16 = 100;
pub const DEFAULT_CANDIDATE_HIGHLIGHT_MS: u16 = 140;
pub const MAX_DICTIONARY_SOURCE_MIB: u64 = 64;
pub const MAX_DICTIONARY_SOURCE_BYTES: u64 = MAX_DICTIONARY_SOURCE_MIB * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "channel", content = "payload", rename_all = "snake_case")]
pub enum UiMessage {
    Hello { client_id: String },
    Candidate(CandidateMessage),
}

impl crate::WireMessage for UiMessage {
    const INVALID_MESSAGE: ProtocolErrorCode = ProtocolErrorCode::InvalidJson;
    const FRAME_LIMIT: usize = crate::MAX_REQUEST_BYTES;

    fn validate(&self) -> Result<(), ProtocolErrorCode> {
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
