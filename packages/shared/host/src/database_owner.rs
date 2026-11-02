//! Cross-process ownership of a database, including across Windows sessions.
//! Lock files live outside the data root so clearing that root keeps the lease.

use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};

pub fn database_identity(path: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component),
        }
    }
    let mut existing = normalized.as_path();
    let mut suffix = Vec::new();
    while !existing.exists() {
        suffix.push(
            existing
                .file_name()
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?
                .to_owned(),
        );
        existing = existing
            .parent()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    }
    let mut canonical = existing.canonicalize()?;
    for part in suffix.iter().rev() {
        canonical.push(part);
    }
    #[cfg(windows)]
    {
        canonical = PathBuf::from(canonical.to_string_lossy().to_lowercase());
    }
    Ok(canonical)
}

#[derive(Debug)]
pub struct DatabaseOwner {
    _file: File,
    identity: PathBuf,
}

impl DatabaseOwner {
    /// None means another process owns the database. OS releases the lease on crash.
    pub fn acquire(database: &Path) -> io::Result<Option<Self>> {
        let identity = database_identity(database)?;
        let digest = Sha256::digest(identity.as_os_str().as_encoded_bytes());
        let name = digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let locks = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("YivacyIME-database-locks");
        std::fs::create_dir_all(&locks)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(locks.join(name))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self {
                _file: file,
                identity,
            })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(error),
        }
    }

    pub fn identity(&self) -> &Path {
        &self.identity
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(database_owner);
}
