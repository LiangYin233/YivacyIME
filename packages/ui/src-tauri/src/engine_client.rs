//! Settings requests over the engine Named Pipe.

use crate::error::UiError;
use crate::settings::UserDictionaryCounts;
use std::time::Duration;
use yivacy_ipc::engine::{
    EngineRequest, EngineResponse, EngineStatus, UserDictionaryLayer, UserDictionaryPageRequest,
    UserDictionaryPageResponse, ENGINE_PIPE_NAME,
};
use yivacy_winpipe::{engine, PipeStream};

fn exchange_error(error: engine::ExchangeError) -> UiError {
    UiError::new(match error {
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

fn engine_exchange(
    stream: &mut PipeStream,
    request: &EngineRequest,
    timeout: Duration,
) -> Result<EngineResponse, UiError> {
    engine::exchange(stream, request, std::time::Instant::now() + timeout).map_err(exchange_error)
}

pub(crate) fn connect_engine(client_id: &str) -> Result<PipeStream, UiError> {
    let mut stream = PipeStream::connect(ENGINE_PIPE_NAME, Duration::from_millis(500))
        .map_err(|_| UiError::new("engine_unavailable"))?;
    engine::handshake(
        &mut stream,
        client_id,
        std::time::Instant::now() + Duration::from_secs(2),
    )
    .map_err(exchange_error)?;
    Ok(stream)
}

pub(crate) fn query_engine_status() -> Result<EngineStatus, UiError> {
    let mut stream = connect_engine("settings-ui-status")?;
    match engine_exchange(&mut stream, &EngineRequest::Status, Duration::from_secs(2))? {
        EngineResponse::Status(response) => Ok(response.status),
        EngineResponse::Error(error) => Err(UiError::new(format!("engine_status_{}", error.code))),
        _ => Err(UiError::new("engine_status_invalid_response")),
    }
}

pub(crate) fn exchange_user_dictionary_page(
    stream: &mut PipeStream,
    layer: UserDictionaryLayer,
    offset: u64,
    page_size: u8,
) -> Result<UserDictionaryPageResponse, UiError> {
    let request = EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
        layer,
        offset,
        page_size,
    });
    match engine_exchange(stream, &request, Duration::from_secs(2))? {
        EngineResponse::UserDictionaryPage(page) => Ok(page),
        EngineResponse::Error(error) => {
            Err(UiError::new(format!("user_dictionary_{}", error.code)))
        }
        _ => Err(UiError::new("user_dictionary_invalid_response")),
    }
}

pub(crate) fn query_user_dictionary_counts() -> Result<UserDictionaryCounts, UiError> {
    let mut stream = connect_engine("settings-ui-user-dictionary-counts")?;
    let frequency =
        exchange_user_dictionary_page(&mut stream, UserDictionaryLayer::Frequency, 0, 1)?;
    let permanent =
        exchange_user_dictionary_page(&mut stream, UserDictionaryLayer::Permanent, 0, 1)?;
    Ok(UserDictionaryCounts {
        frequency_count: frequency.total_count,
        permanent_count: permanent.total_count,
    })
}

pub(crate) fn exchange_user_dictionary_request(
    request: &EngineRequest,
    client_id: &str,
) -> Result<(), UiError> {
    let mut stream = connect_engine(client_id)?;
    match engine_exchange(&mut stream, request, Duration::from_secs(2))? {
        EngineResponse::Ack => Ok(()),
        EngineResponse::Error(error) => {
            Err(UiError::new(format!("user_dictionary_{}", error.code)))
        }
        _ => Err(UiError::new("user_dictionary_invalid_response")),
    }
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

pub(crate) fn request_engine_shutdown() -> Result<(), UiError> {
    let mut stream = connect_engine("settings-ui-restart")?;
    match engine_exchange(
        &mut stream,
        &EngineRequest::Shutdown,
        Duration::from_secs(15),
    )? {
        EngineResponse::Shutdown => Ok(()),
        EngineResponse::Error(error) => {
            Err(UiError::new(format!("engine_shutdown_{}", error.code)))
        }
        _ => Err(UiError::new("engine_shutdown_invalid_response")),
    }
}
