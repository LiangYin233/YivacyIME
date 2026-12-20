//! Validated JSON configuration documents in the product data directory.

use crate::{files::write_atomic, DataError};
use garde::Validate;
use serde::{de::DeserializeOwned, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigError {
    pub path: PathBuf,
    pub kind: DataError,
    pub message: String,
    read_error: bool,
}

impl ConfigError {
    pub(crate) fn new(path: &Path, kind: DataError, message: impl fmt::Display) -> Self {
        Self {
            path: path.to_owned(),
            kind,
            message: message.to_string(),
            read_error: false,
        }
    }

    pub fn is_read_error(&self) -> bool {
        self.read_error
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
pub(crate) fn parse_validated_json<T: DeserializeOwned + Validate<Context = ()>>(
    bytes: &[u8],
) -> Result<T, String> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let value: T =
        serde_path_to_error::deserialize(&mut deserializer).map_err(|error| error.to_string())?;
    deserializer.end().map_err(|error| error.to_string())?;
    value.validate().map_err(|report| report.to_string())?;
    Ok(value)
}

pub fn read<T: DeserializeOwned + Validate<Context = ()>>(
    path: &Path,
) -> Result<Option<T>, ConfigError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ConfigError::new(path, DataError::Io, error).during_read()),
    };
    let mut deserializer = serde_json::Deserializer::from_slice(&bytes);
    let value: T = serde_path_to_error::deserialize(&mut deserializer)
        .map_err(|error| ConfigError::new(path, DataError::Parse, error).during_read())?;
    deserializer
        .end()
        .map_err(|error| ConfigError::new(path, DataError::Parse, error).during_read())?;
    validate(path, &value).map_err(ConfigError::during_read)?;
    Ok(Some(value))
}

pub fn read_or_create<T: DeserializeOwned + Serialize + Default + Validate<Context = ()>>(
    path: &Path,
) -> Result<T, ConfigError> {
    if let Some(value) = read(path)? {
        return Ok(value);
    }
    let value = T::default();
    write(path, &value)?;
    Ok(value)
}

pub fn validate<T: Validate<Context = ()>>(path: &Path, value: &T) -> Result<(), ConfigError> {
    value
        .validate()
        .map_err(|report| ConfigError::new(path, DataError::InvalidConfig, report))
}

pub fn write<T: Serialize + Validate<Context = ()>>(
    path: &Path,
    value: &T,
) -> Result<(), ConfigError> {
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
