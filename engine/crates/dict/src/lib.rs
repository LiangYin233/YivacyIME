//! Compact dictionary compilation and query views backed by a validated shared image.

mod dictionary;
mod image;
pub mod importer;
mod prefix_index;
mod search;

use yivacy_pinyin::{canonicalize_syllable, strip_code_separators};

/// A build-time dictionary row accepted by the current exact-lookup engine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DictionaryEntry {
    /// Candidate surface form.
    pub text: String,
    /// Canonical flattened spelling used by exact lookups.
    pub code: String,
    /// Canonical pronunciation syllables; empty marks a literal code that is
    /// not a pinyin reading.
    pub syllables: Vec<String>,
    /// Non-negative source frequency or rank, normalized against the loaded corpus.
    pub weight: i32,
    /// Optional candidate display annotation carried from the source dictionary.
    pub annotation: Option<String>,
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
            .map(|syllable| canonicalize_syllable(&syllable.into()))
            .collect();
        Self::from_canonical_syllables(text, syllables, weight)
    }

    pub fn from_canonical_syllables(
        text: impl Into<String>,
        syllables: Vec<String>,
        weight: i32,
    ) -> Self {
        let code = syllables.concat();
        Self {
            text: text.into(),
            code,
            syllables,
            weight,
            annotation: None,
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
            code: strip_code_separators(&code.into()),
            syllables: Vec::new(),
            weight,
            annotation: None,
        }
    }

    /// Attaches a non-empty display annotation to this entry.
    pub fn with_annotation(mut self, annotation: impl Into<String>) -> Self {
        let annotation = annotation.into();
        let trimmed = annotation.trim();
        self.annotation = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        self
    }
}

pub use dictionary::{DictionaryEntryView, MemoryDictionary, SyllableIter};
pub use image::{DictionaryBuilder, DictionaryInsertOutcome};
pub use prefix_index::{PrefixIndexNode, PrefixIndexSummary, PrefixWordBounds};
pub use search::{PinyinCodeMatch, PinyinGraphMatchCache, SpellingCodeMatch};
