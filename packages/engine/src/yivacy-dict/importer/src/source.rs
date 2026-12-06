//! Dictionary source discovery and build metadata shared by the compiler and its callers.

use serde::{Deserialize, Serialize};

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

/// One in-memory `*.dict.yaml` dictionary source passed to the compiler.
#[derive(Clone, Copy, Debug)]
pub struct DictionarySourceInput<'a> {
    pub file: &'a str,
    pub bytes: &'a [u8],
    pub modified_unix_nanos: u64,
}

/// Splits a dictionary file name into `(file, stem)` when it ends with `.dict.yaml`.
pub fn dictionary_source_parts(file: &str) -> Option<(&str, &str)> {
    let stem = file
        .strip_suffix(DICTIONARY_SOURCE_SUFFIX)
        .filter(|stem| !stem.is_empty())?;
    Some((file, stem))
}
