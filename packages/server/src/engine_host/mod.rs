mod host;
mod view;

pub use host::{ConnectionId, EngineHost, HostOptions};
pub(crate) use host::{HostWork, QueryId, RequestId};

use yivacy_ipc::engine::{EngineResponse, ErrorResponse};

/// The one wire error response for a stable engine error code.
pub(crate) fn error_response(code: u32) -> EngineResponse {
    EngineResponse::Error(ErrorResponse { code })
}
