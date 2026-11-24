//! Shared lookup table and presentation candidate generation for extension tables.

use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_pinyin::flatten_code;
use yivacy_types::{
    is_cancelled, is_valid_entry_text, Candidate, CandidateSource, ErrorCode, YivacyError,
    MAX_COMMIT_UTF16,
};

type RawExtractor<R> = fn(R) -> (Vec<String>, String, Option<String>);

#[derive(Clone, Debug)]
pub(crate) struct PresentationTable<V> {
    codes: Arc<BTreeMap<String, Vec<V>>>,
}

impl<V> Default for PresentationTable<V> {
    fn default() -> Self {
        Self {
            codes: Arc::new(BTreeMap::new()),
        }
    }
}

impl<V> PresentationTable<V> {
    pub(crate) fn from_json<R: for<'de> Deserialize<'de>>(
        builtin_json: &str,
        user_json: Option<&str>,
        extract: RawExtractor<R>,
        build: fn(String, Option<String>) -> V,
    ) -> Result<Self, YivacyError> {
        let mut codes = BTreeMap::new();
        apply_source(&mut codes, builtin_json, extract, build)?;
        if let Some(user_json) = user_json {
            apply_source(&mut codes, user_json, extract, build)?;
        }
        Ok(Self {
            codes: Arc::new(codes),
        })
    }

    pub(crate) fn load_with_overrides<R: for<'de> Deserialize<'de>>(
        user_path: &Path,
        builtin: fn() -> Self,
        builtin_json: &str,
        extract: RawExtractor<R>,
        build: fn(String, Option<String>) -> V,
    ) -> Result<Self, YivacyError> {
        let user_json = match std::fs::read_to_string(user_path) {
            Ok(contents) => Some(contents),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(_) => return Err(YivacyError::new(ErrorCode::Io)),
        };
        if user_json.is_none() {
            return Ok(builtin());
        }
        Self::from_json(builtin_json, user_json.as_deref(), extract, build)
    }

    pub(crate) fn lookup(&self, code: &str) -> &[V] {
        let code = flatten_code(code);
        self.codes.get(&code).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn candidates_for_code(
        &self,
        code: &str,
        selected_utf16: usize,
        cancellation: Option<&AtomicBool>,
        parts: fn(&V) -> (&str, Option<&str>),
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
        for value in values.iter().filter(|value| {
            let (text, _) = parts(value);
            selected_utf16 + text.encode_utf16().count() <= MAX_COMMIT_UTF16
        }) {
            if is_cancelled(cancellation) {
                return Ok(None);
            }
            let (text, label) = parts(value);
            candidates.push(Candidate {
                id: 0,
                text: text.to_owned(),
                consumed_code_len,
                code: code.to_owned(),
                source: CandidateSource::Generated,
                score_q16: 0,
                attributes: Vec::new(),
                annotation: label.map(str::to_owned),
            });
        }
        Ok(Some(candidates))
    }

    #[cfg(test)]
    pub(crate) fn codes(&self) -> impl Iterator<Item = (&str, &[V])> {
        self.codes
            .iter()
            .map(|(code, values)| (code.as_str(), values.as_slice()))
    }
}

fn apply_source<R: for<'de> Deserialize<'de>, V>(
    target: &mut BTreeMap<String, Vec<V>>,
    json: &str,
    extract: RawExtractor<R>,
    build: fn(String, Option<String>) -> V,
) -> Result<(), YivacyError> {
    let entries: Vec<R> =
        serde_json::from_str(json).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
    let mut source_codes = BTreeMap::<String, Vec<V>>::new();
    let mut source_pairs = BTreeSet::new();
    for entry in entries {
        let (codes, text, label) = extract(entry);
        if codes.is_empty() || !is_valid_entry_text(&text) {
            return Err(YivacyError::new(ErrorCode::Parse));
        }
        for raw_code in codes {
            let code = flatten_code(&raw_code);
            if code.is_empty()
                || !code
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
                || !source_pairs.insert((code.clone(), text.clone()))
            {
                return Err(YivacyError::new(ErrorCode::Parse));
            }
            source_codes
                .entry(code)
                .or_default()
                .push(build(text.clone(), label.clone()));
        }
    }
    target.extend(source_codes);
    Ok(())
}
