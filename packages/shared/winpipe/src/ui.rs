//! Client helpers for the UI named-pipe channel.

use crate::engine::ExchangeError;
use crate::{write_preframed_timeout, PipeStream};
use std::cell::RefCell;
use std::time::Duration;
use yivacy_ipc::{encode_framed_ui_client_into, UiClientMessage, UI_PIPE_NAME};

thread_local! {
    static THREAD_UI_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Encodes and writes one `UiClientMessage` frame before `timeout`.
pub fn write_message(
    stream: &mut PipeStream,
    message: &UiClientMessage,
    timeout: Duration,
) -> Result<(), ExchangeError> {
    THREAD_UI_BUF.with(|slot| {
        let mut buf = slot.borrow_mut();
        buf.clear();
        encode_framed_ui_client_into(message, &mut buf).map_err(ExchangeError::Encode)?;
        write_preframed_timeout(stream, &buf, timeout).map_err(ExchangeError::Write)
    })
}

/// Sends the initial `UiClientMessage::Hello` greeting over an open UI pipe stream.
pub fn handshake(
    stream: &mut PipeStream,
    client_id: &str,
    timeout: Duration,
) -> Result<(), ExchangeError> {
    write_message(
        stream,
        &UiClientMessage::Hello {
            client_id: client_id.to_owned(),
        },
        timeout,
    )
}

/// Connects to [`UI_PIPE_NAME`], performs the `Hello` handshake, and writes one message.
pub fn send_ui_message(
    client_id: &str,
    message: UiClientMessage,
    timeout: Duration,
) -> Result<(), ExchangeError> {
    let mut stream = PipeStream::connect(UI_PIPE_NAME, timeout).map_err(ExchangeError::Connect)?;
    handshake(&mut stream, client_id, timeout)?;
    write_message(&mut stream, &message, timeout)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(ui);
}
