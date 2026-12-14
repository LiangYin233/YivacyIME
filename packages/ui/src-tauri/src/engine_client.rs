//! Settings requests over the engine Named Pipe.

use crate::error::UiError;
use crate::settings::UserDictionaryCounts;
use std::time::Duration;
use yivacy_ipc::engine::{
    CandidateOverridePageResponse, EngineRequest, EngineResponse, EngineStatus,
    UserContextBigramPageResponse, UserDataMergeReport, UserDictionaryLayer,
    UserDictionaryPageRequest, UserDictionaryPageResponse, UserDictionarySort,
};
use yivacy_winpipe::engine;

const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const DEFAULT_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(2);
const SHUTDOWN_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(15);
const USER_DATA_IMPORT_TIMEOUT: Duration = Duration::from_secs(300);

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

fn exchange_expect<T>(
    request: &EngineRequest,
    exchange_timeout: Duration,
    prefix: &str,
    pick: impl FnOnce(EngineResponse) -> Option<T>,
) -> Result<T, UiError> {
    let response = engine::exchange_once(request, CONNECT_TIMEOUT, exchange_timeout)
        .map_err(exchange_error)?;
    expect_response(response, prefix, pick)
}

fn expect_response<T>(
    response: EngineResponse,
    prefix: &str,
    pick: impl FnOnce(EngineResponse) -> Option<T>,
) -> Result<T, UiError> {
    match response {
        EngineResponse::Error { code } => Err(UiError::new(format!("{prefix}_{code}"))),
        response => {
            pick(response).ok_or_else(|| UiError::new(format!("{prefix}_invalid_response")))
        }
    }
}

pub(crate) fn query_engine_status() -> Result<EngineStatus, UiError> {
    exchange_expect(
        &EngineRequest::Status,
        DEFAULT_EXCHANGE_TIMEOUT,
        "engine_status",
        |response| match response {
            EngineResponse::Status(status) => Some(status),
            _ => None,
        },
    )
}

fn page_request(
    layer: UserDictionaryLayer,
    offset: u64,
    page_size: u8,
    sort: UserDictionarySort,
    search: &str,
) -> EngineRequest {
    EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
        layer,
        offset,
        page_size,
        sort,
        search: search.to_owned(),
    })
}

fn expect_page(response: EngineResponse) -> Result<UserDictionaryPageResponse, UiError> {
    expect_response(response, "user_dictionary", |response| match response {
        EngineResponse::UserDictionaryPage(page) => Some(page),
        _ => None,
    })
}

pub(crate) fn exchange_user_dictionary_page(
    layer: UserDictionaryLayer,
    offset: u64,
    page_size: u8,
    sort: UserDictionarySort,
    search: &str,
) -> Result<UserDictionaryPageResponse, UiError> {
    exchange_expect(
        &page_request(layer, offset, page_size, sort, search),
        DEFAULT_EXCHANGE_TIMEOUT,
        "user_dictionary",
        |response| match response {
            EngineResponse::UserDictionaryPage(page) => Some(page),
            _ => None,
        },
    )
}

pub(crate) fn exchange_candidate_override_page(
    offset: u64,
    page_size: u8,
) -> Result<CandidateOverridePageResponse, UiError> {
    exchange_expect(
        &EngineRequest::CandidateOverridePage { offset, page_size },
        DEFAULT_EXCHANGE_TIMEOUT,
        "candidate_override",
        |response| match response {
            EngineResponse::CandidateOverridePage(page) => Some(page),
            _ => None,
        },
    )
}

pub(crate) fn query_user_dictionary_counts() -> Result<UserDictionaryCounts, UiError> {
    let mut stream =
        engine::connect(CONNECT_TIMEOUT, DEFAULT_EXCHANGE_TIMEOUT).map_err(exchange_error)?;
    let deadline = std::time::Instant::now() + DEFAULT_EXCHANGE_TIMEOUT;
    let mut fetch_total = |layer| -> Result<u64, UiError> {
        let response = engine::exchange(
            &mut stream,
            &page_request(layer, 0, 0, UserDictionarySort::default(), ""),
            deadline,
        )
        .map_err(exchange_error)?;
        Ok(expect_page(response)?.total_count)
    };
    Ok(UserDictionaryCounts {
        frequency_count: fetch_total(UserDictionaryLayer::Frequency)?,
        permanent_count: fetch_total(UserDictionaryLayer::Permanent)?,
        bigram_count: expect_response(
            engine::exchange(
                &mut stream,
                &EngineRequest::UserContextBigramPage {
                    offset: 0,
                    page_size: 0,
                    sort: UserDictionarySort::default(),
                    search: String::new(),
                },
                deadline,
            )
            .map_err(exchange_error)?,
            "user_context_bigram",
            bigram_page_response,
        )?
        .total_count,
    })
}

pub(crate) fn exchange_user_dictionary_ack(request: &EngineRequest) -> Result<(), UiError> {
    exchange_expect(
        request,
        DEFAULT_EXCHANGE_TIMEOUT,
        "user_dictionary",
        |response| (response == EngineResponse::Ack).then_some(()),
    )
}

fn bigram_page_response(response: EngineResponse) -> Option<UserContextBigramPageResponse> {
    match response {
        EngineResponse::UserContextBigramPage(page) => Some(page),
        _ => None,
    }
}

pub(crate) fn exchange_user_context_bigram_page(
    offset: u64,
    page_size: u8,
    sort: UserDictionarySort,
    search: String,
) -> Result<UserContextBigramPageResponse, UiError> {
    exchange_expect(
        &EngineRequest::UserContextBigramPage {
            offset,
            page_size,
            sort,
            search,
        },
        DEFAULT_EXCHANGE_TIMEOUT,
        "user_context_bigram",
        bigram_page_response,
    )
}

pub(crate) fn exchange_user_data_import(path: String) -> Result<UserDataMergeReport, UiError> {
    exchange_expect(
        &EngineRequest::UserDataImport { path },
        USER_DATA_IMPORT_TIMEOUT,
        "user_data_import",
        |response| match response {
            EngineResponse::UserDataImported(report) => Some(report),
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

pub(crate) fn request_engine_shutdown() -> Result<(), UiError> {
    exchange_expect(
        &EngineRequest::Shutdown { include_ui: false },
        SHUTDOWN_EXCHANGE_TIMEOUT,
        "engine_shutdown",
        |response| (response == EngineResponse::Shutdown).then_some(()),
    )
}
