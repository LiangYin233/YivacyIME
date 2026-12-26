//! Host-owned configuration, data layout, file operations, and diagnostics.
//!
//! Shared by the server, desktop UI, bridge, and command-line tools.
//! Algorithm crates receive explicit paths and do not depend on this crate.

mod config;
mod config_file;
mod data_root;
mod data_transaction;
pub mod files;
mod installed_resources;
pub mod key_mappings;
pub mod log_timestamp;
pub mod package;
pub mod process;
pub mod ui_contracts;

pub use config::{EngineConfig, RuntimeConfig, ServerParameters, is_debug_log_level};
pub use config_file::{ConfigError, Validate};
pub(crate) use data_root::database_identity;
pub use data_root::{DataRoot, default_data_dir};
pub use data_transaction::{
    DataTransaction, DictionaryEdit, DictionaryPublishError, OctagramMetadata, StagedResource,
};
pub use installed_resources::InstalledResources;
pub use yivacy_dict::importer::BuildManifest;
pub use yivacy_rules::{
    AbbreviationConfig, ExtensionConfig, FuzzyPinyinConfig, OpenCcProfile, RerankerParameters,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DataError {
    InvalidPath,
    InvalidIdentifier,
    InvalidConfig,
    Io,
    Parse,
}
