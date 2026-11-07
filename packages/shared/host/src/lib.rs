//! Host-owned configuration, data layout, file operations, and diagnostics.
//!
//! Shared by the server, desktop UI, bridge, and command-line tools.
//! Algorithm crates receive explicit paths and do not depend on this crate.

mod config;
mod config_file;
mod data_root;
mod data_transaction;
mod database_owner;
pub mod debug_log;
pub mod files;
mod installed_resources;
mod key_mappings;
pub mod log_timestamp;
pub mod package;
pub mod process;

pub use config::{
    installed_runtime_config, RuntimeConfig, MAX_DICTIONARY_IDS, PRESET_DICTIONARY_ID,
    RUNTIME_CONFIG_VERSION,
};
pub use config_file::ConfigError;
pub use data_root::{default_data_dir, DataRoot};
pub use data_transaction::{DataTransaction, PublishedResource, ResourceKind, StagedResource};
pub use database_owner::{database_identity, DatabaseOwner};
pub use installed_resources::InstalledResources;
pub use yivacy_rules::{AbbreviationConfig, EngineParameters, ServerParameters};
pub use yivacy_rules::{ExtensionConfig, OpenCcProfile};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DataError {
    InvalidPath,
    InvalidIdentifier,
    InvalidConfig,
    DictionaryLimit,
    Io,
    Parse,
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(host);
}
