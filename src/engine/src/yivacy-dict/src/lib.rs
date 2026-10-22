//! Compact dictionary compilation and query views backed by a validated shared image.

mod image;

use std::collections::BTreeMap;

use yivacy_pinyin::{
    canonicalize_code, is_erased_spelling, is_pinyin_syllable, split_pinyin_paths,
};
use yivacy_types::{ErrorCode, YivacyError};

type DictionaryReadingRows = BTreeMap<(Vec<String>, String), (i32, bool)>;
type GroupedDictionaryRows = BTreeMap<String, DictionaryReadingRows>;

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

fn flatten_code(code: &str) -> String {
    canonicalize_code(&flatten_code_without_aliases(code))
}

fn flatten_code_without_aliases(code: &str) -> String {
    code.chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '\'')
        .map(|ch| {
            if ch.is_ascii_alphabetic() {
                ch.to_ascii_lowercase()
            } else {
                ch
            }
        })
        .collect()
}

fn code_matches_authoritative_reading(code: &str, syllables: &[String]) -> bool {
    if code.chars().any(|ch| ch.is_whitespace() || ch == '\'') {
        let source_syllables: Vec<_> = code
            .split(|ch: char| ch.is_whitespace() || ch == '\'')
            .map(str::trim)
            .collect();
        !source_syllables.iter().any(|syllable| syllable.is_empty())
            && source_syllables.len() == syllables.len()
            && source_syllables
                .iter()
                .zip(syllables)
                .all(|(source, expected)| flatten_code(source) == *expected)
    } else {
        flatten_code_without_aliases(code) == syllables.concat()
    }
}

/// Decodes the JSONL dictionary row format without constructing lookup indexes.
///
/// Rows may omit `syllables` when importing legacy Rime JSONL; in that case
/// syllable boundaries use the same deterministic inference as the Rime importer.
pub fn decode_jsonl_entries(contents: &str) -> Result<Vec<DictionaryEntry>, YivacyError> {
    let mut entries = Vec::new();
    for line in contents.lines().filter(|line| !line.trim().is_empty()) {
        let value: serde_json::Value =
            serde_json::from_str(line).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
        let text = value
            .get("text")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| YivacyError::new(ErrorCode::Parse))?;
        let code = value
            .get("code")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| YivacyError::new(ErrorCode::Parse))?;
        let weight = value
            .get("weight")
            .and_then(serde_json::Value::as_i64)
            .filter(|weight| (0..=i64::from(i32::MAX)).contains(weight))
            .ok_or_else(|| YivacyError::new(ErrorCode::Parse))? as i32;
        let entry = match value.get("syllables") {
            Some(serde_json::Value::Null) => {
                let entry = DictionaryEntry::from_literal_code(text, code, weight);
                if flatten_code(code) != entry.code {
                    return Err(YivacyError::new(ErrorCode::Parse));
                }
                entry
            }
            Some(syllables) => {
                let syllables = syllables
                    .as_array()
                    .and_then(|values| {
                        values
                            .iter()
                            .map(serde_json::Value::as_str)
                            .collect::<Option<Vec<_>>>()
                    })
                    .ok_or_else(|| YivacyError::new(ErrorCode::Parse))?;
                if syllables.is_empty()
                    || syllables
                        .iter()
                        .any(|syllable| !is_pinyin_syllable(&flatten_code(syllable)))
                {
                    return Err(YivacyError::new(ErrorCode::Parse));
                }
                let entry = DictionaryEntry::from_syllables(text, syllables, weight);
                if !code_matches_authoritative_reading(code, &entry.syllables) {
                    return Err(YivacyError::new(ErrorCode::Parse));
                }
                entry
            }
            None => infer_legacy_entry(text, code, weight),
        };
        entries.push(entry);
    }
    Ok(entries)
}

fn infer_legacy_entry(text: &str, code: &str, weight: i32) -> DictionaryEntry {
    let code = flatten_code(code);
    let syllables = if is_pinyin_syllable(&code) {
        Some(vec![code.clone()])
    } else {
        let paths = split_pinyin_paths(&code);
        paths
            .iter()
            .find(|path| path.len() == text.chars().count())
            .cloned()
            .or_else(|| paths.into_iter().next())
    };

    match syllables {
        Some(syllables) => DictionaryEntry::from_syllables(text, syllables, weight),
        None => DictionaryEntry::from_literal_code(text, code, weight),
    }
}

pub use image::{
    new_entry_owner_id, CodePrefixMatch, CodePrefixMatches, DictionaryBacking, DictionaryEntryIter,
    DictionaryEntryView, EntryIdentity, MemoryDictionary, PinyinCodeMatch, PinyinGraphMatchCache,
    SpellingCodeMatch, SyllableIter,
};

/// The product ships without default dictionary rows; users load verified YVP
/// packs through the settings page or the CLI import workflow.
pub fn built_in_entries() -> MemoryDictionary {
    MemoryDictionary::new([])
}

#[cfg(test)]
mod tests;
