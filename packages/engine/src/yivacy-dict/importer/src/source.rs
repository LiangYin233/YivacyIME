//! Dictionary source discovery and build metadata shared by the compiler and its callers.

use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

/// Suffix for a Rime dictionary source file.
pub const DICTIONARY_SOURCE_SUFFIX: &str = ".dict.yaml";

/// Severity of one build-time import diagnostic.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Warning,
    Error,
}

/// A source-location diagnostic. Text values are intentionally omitted.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ImportDiagnostic {
    pub file: String,
    pub line: u32,
    pub severity: DiagnosticSeverity,
    pub message: String,
}

/// One merged source file recorded in the dictionary build manifest.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SourceFile {
    pub file: String,
    pub name: String,
    pub rows: usize,
    /// Byte length of the source at build time.
    pub bytes: u64,
    /// Modification time in nanoseconds since the Unix epoch at build time.
    pub modified_unix_nanos: u64,
}

/// Build metadata written next to the dictionary image.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct BuildManifest {
    pub source_digest: String,
    pub total_rows: usize,
    pub files: Vec<SourceFile>,
    pub warnings: Vec<ImportDiagnostic>,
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
pub(crate) fn modified_unix_nanos(metadata: &std::fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos() as u64)
}

fn dictionary_source_parts(file_name: &std::ffi::OsStr) -> Option<(&str, &str)> {
    let file = file_name.to_str()?;
    let stem = file
        .strip_suffix(DICTIONARY_SOURCE_SUFFIX)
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
