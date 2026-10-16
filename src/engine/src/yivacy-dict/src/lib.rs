//! Deterministic in-memory dictionary values used by fixtures and the future pack loader.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use yivacy_pinyin::{
    canonicalize_code, for_each_abbreviation_prefix, is_erased_spelling, is_pinyin_syllable,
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
    /// Canonical flattened spelling, retained for compatibility with exact lookups.
    pub code: String,
    /// Canonical pronunciation syllables. A legacy `new` row carries one
    /// deterministic inferred reading; it is not an exhaustive split set.
    pub syllables: Vec<String>,
    /// True only when the source supplied explicit syllable boundaries.
    pub reading_is_authoritative: bool,
    /// Non-negative, source-independent ranking weight.
    pub weight: i32,
}

impl DictionaryEntry {
    /// Creates one candidate row.
    pub fn new(text: impl Into<String>, code: impl Into<String>, weight: i32) -> Self {
        let text = text.into();
        let code = flatten_code(&code.into());
        let syllables = infer_legacy_reading(&text, &code);
        Self {
            text,
            code,
            syllables,
            reading_is_authoritative: false,
            weight,
        }
    }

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

fn infer_legacy_reading(text: &str, code: &str) -> Vec<String> {
    if code.is_empty() {
        return Vec::new();
    }
    let paths = yivacy_pinyin::split_pinyin_paths(code);
    let text_syllable_count = text.chars().count();
    paths
        .iter()
        .find(|path| path.len() == text_syllable_count)
        .cloned()
        .or_else(|| paths.into_iter().next())
        .unwrap_or_else(|| vec![code.to_owned()])
}

/// Decodes the current JSONL dictionary row format without constructing lookup indexes.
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
            None => DictionaryEntry::new(text, code, weight),
        };
        entries.push(entry);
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
    /// Pronunciation whose syllable path matched the spelling input.
    pub syllables: Vec<String>,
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
    /// Exact dictionary reading matched by the graph.
    pub syllables: Vec<String>,
    /// Keyboard and spelling corrections used by the input path.
    pub correction_edits: u8,
    /// Omission and terminal-partial penalties in Q16 units.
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
    matches: std::sync::Arc<[(PinyinCodeMatch, i32)]>,
    max_dependency_position: usize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct SpellingNode {
    children: BTreeMap<String, usize>,
    readings: BTreeSet<(String, Vec<String>)>,
    max_weight: i32,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct PinyinCodeNode {
    children: BTreeMap<u8, usize>,
    code: Option<String>,
    max_weight: i32,
}

impl MemoryDictionary {
    /// Builds a memory dictionary and merges duplicate `(pronunciation, text)` rows by maximum weight.
    pub fn new(entries: impl IntoIterator<Item = DictionaryEntry>) -> Self {
        let mut grouped: BTreeMap<String, BTreeMap<(Vec<String>, String), (i32, bool)>> =
            BTreeMap::new();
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
                let mut node_index = 0;
                spelling_index[0].max_weight = spelling_index[0].max_weight.max(max_weight);
                for syllable in syllables {
                    let next_index = if let Some(next_index) =
                        spelling_index[node_index].children.get(syllable).copied()
                    {
                        next_index
                    } else {
                        let next_index = spelling_index.len();
                        spelling_index.push(SpellingNode::default());
                        spelling_index[node_index]
                            .children
                            .insert(syllable.clone(), next_index);
                        next_index
                    };
                    node_index = next_index;
                    spelling_index[node_index].max_weight =
                        spelling_index[node_index].max_weight.max(max_weight);
                }
                spelling_index[node_index]
                    .readings
                    .insert((code.clone(), syllables.clone()));
            }
        }
        for codes in single_syllable_codes_by_initial.values_mut() {
            codes.sort();
            codes.dedup();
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

    fn reading_max_weight(&self, code: &str, syllables: &[String]) -> i32 {
        self.lookup_reading(code, syllables, 1)
            .next()
            .map_or(0, |entry| entry.weight)
    }

    /// Returns the total number of distinct `(code, reading, text)` dictionary rows.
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
        let mut matches = BTreeMap::<(String, Vec<String>), usize>::new();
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
                if omitted_letters > 0 {
                    for reading in &self.spelling_index[node_index].readings {
                        matches
                            .entry(reading.clone())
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

        let mut ranked: Vec<_> = matches
            .into_iter()
            .map(|((code, syllables), omitted_letters)| {
                let max_weight = self.reading_max_weight(&code, &syllables);
                (
                    SpellingCodeMatch {
                        code,
                        syllables,
                        omitted_letters,
                    },
                    max_weight,
                )
            })
            .collect();
        let order = |(left, left_weight): &(SpellingCodeMatch, i32),
                     (right, right_weight): &(SpellingCodeMatch, i32)| {
            right_weight
                .cmp(left_weight)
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
                cached_starts.push(self.search_pinyin_graph_start(
                    graph,
                    start,
                    max_edits,
                    max_states_per_start,
                    limit,
                    cancellation,
                )?);
            }
        }

        let mut ranked = Vec::new();
        for cached in &cached_starts {
            if is_cancelled(cancellation) {
                return None;
            }
            ranked.extend(cached.matches.iter().cloned());
        }
        let order = pinyin_code_match_order;
        if ranked.len() > limit {
            ranked.select_nth_unstable_by(limit, order);
            ranked.truncate(limit);
        }
        ranked.sort_unstable_by(order);
        let result = ranked.into_iter().map(|(matched, _)| matched).collect();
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
        graph: &PinyinGraph,
        start: usize,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<CachedPinyinStartMatches> {
        let mut pending = BinaryHeap::new();
        pending.push(Reverse((0i32, 0u8, start, 0usize)));
        let mut best_seen = BTreeMap::from([((start, 0usize), (0i32, 0u8))]);
        let mut scheduled_states = 1usize;
        let mut visited = 0usize;
        let mut max_dependency_position = start;
        let mut matches = BTreeMap::<(usize, String, Vec<String>, bool), (i32, u8)>::new();

        while let Some(Reverse((penalty, edits, position, node_index))) = pending.pop() {
            if is_cancelled(cancellation) {
                return None;
            }
            if best_seen
                .get(&(position, node_index))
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

            for (code, syllables) in &self.spelling_index[node_index].readings {
                matches
                    .entry((position, code.clone(), syllables.clone(), false))
                    .and_modify(|best| *best = (*best).min((penalty, edits)))
                    .or_insert((penalty, edits));
            }

            for edge in graph.matching_edges_from(position) {
                if is_cancelled(cancellation) {
                    return None;
                }
                let next_edits = edits.saturating_add(edge.correction_edits);
                if next_edits > max_edits {
                    continue;
                }
                let next_penalty = penalty.saturating_add(edge.match_penalty);
                let Some(syllable) = edge.syllable.as_deref() else {
                    for (code, syllables) in &self.spelling_index[node_index].readings {
                        matches
                            .entry((edge.end, code.clone(), syllables.clone(), false))
                            .and_modify(|best| *best = (*best).min((next_penalty, next_edits)))
                            .or_insert((next_penalty, next_edits));
                    }
                    schedule_graph_state(
                        &mut pending,
                        &mut best_seen,
                        &mut scheduled_states,
                        (edge.end, node_index),
                        next_penalty,
                        next_edits,
                        max_states_per_start,
                    );
                    continue;
                };

                let Some(next_node) = self.spelling_index[node_index]
                    .children
                    .get(syllable)
                    .copied()
                else {
                    continue;
                };

                if edge.is_partial {
                    for (code, syllables) in &self.spelling_index[next_node].readings {
                        matches
                            .entry((edge.end, code.clone(), syllables.clone(), true))
                            .and_modify(|best| *best = (*best).min((next_penalty, next_edits)))
                            .or_insert((next_penalty, next_edits));
                    }
                    continue;
                }
                schedule_graph_state(
                    &mut pending,
                    &mut best_seen,
                    &mut scheduled_states,
                    (edge.end, next_node),
                    next_penalty,
                    next_edits,
                    max_states_per_start,
                );
            }
        }

        let mut ranked: Vec<_> = matches
            .into_iter()
            .map(
                |((end, code, syllables, is_partial), (match_penalty, correction_edits))| {
                    let max_weight = self.reading_max_weight(&code, &syllables);
                    (
                        PinyinCodeMatch {
                            start,
                            end,
                            code,
                            syllables,
                            correction_edits,
                            match_penalty,
                            is_partial,
                        },
                        max_weight,
                    )
                },
            )
            .collect();
        // Every start uses the same total order as the global merge, so a
        // start's rows below its own top `limit` cannot enter the global top K.
        if ranked.len() > limit {
            ranked.select_nth_unstable_by(limit, pinyin_code_match_order);
            ranked.truncate(limit);
        }
        ranked.sort_unstable_by(pinyin_code_match_order);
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
                let weight = self.entries[code][0].weight;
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
            for child in node.children.values().copied() {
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
            .map(|Reverse((_, Reverse(code)))| code)
            .collect::<Vec<_>>();
        result.sort_by(|left, right| {
            self.entries[right][0]
                .weight
                .cmp(&self.entries[left][0].weight)
                .then_with(|| left.cmp(right))
        });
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
                if entry.reading_is_authoritative {
                    let syllables = serde_json::to_string(&entry.syllables)
                        .expect("a syllable sequence is valid JSON");
                    output.push_str(&format!(
                        "{{\"text\":{text},\"code\":{code},\"syllables\":{syllables},\"weight\":{}}}\n",
                        entry.weight
                    ));
                } else if entry.syllables.is_empty() {
                    output.push_str(&format!(
                        "{{\"text\":{text},\"code\":{code},\"syllables\":null,\"weight\":{}}}\n",
                        entry.weight
                    ));
                } else {
                    output.push_str(&format!(
                        "{{\"text\":{text},\"code\":{code},\"weight\":{}}}\n",
                        entry.weight
                    ));
                }
            }
        }
        output
    }

    /// Decodes the minimal JSONL fixture format without silently accepting malformed rows.
    pub fn from_jsonl(contents: &str) -> Result<Self, YivacyError> {
        Ok(Self::new(decode_jsonl_entries(contents)?))
    }
}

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

fn schedule_graph_state(
    pending: &mut BinaryHeap<Reverse<(i32, u8, usize, usize)>>,
    best_seen: &mut BTreeMap<(usize, usize), (i32, u8)>,
    scheduled_states: &mut usize,
    state: (usize, usize),
    match_penalty: i32,
    edits: u8,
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
    pending.push(Reverse((match_penalty, edits, state.0, state.1)));
}

/// The product ships without default dictionary rows; users load verified YVP
/// packs through the settings page or the CLI import workflow.
pub fn built_in_entries() -> MemoryDictionary {
    MemoryDictionary::new([])
}

#[cfg(test)]
mod tests;
