//! Dictionary source discovery and build metadata for Rime dictionaries.

mod source;

pub use source::{
    BuildManifest, DICTIONARY_SOURCE_SUFFIX, DiagnosticSeverity, DictionarySourceInput,
    ImportDiagnostic, SourceFile, dictionary_source_parts,
};

#[cfg(any(test, feature = "compiler"))]
mod compiler;

#[cfg(any(test, feature = "compiler"))]
pub use compiler::{
    BuildOptions, BuildReport, build_source, build_sources, build_sources_to_bytes, sources_digest,
};
