//! Pinyin-to-Symbol lookup table and presentation candidate generation.

use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use yivacy_pinyin::flatten_code;
use yivacy_types::{
    is_cancelled, is_valid_entry_text, Candidate, CandidateSource, ErrorCode, YivacyError,
    MAX_COMMIT_UTF16,
};

const BUILTIN_SYMBOL_JSON: &str = include_str!("../../../../../assets/extensions/symbol.json");

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SymbolValue {
    pub symbol: String,
    pub label: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct SymbolSourceEntry {
    codes: Vec<String>,
    #[serde(alias = "text")]
    symbol: String,
    #[serde(default)]
    label: Option<String>,
}

/// A pinyin-code-to-Symbol table. Each code keeps the source order of its values.
#[derive(Clone, Debug, Default)]
pub struct SymbolTable {
    codes: BTreeMap<String, Vec<SymbolValue>>,
}

impl SymbolTable {
    /// Builds a symbol table from base JSON and optional user override JSON.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] with [`ErrorCode::Parse`] if either payload is invalid.
    pub fn from_json(builtin_json: &str, user_json: Option<&str>) -> Result<Self, YivacyError> {
        let mut table = Self::default();
        table.apply_source(builtin_json)?;
        if let Some(user_json) = user_json {
            table.apply_source(user_json)?;
        }
        Ok(table)
    }

    /// Builds the built-in symbol table embedded with the engine assets.
    ///
    /// # Panics
    ///
    /// Panics if the bundled `symbol.json` asset fails validation.
    #[must_use]
    pub fn builtin() -> Self {
        Self::from_json(BUILTIN_SYMBOL_JSON, None).expect("the built-in Symbol resource is valid")
    }

    /// Loads the built-in symbol table merged with an override file at `user_path`.
    ///
    /// A missing override file is ignored; unreadable or malformed files return an error.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] with [`ErrorCode::Io`] or [`ErrorCode::Parse`].
    pub fn load_with_overrides(user_path: &Path) -> Result<Self, YivacyError> {
        let user_json = match std::fs::read_to_string(user_path) {
            Ok(contents) => Some(contents),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(_) => return Err(YivacyError::new(ErrorCode::Io)),
        };
        Self::from_json(BUILTIN_SYMBOL_JSON, user_json.as_deref())
    }

    /// Looks up all symbol entries mapped to `code`.
    #[must_use]
    pub fn lookup(&self, code: &str) -> &[SymbolValue] {
        let code = flatten_code(code);
        self.codes.get(&code).map_or(&[], Vec::as_slice)
    }

    /// Builds presentation-only symbol candidates matching `code`.
    ///
    /// Returns `Ok(None)` if `cancellation` is signaled.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] with [`ErrorCode::ResourceLimit`] if `code` exceeds `u16` length.
    pub fn candidates_for_code(
        &self,
        code: &str,
        selected_utf16: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<Vec<Candidate>>, YivacyError> {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let values = self.lookup(code);
        if values.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let input_code_len = code.chars().count();
        let consumed_code_len = u16::try_from(input_code_len)
            .map_err(|_| YivacyError::new(ErrorCode::ResourceLimit))?;
        let mut candidates = Vec::new();
        for value in values.iter().filter(|value| {
            selected_utf16 + value.symbol.encode_utf16().count() <= MAX_COMMIT_UTF16
        }) {
            if is_cancelled(cancellation) {
                return Ok(None);
            }
            candidates.push(Candidate {
                id: 0,
                text: value.symbol.clone(),
                consumed_code_len,
                code: code.to_owned(),
                source: CandidateSource::Generated,
                score_q16: 0,
                attributes: Vec::new(),
                annotation: value.label.clone(),
            });
        }
        Ok(Some(candidates))
    }

    #[cfg(test)]
    pub(crate) fn codes(&self) -> impl Iterator<Item = (&str, &[SymbolValue])> {
        self.codes
            .iter()
            .map(|(code, values)| (code.as_str(), values.as_slice()))
    }

    fn apply_source(&mut self, json: &str) -> Result<(), YivacyError> {
        let entries: Vec<SymbolSourceEntry> =
            serde_json::from_str(json).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
        let mut source_codes = BTreeMap::<String, Vec<SymbolValue>>::new();
        let mut source_pairs = BTreeSet::new();
        for entry in entries {
            if entry.codes.is_empty() || !is_valid_entry_text(&entry.symbol) {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
            for raw_code in entry.codes {
                let code = flatten_code(&raw_code);
                if code.is_empty()
                    || !code
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
                    || !source_pairs.insert((code.clone(), entry.symbol.clone()))
                {
                    return Err(YivacyError::new(ErrorCode::Parse));
                }
                source_codes.entry(code).or_default().push(SymbolValue {
                    symbol: entry.symbol.clone(),
                    label: entry.label.clone(),
                });
            }
        }
        self.codes.extend(source_codes);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(symbol);
}
