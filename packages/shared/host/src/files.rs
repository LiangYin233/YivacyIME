//! Atomic writes and resource staging within the host data directory.

use crate::DataError;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use tempfile::{NamedTempFile, PersistError};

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

/// One discovered top-level `*.dict.yaml` dictionary source file.
pub struct DictionarySourceFile {
    pub file: String,
    pub stem: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub modified_unix_nanos: u64,
}

/// Modification time in nanoseconds since the Unix epoch, or zero when unavailable.
pub fn modified_unix_nanos(metadata: &std::fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos() as u64)
}

fn dictionary_source_parts(file_name: &std::ffi::OsStr) -> Option<(&str, &str)> {
    let file = file_name.to_str()?;
    let stem = file
        .strip_suffix(crate::DataRoot::DICTIONARY_SOURCE_SUFFIX)
        .filter(|stem| !stem.is_empty())?;
    Some((file, stem))
}

/// Reports whether `dir` contains at least one top-level `*.dict.yaml` source file.
pub fn has_dictionary_sources(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_file() && dictionary_source_parts(&entry.file_name()).is_some() {
            return true;
        }
    }
    false
}

/// Lists top-level `*.dict.yaml` dictionary sources under `dir`, sorted by file name.
pub fn discover_dictionary_sources(dir: &Path) -> io::Result<Vec<DictionarySourceFile>> {
    let entries = std::fs::read_dir(dir)?;
    let mut sources = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let Some((file, stem)) = dictionary_source_parts(&file_name) else {
            continue;
        };
        let metadata = entry.metadata()?;
        sources.push(DictionarySourceFile {
            file: file.to_owned(),
            stem: stem.to_owned(),
            path: entry.path(),
            bytes: metadata.len(),
            modified_unix_nanos: modified_unix_nanos(&metadata),
        });
    }
    sources.sort_by(|left, right| left.file.cmp(&right.file));
    Ok(sources)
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

/// Atomically replaces `target` with the staged file. On failure the file is
/// handed back in `staged` so the caller can retry.
pub fn persist_staged(staged: &mut Option<NamedTempFile>, target: &Path) -> io::Result<()> {
    let file = staged
        .take()
        .expect("a staged file is present until it is persisted");
    file.persist(target)
        .map(drop)
        .map_err(|PersistError { error, file }| {
            *staged = Some(file);
            error
        })
}

/// Atomically writes host-owned files through a same-directory temporary file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut staged = Some(stage_temp_file(path, bytes)?);
    persist_staged(&mut staged, path)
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
