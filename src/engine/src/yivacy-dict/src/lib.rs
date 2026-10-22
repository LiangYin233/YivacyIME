//! Deterministic in-memory dictionary values used by fixtures and the future pack loader.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use yivacy_pinyin::{
    canonicalize_code, for_each_abbreviation_prefix, is_erased_spelling, is_pinyin_syllable,
    split_pinyin_paths, PinyinGraph, SPELLING_ABBREVIATION_PENALTY_Q16,
};
use yivacy_types::{ErrorCode, YivacyError};

type PinyinGraphPending = BinaryHeap<Reverse<(Reverse<i32>, i32, u8, u8, usize, usize)>>;
type DictionaryReadingRows = BTreeMap<(Vec<String>, String), (i32, bool)>;
type GroupedDictionaryRows = BTreeMap<String, DictionaryReadingRows>;

fn is_cancelled(cancellation: Option<&AtomicBool>) -> bool {
    cancellation.is_some_and(|token| token.load(AtomicOrdering::Acquire))
}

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

/// Immutable, deterministic mapping of exact codes to candidate rows.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MemoryDictionary {
    entries: BTreeMap<String, Vec<DictionaryEntry>>,
    spelling_index: Vec<SpellingNode>,
    syllable_id_by_text: HashMap<String, usize>,
    readings: Vec<IndexedReading>,
    pinyin_code_index: Box<[PinyinCodeNode]>,
    pinyin_code_edges: Box<[(u8, usize)]>,
    single_syllable_codes_by_initial: BTreeMap<char, Vec<String>>,
    candidate_count: usize,
    total_weight: u64,
    minimum_positive_weight: i32,
    zero_weight_count: usize,
}

/// One complete dictionary code matched by a full/abbreviated spelling path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpellingCodeMatch {
    pub code: String,
    /// Pronunciation whose syllable path matched the spelling input.
    pub syllables: Vec<String>,
    /// Number of omitted pinyin letters, retained for callers that need it.
    pub omitted_letters: usize,
    /// Q16 penalty for the legal abbreviation path used to reach this code.
    pub match_penalty: i32,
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
    /// Exact dictionary reading matched by the graph.
    pub syllables: Vec<String>,
    /// Keyboard and spelling corrections used by the input path.
    pub correction_edits: u8,
    /// Number of corrected syllables in the input path.
    pub correction_syllables: u8,
    /// Abbreviation and terminal-prefix completion penalties in Q16 units.
    pub match_penalty: i32,
    /// True when the final typed edge only prefixes the final reading syllable.
    pub is_partial: bool,
}

