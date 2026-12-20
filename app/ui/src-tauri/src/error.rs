//! Errors returned by desktop commands.

use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub(crate) struct UiError {
    pub(crate) code: String,
}

impl UiError {
    pub(crate) fn new(code: impl std::fmt::Display) -> Self {
        Self {
            code: code.to_string(),
        }
    }
}

pub(crate) fn config_access_error(error: yivacy_host::ConfigError, document: &str) -> UiError {
    UiError::new(format!(
        "{document}_{}_failed",
        if error.is_read_error() {
            "read"
        } else {
            "write"
        }
    ))
}

pub(crate) fn config_or_operation_error(
    error: yivacy_host::ConfigError,
    config_path: &std::path::Path,
    document: &str,
    operation_code: &str,
) -> UiError {
    if error.path == config_path {
        config_access_error(error, document)
    } else {
        UiError::new(operation_code)
    }
}
