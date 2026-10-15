//! Deterministic in-memory dictionary values used by fixtures and the future pack loader.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use yivacy_pinyin::{
    canonicalize_code, for_each_abbreviation_prefix, is_erased_spelling, split_pinyin_paths,
    PinyinGraph,
};
use yivacy_types::{ErrorCode, YivacyError};

fn is_cancelled(cancellation: Option<&AtomicBool>) -> bool {
    cancellation.is_some_and(|token| token.load(AtomicOrdering::Acquire))
}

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

/// Decodes JSONL dictionary rows without constructing lookup indexes.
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
        entries.push(DictionaryEntry::new(text, code, weight));
    }
    Ok(entries)
}

/// Immutable, deterministic mapping of exact codes to candidate rows.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MemoryDictionary {
    entries: BTreeMap<String, Vec<DictionaryEntry>>,
    spelling_index: Vec<SpellingNode>,
    pinyin_code_index: Vec<PinyinCodeNode>,
    single_syllable_codes_by_initial: BTreeMap<char, Vec<String>>,
    candidate_count: usize,
}

/// One complete dictionary code matched by a full/abbreviated spelling path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpellingCodeMatch {
    pub code: String,
    pub omitted_letters: usize,
}

/// One dictionary code reached through a legal input-graph path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinyinCodeMatch {
    /// Inclusive raw input offset.
    pub start: usize,
    /// Exclusive raw input offset.
    pub end: usize,
    /// Canonical dictionary code reached in the code prefix index.
    pub code: String,
    /// Keyboard and spelling corrections used by the input path.
    pub correction_edits: u8,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct SpellingNode {
    children: BTreeMap<String, usize>,
    code: Option<String>,
    max_weight: i32,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct PinyinCodeNode {
    children: BTreeMap<u8, usize>,
    code: Option<String>,
    max_weight: i32,
}

impl MemoryDictionary {
    /// Builds a memory dictionary and merges duplicate `(code, text)` rows by maximum weight.
    pub fn new(entries: impl IntoIterator<Item = DictionaryEntry>) -> Self {
        let mut grouped: BTreeMap<String, BTreeMap<String, i32>> = BTreeMap::new();
        for mut entry in entries {
            if entry.text.is_empty() || entry.code.is_empty() {
                continue;
            }
            entry.code = canonicalize_code(&entry.code);
            if entry.code.is_empty() || is_erased_spelling(&entry.code) {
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
        let mut pinyin_code_index = vec![PinyinCodeNode::default()];
        let mut single_syllable_codes_by_initial = BTreeMap::<char, Vec<String>>::new();
        for (code, values) in &entries {
            let max_weight = values[0].weight;
            {
                let mut node_index = 0;
                pinyin_code_index[0].max_weight = pinyin_code_index[0].max_weight.max(max_weight);
                for byte in code.bytes() {
                    let next_index = if let Some(next_index) =
                        pinyin_code_index[node_index].children.get(&byte).copied()
                    {
                        next_index
                    } else {
                        let next_index = pinyin_code_index.len();
                        pinyin_code_index.push(PinyinCodeNode::default());
                        pinyin_code_index[node_index]
                            .children
                            .insert(byte, next_index);
                        next_index
                    };
                    node_index = next_index;
                    pinyin_code_index[node_index].max_weight =
                        pinyin_code_index[node_index].max_weight.max(max_weight);
                }
                pinyin_code_index[node_index].code = Some(code.clone());
            }
            let syllable_paths = split_pinyin_paths(code);
            if syllable_paths.is_empty() {
                continue;
            }
            if let Some(initial) = syllable_paths
                .iter()
                .find(|path| path.len() == 1)
                .and_then(|path| path[0].chars().next())
            {
                single_syllable_codes_by_initial
                    .entry(initial)
                    .or_default()
                    .push(code.clone());
            }
            for syllables in syllable_paths.into_iter().filter(|path| path.len() > 1) {
                let mut node_index = 0;
                spelling_index[0].max_weight = spelling_index[0].max_weight.max(max_weight);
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
                    spelling_index[node_index].max_weight =
                        spelling_index[node_index].max_weight.max(max_weight);
                }
                spelling_index[node_index].code = Some(code.clone());
            }
        }
        Self {
            entries,
            spelling_index,
            pinyin_code_index,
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
    /// All retained valid syllabifications are indexed. Each syllable may use
    /// its full spelling, first letter, or the two-letter initials `zh`, `ch`,
    /// and `sh`. The query walk is bounded by `max_states`.
    pub fn codes_matching_spelling(
        &self,
        spelling: &str,
        max_states: usize,
        limit: usize,
    ) -> Vec<SpellingCodeMatch> {
        self.codes_matching_spelling_inner(spelling, max_states, limit, None)
            .unwrap_or_default()
    }

    /// Bounded spelling lookup that stops when candidate refresh is cancelled.
    pub fn codes_matching_spelling_cancellable(
        &self,
        spelling: &str,
        max_states: usize,
        limit: usize,
        cancellation: &AtomicBool,
    ) -> Option<Vec<SpellingCodeMatch>> {
        self.codes_matching_spelling_inner(spelling, max_states, limit, Some(cancellation))
    }

    fn codes_matching_spelling_inner(
        &self,
        spelling: &str,
        max_states: usize,
        limit: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<SpellingCodeMatch>> {
        if spelling.is_empty()
            || max_states == 0
            || limit == 0
            || self.spelling_index.is_empty()
            || !spelling
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'\'')
        {
            return Some(Vec::new());
        }
        if is_cancelled(cancellation) {
            return None;
        }

        let bytes = spelling.as_bytes();
        let mut pending = BinaryHeap::new();
        pending.push(Reverse((
            Reverse(self.spelling_index[0].max_weight),
            0usize,
            0usize,
            0usize,
        )));
        let mut best_seen = BTreeMap::from([((0usize, 0usize), 0usize)]);
        let mut matches = BTreeMap::<String, usize>::new();
        let mut visited_states = 0usize;
        let mut scheduled_states = 1usize;

        while let Some(Reverse((_, omitted_letters, node_index, input_offset))) = pending.pop() {
            if is_cancelled(cancellation) {
                return None;
            }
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
                if is_cancelled(cancellation) {
                    return None;
                }
                let syllable_bytes = syllable.as_bytes();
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
                    pending.push(Reverse((
                        Reverse(self.spelling_index[*child_index].max_weight),
                        next_omitted,
                        *child_index,
                        next_offset,
                    )));
                    scheduled_states += 1;
                };

                if bytes[syllable_offset..].starts_with(syllable_bytes) {
                    queue_match(syllable_bytes.len());
                }
                for_each_abbreviation_prefix(syllable, |consumed| {
                    if bytes[syllable_offset..].starts_with(&syllable_bytes[..consumed]) {
                        queue_match(consumed);
                    }
                });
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
            self.entries[&right.code][0]
                .weight
                .cmp(&self.entries[&left.code][0].weight)
                .then_with(|| left.omitted_letters.cmp(&right.omitted_letters))
                .then_with(|| left.code.cmp(&right.code))
        });
        result.truncate(limit);
        Some(result)
    }

    /// Intersects legal pinyin syllable paths with the canonical code prefix index.
    ///
    /// The graph carries raw input ranges and edit counts, while this index walks
    /// canonical dictionary codes one character at a time. Each input start has a
    /// bounded traversal budget so malformed or highly ambiguous input stays cheap.
    pub fn codes_matching_pinyin_graph(
        &self,
        graph: &PinyinGraph,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
    ) -> Vec<PinyinCodeMatch> {
        self.codes_matching_pinyin_graph_inner(graph, max_edits, max_states_per_start, limit, None)
            .unwrap_or_default()
    }

    /// Bounded pinyin graph lookup that stops when candidate refresh is cancelled.
    pub fn codes_matching_pinyin_graph_cancellable(
        &self,
        graph: &PinyinGraph,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        cancellation: &AtomicBool,
    ) -> Option<Vec<PinyinCodeMatch>> {
        self.codes_matching_pinyin_graph_inner(
            graph,
            max_edits,
            max_states_per_start,
            limit,
            Some(cancellation),
        )
    }

    fn codes_matching_pinyin_graph_inner(
        &self,
        graph: &PinyinGraph,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<PinyinCodeMatch>> {
        if self.pinyin_code_index.is_empty()
            || graph.input_len() == 0
            || max_edits > 2
            || max_states_per_start == 0
            || limit == 0
        {
            return Some(Vec::new());
        }
        if is_cancelled(cancellation) {
            return None;
        }

        let mut matches = BTreeMap::<(usize, usize, String), u8>::new();
        for start in 0..graph.input_len() {
            if is_cancelled(cancellation) {
                return None;
            }
            let mut pending = BinaryHeap::new();
            pending.push(Reverse((0u8, start, 0usize)));
            let mut best_seen = BTreeMap::from([((start, 0usize), 0u8)]);
            let mut scheduled_states = 1usize;
            let mut visited = 0usize;

            while let Some(Reverse((edits, position, node_index))) = pending.pop() {
                if is_cancelled(cancellation) {
                    return None;
                }
                if best_seen
                    .get(&(position, node_index))
                    .is_some_and(|best| *best < edits)
                {
                    continue;
                }
                if visited >= max_states_per_start {
                    break;
                }
                visited += 1;

                for edge in graph.edges_from(position) {
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    let next_edits = edits.saturating_add(edge.correction_edits);
                    if next_edits > max_edits {
                        continue;
                    }
                    let Some(syllable) = edge.syllable.as_deref() else {
                        schedule_graph_state(
                            &mut pending,
                            &mut best_seen,
                            &mut scheduled_states,
                            (edge.end, node_index),
                            next_edits,
                            max_states_per_start,
                        );
                        continue;
                    };

                    let mut next_node = node_index;
                    let mut matched = true;
                    for byte in syllable.bytes() {
                        if is_cancelled(cancellation) {
                            return None;
                        }
                        let Some(child) = self.pinyin_code_index[next_node]
                            .children
                            .get(&byte)
                            .copied()
                        else {
                            matched = false;
                            break;
                        };
                        next_node = child;
                    }
                    if !matched {
                        continue;
                    }

                    if let Some(code) = self.pinyin_code_index[next_node].code.as_ref() {
                        matches
                            .entry((start, edge.end, code.clone()))
                            .and_modify(|best| *best = (*best).min(next_edits))
                            .or_insert(next_edits);
                    }
                    schedule_graph_state(
                        &mut pending,
                        &mut best_seen,
                        &mut scheduled_states,
                        (edge.end, next_node),
                        next_edits,
                        max_states_per_start,
                    );
                }
            }
        }

        let mut result: Vec<_> = matches
            .into_iter()
            .map(|((start, end, code), correction_edits)| PinyinCodeMatch {
                start,
                end,
                code,
                correction_edits,
            })
            .collect();
        result.sort_by(|left, right| {
            left.start
                .cmp(&right.start)
                .then_with(|| left.end.cmp(&right.end))
                .then_with(|| left.correction_edits.cmp(&right.correction_edits))
                .then_with(|| left.code.cmp(&right.code))
        });
        result.truncate(limit);
        Some(result)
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

    /// Recalls the most frequent prefix completions within a bounded trie walk.
    pub fn ranked_codes_with_prefix(
        &self,
        prefix: &str,
        max_states: usize,
        limit: usize,
    ) -> Vec<String> {
        self.ranked_codes_with_prefix_inner(prefix, max_states, limit, None)
            .unwrap_or_default()
    }

    /// Cancellable variant of [`Self::ranked_codes_with_prefix`].
    pub fn ranked_codes_with_prefix_cancellable(
        &self,
        prefix: &str,
        max_states: usize,
        limit: usize,
        cancellation: &AtomicBool,
    ) -> Option<Vec<String>> {
        self.ranked_codes_with_prefix_inner(prefix, max_states, limit, Some(cancellation))
    }

    fn ranked_codes_with_prefix_inner(
        &self,
        prefix: &str,
        max_states: usize,
        limit: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<String>> {
        if is_cancelled(cancellation) {
            return None;
        }
        if prefix.is_empty() || max_states == 0 || limit == 0 || self.pinyin_code_index.is_empty() {
            return Some(Vec::new());
        }
        let mut root = 0;
        for byte in prefix.bytes() {
            let Some(child) = self.pinyin_code_index[root].children.get(&byte) else {
                return Some(Vec::new());
            };
            root = *child;
        }

        let mut pending =
            BinaryHeap::from([(self.pinyin_code_index[root].max_weight, Reverse(root))]);
        let mut result = Vec::new();
        for _ in 0..max_states {
            if is_cancelled(cancellation) {
                return None;
            }
            let Some((_, Reverse(index))) = pending.pop() else {
                break;
            };
            let node = &self.pinyin_code_index[index];
            if let Some(code) = &node.code {
                result.push(code.clone());
            }
            for child in node.children.values().copied() {
                pending.push((self.pinyin_code_index[child].max_weight, Reverse(child)));
            }
            if result.len() >= limit {
                result.sort_by(|left, right| {
                    self.entries[right][0]
                        .weight
                        .cmp(&self.entries[left][0].weight)
                        .then_with(|| left.cmp(right))
                });
                result.truncate(limit);
                if pending
                    .peek()
                    .is_none_or(|(weight, _)| *weight < self.entries[&result[limit - 1]][0].weight)
                {
                    break;
                }
            }
        }
        result.sort_by(|left, right| {
            self.entries[right][0]
                .weight
                .cmp(&self.entries[left][0].weight)
                .then_with(|| left.cmp(right))
        });
        result.truncate(limit);
        Some(result)
    }

    /// Returns complete one-syllable codes that begin with one initial letter.
    pub fn single_syllable_codes_for_initial(&self, initial: char) -> impl Iterator<Item = &str> {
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
        Ok(Self::new(decode_jsonl_entries(contents)?))
    }
}

fn schedule_graph_state(
    pending: &mut BinaryHeap<Reverse<(u8, usize, usize)>>,
    best_seen: &mut BTreeMap<(usize, usize), u8>,
    scheduled_states: &mut usize,
    state: (usize, usize),
    edits: u8,
    max_states: usize,
) {
    if let Some(best) = best_seen.get_mut(&state) {
        if *best <= edits {
            return;
        }
        *best = edits;
    } else {
        if *scheduled_states >= max_states {
            return;
        }
        best_seen.insert(state, edits);
        *scheduled_states += 1;
    }
    pending.push(Reverse((edits, state.0, state.1)));
}

/// The product ships without default dictionary rows; users load verified YVP
/// packs through the settings page or the CLI import workflow.
pub fn built_in_entries() -> MemoryDictionary {
    MemoryDictionary::new([])
}

#[cfg(test)]
mod tests;