/// Reusable per-input-start results from pinyin graph matching.
///
/// Pass this value only with the same immutable dictionary. Changed inputs
/// reuse a start only when its previous traversal never depended on the
/// changed graph suffix.
#[doc(hidden)]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PinyinGraphMatchCache {
    input: String,
    dictionary_identity: usize,
    graph_correction_edits: u8,
    max_edits: u8,
    max_states_per_start: usize,
    result_limit: usize,
    starts: Vec<CachedPinyinStartMatches>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct CachedPinyinStartMatches {
    matches: std::sync::Arc<[CompactPinyinMatch]>,
    max_dependency_position: usize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct SpellingNode {
    children: Vec<SpellingChild>,
    reading: Option<usize>,
    max_weight: i32,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct SpellingNodeBuilder {
    children: BTreeMap<String, usize>,
    reading: Option<usize>,
    max_weight: i32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SpellingChild {
    syllable: String,
    syllable_id: usize,
    node_index: usize,
}

impl SpellingNode {
    fn child_for_syllable_id(&self, syllable_id: usize) -> Option<usize> {
        let index = self
            .children
            .binary_search_by_key(&syllable_id, |child| child.syllable_id)
            .ok()?;
        Some(self.children[index].node_index)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct IndexedReading {
    code: String,
    syllables: Vec<String>,
    max_weight: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CompactPinyinMatch {
    end: usize,
    reading_index: usize,
    correction_edits: u8,
    correction_syllables: u8,
    match_penalty: i32,
    is_partial: bool,
}

#[derive(Default)]
struct PinyinGraphSearchScratch {
    pending: PinyinGraphPending,
    best_seen: HashMap<(usize, usize, u8), (i32, u8)>,
    matches: HashMap<(usize, usize, bool), (i32, u8, u8)>,
    graph_edge_offsets: Vec<usize>,
    graph_edges: Vec<IndexedGraphEdge>,
}

#[derive(Clone, Copy)]
struct IndexedGraphEdge {
    end: usize,
    correction_edits: u8,
    correction_syllables: u8,
    match_penalty: i32,
    is_partial: bool,
    syllable: IndexedGraphSyllable,
}

#[derive(Clone, Copy)]
enum IndexedGraphSyllable {
    Boundary,
    Unknown,
    Id(usize),
}

impl PinyinGraphSearchScratch {
    fn decode_graph_edges(
        &mut self,
        graph: &PinyinGraph,
        syllable_id_by_text: &HashMap<String, usize>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<()> {
        self.graph_edge_offsets.clear();
        self.graph_edges.clear();
        for position in 0..=graph.input_len() {
            if is_cancelled(cancellation) {
                return None;
            }
            self.graph_edge_offsets.push(self.graph_edges.len());
            if position == graph.input_len() {
                break;
            }
            for edge in graph.matching_edges_from(position) {
                if is_cancelled(cancellation) {
                    return None;
                }
                let syllable = match edge.syllable.as_deref() {
                    None => IndexedGraphSyllable::Boundary,
                    Some(syllable) => syllable_id_by_text
                        .get(syllable)
                        .copied()
                        .map_or(IndexedGraphSyllable::Unknown, IndexedGraphSyllable::Id),
                };
                self.graph_edges.push(IndexedGraphEdge {
                    end: edge.end,
                    correction_edits: edge.correction_edits,
                    correction_syllables: edge.correction_syllables,
                    match_penalty: edge.match_penalty,
                    is_partial: edge.is_partial,
                    syllable,
                });
            }
        }
        self.graph_edge_offsets.push(self.graph_edges.len());
        Some(())
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct PinyinCodeNode {
    children: Range<usize>,
    code: Option<String>,
    terminal_weight: i32,
    max_weight: i32,
}

impl PinyinCodeNode {
    fn child(&self, edges: &[(u8, usize)], byte: u8) -> Option<usize> {
        let children = &edges[self.children.clone()];
        let index = children
            .binary_search_by_key(&byte, |&(byte, _)| byte)
            .ok()?;
        Some(children[index].1)
    }
}

/// One exact dictionary code encountered while walking an input prefix.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CodePrefixMatch<'a> {
    /// Dictionary code that exactly matches the input prefix.
    pub code: &'a str,
    /// Number of UTF-8 bytes consumed from the input.
    pub byte_len: usize,
}

/// Exact dictionary code prefixes found by one walk through the code trie.
///
/// Call [`Self::is_input_prefix`] after exhausting the iterator to determine
/// whether the entire input remains a prefix of at least one dictionary code.
pub struct CodePrefixMatches<'a> {
    dictionary: &'a MemoryDictionary,
    input: &'a str,
    node_index: Option<usize>,
    byte_offset: usize,
}

impl<'a> Iterator for CodePrefixMatches<'a> {
    type Item = CodePrefixMatch<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        while self.byte_offset < self.input.len() {
            let byte = self.input.as_bytes()[self.byte_offset];
            let node_index = self.node_index?;
            let next_index = self.dictionary.pinyin_code_index[node_index]
                .child(&self.dictionary.pinyin_code_edges, byte)?;
            self.byte_offset += 1;
            self.node_index = Some(next_index);
            if let Some(code) = self.dictionary.pinyin_code_index[next_index]
                .code
                .as_deref()
            {
                return Some(CodePrefixMatch {
                    code,
                    byte_len: self.byte_offset,
                });
            }
        }
        None
    }
}

impl CodePrefixMatches<'_> {
    /// Returns whether the complete input follows a path in the code trie.
    /// The iterator must be exhausted before calling this method.
    pub fn is_input_prefix(&self) -> bool {
        self.byte_offset == self.input.len() && self.node_index.is_some()
    }
}

impl MemoryDictionary {
    /// Builds a memory dictionary and merges duplicate `(pronunciation, text)` rows by maximum weight.
    pub fn new(entries: impl IntoIterator<Item = DictionaryEntry>) -> Self {
        let mut grouped = GroupedDictionaryRows::new();
        for mut entry in entries {
            if entry.text.is_empty() {
                continue;
            }
            entry.syllables = entry
                .syllables
                .iter()
                .map(|syllable| flatten_code(syllable))
                .collect();
            if (entry.syllables.is_empty() && entry.reading_is_authoritative)
                || entry.syllables.iter().any(String::is_empty)
                || (entry.reading_is_authoritative
                    && entry
                        .syllables
                        .iter()
                        .any(|syllable| !is_pinyin_syllable(syllable)))
            {
                continue;
            }
            // Authoritative boundaries were normalized syllable by syllable
            // when the entry was constructed. Re-normalizing their flattened
            // spelling can apply a u/v alias across a real syllable boundary
            // (for example `[lu, er]` -> `lver`) and then discard the row.
            entry.code = if entry.reading_is_authoritative {
                entry.syllables.concat()
            } else {
                flatten_code(&entry.code)
            };
            if !entry.syllables.is_empty() && entry.syllables.concat() != entry.code {
                continue;
            }
            if entry.code.is_empty() || is_erased_spelling(&entry.code) {
                continue;
            }
            let key = (entry.syllables, entry.text);
            grouped
                .entry(entry.code)
                .or_default()
                .entry(key)
                .and_modify(|(weight, authoritative)| {
                    *weight = (*weight).max(entry.weight);
                    *authoritative |= entry.reading_is_authoritative;
                })
                .or_insert((entry.weight.max(0), entry.reading_is_authoritative));
        }

        let entries: BTreeMap<String, Vec<DictionaryEntry>> = grouped
            .into_iter()
            .map(|(code, candidates)| {
                let mut values: Vec<_> = candidates
                    .into_iter()
                    .map(|((syllables, text), (weight, reading_is_authoritative))| {
                        DictionaryEntry {
                            text,
                            code: code.clone(),
                            syllables,
                            reading_is_authoritative,
                            weight,
                        }
                    })
                    .collect();
                values.sort_by(|left, right| {
                    right
                        .weight
                        .cmp(&left.weight)
                        .then_with(|| left.text.cmp(&right.text))
                        .then_with(|| left.syllables.cmp(&right.syllables))
                });
                (code, values)
            })
            .collect();
        let candidate_count = entries.values().map(Vec::len).sum();
        let mut total_weight = 0u64;
        let mut minimum_positive_weight = i32::MAX;
        let mut zero_weight_count = 0usize;
        for entry in entries.values().flatten() {
            if entry.weight > 0 {
                total_weight = total_weight.saturating_add(entry.weight as u64);
                minimum_positive_weight = minimum_positive_weight.min(entry.weight);
            } else {
                zero_weight_count += 1;
            }
        }
        let mut spelling_index = vec![SpellingNodeBuilder::default()];
        let mut readings = Vec::new();
        let mut pinyin_code_index = vec![PinyinCodeNode::default()];
        let mut pinyin_code_parents = Vec::new();
        let mut code_path = vec![0];
        let mut previous_code = "";
        let mut single_syllable_codes_by_initial = BTreeMap::<char, Vec<String>>::new();
        for (code, values) in &entries {
            let max_weight = values[0].weight;
            {
                // Sorted codes share the previous path up to their common byte prefix.
                // New branches therefore retain the original node IDs and byte order.
                let common_prefix = previous_code
                    .bytes()
                    .zip(code.bytes())
                    .take_while(|(left, right)| left == right)
                    .count();
                code_path.truncate(common_prefix + 1);
                for &node_index in &code_path {
                    pinyin_code_index[node_index].max_weight =
                        pinyin_code_index[node_index].max_weight.max(max_weight);
                }
                for byte in code.bytes().skip(common_prefix) {
                    let parent = code_path[code_path.len() - 1];
                    let node_index = pinyin_code_index.len();
                    // Count children in the range end until edges are laid out below.
                    pinyin_code_index[parent].children.end += 1;
                    pinyin_code_index.push(PinyinCodeNode {
                        max_weight,
                        ..PinyinCodeNode::default()
                    });
                    pinyin_code_parents.push((parent, byte));
                    code_path.push(node_index);
                }
                let node_index = code_path[code_path.len() - 1];
                pinyin_code_index[node_index].code = Some(code.clone());
                pinyin_code_index[node_index].terminal_weight = values[0].weight;
                previous_code = code;
            }
            let mut indexed_readings = BTreeSet::new();
            for entry in values {
                let syllables = &entry.syllables;
                if syllables.is_empty()
                    || syllables.iter().any(|item| !is_pinyin_syllable(item))
                    || !indexed_readings.insert(syllables.clone())
                {
                    continue;
                }
                if syllables.len() == 1 && is_pinyin_syllable(&syllables[0]) {
                    if let Some(initial) = syllables[0].chars().next() {
                        single_syllable_codes_by_initial
                            .entry(initial)
                            .or_default()
                            .push(code.clone());
                    }
                }
                let reading_index = readings.len();
                readings.push(IndexedReading {
                    code: code.clone(),
                    syllables: syllables.clone(),
                    max_weight: entry.weight,
                });
                let mut node_index = 0;
                spelling_index[0].max_weight = spelling_index[0].max_weight.max(max_weight);
                for syllable in syllables {
                    let next_index = if let Some(next_index) =
                        spelling_index[node_index].children.get(syllable).copied()
                    {
                        next_index
                    } else {
                        let next_index = spelling_index.len();
                        spelling_index.push(SpellingNodeBuilder::default());
                        spelling_index[node_index]
                            .children
                            .insert(syllable.clone(), next_index);
                        next_index
                    };
                    node_index = next_index;
                    spelling_index[node_index].max_weight =
                        spelling_index[node_index].max_weight.max(max_weight);
                }
                debug_assert!(spelling_index[node_index].reading.is_none());
                spelling_index[node_index].reading = Some(reading_index);
            }
        }
        for codes in single_syllable_codes_by_initial.values_mut() {
            codes.sort();
            codes.dedup();
        }
        // Fill each child range backwards so its start becomes the final lower bound.
        let mut edge_end = 0;
        for node in &mut pinyin_code_index {
            edge_end += node.children.end;
            node.children = edge_end..edge_end;
        }
        let mut pinyin_code_edges = vec![(0, 0); pinyin_code_parents.len()];
        for (index, (parent, byte)) in pinyin_code_parents.into_iter().enumerate().rev() {
            let children = &mut pinyin_code_index[parent].children;
            children.start -= 1;
            pinyin_code_edges[children.start] = (byte, index + 1);
        }
        let unique_syllables = spelling_index
            .iter()
            .flat_map(|node| node.children.keys().map(String::as_str))
            .collect::<BTreeSet<_>>();
        let syllable_id_by_text = unique_syllables
            .into_iter()
            .enumerate()
            .map(|(syllable_id, syllable)| (syllable.to_owned(), syllable_id))
            .collect::<HashMap<_, _>>();
        let spelling_index = spelling_index
            .into_iter()
            .map(|node| SpellingNode {
                children: node
                    .children
                    .into_iter()
                    .map(|(syllable, node_index)| SpellingChild {
                        syllable_id: syllable_id_by_text[syllable.as_str()],
                        syllable,
                        node_index,
                    })
                    .collect(),
                reading: node.reading,
                max_weight: node.max_weight,
            })
            .collect();
        Self {
            entries,
            spelling_index,
            syllable_id_by_text,
            readings,
            pinyin_code_index: pinyin_code_index.into_boxed_slice(),
            pinyin_code_edges: pinyin_code_edges.into_boxed_slice(),
            single_syllable_codes_by_initial,
            candidate_count,
            total_weight,
            minimum_positive_weight,
            zero_weight_count,
        }
    }

    /// Returns the exact candidates for one normalized code.
    pub fn lookup(&self, code: &str, limit: usize) -> &[DictionaryEntry] {
        self.entries
            .get(code)
            .map_or(&[], |entries| &entries[..entries.len().min(limit)])
    }

    /// Returns exact candidates for one flattened code and pronunciation.
    pub fn lookup_reading<'a>(
        &'a self,
        code: &str,
        syllables: &'a [String],
        limit: usize,
    ) -> impl Iterator<Item = &'a DictionaryEntry> + 'a {
        self.lookup_edge(code, Some(syllables), limit)
    }

    /// Returns candidates for one code, optionally restricted to one reading.
    ///
    /// The iterator borrows the code bucket and filters it in place, avoiding a
    /// temporary allocation during decoder beam expansion.
    pub fn lookup_edge<'a>(
        &'a self,
        code: &str,
        reading: Option<&'a [String]>,
        limit: usize,
    ) -> impl Iterator<Item = &'a DictionaryEntry> + 'a {
        self.lookup(code, usize::MAX)
            .iter()
            .filter(move |entry| reading.is_none_or(|reading| entry.syllables == reading))
            .take(limit)
    }

    /// Returns the total number of distinct `(code, reading, text)` dictionary rows.
    pub fn candidate_count(&self) -> usize {
        self.candidate_count
    }

    /// Weight mass after duplicate readings have been merged.
    pub fn total_weight(&self) -> u64 {
        self.total_weight
    }

    /// Lowest positive source weight, used for scale-relative zero smoothing.
    pub fn minimum_positive_weight(&self) -> Option<i32> {
        (self.total_weight > 0).then_some(self.minimum_positive_weight)
    }

    pub fn zero_weight_count(&self) -> usize {
        self.zero_weight_count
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
            0i32,
            0usize,
            0usize,
            0usize,
        )));
        let mut best_seen = HashMap::from([((0usize, 0usize), (0i32, 0usize))]);
        let mut matches = HashMap::<usize, (i32, usize)>::new();
        let mut visited_states = 0usize;
        let mut scheduled_states = 1usize;

        while let Some(Reverse((_, match_penalty, omitted_letters, node_index, input_offset))) =
            pending.pop()
        {
            if is_cancelled(cancellation) {
                return None;
            }
            if best_seen
                .get(&(node_index, input_offset))
                .is_some_and(|best| *best < (match_penalty, omitted_letters))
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
                if omitted_letters > 0 {
                    if let Some(reading_index) = self.spelling_index[node_index].reading {
                        matches
                            .entry(reading_index)
                            .and_modify(|best| {
                                *best = (*best).min((match_penalty, omitted_letters))
                            })
                            .or_insert((match_penalty, omitted_letters));
                    }
                }
                continue;
            }

            for child in &self.spelling_index[node_index].children {
                if is_cancelled(cancellation) {
                    return None;
                }
                let syllable_bytes = child.syllable.as_bytes();
                let mut queue_match = |consumed: usize, is_abbreviation: bool| {
                    let next_offset = syllable_offset + consumed;
                    let next_omitted = omitted_letters
                        .saturating_add(syllable_bytes.len().saturating_sub(consumed));
                    let next_penalty = match_penalty.saturating_add(if is_abbreviation {
                        SPELLING_ABBREVIATION_PENALTY_Q16
                    } else {
                        0
                    });
                    let next_score = (next_penalty, next_omitted);
                    let state_key = (child.node_index, next_offset);
                    if best_seen
                        .get(&state_key)
                        .is_some_and(|best| *best <= next_score)
                    {
                        return;
                    }
                    if scheduled_states >= max_states {
                        return;
                    }
                    best_seen.insert(state_key, next_score);
                    pending.push(Reverse((
                        Reverse(self.spelling_index[child.node_index].max_weight),
                        next_penalty,
                        next_omitted,
                        child.node_index,
                        next_offset,
                    )));
                    scheduled_states += 1;
                };

                if bytes[syllable_offset..].starts_with(syllable_bytes) {
                    queue_match(syllable_bytes.len(), false);
                }
                for_each_abbreviation_prefix(&child.syllable, |consumed| {
                    if bytes[syllable_offset..].starts_with(&syllable_bytes[..consumed]) {
                        queue_match(consumed, true);
                    }
                });
            }
        }

        let mut ranked: Vec<_> = matches
            .into_iter()
            .map(|(reading_index, (match_penalty, omitted_letters))| {
                let reading = &self.readings[reading_index];
                (
                    SpellingCodeMatch {
                        code: reading.code.clone(),
                        syllables: reading.syllables.clone(),
                        omitted_letters,
                        match_penalty,
                    },
                    reading.max_weight,
                )
            })
            .collect();
        let order = |(left, left_weight): &(SpellingCodeMatch, i32),
                     (right, right_weight): &(SpellingCodeMatch, i32)| {
            right_weight
                .cmp(left_weight)
                .then_with(|| left.match_penalty.cmp(&right.match_penalty))
                .then_with(|| left.omitted_letters.cmp(&right.omitted_letters))
                .then_with(|| left.code.cmp(&right.code))
                .then_with(|| left.syllables.cmp(&right.syllables))
        };
        if ranked.len() > limit {
            ranked.select_nth_unstable_by(limit, order);
            ranked.truncate(limit);
        }
        ranked.sort_unstable_by(order);
        let result = ranked.into_iter().map(|(matched, _)| matched).collect();
        Some(result)
    }

    /// Intersects full, abbreviated, and partial graph edges with exact readings.
    ///
    /// The graph carries raw input ranges and edit counts, while this index walks
    /// dictionary readings one syllable at a time. Each input start has a bounded
    /// traversal budget so malformed or highly ambiguous input stays cheap.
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
        self.codes_matching_pinyin_graph_incremental_inner(
            graph,
            max_edits,
            max_states_per_start,
            limit,
            Some(cancellation),
            None,
        )
        .map(|(matches, _)| matches)
    }

    /// Looks up pinyin graph matches while reusing safe per-start search results.
    ///
    /// A cached start is reusable only when the old traversal did not inspect
    /// any graph position in the changed suffix. Global ranking is always
    /// repeated after cached and newly searched starts are combined.
    #[doc(hidden)]
    pub fn codes_matching_pinyin_graph_incremental(
        &self,
        graph: &PinyinGraph,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        previous: Option<&PinyinGraphMatchCache>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<(Vec<PinyinCodeMatch>, PinyinGraphMatchCache)> {
        self.codes_matching_pinyin_graph_incremental_inner(
            graph,
            max_edits,
            max_states_per_start,
            limit,
            cancellation,
            previous,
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
        self.codes_matching_pinyin_graph_incremental_inner(
            graph,
            max_edits,
            max_states_per_start,
            limit,
            cancellation,
            None,
        )
        .map(|(matches, _)| matches)
    }

    fn codes_matching_pinyin_graph_incremental_inner(
        &self,
        graph: &PinyinGraph,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        cancellation: Option<&AtomicBool>,
        previous: Option<&PinyinGraphMatchCache>,
    ) -> Option<(Vec<PinyinCodeMatch>, PinyinGraphMatchCache)> {
        if self.spelling_index.is_empty()
            || graph.input_len() == 0
            || max_edits > 2
            || max_states_per_start == 0
            || limit == 0
        {
            return Some((
                Vec::new(),
                PinyinGraphMatchCache {
                    input: graph.input().to_owned(),
                    dictionary_identity: self as *const Self as usize,
                    graph_correction_edits: graph.max_correction_edits(),
                    max_edits,
                    max_states_per_start,
                    result_limit: limit,
                    starts: Vec::new(),
                },
            ));
        }
        if is_cancelled(cancellation) {
            return None;
        }

        let dictionary_identity = self as *const Self as usize;
        let previous_is_compatible = previous.is_some_and(|cache| {
            cache.dictionary_identity == dictionary_identity
                && cache.graph_correction_edits == graph.max_correction_edits()
                && cache.max_edits == max_edits
                && cache.max_states_per_start == max_states_per_start
                && cache.result_limit >= limit
        });
        let common_prefix = previous
            .filter(|_| previous_is_compatible)
            .map_or(0, |cache| {
                cache
                    .input
                    .chars()
                    .zip(graph.input().chars())
                    .take_while(|(left, right)| left == right)
                    .count()
            });
        let same_input = previous
            .filter(|_| previous_is_compatible)
            .is_some_and(|cache| cache.input == graph.input());
        let reusable_position = if same_input {
            usize::MAX
        } else {
            common_prefix.saturating_sub(yivacy_pinyin::MAX_PINYIN_SYLLABLE_LENGTH)
        };
        let mut cached_starts = Vec::with_capacity(graph.input_len());
        let mut search_scratch = PinyinGraphSearchScratch::default();
        let mut graph_edges_decoded = false;
        for start in 0..graph.input_len() {
            if is_cancelled(cancellation) {
                return None;
            }
            let reusable = previous
                .filter(|_| previous_is_compatible)
                .and_then(|cache| cache.starts.get(start))
                .filter(|cached| {
                    same_input
                        || (start < reusable_position
                            && cached.max_dependency_position < reusable_position)
                });
            if let Some(cached) = reusable {
                cached_starts.push(CachedPinyinStartMatches {
                    matches: std::sync::Arc::clone(&cached.matches),
                    max_dependency_position: cached.max_dependency_position,
                });
            } else {
                if !graph_edges_decoded {
                    search_scratch.decode_graph_edges(
                        graph,
                        &self.syllable_id_by_text,
                        cancellation,
                    )?;
                    graph_edges_decoded = true;
                }
                cached_starts.push(self.search_pinyin_graph_start(
                    start,
                    max_edits,
                    max_states_per_start,
                    limit,
                    cancellation,
                    &mut search_scratch,
                )?);
            }
        }

        let mut pending = BinaryHeap::with_capacity(cached_starts.len());
        let mut available = 0usize;
        for (start_index, cached) in cached_starts.iter().enumerate() {
            if is_cancelled(cancellation) {
                return None;
            }
            available += cached.matches.len();
            if let Some(item) = cached.matches.first() {
                pending.push(RankedMatchHead {
                    item,
                    reading: &self.readings[item.reading_index],
                    start_index,
                    match_index: 0,
                });
            }
        }
        let mut result = Vec::with_capacity(limit.min(available));
        while result.len() < limit {
            if is_cancelled(cancellation) {
                return None;
            }
            let Some(head) = pending.pop() else {
                break;
            };
            result.push(PinyinCodeMatch {
                start: head.start_index,
                end: head.item.end,
                code: head.reading.code.clone(),
                syllables: head.reading.syllables.clone(),
                correction_edits: head.item.correction_edits,
                correction_syllables: head.item.correction_syllables,
                match_penalty: head.item.match_penalty,
                is_partial: head.item.is_partial,
            });
            let next_index = head.match_index + 1;
            if let Some(item) = cached_starts[head.start_index].matches.get(next_index) {
                pending.push(RankedMatchHead {
                    item,
                    reading: &self.readings[item.reading_index],
                    start_index: head.start_index,
                    match_index: next_index,
                });
            }
        }
        Some((
            result,
            PinyinGraphMatchCache {
                input: graph.input().to_owned(),
                dictionary_identity,
                graph_correction_edits: graph.max_correction_edits(),
                max_edits,
                max_states_per_start,
                result_limit: limit,
                starts: cached_starts,
            },
        ))
    }

    fn search_pinyin_graph_start(
        &self,
        start: usize,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        cancellation: Option<&AtomicBool>,
        scratch: &mut PinyinGraphSearchScratch,
    ) -> Option<CachedPinyinStartMatches> {
        scratch.pending.clear();
        scratch.pending.push(Reverse((
            Reverse(self.spelling_index[0].max_weight),
            0i32,
            0u8,
            0u8,
            start,
            0usize,
        )));
        scratch.best_seen.clear();
        scratch.best_seen.insert((start, 0usize, 0u8), (0i32, 0u8));
        let mut scheduled_states = 1usize;
        let mut visited = 0usize;
        let mut max_dependency_position = start;
        scratch.matches.clear();

        while let Some(Reverse((_, penalty, edits, corrected_syllables, position, node_index))) =
            scratch.pending.pop()
        {
            if is_cancelled(cancellation) {
                return None;
            }
            if scratch
                .best_seen
                .get(&(position, node_index, corrected_syllables))
                .is_some_and(|best| *best < (penalty, edits))
            {
                continue;
            }
            if visited >= max_states_per_start {
                break;
            }
            visited += 1;
            // This is recorded before reading outgoing edges, including the
            // terminal position whose edge list is empty.
            max_dependency_position = max_dependency_position.max(position);

            if let Some(reading_index) = self.spelling_index[node_index].reading {
                retain_graph_match(
                    &mut scratch.matches,
                    position,
                    reading_index,
                    false,
                    penalty,
                    edits,
                    corrected_syllables,
                );
            }

            let edge_start = scratch.graph_edge_offsets[position];
            let edge_end = scratch.graph_edge_offsets[position + 1];
            for edge in &scratch.graph_edges[edge_start..edge_end] {
                if is_cancelled(cancellation) {
                    return None;
                }
                let next_edits = edits.saturating_add(edge.correction_edits);
                let next_corrected_syllables =
                    corrected_syllables.saturating_add(edge.correction_syllables);
                if next_edits > max_edits {
                    continue;
                }
                let next_penalty = penalty.saturating_add(edge.match_penalty);
                let syllable_id = match edge.syllable {
                    IndexedGraphSyllable::Boundary => {
                        if let Some(reading_index) = self.spelling_index[node_index].reading {
                            retain_graph_match(
                                &mut scratch.matches,
                                edge.end,
                                reading_index,
                                false,
                                next_penalty,
                                next_edits,
                                next_corrected_syllables,
                            );
                        }
                        schedule_graph_state(
                            &mut scratch.pending,
                            &mut scratch.best_seen,
                            &mut scheduled_states,
                            (edge.end, node_index, next_corrected_syllables),
                            next_penalty,
                            next_edits,
                            next_corrected_syllables,
                            self.spelling_index[node_index].max_weight,
                            max_states_per_start,
                        );
                        continue;
                    }
                    IndexedGraphSyllable::Unknown => continue,
                    IndexedGraphSyllable::Id(syllable_id) => syllable_id,
                };

                let Some(next_node) =
                    self.spelling_index[node_index].child_for_syllable_id(syllable_id)
                else {
                    continue;
                };

                if edge.is_partial {
                    if let Some(reading_index) = self.spelling_index[next_node].reading {
                        retain_graph_match(
                            &mut scratch.matches,
                            edge.end,
                            reading_index,
                            true,
                            next_penalty,
                            next_edits,
                            next_corrected_syllables,
                        );
                    }
                    continue;
                }
                schedule_graph_state(
                    &mut scratch.pending,
                    &mut scratch.best_seen,
                    &mut scheduled_states,
                    (edge.end, next_node, next_corrected_syllables),
                    next_penalty,
                    next_edits,
                    next_corrected_syllables,
                    self.spelling_index[next_node].max_weight,
                    max_states_per_start,
                );
            }
        }

        let mut ranked: Vec<_> = scratch
            .matches
            .drain()
            .map(
                |(
                    (end, reading_index, is_partial),
                    (match_penalty, correction_edits, correction_syllables),
                )| {
                    CompactPinyinMatch {
                        end,
                        reading_index,
                        correction_edits,
                        correction_syllables,
                        match_penalty,
                        is_partial,
                    }
                },
            )
            .collect();
        let order = |left: &CompactPinyinMatch, right: &CompactPinyinMatch| {
            compact_pinyin_match_order(
                left,
                start,
                &self.readings[left.reading_index],
                right,
                start,
                &self.readings[right.reading_index],
            )
        };
        // Every start uses the same total order as the global merge, so a
        // start's rows below its own top `limit` cannot enter the global top K.
        if ranked.len() > limit {
            ranked.select_nth_unstable_by(limit, order);
            ranked.truncate(limit);
        }
        ranked.sort_unstable_by(order);
        Some(CachedPinyinStartMatches {
            matches: std::sync::Arc::from(ranked),
            max_dependency_position,
        })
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

    /// Walks the code trie once and yields every exact dictionary code prefix
    /// of `input`, in increasing input length.
    pub fn matching_code_prefixes<'a>(&'a self, input: &'a str) -> CodePrefixMatches<'a> {
        CodePrefixMatches {
            dictionary: self,
            input,
            node_index: (!self.pinyin_code_index.is_empty()).then_some(0),
            byte_offset: 0,
        }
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
            let Some(child) = self.pinyin_code_index[root].child(&self.pinyin_code_edges, byte)
            else {
                return Some(Vec::new());
            };
            root = child;
        }

        let mut pending =
            BinaryHeap::from([(self.pinyin_code_index[root].max_weight, Reverse(root))]);
        // Keep only the current top `limit` codes. The heap root is the worst
        // retained result: lowest weight first, then lexicographically largest
        // code, which is the inverse of the final result ordering.
        let mut result = BinaryHeap::<Reverse<(i32, Reverse<String>)>>::new();
        for _ in 0..max_states {
            if is_cancelled(cancellation) {
                return None;
            }
            let Some((_, Reverse(index))) = pending.pop() else {
                break;
            };
            let node = &self.pinyin_code_index[index];
            if let Some(code) = &node.code {
                let weight = node.terminal_weight;
                if result.len() < limit {
                    result.push(Reverse((weight, Reverse(code.clone()))));
                } else if let Some(Reverse((worst_weight, Reverse(worst_code)))) = result.peek() {
                    if weight > *worst_weight
                        || (weight == *worst_weight && code.as_str() < worst_code.as_str())
                    {
                        result.pop();
                        result.push(Reverse((weight, Reverse(code.clone()))));
                    }
                }
            }
            for &(_, child) in &self.pinyin_code_edges[node.children.clone()] {
                pending.push((self.pinyin_code_index[child].max_weight, Reverse(child)));
            }
            if result.len() == limit {
                let Reverse((worst_weight, _)) = result.peek().expect("full result heap");
                if pending
                    .peek()
                    .is_none_or(|(weight, _)| *weight < *worst_weight)
                {
                    break;
                }
            }
        }
        let mut result = result
            .into_iter()
            .map(|Reverse((weight, Reverse(code)))| (weight, code))
            .collect::<Vec<_>>();
        result.sort_by(|(left_weight, left), (right_weight, right)| {
            right_weight.cmp(left_weight).then_with(|| left.cmp(right))
        });
        Some(result.into_iter().map(|(_, code)| code).collect())
    }

    /// Returns complete one-syllable codes that begin with one initial letter.
    pub fn single_syllable_codes_for_initial(&self, initial: char) -> impl Iterator<Item = &str> {
        self.single_syllable_codes_by_initial
            .get(&initial)
            .into_iter()
            .flatten()
            .map(String::as_str)
    }

    /// Encodes the deterministic JSONL format, one JSON object per line, always
    /// writing the `syllables` field.
    pub fn to_jsonl(&self) -> String {
        let mut output = String::new();
        for entries in self.entries.values() {
            for entry in entries {
                let text = serde_json::to_string(&entry.text).expect("a Rust string is valid JSON");
                let code = serde_json::to_string(&entry.code).expect("a Rust string is valid JSON");
                if entry.syllables.is_empty() {
                    output.push_str(&format!(
                        "{{\"text\":{text},\"code\":{code},\"syllables\":null,\"weight\":{}}}\n",
                        entry.weight
                    ));
                } else {
                    let syllables = serde_json::to_string(&entry.syllables)
                        .expect("a syllable sequence is valid JSON");
                    output.push_str(&format!(
                        "{{\"text\":{text},\"code\":{code},\"syllables\":{syllables},\"weight\":{}}}\n",
                        entry.weight
                    ));
                }
            }
        }
        output
    }

    /// Decodes JSONL rows with required pronunciation metadata.
    pub fn from_jsonl(contents: &str) -> Result<Self, YivacyError> {
        Ok(Self::new(decode_jsonl_entries(contents)?))
    }
}

#[cfg(test)]
fn pinyin_code_match_order(
    (left, left_weight): &(PinyinCodeMatch, i32),
    (right, right_weight): &(PinyinCodeMatch, i32),
) -> std::cmp::Ordering {
    right_weight
        .cmp(left_weight)
        .then_with(|| left.match_penalty.cmp(&right.match_penalty))
        .then_with(|| left.correction_edits.cmp(&right.correction_edits))
        .then_with(|| right.end.cmp(&left.end))
        .then_with(|| left.start.cmp(&right.start))
        .then_with(|| left.code.cmp(&right.code))
        .then_with(|| left.syllables.cmp(&right.syllables))
        .then_with(|| left.is_partial.cmp(&right.is_partial))
}

fn compact_pinyin_match_order(
    left: &CompactPinyinMatch,
    left_start: usize,
    left_reading: &IndexedReading,
    right: &CompactPinyinMatch,
    right_start: usize,
    right_reading: &IndexedReading,
) -> std::cmp::Ordering {
    right_reading
        .max_weight
        .cmp(&left_reading.max_weight)
        .then_with(|| left.match_penalty.cmp(&right.match_penalty))
        .then_with(|| left.correction_edits.cmp(&right.correction_edits))
        .then_with(|| right.end.cmp(&left.end))
        .then_with(|| left_start.cmp(&right_start))
        .then_with(|| left_reading.code.cmp(&right_reading.code))
        .then_with(|| left_reading.syllables.cmp(&right_reading.syllables))
        .then_with(|| left.is_partial.cmp(&right.is_partial))
}

#[derive(Clone, Copy)]
struct RankedMatchHead<'a> {
    item: &'a CompactPinyinMatch,
    reading: &'a IndexedReading,
    start_index: usize,
    match_index: usize,
}

