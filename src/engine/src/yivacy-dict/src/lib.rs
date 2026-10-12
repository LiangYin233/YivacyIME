//! Deterministic in-memory dictionary values used by fixtures and the future pack loader.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};
use yivacy_profile::InputProfile;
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
    spelling_index: Vec<SpellingNode>,
    single_syllable_codes_by_initial: BTreeMap<char, Vec<String>>,
    candidate_count: usize,
}

/// One complete dictionary code matched by a full/abbreviated spelling path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpellingCodeMatch {
    pub code: String,
    pub omitted_letters: usize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct SpellingNode {
    children: BTreeMap<String, usize>,
    code: Option<String>,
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
        let mut spelling_index = vec![SpellingNode::default()];
        let mut single_syllable_codes_by_initial = BTreeMap::<char, Vec<String>>::new();
        let profile = InputProfile::pinyin();
        for code in entries.keys() {
            let Some(syllables) = profile.split_pinyin(code) else {
                continue;
            };
            if syllables.len() == 1 {
                if let Some(initial) = syllables[0].chars().next() {
                    single_syllable_codes_by_initial
                        .entry(initial)
                        .or_default()
                        .push(code.clone());
                }
                continue;
            }
            if syllables.len() < 2 {
                continue;
            }
            let mut node_index = 0;
            for syllable in syllables {
                let next_index = if let Some(next_index) =
                    spelling_index[node_index].children.get(&syllable).copied()
                {
                    next_index
                } else {
                    let next_index = spelling_index.len();
                    spelling_index.push(SpellingNode::default());
                    spelling_index[node_index]
                        .children
                        .insert(syllable, next_index);
                    next_index
                };
                node_index = next_index;
            }
            spelling_index[node_index].code = Some(code.clone());
        }
        Self {
            entries,
            spelling_index,
            single_syllable_codes_by_initial,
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

    /// Returns all entries in deterministic code/text order for controlled merging.
    pub fn entries(&self) -> impl Iterator<Item = &DictionaryEntry> {
        self.entries.values().flat_map(|entries| entries.iter())
    }

    /// Returns complete multi-syllable codes matched by full or abbreviated input.
    ///
    /// Every syllable may use its full spelling, first letter, or the two-letter
    /// initials `zh`, `ch`, and `sh`. The query walk is bounded by `max_states`.
    pub fn codes_matching_spelling(
        &self,
        spelling: &str,
        max_states: usize,
        limit: usize,
    ) -> Vec<SpellingCodeMatch> {
        if spelling.is_empty()
            || max_states == 0
            || limit == 0
            || self.spelling_index.is_empty()
            || !spelling
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'\'')
        {
            return Vec::new();
        }

        let bytes = spelling.as_bytes();
        let mut pending = BinaryHeap::new();
        pending.push(Reverse((0usize, 0usize, 0usize)));
        let mut best_seen = BTreeMap::from([((0usize, 0usize), 0usize)]);
        let mut matches = BTreeMap::<String, usize>::new();
        let mut visited_states = 0usize;
        let mut scheduled_states = 1usize;

        while let Some(Reverse((omitted_letters, node_index, input_offset))) = pending.pop() {
            if best_seen
                .get(&(node_index, input_offset))
                .is_some_and(|best| *best < omitted_letters)
            {
                continue;
            }
            if visited_states >= max_states {
                break;
            }
            visited_states += 1;

            let mut syllable_offset = input_offset;
            if syllable_offset > 0 && bytes.get(syllable_offset) == Some(&b'\'') {
                syllable_offset += 1;
            }
            if syllable_offset == bytes.len() {
                if let Some(code) = self.spelling_index[node_index].code.as_ref() {
                    if omitted_letters > 0 {
                        matches
                            .entry(code.clone())
                            .and_modify(|best| *best = (*best).min(omitted_letters))
                            .or_insert(omitted_letters);
                    }
                }
                continue;
            }

            for (syllable, child_index) in &self.spelling_index[node_index].children {
                let syllable_bytes = syllable.as_bytes();
                let first_letter = syllable_bytes[0];
                let mut queue_match = |consumed: usize| {
                    let next_offset = syllable_offset + consumed;
                    let next_omitted = omitted_letters
                        .saturating_add(syllable_bytes.len().saturating_sub(consumed));
                    let state_key = (*child_index, next_offset);
                    if best_seen
                        .get(&state_key)
                        .is_some_and(|best| *best <= next_omitted)
                    {
                        return;
                    }
                    if scheduled_states >= max_states {
                        return;
                    }
                    best_seen.insert(state_key, next_omitted);
                    pending.push(Reverse((next_omitted, *child_index, next_offset)));
                    scheduled_states += 1;
                };

                if bytes[syllable_offset..].starts_with(syllable_bytes) {
                    queue_match(syllable_bytes.len());
                }
                if bytes[syllable_offset] == first_letter {
                    queue_match(1);
                }
                let has_two_letter_initial = syllable_bytes.starts_with(b"zh")
                    || syllable_bytes.starts_with(b"ch")
                    || syllable_bytes.starts_with(b"sh");
                if has_two_letter_initial
                    && bytes[syllable_offset..].starts_with(&syllable_bytes[..2])
                {
                    queue_match(2);
                }
            }
        }

        let mut result: Vec<_> = matches
            .into_iter()
            .map(|(code, omitted_letters)| SpellingCodeMatch {
                code,
                omitted_letters,
            })
            .collect();
        result.sort_by(|left, right| {
            left.omitted_letters
                .cmp(&right.omitted_letters)
                .then_with(|| left.code.cmp(&right.code))
        });
        result.truncate(limit);
        result
    }

    /// Returns all normalized codes in deterministic byte order for model
    /// construction. The returned strings borrow the immutable dictionary.
    pub fn codes(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    /// Returns codes that begin with `prefix` in deterministic order.
    pub fn codes_with_prefix<'a>(&'a self, prefix: &str) -> impl Iterator<Item = &'a str> {
        let prefix = prefix.to_owned();
        self.entries
            .range(prefix.clone()..)
            .take_while(move |(code, _)| code.starts_with(&prefix))
            .map(|(code, _)| code.as_str())
    }

    /// Returns complete one-syllable codes that begin with one initial letter.
    pub fn single_syllable_codes_for_initial<'a>(
        &'a self,
        initial: char,
    ) -> impl Iterator<Item = &'a str> {
        self.single_syllable_codes_by_initial
            .get(&initial)
            .into_iter()
            .flatten()
            .map(String::as_str)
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

/// The product ships without default dictionary rows; users load verified YVP
/// packs through the settings page or the CLI import workflow.
pub fn built_in_entries() -> MemoryDictionary {
    MemoryDictionary::new([])
}

#[cfg(test)]
mod tests;
