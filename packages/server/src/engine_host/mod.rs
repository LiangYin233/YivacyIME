mod host;
mod view;

pub use host::{ConnectionId, EngineHost, HostOptions, UiOpenTarget};
pub(crate) use host::{HostPush, HostStep, HostWork, QueryId, ReplyTarget};

use yivacy_ipc::engine::EngineResponse;

/// The one wire error response for a stable engine error code.
pub(crate) fn error_response(code: u32) -> EngineResponse {
    EngineResponse::Error { code }
}
