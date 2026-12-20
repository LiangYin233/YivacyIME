//! Dictionary source discovery and build metadata for Rime dictionaries.

mod source;

pub use source::{
    dictionary_source_parts, BuildManifest, DiagnosticSeverity, DictionarySourceInput,
    ImportDiagnostic, SourceFile, DICTIONARY_SOURCE_SUFFIX,
};

#[cfg(any(test, feature = "compiler"))]
mod compiler;

#[cfg(any(test, feature = "compiler"))]
pub use compiler::{
    build_source, build_sources, build_sources_to_bytes, sources_digest, BuildOptions, BuildReport,
};
