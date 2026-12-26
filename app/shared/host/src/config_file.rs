//! Validated JSON configuration documents in the product data directory.

use crate::{DataError, files::write_atomic};
use serde::{Serialize, de::DeserializeOwned};
use std::fmt;
use std::path::{Path, PathBuf};

/// A persisted document that rejects values outside its accepted domain.
pub trait Validate {
    /// Returns a message naming the first field that is out of range.
    fn validate(&self) -> Result<(), String>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigError {
    pub path: PathBuf,
    pub kind: DataError,
    pub message: String,
    line_col: Option<(usize, usize)>,
    read_error: bool,
}

impl ConfigError {
    pub(crate) fn new(path: &Path, kind: DataError, message: impl fmt::Display) -> Self {
        Self {
            path: path.to_owned(),
            kind,
            message: message.to_string(),
            line_col: None,
            read_error: false,
        }
    }

    pub fn line_col(&self) -> Option<(usize, usize)> {
        self.line_col
    }

    pub fn is_read_error(&self) -> bool {
        self.read_error
    }

    fn with_line_col(mut self, line: usize, column: usize) -> Self {
        if line > 0 && column > 0 {
            self.line_col = Some((line, column));
        }
        self
    }

    fn during_read(mut self) -> Self {
        self.read_error = true;
        self
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.path.display(), self.message)
    }
}

impl std::error::Error for ConfigError {}

#[cfg(test)]
pub(crate) fn parse_validated_json<T: DeserializeOwned + Validate>(
    bytes: &[u8],
) -> Result<T, String> {
    let value: T = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    value.validate()?;
    Ok(value)
}

pub fn read<T: DeserializeOwned + Validate>(path: &Path) -> Result<Option<T>, ConfigError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ConfigError::new(path, DataError::Io, error).during_read()),
    };
    let value: T = serde_json::from_slice(&bytes).map_err(|error| {
        ConfigError::new(path, DataError::Parse, &error)
            .with_line_col(error.line(), error.column())
            .during_read()
    })?;
    validate(path, &value).map_err(ConfigError::during_read)?;
    Ok(Some(value))
}

pub fn read_or_create<T: DeserializeOwned + Serialize + Default + Validate>(
    path: &Path,
) -> Result<T, ConfigError> {
    if let Some(value) = read(path)? {
        return Ok(value);
    }
    let value = T::default();
    write(path, &value)?;
    Ok(value)
}

pub fn validate<T: Validate>(path: &Path, value: &T) -> Result<(), ConfigError> {
    value
        .validate()
        .map_err(|message| ConfigError::new(path, DataError::InvalidConfig, message))
}

pub fn write<T: Serialize + Validate>(path: &Path, value: &T) -> Result<(), ConfigError> {
    validate(path, value)?;
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| ConfigError::new(path, DataError::Parse, error))?;
    write_atomic(path, &bytes).map_err(|error| ConfigError::new(path, DataError::Io, error))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(config_file);
}
