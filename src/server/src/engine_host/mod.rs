mod backend;
mod host;
#[allow(dead_code)]
pub(crate) mod host_data;
mod view;

pub(crate) use backend::wire_key_mapping;
pub use backend::{Backend, BackendError, BackendOptions};
pub use host::ConnectionId;

use yivacy_engine::{
    input_invalidates_refresh as engine_input_invalidates_refresh, ConfigInputMode,
    ConfigKeyMapping, KeyEventPhase as EngineKeyEventPhase, PhysicalKeyStroke,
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
        PhysicalKeyStroke {
            virtual_key: stroke.virtual_key,
            scan_code: stroke.scan_code,
            extended: stroke.extended,
            repeat: stroke.repeat,
            caps_lock: stroke.caps_lock,
            unicode: stroke.unicode,
            modifiers: stroke.modifiers.0,
        },
        match mode {
            InputMode::Chinese => ConfigInputMode::Chinese,
            InputMode::English => ConfigInputMode::English,
        },
        match phase {
            KeyEventPhase::Down => EngineKeyEventPhase::Down,
            KeyEventPhase::Up => EngineKeyEventPhase::Up,
        },
        composing,
    )
}

#[cfg(test)]
mod tests;
