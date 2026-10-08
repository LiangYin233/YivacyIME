//! Deterministic in-memory dictionary values used by fixtures and the future pack loader.

use std::collections::BTreeMap;
use yivacy_types::{ErrorCode, YivacyError};

/// A build-time dictionary row accepted by the current exact-lookup engine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DictionaryEntry {
    /// Candidate surface form.
    pub text: String,
    /// Full input code mapped to this surface form.
    pub code: String,
    /// Non-negative, source-independent ranking weight.
    pub weight: i32,
}

impl DictionaryEntry {
    /// Creates one candidate row.
    pub fn new(text: impl Into<String>, code: impl Into<String>, weight: i32) -> Self {
        Self {
            text: text.into(),
            code: code.into(),
            weight,
        }
    }
}

/// Immutable, deterministic mapping of exact codes to candidate rows.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MemoryDictionary {
    entries: BTreeMap<String, Vec<DictionaryEntry>>,
    candidate_count: usize,
}

impl MemoryDictionary {
    /// Builds a memory dictionary and merges duplicate `(code, text)` rows by maximum weight.
    pub fn new(entries: impl IntoIterator<Item = DictionaryEntry>) -> Self {
        let mut grouped: BTreeMap<String, BTreeMap<String, i32>> = BTreeMap::new();
        for entry in entries {
            if entry.text.is_empty() || entry.code.is_empty() {
                continue;
            }
            grouped
                .entry(entry.code)
                .or_default()
                .entry(entry.text)
                .and_modify(|weight| *weight = (*weight).max(entry.weight))
                .or_insert(entry.weight.max(0));
        }

        let entries: BTreeMap<String, Vec<DictionaryEntry>> = grouped
            .into_iter()
            .map(|(code, candidates)| {
                let mut values: Vec<_> = candidates
                    .into_iter()
                    .map(|(text, weight)| DictionaryEntry::new(text, code.clone(), weight))
                    .collect();
                values.sort_by(|left, right| {
                    right
                        .weight
                        .cmp(&left.weight)
                        .then_with(|| left.text.cmp(&right.text))
                });
                (code, values)
            })
            .collect();
        let candidate_count = entries.values().map(Vec::len).sum();
        Self {
            entries,
            candidate_count,
        }
    }

    /// Returns the exact candidates for one normalized code.
    pub fn lookup(&self, code: &str, limit: usize) -> &[DictionaryEntry] {
        self.entries
            .get(code)
            .map_or(&[], |entries| &entries[..entries.len().min(limit)])
    }

    /// Returns the total number of distinct `(code, text)` dictionary rows.
    pub fn candidate_count(&self) -> usize {
        self.candidate_count
    }

    /// Encodes the minimal deterministic fixture format, one JSON object per line.
    pub fn to_jsonl(&self) -> String {
        let mut output = String::new();
        for entries in self.entries.values() {
            for entry in entries {
                let text = serde_json::to_string(&entry.text).expect("a Rust string is valid JSON");
                let code = serde_json::to_string(&entry.code).expect("a Rust string is valid JSON");
                output.push_str(&format!(
                    "{{\"text\":{text},\"code\":{code},\"weight\":{}}}\n",
                    entry.weight
                ));
            }
        }
        output
    }

    /// Decodes the minimal JSONL fixture format without silently accepting malformed rows.
    pub fn from_jsonl(contents: &str) -> Result<Self, YivacyError> {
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
            entries.push(DictionaryEntry::new(text, code, weight));
        }
        Ok(Self::new(entries))
    }
}

/// Empty dictionaries produce a safe, self-contained engine fixture.
pub fn built_in_entries() -> MemoryDictionary {
    MemoryDictionary::new([
        DictionaryEntry::new("输入法", "shurufa", 120),
        DictionaryEntry::new("输入", "shuru", 100),
        DictionaryEntry::new("树", "shu", 80),
        DictionaryEntry::new("书", "shu", 100),
        DictionaryEntry::new("数", "shu", 90),
    ])
}

#[cfg(test)]
mod tests {
    use super::{DictionaryEntry, MemoryDictionary};
    use yivacy_types::ErrorCode;

    #[test]
    fn duplicate_entries_merge_by_max_and_sort_deterministically() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::new("词", "ci", 1),
            DictionaryEntry::new("字", "ci", 3),
            DictionaryEntry::new("词", "ci", 5),
        ]);
        assert_eq!(dictionary.lookup("ci", 10)[0].text, "词");
        assert_eq!(dictionary.lookup("ci", 10)[0].weight, 5);
        assert_eq!(dictionary.candidate_count(), 2);
    }

    #[test]
    fn jsonl_fixtures_round_trip_with_strict_row_diagnostics() {
        let dictionary = MemoryDictionary::new([DictionaryEntry::new("输入法\n", "shurufa", 7)]);
        let jsonl = dictionary.to_jsonl();
        let restored = MemoryDictionary::from_jsonl(&jsonl).expect("fixture should be valid");
        assert_eq!(restored, dictionary);
        assert_eq!(
            MemoryDictionary::from_jsonl("{\"code\":\"x\"}")
                .err()
                .map(|e| e.code()),
            Some(ErrorCode::Parse)
        );
    }
}
