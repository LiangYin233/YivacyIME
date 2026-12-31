//! Stable error codes and privacy-safe, allocation-free error values.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Stable, machine-readable error codes. Values are part of the C ABI contract.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[repr(u32)]
pub enum ErrorCode {
    /// The action, key, or input is malformed.
    InvalidInput = 1001,
    /// The full-Pinyin code buffer exceeded its input limit.
    InputTooLong = 1004,
    /// The candidate ordinal or id does not exist in this snapshot.
    CandidateOutOfRange = 1005,
    /// There is no active composition to commit.
    NoComposition = 2002,
    /// A handle is unknown, belongs to another thread, or was already released.
    InvalidHandle = 3002,
    /// A bounded counter, allocation, or configured limit was exceeded.
    ResourceLimit = 4001,
    /// The pack is truncated, malformed, or fails an integrity check.
    CorruptPack = 4002,
    /// The pack requests a format or required section this version cannot read.
    UnsupportedPack = 4003,
    /// A file could not be read or written.
    Io = 4004,
    /// Input data could not be parsed or validated.
    Parse = 4005,
    /// An unexpected internal failure occurred.
    Internal = 5001,
}

impl ErrorCode {
    /// Returns the stable numeric representation used at ABI boundaries.
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

/// Machine-readable, PII-free diagnostic detail attached to a [`YivacyError`].
///
/// Every variant is `Copy` and contains only closed enums or numeric codes,
/// making it impossible by construction to carry user text or filesystem paths.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ErrorDetail {
    #[default]
    None,
    DictImage(DictImageError),
    Octagram(OctagramError),
    Reranker(RerankerError),
    UserStore(UserStoreError),
    Io {
        resource: ResourceKind,
        kind: IoErrorKind,
    },
}

/// Structural failure reasons reported while parsing or validating a dictionary image.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DictImageError {
    BadMagic,
    Truncated,
    TrailingBytes,
    InvalidWeights,
    NonZeroPadding,
    SectionOutOfBounds { section: u8 },
    InvalidSectionLength { section: u8 },
    InvalidCounts,
    InvalidSentinel { section: u8 },
    InvalidSyllableTable,
    InvalidTrie,
    InvalidPrefixIndex,
}

/// Structural failure reasons reported while parsing an Octagram `.gram` buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OctagramError {
    Truncated,
    BadFormatField,
    UnsupportedFormat,
    NonZeroPadding,
    InvalidArrayLayout,
    InvalidRootNode,
}

/// Failure reasons reported while loading or running the neural reranker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RerankerError {
    EmptyModel,
    OrtDylibLoad,
    OrtEnvInit,
    OrtSessionCreate,
    OrtInference,
    InvalidModelInput,
    UnsupportedModelInput,
    TokenizerJson,
    TokenizerMissingSpecialToken,
    TokenizerInvalidVocab,
    TokenizerInvalidMerges,
    WeightsJson,
    WeightsUnsupportedVersion,
    WeightsUnsupportedFeatures,
    WeightsInvalidValues,
}

/// Failure reasons reported by the local SQLite learning store.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserStoreError {
    CreateDir,
    OpenDb { sqlite_code: i32 },
    BusyTimeout { sqlite_code: i32 },
    SchemaInit { sqlite_code: i32 },
    PragmaWal { sqlite_code: i32 },
    Sqlite { sqlite_code: i32 },
    ExportJson,
    ExportEncode,
    ThreadSpawn,
    QueueDisconnected,
}

/// Host resource category associated with an I/O failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceKind {
    Dictionary,
    Octagram,
    RerankerOnnx,
    RerankerTokenizer,
    RerankerWeights,
}

/// Privacy-safe subset of [`std::io::ErrorKind`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IoErrorKind {
    NotFound,
    PermissionDenied,
    InvalidData,
    Other,
}

impl IoErrorKind {
    /// Converts a standard I/O error kind into its coarse privacy-safe category.
    #[must_use]
    pub const fn from_io_error_kind(kind: std::io::ErrorKind) -> Self {
        match kind {
            std::io::ErrorKind::NotFound => Self::NotFound,
            std::io::ErrorKind::PermissionDenied => Self::PermissionDenied,
            std::io::ErrorKind::InvalidData => Self::InvalidData,
            _ => Self::Other,
        }
    }
}

impl fmt::Display for DictImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic => f.write_str("dict.bad_magic"),
            Self::Truncated => f.write_str("dict.truncated"),
            Self::TrailingBytes => f.write_str("dict.trailing_bytes"),
            Self::InvalidWeights => f.write_str("dict.invalid_weights"),
            Self::NonZeroPadding => f.write_str("dict.non_zero_padding"),
            Self::SectionOutOfBounds { section } => {
                write!(f, "dict.section_out_of_bounds[{section}]")
            }
            Self::InvalidSectionLength { section } => {
                write!(f, "dict.invalid_section_length[{section}]")
            }
            Self::InvalidCounts => f.write_str("dict.invalid_counts"),
            Self::InvalidSentinel { section } => write!(f, "dict.invalid_sentinel[{section}]"),
            Self::InvalidSyllableTable => f.write_str("dict.invalid_syllable_table"),
            Self::InvalidTrie => f.write_str("dict.invalid_trie"),
            Self::InvalidPrefixIndex => f.write_str("dict.invalid_prefix_index"),
        }
    }
}

