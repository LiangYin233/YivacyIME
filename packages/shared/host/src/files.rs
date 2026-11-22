//! Atomic writes and resource staging within the host data directory.

use crate::DataError;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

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
        let Some(file) = file_name.to_str() else {
            continue;
        };
        let Some(stem) = file.strip_suffix(crate::DataRoot::DICTIONARY_SOURCE_SUFFIX) else {
            continue;
        };
        if stem.is_empty() {
            continue;
        }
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
pub(crate) fn next_import_id(
    directory: &Path,
    reserved: &[String],
    limit: u64,
) -> Result<String, DataError> {
    let mut used: std::collections::BTreeSet<_> = reserved.iter().map(OsString::from).collect();
    for entry in std::fs::read_dir(directory).map_err(|_| DataError::Io)? {
        used.insert(entry.map_err(|_| DataError::Io)?.file_name());
    }
    (1..=limit)
        .map(|serial| format!("import-{serial}"))
        .find(|id| !used.contains(std::ffi::OsStr::new(id)))
        .ok_or(DataError::InvalidIdentifier)
}

/// A staged temporary file beside its target path, removed on drop unless persisted.
pub struct StagedTempFile {
    path: PathBuf,
    committed: bool,
}

impl StagedTempFile {
    /// Attempts to atomically replace `target` without consuming `self` on error.
    pub fn try_replace(&mut self, target: &Path) -> io::Result<()> {
        replace_file(&self.path, target)?;
        self.committed = true;
        Ok(())
    }

    /// Replaces `target` with this staged temporary file atomically.
    pub fn replace(mut self, target: &Path) -> io::Result<()> {
        self.try_replace(target)
    }
}

impl Drop for StagedTempFile {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Writes `bytes` into a flushed, synced temporary file in `target`'s directory.
pub fn stage_temp_file(target: &Path, bytes: &[u8]) -> io::Result<StagedTempFile> {
    std::fs::create_dir_all(parent_dir(target))?;
    let temporary = temporary_path(target)?;
    write_temporary_file(&temporary, |file| file.write_all(bytes))?;
    Ok(StagedTempFile {
        path: temporary,
        committed: false,
    })
}

/// Atomically writes host-owned files through a same-directory temporary file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    stage_temp_file(path, bytes)?.replace(path)
}

/// Publishes prepared bytes only if a regular destination file is absent.
pub(crate) fn atomic_copy_bytes_if_absent(path: &Path, bytes: &[u8]) -> io::Result<bool> {
    if path.is_file() {
        return Ok(false);
    }
    std::fs::create_dir_all(parent_dir(path))?;
    let temporary = temporary_path(path)?;
    write_temporary_file(&temporary, |file| file.write_all(bytes))?;
    let result = match std::fs::hard_link(&temporary, path) {
        Ok(()) => Ok(true),
        Err(_) if path.is_file() => Ok(false),
        Err(error) => Err(error),
    };
    let _ = std::fs::remove_file(temporary);
    result
}

/// Returns the directory that holds `path`, falling back to the current
/// directory for a bare file name.
fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn temporary_path(path: &Path) -> io::Result<PathBuf> {
    let file_name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing output filename"))?;
    let mut temporary_name = OsString::from(".");
    temporary_name.push(file_name);
    temporary_name.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    Ok(path.with_file_name(temporary_name))
}

fn write_temporary_file(
    temporary: &Path,
    write: impl FnOnce(&mut std::fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temporary)?;
    let result = write(&mut file).and_then(|()| {
        file.flush()?;
        file.sync_all()
    });
    drop(file);
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

/// Atomically replaces or renames `target` with `source` on the same volume.
#[cfg(windows)]
pub fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: both paths are NUL-terminated for the duration of the Win32 call.
    unsafe {
        MoveFileExW(
            PCWSTR(source.as_ptr()),
            PCWSTR(target.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|_| io::Error::last_os_error())
}

/// Atomically replaces or renames `target` with `source` on the same volume.
#[cfg(not(windows))]
pub fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    std::fs::rename(source, target)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(files);
}
