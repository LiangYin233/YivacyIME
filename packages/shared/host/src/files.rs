//! Atomic writes and resource staging within the host data directory.

use crate::DataError;
use serde::Serialize;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Computes a file digest with a bounded read buffer.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(format!("{:x}", digest.finalize()));
        }
        digest.update(&buffer[..read]);
    }
}

/// Finds the first unused `import-*` name, including ids reserved by configuration.
pub fn next_import_id(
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

/// Atomically writes pretty JSON, for any file in the data directory.
pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), DataError> {
    let parent = path.parent().ok_or(DataError::InvalidPath)?;
    std::fs::create_dir_all(parent).map_err(|_| DataError::Io)?;
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| DataError::Parse)?;
    write_atomic(path, &bytes).map_err(|_| DataError::Io)
}

/// Atomically copies a file only when its target does not already exist.
pub fn atomic_copy_if_absent(source: &Path, target: &Path) -> Result<bool, DataError> {
    if target.parent().is_none() {
        return Err(DataError::InvalidPath);
    }
    copy_atomic_inner(source, target).map_err(|_| DataError::Io)
}

fn copy_atomic_inner(source: &Path, target: &Path) -> io::Result<bool> {
    let parent = target
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing output directory"))?;
    std::fs::create_dir_all(parent)?;
    let temporary = temporary_path(target)?;
    let mut source_file = std::fs::File::open(source)?;
    if target.is_file() {
        return Ok(false);
    }
    write_temporary_file(&temporary, |temporary_file| {
        std::io::copy(&mut source_file, temporary_file).map(|_| ())
    })?;
    let result = match std::fs::rename(&temporary, target) {
        Ok(()) => Ok(true),
        Err(_) if target.is_file() => {
            let _ = std::fs::remove_file(&temporary);
            Ok(false)
        }
        Err(error) => Err(error),
    };
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// Atomically writes host-owned files through a same-directory temporary file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    write_to_temporary(path, &temporary_path(path)?, bytes)
}

/// Publishes prepared bytes only if a regular destination file is absent.
pub fn atomic_copy_bytes_if_absent(path: &Path, bytes: &[u8]) -> io::Result<bool> {
    if path.is_file() {
        return Ok(false);
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    std::fs::create_dir_all(parent)?;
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

fn write_to_temporary(path: &Path, temporary: &Path, bytes: &[u8]) -> io::Result<()> {
    write_temporary_file(temporary, |file| {
        file.write_all(bytes)?;
        Ok(())
    })?;
    let result = (|| {
        if std::fs::read(temporary)? != bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "temporary file verification failed",
            ));
        }
        replace_file(temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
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

#[cfg(windows)]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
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

#[cfg(not(windows))]
fn replace_file(source: &Path, target: &Path) -> io::Result<()> {
    std::fs::rename(source, target)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(files);
}