impl fmt::Display for OctagramError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("octagram.truncated"),
            Self::BadFormatField => f.write_str("octagram.bad_format_field"),
            Self::UnsupportedFormat => f.write_str("octagram.unsupported_format"),
            Self::NonZeroPadding => f.write_str("octagram.non_zero_padding"),
            Self::InvalidArrayLayout => f.write_str("octagram.invalid_array_layout"),
            Self::InvalidRootNode => f.write_str("octagram.invalid_root_node"),
        }
    }
}

impl fmt::Display for RerankerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyModel => f.write_str("reranker.empty_model"),
            Self::OrtDylibLoad => f.write_str("reranker.ort_dylib_load"),
            Self::OrtEnvInit => f.write_str("reranker.ort_env_init"),
            Self::OrtSessionCreate => f.write_str("reranker.ort_session_create"),
            Self::OrtInference => f.write_str("reranker.ort_inference"),
            Self::InvalidModelInput => f.write_str("reranker.invalid_model_input"),
            Self::UnsupportedModelInput => f.write_str("reranker.unsupported_model_input"),
            Self::TokenizerJson => f.write_str("reranker.tokenizer_json"),
            Self::TokenizerMissingSpecialToken => {
                f.write_str("reranker.tokenizer_missing_special_token")
            }
            Self::TokenizerInvalidVocab => f.write_str("reranker.tokenizer_invalid_vocab"),
            Self::TokenizerInvalidMerges => f.write_str("reranker.tokenizer_invalid_merges"),
            Self::WeightsJson => f.write_str("reranker.weights_json"),
            Self::WeightsUnsupportedVersion => f.write_str("reranker.weights_unsupported_version"),
            Self::WeightsUnsupportedFeatures => {
                f.write_str("reranker.weights_unsupported_features")
            }
            Self::WeightsInvalidValues => f.write_str("reranker.weights_invalid_values"),
        }
    }
}

impl fmt::Display for UserStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CreateDir => f.write_str("user_store.create_dir"),
            Self::OpenDb { sqlite_code } => write!(f, "user_store.open_db[{sqlite_code}]"),
            Self::BusyTimeout { sqlite_code } => {
                write!(f, "user_store.busy_timeout[{sqlite_code}]")
            }
            Self::SchemaInit { sqlite_code } => write!(f, "user_store.schema_init[{sqlite_code}]"),
            Self::PragmaWal { sqlite_code } => write!(f, "user_store.pragma_wal[{sqlite_code}]"),
            Self::Sqlite { sqlite_code } => write!(f, "user_store.sqlite[{sqlite_code}]"),
            Self::ExportJson => f.write_str("user_store.export_json"),
            Self::ExportEncode => f.write_str("user_store.export_encode"),
            Self::ThreadSpawn => f.write_str("user_store.thread_spawn"),
            Self::QueueDisconnected => f.write_str("user_store.queue_disconnected"),
        }
    }
}

impl fmt::Display for ResourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dictionary => f.write_str("dictionary"),
            Self::Octagram => f.write_str("octagram"),
            Self::RerankerOnnx => f.write_str("reranker_onnx"),
            Self::RerankerTokenizer => f.write_str("reranker_tokenizer"),
            Self::RerankerWeights => f.write_str("reranker_weights"),
        }
    }
}

impl fmt::Display for IoErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("not_found"),
            Self::PermissionDenied => f.write_str("permission_denied"),
            Self::InvalidData => f.write_str("invalid_data"),
            Self::Other => f.write_str("other"),
        }
    }
}

impl fmt::Display for ErrorDetail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => Ok(()),
            Self::DictImage(err) => write!(f, "{err}"),
            Self::Octagram(err) => write!(f, "{err}"),
            Self::Reranker(err) => write!(f, "{err}"),
            Self::UserStore(err) => write!(f, "{err}"),
            Self::Io { resource, kind } => write!(f, "io.{resource}.{kind}"),
        }
    }
}

/// A privacy-safe, stable error value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct YivacyError {
    code: ErrorCode,
    detail: ErrorDetail,
}

impl YivacyError {
    /// Creates a stable error without including user text or filesystem contents.
    pub const fn new(code: ErrorCode) -> Self {
        Self {
            code,
            detail: ErrorDetail::None,
        }
    }

    /// Creates a stable error carrying a privacy-safe structured diagnostic detail.
    pub const fn with_detail(code: ErrorCode, detail: ErrorDetail) -> Self {
        Self { code, detail }
    }

    /// Returns the stable machine-readable code.
    pub const fn code(self) -> ErrorCode {
        self.code
    }

    /// Returns the structured privacy-safe diagnostic detail.
    pub const fn detail(self) -> ErrorDetail {
        self.detail
    }
}

impl fmt::Display for YivacyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.detail == ErrorDetail::None {
            write!(f, "{:?} ({})", self.code, self.code.as_u32())
        } else {
            write!(
                f,
                "{:?} ({}: {})",
                self.code,
                self.code.as_u32(),
                self.detail
            )
        }
    }
}

impl std::error::Error for YivacyError {}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(error);
}
