mod backend;
mod host;
mod view;

pub use backend::{Backend, BackendError, BackendOptions};
pub use host::ConnectionId;

use yivacy_engine::{
    input_appends_to_composition as engine_input_appends_to_composition, ConfigInputMode,
    ConfigKeyMapping, PhysicalKeyStroke,
};
use yivacy_ipc::engine::{InputMode, KeyStrokeView};

/// Adapts wire key data before asking the platform-neutral engine classifier.
pub fn input_appends_to_composition(
    mappings: &[ConfigKeyMapping],
    stroke: KeyStrokeView,
    mode: InputMode,
) -> bool {
    engine_input_appends_to_composition(
        mappings,
        PhysicalKeyStroke {
            virtual_key: stroke.virtual_key,
            scan_code: stroke.scan_code,
            extended: stroke.extended,
            repeat: stroke.repeat,
            caps_lock: stroke.caps_lock,
            unicode: stroke.unicode,
            modifiers: stroke.modifiers.0,
            timestamp_ms: stroke.timestamp_ms,
        },
        match mode {
            InputMode::Chinese => ConfigInputMode::Chinese,
            InputMode::English => ConfigInputMode::English,
        },
    )
}

#[cfg(test)]
mod tests;
