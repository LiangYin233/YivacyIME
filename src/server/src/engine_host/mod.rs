mod backend;
mod host;
#[allow(dead_code)]
pub(crate) mod host_data;
mod view;

pub(crate) use backend::wire_key_mapping;
pub use backend::{Backend, BackendError, BackendOptions};
pub use host::ConnectionId;

use yivacy_engine::{
    input_invalidates_refresh as engine_input_invalidates_refresh, ConfigKeyMapping,
};
use yivacy_ipc::engine::{InputMode, KeyEventPhase, KeyStrokeView};

/// Adapts wire key data before asking the platform-neutral engine classifier.
pub fn input_invalidates_refresh(
    mappings: &[ConfigKeyMapping],
    stroke: KeyStrokeView,
    mode: InputMode,
    phase: KeyEventPhase,
    composing: bool,
) -> bool {
    engine_input_invalidates_refresh(
        mappings,
        view::to_engine_physical_key_stroke(stroke),
        view::to_engine_input_mode(mode),
        view::to_engine_key_event_phase(phase),
        composing,
    )
}

#[cfg(test)]
mod tests;
