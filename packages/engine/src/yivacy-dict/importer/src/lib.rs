//! Dictionary source discovery and build metadata for Rime dictionaries.

mod source;

pub use source::{
    discover_dictionary_sources, has_dictionary_sources, BuildManifest, DiagnosticSeverity,
    DictionarySourceFile, ImportDiagnostic, SourceFile, DICTIONARY_SOURCE_SUFFIX,
};

#[cfg(feature = "compiler")]
mod compiler;

#[cfg(feature = "compiler")]
pub use compiler::{
    build_directory, build_directory_to_file, build_file, parse_user_dictionary,
    render_user_dictionary, source_digest, BuildOptions, BuildReport,
};
