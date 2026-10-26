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
