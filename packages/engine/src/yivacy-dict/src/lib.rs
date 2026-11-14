//! Compact dictionary compilation and query views backed by a validated shared image.

mod dictionary;
mod image;
mod prefix_index;
mod search;

use yivacy_pinyin::flatten_code;

/// A build-time dictionary row accepted by the current exact-lookup engine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DictionaryEntry {
    /// Candidate surface form.
    pub text: String,
    /// Canonical flattened spelling used by exact lookups.
    pub code: String,
    /// Canonical pronunciation syllables; empty for literal codes.
    pub syllables: Vec<String>,
    /// True when the row represents a pinyin reading with known boundaries.
    pub reading_is_authoritative: bool,
    /// Non-negative source frequency or rank, normalized against the loaded corpus.
    pub weight: i32,
}

impl DictionaryEntry {
    /// Creates one candidate row with source-provided pronunciation boundaries.
    pub fn from_syllables<I, S>(text: impl Into<String>, syllables: I, weight: i32) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let syllables: Vec<String> = syllables
            .into_iter()
            .map(|syllable| flatten_code(&syllable.into()))
            .collect();
        let code = syllables.concat();
        Self {
            text: text.into(),
            code,
            syllables,
            reading_is_authoritative: true,
            weight,
        }
    }

    /// Creates a literal shortcut whose code is not a pinyin reading.
    ///
    /// The empty syllable sequence is a deliberate marker used for custom
    /// source codes that can coincidentally spell a valid pinyin syllable.
    pub fn from_literal_code(
        text: impl Into<String>,
        code: impl Into<String>,
        weight: i32,
    ) -> Self {
        Self {
            text: text.into(),
            code: flatten_code(&code.into()),
            syllables: Vec::new(),
            reading_is_authoritative: false,
            weight,
        }
    }
}

pub use dictionary::{
    load_image_file, DictionaryEntryView, EntryIdentity, MemoryDictionary, SyllableIter,
};
pub use prefix_index::{PrefixIndexNode, PrefixIndexSummary, PrefixWordBounds};
pub use search::{PinyinCodeMatch, PinyinGraphMatchCache, SpellingCodeMatch};

/// The product ships without default dictionary rows; users install Rime
/// dictionary sources through the settings page or the CLI build workflow.
pub fn built_in_entries() -> MemoryDictionary {
    MemoryDictionary::new([])
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    dictionary_tests!(dictionary);
}
