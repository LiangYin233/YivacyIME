//! Settings requests over the engine Named Pipe.

use crate::error::UiError;
use std::time::Duration;
use yivacy_ipc::engine::{EngineRequest, EngineResponse, EngineStatus};
use yivacy_winpipe::engine;

const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
pub(crate) const DEFAULT_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const SHUTDOWN_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const USER_DATA_IMPORT_TIMEOUT: Duration = Duration::from_secs(300);

fn exchange_error(error: engine::ExchangeError) -> UiError {
    UiError::new(match error {
        engine::ExchangeError::Connect(_) => "engine_unavailable",
        engine::ExchangeError::Encode(_) => "engine_invalid_request",
        engine::ExchangeError::Write(_) => "engine_write_failed",
        engine::ExchangeError::Read(_) => "engine_read_failed",
        engine::ExchangeError::Disconnected => "engine_disconnected",
        engine::ExchangeError::Decode(_) => "engine_invalid_response",
        engine::ExchangeError::Rejected(_) | engine::ExchangeError::UnexpectedGreeting => {
            "engine_handshake_failed"
        }
    })
}

pub(crate) fn exchange<T>(
    request: &EngineRequest,
    exchange_timeout: Duration,
    prefix: &str,
    pick: impl FnOnce(EngineResponse) -> Option<T>,
) -> Result<T, UiError> {
    let response = engine::exchange_once(request, CONNECT_TIMEOUT, exchange_timeout)
        .map_err(exchange_error)?;
    match response {
        EngineResponse::Error { code } => Err(UiError::new(format!("{prefix}_{code}"))),
        response => {
            pick(response).ok_or_else(|| UiError::new(format!("{prefix}_invalid_response")))
        }
    }
}

pub(crate) fn exchange_ack(
    request: &EngineRequest,
    exchange_timeout: Duration,
    prefix: &str,
) -> Result<(), UiError> {
    exchange(request, exchange_timeout, prefix, |response| {
        (response == EngineResponse::Ack).then_some(())
    })
}

pub(crate) fn query_engine_status() -> Result<EngineStatus, UiError> {
    exchange(
        &EngineRequest::Status,
        DEFAULT_EXCHANGE_TIMEOUT,
        "engine_status",
        |response| match response {
            EngineResponse::Status(status) => Some(status),
            _ => None,
        },
    )
}

pub(crate) fn is_engine_offline(error: &UiError) -> bool {
    matches!(
        error.code.as_str(),
        "engine_unavailable" | "engine_disconnected"
    )
}

pub(crate) fn optional_engine_result<T>(result: Result<T, UiError>) -> Result<Option<T>, UiError> {
    match result {
        Ok(status) => Ok(Some(status)),
        Err(error) if is_engine_offline(&error) => Ok(None),
        Err(error) => Err(error),
    }
}
