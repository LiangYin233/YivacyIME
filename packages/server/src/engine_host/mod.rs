mod backend;
mod host;
mod view;

pub use backend::{Backend, BackendOptions};
pub use host::ConnectionId;

use yivacy_ipc::engine::{EngineResponse, ErrorResponse};

/// The one wire error response for a stable engine error code.
pub(crate) fn error_response(code: u32) -> EngineResponse {
    EngineResponse::Error(ErrorResponse { code })
}

#[cfg(test)]
mod tests;
