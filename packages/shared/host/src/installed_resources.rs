//! Bundled defaults and dictionary build manifests shared across host tools and UI.

use crate::{files, package, DataTransaction};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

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

pub struct InstalledResources {
    dictionary_name: String,
    dictionary_source: Vec<u8>,
    emoji: Vec<u8>,
    symbol: Vec<u8>,
}

impl InstalledResources {
    /// Loads bundled dictionary and emoji defaults from a staged or installed directory.
    pub fn load_from_package(program_dir: &Path) -> io::Result<Self> {
        let read_bundled = |relative: &str, label: &str| {
            std::fs::read(program_dir.join(relative)).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("could not read {label} {relative}: {error}"),
                )
            })
        };
        let dictionary_source = read_bundled(
            package::DEFAULT_DICTIONARY_SOURCE_PATH,
            "bundled dictionary",
        )?;
        let dictionary_name = Path::new(package::DEFAULT_DICTIONARY_SOURCE_PATH)
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| io::Error::other("invalid bundled dictionary file name"))?
            .to_owned();
        let emoji = read_bundled(package::DEFAULT_EMOJI_PATH, "bundled emoji overrides")?;
        let symbol = read_bundled(package::DEFAULT_SYMBOL_PATH, "bundled symbol overrides")?;
        Ok(Self {
            dictionary_name,
            dictionary_source,
            emoji,
            symbol,
        })
    }

    /// Writes the bundled sources and keeps a usable user configuration.
    pub fn install(&self, root: &mut DataTransaction<'_>) -> io::Result<()> {
        self.install_resources(root)?;
        if !matches!(root.read_runtime_config(), Ok(Some(_))) {
            root.reset_installed_runtime_config()
                .map_err(io::Error::other)?;
        }
        Ok(())
    }

    /// Recreates every bundled resource and resets the configuration.
    pub fn restore(&self, root: &mut DataTransaction<'_>) -> io::Result<()> {
        self.install_resources(root)?;
        root.reset_installed_runtime_config()
            .map_err(io::Error::other)
    }

    fn install_resources(&self, root: &mut DataTransaction<'_>) -> io::Result<()> {
        root.ensure_layout()
            .map_err(|_| io::Error::other("could not create data layout"))?;
        root.write_dictionary_source(&self.dictionary_name, &self.dictionary_source)
            .map_err(io::Error::other)?;
        files::atomic_copy_bytes_if_absent(&root.emoji_overrides_path(), &self.emoji)?;
        files::atomic_copy_bytes_if_absent(&root.symbol_overrides_path(), &self.symbol)?;
        Ok(())
    }
}
