mod host;
mod view;

pub(crate) use host::{run_merge, HostStep, HostWork, QueryId, RequestId};
pub use host::{ConnectionId, EngineHost, HostOptions};

use yivacy_ipc::engine::{EngineResponse, ErrorResponse};

/// The one wire error response for a stable engine error code.
pub(crate) fn error_response(code: u32) -> EngineResponse {
    EngineResponse::Error(ErrorResponse { code })
}

#[cfg(test)]
mod tests;
