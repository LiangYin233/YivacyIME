//! Atomic writes and resource staging within the host data directory.

use crate::DataError;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::Path;
use tempfile::NamedTempFile;

pub use yivacy_dict_source::{
    discover_dictionary_sources, has_dictionary_sources, DictionarySourceFile,
};

/// Computes a lowercase hex SHA-256 digest from an active hasher.
pub fn sha256_hex(digest: sha2::Sha256) -> String {
    use sha2::Digest;
    format!("{:x}", digest.finalize())
}

/// Computes a lowercase hex SHA-256 digest for an in-memory buffer.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

/// Computes a file digest with a bounded read buffer.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(sha256_hex(digest));
        }
        digest.update(&buffer[..read]);
    }
}

/// Finds the first unused `import-*` name, including ids reserved by configuration.
pub(crate) fn next_import_id(directory: &Path, reserved: &[String]) -> Result<String, DataError> {
    let mut used: std::collections::BTreeSet<_> = reserved.iter().map(OsString::from).collect();
    for entry in std::fs::read_dir(directory).map_err(|_| DataError::Io)? {
        used.insert(entry.map_err(|_| DataError::Io)?.file_name());
    }
    (1u64..)
        .map(|serial| format!("import-{serial}"))
        .find(|id| !used.contains(std::ffi::OsStr::new(id)))
        .ok_or(DataError::InvalidIdentifier)
}

/// Writes `bytes` into a flushed, synced temporary file in `target`'s directory.
/// Dropping the file removes it.
pub fn stage_temp_file(target: &Path, bytes: &[u8]) -> io::Result<NamedTempFile> {
    let directory = parent_dir(target);
    std::fs::create_dir_all(directory)?;
    let mut file = tempfile::Builder::new()
        .prefix(".yivacy-")
        .suffix(".tmp")
        .tempfile_in(directory)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

/// Atomically writes host-owned files through a same-directory temporary file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    stage_temp_file(path, bytes)?
        .persist(path)
        .map(drop)
        .map_err(|error| error.error)
}

/// Publishes prepared bytes only if a regular destination file is absent.
pub(crate) fn atomic_copy_bytes_if_absent(path: &Path, bytes: &[u8]) -> io::Result<bool> {
    if path.is_file() {
        return Ok(false);
    }
    match stage_temp_file(path, bytes)?.persist_noclobber(path) {
        Ok(_) => Ok(true),
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error.error),
    }
}

/// Returns the directory that holds `path`, falling back to the current
/// directory for a bare file name.
fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(files);
}
