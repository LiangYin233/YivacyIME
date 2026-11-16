//! Client helpers for the UI named-pipe channel.

use crate::engine::ExchangeError;
use crate::{write_frame_timeout, PipeStream};
use std::time::Duration;
use yivacy_ipc::{encode_ui_message, CandidateMessage, UiMessage, UI_PIPE_NAME};

/// Encodes and writes one `UiMessage` frame before `timeout`.
pub fn write_message(
    stream: &mut PipeStream,
    message: &UiMessage,
    timeout: Duration,
) -> Result<(), ExchangeError> {
    let payload = encode_ui_message(message).map_err(ExchangeError::Encode)?;
    write_frame_timeout(stream, &payload, timeout).map_err(ExchangeError::Write)
}

/// Sends the initial `UiMessage::Hello` greeting over an open UI pipe stream.
pub fn handshake(
    stream: &mut PipeStream,
    client_id: &str,
    timeout: Duration,
) -> Result<(), ExchangeError> {
    write_message(
        stream,
        &UiMessage::Hello {
            client_id: client_id.to_owned(),
        },
        timeout,
    )
}

/// Connects to [`UI_PIPE_NAME`], performs the `Hello` handshake, and writes one candidate message.
pub fn send_candidate_message(
    client_id: &str,
    message: CandidateMessage,
    timeout: Duration,
) -> Result<(), ExchangeError> {
    let mut stream = PipeStream::connect(UI_PIPE_NAME, timeout).map_err(ExchangeError::Connect)?;
    handshake(&mut stream, client_id, timeout)?;
    write_message(&mut stream, &UiMessage::Candidate(message), timeout)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(ui);
}
