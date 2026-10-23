//! Atomic writes and resource staging within the host data directory.

use crate::DataError;
use serde::Serialize;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Atomically writes pretty JSON, for any file in the data directory.
pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), DataError> {
    let parent = path.parent().ok_or(DataError::InvalidPath)?;
    std::fs::create_dir_all(parent).map_err(|_| DataError::Io)?;
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| DataError::Parse)?;
    let temporary = temporary_path(path).map_err(|_| DataError::Io)?;
    write_to_temporary(path, &temporary, &bytes).map_err(|_| DataError::Io)
}

pub(crate) fn atomic_copy_if_absent(source: &Path, target: &Path) -> Result<bool, DataError> {
    let parent = target.parent().ok_or(DataError::InvalidPath)?;
    std::fs::create_dir_all(parent).map_err(|_| DataError::Io)?;
    let temporary = temporary_path(target).map_err(|_| DataError::Io)?;
    let mut source_file = std::fs::File::open(source).map_err(|_| DataError::Io)?;
    let mut temporary_file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
    {
        Ok(file) => file,
        Err(_) => return Err(DataError::Io),
    };
    let copy_result = (|| -> Result<(), DataError> {
        std::io::copy(&mut source_file, &mut temporary_file).map_err(|_| DataError::Io)?;
        temporary_file.sync_all().map_err(|_| DataError::Io)?;
        Ok(())
    })();
    drop(temporary_file);
    if let Err(error) = copy_result {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    match std::fs::rename(&temporary, target) {
        Ok(()) => Ok(true),
        Err(_) if target.is_file() => {
            let _ = std::fs::remove_file(&temporary);
            Ok(false)
        }
        Err(_) => {
            let _ = std::fs::remove_file(&temporary);
            Err(DataError::Io)
        }
    }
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
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temporary)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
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
