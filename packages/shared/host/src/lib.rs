//! Host-owned configuration, data layout, file operations, and diagnostics.
//!
//! Shared by the server, desktop UI, bridge, and command-line tools.
//! Algorithm crates receive explicit paths and do not depend on this crate.

mod config;
mod config_file;
mod data_root;
mod data_transaction;
pub mod debug_log;
pub mod files;
mod installed_resources;
pub mod key_mappings;
pub mod log_timestamp;
pub mod package;
pub mod process;
#[cfg(all(windows, feature = "tsf-registration"))]
pub mod tsf_registration;
pub mod ui_contracts;

pub use config::{is_debug_log_level, EngineConfig, RuntimeConfig, ServerParameters};
pub use config_file::ConfigError;
pub use data_root::{database_identity, default_data_dir, DataRoot};
pub use data_transaction::{
    DataTransaction, DictionaryEdit, StagedResource, USER_DICTIONARY_TRANSFER_FILE,
};
pub use installed_resources::{
    BuildManifest, DiagnosticSeverity, ImportDiagnostic, InstalledResources, SourceFile,
};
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