impl PartialEq for RankedMatchHead<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for RankedMatchHead<'_> {}

impl PartialOrd for RankedMatchHead<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RankedMatchHead<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        compact_pinyin_match_order(
            other.item,
            other.start_index,
            other.reading,
            self.item,
            self.start_index,
            self.reading,
        )
        .then_with(|| other.start_index.cmp(&self.start_index))
        .then_with(|| other.match_index.cmp(&self.match_index))
    }
}

fn retain_graph_match(
    matches: &mut HashMap<(usize, usize, bool), (i32, u8, u8)>,
    end: usize,
    reading_index: usize,
    is_partial: bool,
    match_penalty: i32,
    correction_edits: u8,
    correction_syllables: u8,
) {
    matches
        .entry((end, reading_index, is_partial))
        .and_modify(|best| {
            *best = (*best).min((match_penalty, correction_edits, correction_syllables))
        })
        .or_insert((match_penalty, correction_edits, correction_syllables));
}

fn schedule_graph_state(
    pending: &mut PinyinGraphPending,
    best_seen: &mut HashMap<(usize, usize, u8), (i32, u8)>,
    scheduled_states: &mut usize,
    state: (usize, usize, u8),
    match_penalty: i32,
    edits: u8,
    corrected_syllables: u8,
    max_weight: i32,
    max_states: usize,
) {
    let score = (match_penalty, edits);
    if let Some(best) = best_seen.get_mut(&state) {
        if *best <= score {
            return;
        }
        *best = score;
    } else {
        if *scheduled_states >= max_states {
            return;
        }
        best_seen.insert(state, score);
        *scheduled_states += 1;
    }
    pending.push(Reverse((
        Reverse(max_weight),
        match_penalty,
        edits,
        corrected_syllables,
        state.0,
        state.1,
    )));
}

/// The product ships without default dictionary rows; users load verified YVP
/// packs through the settings page or the CLI import workflow.
pub fn built_in_entries() -> MemoryDictionary {
    MemoryDictionary::new([])
}

#[cfg(test)]
mod tests;
