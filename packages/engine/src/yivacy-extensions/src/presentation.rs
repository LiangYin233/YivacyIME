//! Shared lookup table and presentation candidate generation for Emoji and Symbol tables.

use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};
use yivacy_pinyin::flatten_code;
use yivacy_types::{
    is_cancelled, is_valid_entry_text, Candidate, CandidateSource, ErrorCode, YivacyError,
    MAX_COMMIT_UTF16,
};

const BUILTIN_EMOJI_JSON: &str = include_str!("../../../../../assets/extensions/emoji.json");
const BUILTIN_SYMBOL_JSON: &str = include_str!("../../../../../assets/extensions/symbol.json");

/// Built-in presentation resource category.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentationKind {
    Emoji,
    Symbol,
}

impl PresentationKind {
    fn builtin_json(self) -> &'static str {
        match self {
            Self::Emoji => BUILTIN_EMOJI_JSON,
            Self::Symbol => BUILTIN_SYMBOL_JSON,
        }
    }
}

/// One presentation candidate row stored under a flattened pinyin code.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PresentationEntry {
    pub text: String,
    pub label: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct EmojiSourceEntry {
    codes: Vec<String>,
    emoji: String,
    #[serde(default)]
    label: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct SymbolSourceEntry {
    codes: Vec<String>,
    #[serde(alias = "text")]
    symbol: String,
    #[serde(default)]
    label: Option<String>,
}

/// A pinyin-code-to-presentation table. Each code keeps the source order of its values.
#[derive(Clone, Debug, Default)]
pub struct PresentationTable {
    codes: Arc<BTreeMap<String, Vec<PresentationEntry>>>,
}

impl PresentationTable {
    /// Builds a presentation table from base JSON and optional user override JSON.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] with [`ErrorCode::Parse`] if either payload is invalid.
    pub fn from_json(
        kind: PresentationKind,
        builtin_json: &str,
        user_json: Option<&str>,
    ) -> Result<Self, YivacyError> {
        let mut codes = BTreeMap::new();
        apply_source_by_kind(kind, &mut codes, builtin_json)?;
        if let Some(user_json) = user_json {
            apply_source_by_kind(kind, &mut codes, user_json)?;
        }
        Ok(Self {
            codes: Arc::new(codes),
        })
    }

    /// Returns the cached built-in table embedded with the engine assets.
    ///
    /// # Panics
    ///
    /// Panics if the bundled asset fails validation.
    #[must_use]
    pub fn builtin(kind: PresentationKind) -> Self {
        static EMOJI_CACHE: OnceLock<PresentationTable> = OnceLock::new();
        static SYMBOL_CACHE: OnceLock<PresentationTable> = OnceLock::new();
        let cache = match kind {
            PresentationKind::Emoji => &EMOJI_CACHE,
            PresentationKind::Symbol => &SYMBOL_CACHE,
        };
        cache
            .get_or_init(|| {
                Self::from_json(kind, kind.builtin_json(), None)
                    .expect("the built-in presentation resource is valid")
            })
            .clone()
    }

    /// Builds the built-in table merged with an optional JSON override string.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] with [`ErrorCode::Parse`] when `user_json` is malformed.
    pub fn from_overrides_json(
        kind: PresentationKind,
        user_json: Option<&str>,
    ) -> Result<Self, YivacyError> {
        let Some(user_json) = user_json else {
            return Ok(Self::builtin(kind));
        };
        Self::from_json(kind, kind.builtin_json(), Some(user_json))
    }

    /// Looks up all entries mapped to `code`.
    #[must_use]
    pub fn lookup(&self, code: &str) -> &[PresentationEntry] {
        let code = flatten_code(code);
        self.codes.get(&code).map_or(&[], Vec::as_slice)
    }

    /// Builds presentation-only candidates matching `code`.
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
        let consumed_code_len = u16::try_from(code.chars().count())
            .map_err(|_| YivacyError::new(ErrorCode::ResourceLimit))?;
        let mut candidates = Vec::new();
        for value in values
            .iter()
            .filter(|value| selected_utf16 + value.text.encode_utf16().count() <= MAX_COMMIT_UTF16)
        {
            if is_cancelled(cancellation) {
                return Ok(None);
            }
            candidates.push(Candidate {
                id: 0,
                text: value.text.clone(),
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
    pub(crate) fn codes(&self) -> impl Iterator<Item = (&str, &[PresentationEntry])> {
        self.codes
            .iter()
            .map(|(code, values)| (code.as_str(), values.as_slice()))
    }
}

fn apply_source_by_kind(
    kind: PresentationKind,
    target: &mut BTreeMap<String, Vec<PresentationEntry>>,
    json: &str,
) -> Result<(), YivacyError> {
    match kind {
        PresentationKind::Emoji => apply_source::<EmojiSourceEntry>(target, json, |raw| {
            (
                raw.codes,
                PresentationEntry {
                    text: raw.emoji,
                    label: raw.label,
                },
            )
        }),
        PresentationKind::Symbol => apply_source::<SymbolSourceEntry>(target, json, |raw| {
            (
                raw.codes,
                PresentationEntry {
                    text: raw.symbol,
                    label: raw.label,
                },
            )
        }),
    }
}

fn apply_source<R: for<'de> Deserialize<'de>>(
    target: &mut BTreeMap<String, Vec<PresentationEntry>>,
    json: &str,
    extract: fn(R) -> (Vec<String>, PresentationEntry),
) -> Result<(), YivacyError> {
    let entries: Vec<R> =
        serde_json::from_str(json).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
    let mut source_codes = BTreeMap::<String, Vec<PresentationEntry>>::new();
    let mut source_pairs = BTreeSet::new();
    for entry in entries {
        let (codes, presentation) = extract(entry);
        if codes.is_empty() || !is_valid_entry_text(&presentation.text) {
            return Err(YivacyError::new(ErrorCode::Parse));
        }
        for raw_code in codes {
            let code = flatten_code(&raw_code);
            if code.is_empty()
                || !code
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
                || !source_pairs.insert((code.clone(), presentation.text.clone()))
            {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
            source_codes
                .entry(code)
                .or_default()
                .push(presentation.clone());
        }
    }
    target.extend(source_codes);
    Ok(())
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(presentation);
}
