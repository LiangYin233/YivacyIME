//! Dictionary source discovery and build metadata for Rime dictionaries.

mod source;

pub use source::{
    dictionary_source_parts, BuildManifest, DiagnosticSeverity, DictionarySourceInput,
    ImportDiagnostic, SourceFile, DICTIONARY_SOURCE_SUFFIX,
};

#[cfg(feature = "compiler")]
mod compiler;

#[cfg(feature = "compiler")]
pub use compiler::{
    build_source, build_sources, build_sources_to_bytes, parse_user_dictionary,
    render_user_dictionary, sources_digest, BuildOptions, BuildReport,
};
