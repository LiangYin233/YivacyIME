//! Host-owned configuration, data layout, file operations, and diagnostics.
//!
//! Shared by the server, desktop UI, bridge, and command-line tools.
//! Algorithm crates receive explicit paths and do not depend on this crate.

mod config;
pub mod config_file;
mod data_root;
pub mod debug_log;
pub mod files;
mod key_mappings;
pub mod log_timestamp;

pub use config::{
    default_runtime_config, RuntimeConfig, MAX_DICTIONARY_IDS, PRESET_DICTIONARY_ID,
    RUNTIME_CONFIG_VERSION,
};
pub use config_file::ConfigError;
pub use data_root::{default_data_dir, DataRoot};
pub use files::atomic_write_json;
pub use yivacy_rules::{AbbreviationConfig, EngineParameters, ServerParameters};
pub use yivacy_rules::{ExtensionConfig, OpenCcProfile};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DataError {
    InvalidPath,
    InvalidIdentifier,
    InvalidConfig,
    Io,
    Parse,
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(host);
}
