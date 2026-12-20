//! Atomic writes and resource staging within the host data directory.

use crate::DataError;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::NamedTempFile;
use yivacy_dict::importer::{dictionary_source_parts, DictionarySourceInput};

pub use crate::package::{RERANKER_ONNX_FILE, RERANKER_TOKENIZER_FILE, RERANKER_WEIGHTS_FILE};

/// One discovered top-level `*.dict.yaml` dictionary source file.
pub struct DictionarySourceFile {
    pub file: String,
    pub stem: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub modified_unix_nanos: u64,
}

/// An in-memory `*.dict.yaml` source loaded from disk by the host.
pub struct LoadedDictionarySource {
    pub file: String,
    pub bytes: Vec<u8>,
    pub modified_unix_nanos: u64,
}

/// File paths for a bundled neural reranker directory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RerankerFilePaths {
    pub onnx_path: PathBuf,
    pub tokenizer_path: PathBuf,
    pub weights_path: PathBuf,
    pub dylib_path: Option<PathBuf>,
}

impl RerankerFilePaths {
    #[must_use]
    pub fn from_dir(dir: impl AsRef<Path>, dylib_path: Option<PathBuf>) -> Self {
        let dir = dir.as_ref();
        Self {
            onnx_path: dir.join(RERANKER_ONNX_FILE),
            tokenizer_path: dir.join(RERANKER_TOKENIZER_FILE),
            weights_path: dir.join(RERANKER_WEIGHTS_FILE),
            dylib_path,
        }
    }
}

struct MappedBytes(memmap2::Mmap);

impl AsRef<[u8]> for MappedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// Memory-maps a read-only file into a shared byte backing for engine resources.
pub fn mmap_file(path: &Path) -> io::Result<Arc<dyn AsRef<[u8]> + Send + Sync>> {
    let file = std::fs::File::open(path)?;
    // SAFETY: Caller keeps the backing file immutable for the mapping lifetime.
    let mapping = unsafe { memmap2::MmapOptions::new().map(&file)? };
    Ok(Arc::new(MappedBytes(mapping)))
}

/// Reads an optional UTF-8 text file, returning `Ok(None)` when absent.
pub fn read_optional_utf8(path: &Path) -> io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn modified_unix_nanos(metadata: &std::fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos() as u64)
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
        if !file_type.is_file() {
            continue;
        }
        if entry
            .file_name()
            .to_str()
            .and_then(dictionary_source_parts)
            .is_some()
        {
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
        let Some((file, stem)) = file_name.to_str().and_then(dictionary_source_parts) else {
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

/// Reads all top-level `*.dict.yaml` sources under `dir`, sorted by file name.
pub fn read_dictionary_sources(dir: &Path) -> io::Result<Vec<LoadedDictionarySource>> {
    let discovered = discover_dictionary_sources(dir)?;
    let mut loaded = Vec::with_capacity(discovered.len());
    for source in discovered {
        let bytes = std::fs::read(&source.path)?;
        loaded.push(LoadedDictionarySource {
            file: source.file,
            bytes,
            modified_unix_nanos: source.modified_unix_nanos,
        });
    }
    Ok(loaded)
}

/// Borrows loaded dictionary sources as [`DictionarySourceInput`] slices for the compiler.
pub fn dictionary_source_inputs(
    sources: &[LoadedDictionarySource],
) -> Vec<DictionarySourceInput<'_>> {
    sources
        .iter()
        .map(|source| DictionarySourceInput {
            file: &source.file,
            bytes: &source.bytes,
            modified_unix_nanos: source.modified_unix_nanos,
        })
        .collect()
}

/// Failure to compile the `*.dict.yaml` sources under one directory.
#[cfg(feature = "dictionary-build")]
#[derive(Debug)]
pub enum DictionaryBuildError {
    /// A source file could not be read from disk.
    Read(io::Error),
    /// The compiler rejected the source set; the payload is its stable error code.
    Build(u32),
}

/// Reads every top-level `*.dict.yaml` source under `dir` and compiles them into
/// one dictionary image plus manifest.
///
/// Callers own whatever they persist: the image, the manifest, or both.
#[cfg(feature = "dictionary-build")]
pub fn build_dictionary_directory(
    dir: &Path,
) -> Result<yivacy_dict::importer::BuildReport, DictionaryBuildError> {
    let loaded = read_dictionary_sources(dir).map_err(DictionaryBuildError::Read)?;
    yivacy_dict::importer::build_sources(
        dictionary_source_inputs(&loaded),
        yivacy_dict::importer::BuildOptions::default(),
    )
    .map_err(|error| DictionaryBuildError::Build(error.code().as_u32()))
}

/// Computes a lowercase hex SHA-256 digest from an active hasher.
fn sha256_hex(digest: sha2::Sha256) -> String {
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

/// Resolves `onnxruntime.dll` from explicit path, `ORT_DYLIB_PATH`, or candidate directories.
#[must_use]
pub fn resolve_ort_dylib(
    explicit: Option<&Path>,
    dirs_before_env: &[&Path],
    dirs_after_env: &[&Path],
) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.to_path_buf());
    }
    let dll = crate::package::ONNXRUNTIME_DLL_NAME;
    for dir in dirs_before_env {
        let candidate = dir.join(dll);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(path) = std::env::var_os("ORT_DYLIB_PATH")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
    {
        return Some(path);
    }
    for dir in dirs_after_env {
        let candidate = dir.join(dll);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Finds the first unused `import-*` name in `directory`.
pub(crate) fn next_import_id(directory: &Path) -> Result<String, DataError> {
    let mut used = std::collections::BTreeSet::new();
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
fn stage_temp_file(target: &Path, bytes: &[u8]) -> io::Result<NamedTempFile> {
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
