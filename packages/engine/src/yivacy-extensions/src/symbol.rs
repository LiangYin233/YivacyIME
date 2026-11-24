//! Pinyin-to-Symbol lookup table and presentation candidate generation.

use crate::presentation::PresentationTable;
use serde::Deserialize;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::OnceLock;
use yivacy_types::{Candidate, YivacyError};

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
pub struct SymbolTable(PresentationTable<SymbolValue>);

impl SymbolTable {
    fn extract(raw: SymbolSourceEntry) -> (Vec<String>, String, Option<String>) {
        (raw.codes, raw.symbol, raw.label)
    }

    fn build(symbol: String, label: Option<String>) -> SymbolValue {
        SymbolValue { symbol, label }
    }

    fn parts(value: &SymbolValue) -> (&str, Option<&str>) {
        (&value.symbol, value.label.as_deref())
    }

    /// Builds a symbol table from base JSON and optional user override JSON.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] with [`ErrorCode::Parse`] if either payload is invalid.
    pub fn from_json(builtin_json: &str, user_json: Option<&str>) -> Result<Self, YivacyError> {
        PresentationTable::from_json(builtin_json, user_json, Self::extract, Self::build).map(Self)
    }

    /// Returns the cached built-in symbol table embedded with the engine assets.
    ///
    /// # Panics
    ///
    /// Panics if the bundled `symbol.json` asset fails validation.
    #[must_use]
    pub fn builtin() -> Self {
        static CACHE: OnceLock<SymbolTable> = OnceLock::new();
        CACHE
            .get_or_init(|| {
                Self::from_json(BUILTIN_SYMBOL_JSON, None)
                    .expect("the built-in Symbol resource is valid")
            })
            .clone()
    }

    /// Loads the built-in symbol table merged with an override file at `user_path`.
    ///
    /// A missing override file is ignored; unreadable or malformed files return an error.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] with [`ErrorCode::Io`] or [`ErrorCode::Parse`].
    pub fn load_with_overrides(user_path: &Path) -> Result<Self, YivacyError> {
        PresentationTable::load_with_overrides(
            user_path,
            || Self::builtin().0,
            BUILTIN_SYMBOL_JSON,
            Self::extract,
            Self::build,
        )
        .map(Self)
    }

    /// Looks up all symbol entries mapped to `code`.
    #[must_use]
    pub fn lookup(&self, code: &str) -> &[SymbolValue] {
        self.0.lookup(code)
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
        self.0
            .candidates_for_code(code, selected_utf16, cancellation, Self::parts)
    }

    #[cfg(test)]
    pub(crate) fn codes(&self) -> impl Iterator<Item = (&str, &[SymbolValue])> {
        self.0.codes()
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(symbol);
}
