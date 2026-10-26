//! Full-Pinyin parsing, segmentation, and correction primitives.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::LazyLock;
use yivacy_rules::AbbreviationConfig;
pub use yivacy_rules::EngineParameters;

use yivacy_rules::{
    pinyin::{AbbreviationRule, UvAliasRule},
    ENGINE_RULES,
};

pub use yivacy_rules::decoder::SPELLING_ABBREVIATION_PENALTY_Q16;

/// Maximum number of letters in one built-in pinyin syllable.
pub const MAX_PINYIN_SYLLABLE_LENGTH: usize = ENGINE_RULES.pinyin.max_syllable_length;

/// Maximum adjacent-key corrections accepted by the engine.
pub const MAX_CORRECTION_EDITS: u8 = ENGINE_RULES.pinyin.max_correction_edits;

/// Returns whether a complete dictionary spelling is erased from pinyin lookup.
#[doc(hidden)]
pub fn is_erased_spelling(spelling: &str) -> bool {
    ENGINE_RULES.pinyin.erased_spellings.contains(&spelling)
}

/// Compiled runtime spelling rules shared by a dictionary and its queries.
#[derive(Clone, Debug, PartialEq)]
pub struct SpellingRules {
    pub parameters: Arc<EngineParameters>,
    abbreviations: BTreeMap<String, Vec<String>>,
}
impl SpellingRules {
    pub fn new(parameters: Arc<EngineParameters>) -> Self {
        let mut abbreviations = BTreeMap::<String, Vec<String>>::new();
        for syllable in ENGINE_RULES.pinyin.syllables.iter().copied() {
            Self::visit_prefixes(&parameters.pinyin.abbreviations, syllable, |length| {
                abbreviations
                    .entry(syllable[..length].into())
                    .or_default()
                    .push(syllable.into());
            });
        }
        for targets in abbreviations.values_mut() {
            targets.sort();
            targets.dedup();
        }
        Self {
            parameters,
            abbreviations,
        }
    }
    fn visit_prefixes(rules: &[AbbreviationConfig], syllable: &str, mut visit: impl FnMut(usize)) {
        for rule in rules {
            match rule {
                AbbreviationConfig::FirstLetter if syllable.len() > 1 => visit(1),
                AbbreviationConfig::InitialPrefixes { prefixes } => {
                    for prefix in prefixes {
                        if syllable.len() > prefix.len() && syllable.starts_with(prefix) {
                            visit(prefix.len());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    pub fn for_each_abbreviation_prefix(&self, syllable: &str, visit: impl FnMut(usize)) {
        Self::visit_prefixes(&self.parameters.pinyin.abbreviations, syllable, visit)
    }
}
pub fn default_spelling_rules() -> Arc<SpellingRules> {
    static DEFAULT: LazyLock<Arc<SpellingRules>> =
        LazyLock::new(|| Arc::new(SpellingRules::new(Arc::new(EngineParameters::default()))));
    Arc::clone(&DEFAULT)
}

/// One legal full, abbreviated, partial, or apostrophe-boundary graph edge.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinyinGraphEdge {
    /// Inclusive input offset in Unicode scalar values.
    pub start: usize,
    /// Exclusive input offset in Unicode scalar values.
    pub end: usize,
    /// Canonical target syllable; `None` marks a hard apostrophe boundary.
    pub syllable: Option<String>,
    /// Number of spelling corrections used to produce this syllable.
    pub correction_edits: u8,
    /// Number of syllables whose spelling was corrected.
    pub correction_syllables: u8,
    /// Fixed abbreviation cost or terminal-prefix completion cost in Q16 units.
    pub match_penalty: i32,
    /// True only for a strict syllable prefix at the end of the input.
    pub is_partial: bool,
}

/// One match of a supplied syllable sequence against a pinyin graph.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinyinGraphMatch {
    /// Inclusive input offset in Unicode scalar values.
    pub start: usize,
    /// Exclusive input offset in Unicode scalar values.
    pub end: usize,
    /// Number of spelling corrections used by the match.
    pub correction_edits: u8,
    /// Number of syllables whose spelling was corrected.
    pub correction_syllables: u8,
    /// Fixed abbreviation cost or terminal-prefix completion cost in Q16 units.
    pub match_penalty: i32,
    /// True when the final reading syllable was matched by a strict prefix.
    pub is_partial: bool,
}

/// All legal bounded pinyin paths through one input string.
#[derive(Clone, Debug, PartialEq)]
pub struct PinyinGraph {
    rules: Arc<SpellingRules>,
    input: String,
    max_correction_edits: u8,
    input_len: usize,
    edges_by_start: Vec<Arc<[PinyinGraphEdge]>>,
    abbreviation_edges_by_start: Vec<Arc<[PinyinGraphEdge]>>,
}

impl PinyinGraph {
    /// Builds every legal syllable path, preserving apostrophes as hard boundaries.
    pub fn new(code: &str, max_correction_edits: u8) -> Self {
        Self::new_incremental(code, max_correction_edits, None)
    }

    /// Builds a graph while sharing per-start edges outside the changed suffix.
    ///
    /// An input edit can affect edges from positions up to one maximum syllable
    /// length before the common prefix, and it can change which edges are
    /// terminal partials. Those starts are rebuilt against the new input.
    pub fn new_incremental(code: &str, max_correction_edits: u8, previous: Option<&Self>) -> Self {
        Self::new_incremental_with_rules(
            code,
            max_correction_edits,
            previous,
            default_spelling_rules(),
        )
    }

    pub fn parameters(&self) -> &EngineParameters {
        &self.rules.parameters
    }

    pub fn new_incremental_with_rules(
        code: &str,
        max_correction_edits: u8,
        previous: Option<&Self>,
        rules: Arc<SpellingRules>,
    ) -> Self {
        let previous = previous.filter(|old| Arc::ptr_eq(&old.rules, &rules));
        let chars: Vec<char> = code.chars().collect();
        let common_prefix = previous
            .filter(|old| old.max_correction_edits == max_correction_edits)
            .map_or(0, |old| {
                old.input
                    .chars()
                    .zip(chars.iter().copied())
                    .take_while(|(left, right)| left == right)
                    .count()
            });
        let reusable_starts = if previous.is_some_and(|old| {
            old.max_correction_edits == max_correction_edits
                && max_correction_edits <= rules.parameters.pinyin.correction_edit_limit
        }) {
            common_prefix.saturating_sub(ENGINE_RULES.pinyin.max_syllable_length)
        } else {
            0
        };
        let valid_correction_setting =
            max_correction_edits <= rules.parameters.pinyin.correction_edit_limit;
        let mut edges_by_start = Vec::with_capacity(chars.len() + 1);
        let mut abbreviation_edges_by_start = Vec::with_capacity(chars.len() + 1);
        for start in 0..chars.len() {
            if start < reusable_starts {
                if let Some(old) = previous {
                    edges_by_start.push(Arc::clone(&old.edges_by_start[start]));
                    abbreviation_edges_by_start
                        .push(Arc::clone(&old.abbreviation_edges_by_start[start]));
                    continue;
                }
            }
            let (edges, abbreviation_edges) = if valid_correction_setting {
                build_graph_edges_for_start(&chars, start, max_correction_edits, &rules)
            } else {
                (Vec::new(), Vec::new())
            };
            edges_by_start.push(Arc::from(edges));
            abbreviation_edges_by_start.push(Arc::from(abbreviation_edges));
        }
        edges_by_start.push(Arc::from([]));
        abbreviation_edges_by_start.push(Arc::from([]));
        Self {
            rules,
            input: code.to_owned(),
            max_correction_edits,
            input_len: chars.len(),
            edges_by_start,
            abbreviation_edges_by_start,
        }
    }

    /// Original input used to construct this graph.
    pub fn input(&self) -> &str {
        &self.input
    }

    /// Correction depth used to build the graph.
    pub fn max_correction_edits(&self) -> u8 {
        self.max_correction_edits
    }

    /// Input length in Unicode scalar offsets.
    pub fn input_len(&self) -> usize {
        self.input_len
    }

    /// Outgoing syllable and boundary edges from one input position.
    pub fn edges_from(&self, position: usize) -> &[PinyinGraphEdge] {
        self.edges_by_start
            .get(position)
            .map(AsRef::as_ref)
            .unwrap_or(&[])
    }

    /// Outgoing full, abbreviation, partial, and apostrophe-boundary edges.
    ///
    /// [`Self::edges_from`] keeps its original full-spelling contract for
    /// callers that inspect ordinary syllabification. Dictionary matching uses
    /// this combined view to recognize configured initials.
    pub fn matching_edges_from(&self, position: usize) -> impl Iterator<Item = &PinyinGraphEdge> {
        self.edges_from(position).iter().chain(
            self.abbreviation_edges_by_start
                .get(position)
                .into_iter()
                .flat_map(|edges| edges.iter()),
        )
    }

    /// Matches one canonical syllable sequence against this graph.
    ///
    /// Full spellings and configured initials may match any syllable. A strict
    /// partial spelling is accepted only for the final reading syllable and only
    /// when it reaches the end of the input.
    pub fn matches_reading(
        &self,
        reading: &[String],
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
    ) -> Vec<PinyinGraphMatch> {
        if reading.is_empty()
            || self.input_len == 0
            || max_edits > self.rules.parameters.pinyin.correction_edit_limit
            || max_states_per_start == 0
            || limit == 0
        {
            return Vec::new();
        }

        let mut matches = BTreeMap::<(usize, usize, bool), (i32, u8, u8)>::new();
        let mut pending = std::collections::BinaryHeap::new();
        let mut best_seen = HashMap::new();
        for start in 0..self.input_len {
            let has_viable_first_edge = self.matching_edges_from(start).any(|edge| {
                if edge.correction_edits > max_edits {
                    return false;
                }
                let Some(syllable) = edge.syllable.as_deref() else {
                    return true;
                };
                syllable == reading[0]
                    && (!edge.is_partial || (reading.len() == 1 && edge.end == self.input_len))
            });
            if !has_viable_first_edge {
                continue;
            }

            pending.clear();
            pending.push(std::cmp::Reverse((0i32, 0u8, 0u8, start, 0usize)));
            best_seen.clear();
            best_seen.insert((start, 0usize, 0u8), (0i32, 0u8));
            let mut scheduled = 1usize;
            let mut visited = 0usize;

            while let Some(std::cmp::Reverse((
                penalty,
                edits,
                corrected_syllables,
                position,
                reading_index,
            ))) = pending.pop()
            {
                if best_seen
                    .get(&(position, reading_index, corrected_syllables))
                    .is_some_and(|best| *best < (penalty, edits))
                {
                    continue;
                }
                if visited >= max_states_per_start {
                    break;
                }
                visited += 1;

                if reading_index == reading.len() {
                    matches
                        .entry((start, position, false))
                        .and_modify(|best| {
                            *best = (*best).min((penalty, edits, corrected_syllables))
                        })
                        .or_insert((penalty, edits, corrected_syllables));
                }

                for edge in self.matching_edges_from(position) {
                    let next_edits = edits.saturating_add(edge.correction_edits);
                    let next_corrected_syllables =
                        corrected_syllables.saturating_add(edge.correction_syllables);
                    if next_edits > max_edits {
                        continue;
                    }
                    let next_penalty = penalty.saturating_add(edge.match_penalty);
                    let Some(syllable) = edge.syllable.as_deref() else {
                        if reading_index == reading.len() {
                            matches
                                .entry((start, edge.end, false))
                                .and_modify(|best| {
                                    *best = (*best).min((
                                        next_penalty,
                                        next_edits,
                                        next_corrected_syllables,
                                    ))
                                })
                                .or_insert((next_penalty, next_edits, next_corrected_syllables));
                        }
                        schedule_reading_state(
                            &mut pending,
                            &mut best_seen,
                            &mut scheduled,
                            (edge.end, reading_index, next_corrected_syllables),
                            next_penalty,
                            next_edits,
                            max_states_per_start,
                        );
                        continue;
                    };

                    if reading_index == reading.len() || reading[reading_index] != syllable {
                        continue;
                    }
                    if edge.is_partial {
                        if reading_index + 1 == reading.len() && edge.end == self.input_len {
                            matches
                                .entry((start, edge.end, true))
                                .and_modify(|best| {
                                    *best = (*best).min((
                                        next_penalty,
                                        next_edits,
                                        next_corrected_syllables,
                                    ))
                                })
                                .or_insert((next_penalty, next_edits, next_corrected_syllables));
                        }
                        continue;
                    }
                    schedule_reading_state(
                        &mut pending,
                        &mut best_seen,
                        &mut scheduled,
                        (edge.end, reading_index + 1, next_corrected_syllables),
                        next_penalty,
                        next_edits,
                        max_states_per_start,
                    );
                }
            }
        }

        let mut result: Vec<_> = matches
            .into_iter()
            .map(
                |(
                    (start, end, is_partial),
                    (match_penalty, correction_edits, correction_syllables),
                )| PinyinGraphMatch {
                    start,
                    end,
                    correction_edits,
                    correction_syllables,
                    match_penalty,
                    is_partial,
                },
            )
            .collect();
        result.sort_by(|left, right| {
            left.match_penalty
                .cmp(&right.match_penalty)
                .then_with(|| left.correction_edits.cmp(&right.correction_edits))
                .then_with(|| right.end.cmp(&left.end))
                .then_with(|| left.start.cmp(&right.start))
                .then_with(|| left.is_partial.cmp(&right.is_partial))
        });
        result.truncate(limit);
        result
    }

    /// Matches a reading and keeps at most `per_start` matches for each start.
    ///
    /// Unlike [`Self::matches_reading`], where `limit` caps the total number of
    /// matches, this keeps the best matches per start so an earlier occurrence
    /// of the same reading cannot be displaced by later occurrences.
    pub fn matches_reading_covering_starts(
        &self,
        reading: &[String],
        max_edits: u8,
        max_states_per_start: usize,
        per_start: usize,
    ) -> Vec<PinyinGraphMatch> {
        if per_start == 0 {
            return Vec::new();
        }
        let mut matches =
            self.matches_reading(reading, max_edits, max_states_per_start, usize::MAX);
        let mut counts = HashMap::<usize, usize>::new();
        matches.retain(|matched| {
            let count = counts.entry(matched.start).or_insert(0);
            if *count >= per_start {
                return false;
            }
            *count += 1;
            true
        });
        matches
    }
}

fn build_graph_edges_for_start(
    chars: &[char],
    start: usize,
    max_correction_edits: u8,
    rules: &SpellingRules,
) -> (Vec<PinyinGraphEdge>, Vec<PinyinGraphEdge>) {
    let mut edges = Vec::new();
    let mut abbreviation_edges = Vec::new();
    if chars[start] == ENGINE_RULES.pinyin.syllable_separator {
        edges.push(PinyinGraphEdge {
            start,
            end: start + 1,
            syllable: None,
            correction_edits: 0,
            correction_syllables: 0,
            match_penalty: 0,
            is_partial: false,
        });
        return (edges, abbreviation_edges);
    }
    if !chars[start].is_ascii_lowercase() {
        return (edges, abbreviation_edges);
    }

    let mut end = start;
    let mut typed = String::new();
    while end < chars.len()
        && chars[end].is_ascii_lowercase()
        && end - start < ENGINE_RULES.pinyin.max_syllable_length
    {
        typed.push(chars[end]);
        end += 1;
        let variants = build_syllable_variants_with_rules(&typed, max_correction_edits, rules);
        for (variant, correction_edits) in variants {
            let variant = canonicalize_code(&variant);
            if PINYIN_SYLLABLES.contains(variant.as_str()) {
                edges.push(PinyinGraphEdge {
                    start,
                    end,
                    syllable: Some(variant.clone()),
                    correction_edits,
                    correction_syllables: u8::from(correction_edits > 0),
                    match_penalty: 0,
                    is_partial: false,
                });
            }

            if let Some(targets) = rules.abbreviations.get(&variant) {
                for target in targets {
                    abbreviation_edges.push(PinyinGraphEdge {
                        start,
                        end,
                        syllable: Some(target.clone()),
                        correction_edits,
                        correction_syllables: u8::from(correction_edits > 0),
                        match_penalty: rules.parameters.ranking.spelling_abbreviation_penalty_q16,
                        is_partial: false,
                    });
                }
            }

            if end == chars.len() {
                if let Some(targets) = PINYIN_STRICT_PREFIXES.get(&variant) {
                    for target in targets {
                        edges.push(PinyinGraphEdge {
                            start,
                            end,
                            syllable: Some(target.clone()),
                            correction_edits,
                            correction_syllables: u8::from(correction_edits > 0),
                            match_penalty: (target.len().saturating_sub(variant.len()) as i32)
                                .saturating_mul(
                                    rules.parameters.ranking.spelling_omission_penalty_q16,
                                )
                                .saturating_add(
                                    rules.parameters.ranking.partial_prefix_penalty_q16,
                                ),
                            is_partial: true,
                        });
                    }
                }
            }
        }
    }
    edges.sort_by(|left, right| {
        left.end
            .cmp(&right.end)
            .then_with(|| left.correction_edits.cmp(&right.correction_edits))
            .then_with(|| left.match_penalty.cmp(&right.match_penalty))
            .then_with(|| left.is_partial.cmp(&right.is_partial))
            .then_with(|| left.syllable.cmp(&right.syllable))
    });
    edges.dedup();
    abbreviation_edges.sort_by(|left, right| {
        left.end
            .cmp(&right.end)
            .then_with(|| left.correction_edits.cmp(&right.correction_edits))
            .then_with(|| left.match_penalty.cmp(&right.match_penalty))
            .then_with(|| left.syllable.cmp(&right.syllable))
    });
    abbreviation_edges.dedup();
    (edges, abbreviation_edges)
}

fn schedule_reading_state(
    pending: &mut std::collections::BinaryHeap<std::cmp::Reverse<(i32, u8, u8, usize, usize)>>,
    best_seen: &mut HashMap<(usize, usize, u8), (i32, u8)>,
    scheduled: &mut usize,
    state: (usize, usize, u8),
    penalty: i32,
    edits: u8,
    max_states: usize,
) {
    let score = (penalty, edits);
    if let Some(best) = best_seen.get_mut(&state) {
        if *best <= score {
            return;
        }
        *best = score;
    } else {
        if *scheduled >= max_states {
            return;
        }
        best_seen.insert(state, score);
        *scheduled += 1;
    }
    pending.push(std::cmp::Reverse((
        penalty, edits, state.2, state.0, state.1,
    )));
}

fn build_syllable_variants_with_rules(
    typed: &str,
    max_edits: u8,
    rules: &SpellingRules,
) -> Vec<(String, u8)> {
    let mut best_edits = BTreeMap::from([(typed.to_owned(), 0)]);
    let mut pending = VecDeque::from([(typed.to_owned(), 0)]);

    while let Some((spelling, edits)) = pending.pop_front() {
        if best_edits.get(&spelling).is_some_and(|best| *best < edits) || edits >= max_edits {
            continue;
        }

        let bytes = spelling.as_bytes();
        for position in 1..bytes.len() {
            if bytes[position - 1] == bytes[position]
                && rules
                    .parameters
                    .pinyin
                    .deduplicate_letters
                    .as_bytes()
                    .contains(&bytes[position])
            {
                let mut candidate = bytes.to_vec();
                candidate.remove(position);
                let candidate = String::from_utf8(candidate)
                    .expect("doubling correction preserves ASCII pinyin");
                enqueue_spelling_variant(candidate, edits + 1, &mut best_edits, &mut pending);
            }
        }
        for position in 0..bytes.len() {
            let (neighbors, neighbor_count) =
                qwerty_row_neighbors_with_rules(bytes[position], rules);
            for neighbor in neighbors.into_iter().take(neighbor_count) {
                let mut candidate = bytes.to_vec();
                candidate[position] = neighbor;
                let candidate = String::from_utf8(candidate)
                    .expect("keyboard substitutions preserve ASCII pinyin");
                enqueue_spelling_variant(candidate, edits + 1, &mut best_edits, &mut pending);
            }
        }

        let initial = pinyin_initial(&spelling);
        let body = &spelling[initial.len()..];
        let mut derived = Vec::new();
        for rule in &rules.parameters.pinyin.final_spelling_derivations {
            if !rule.initials.iter().any(|value| value == initial) {
                continue;
            }
            for misspelling in &rule.misspellings {
                if body == misspelling {
                    derived.push(format!("{initial}{}", rule.canonical_suffix));
                }
            }
        }

        for rule in &rules.parameters.pinyin.initial_spelling_derivations {
            let Some(final_part) = spelling.strip_prefix(rule.typed_initial.as_str()) else {
                continue;
            };
            if rule.finals.iter().any(|value| value == final_part) {
                derived.push(format!("{}{final_part}", rule.canonical_initial));
            }
        }

        for rule in &rules.parameters.pinyin.missing_vowel_derivations {
            if initial.len() != 1
                || !rule.initials.contains(initial)
                || body != rule.misspelled_final
            {
                continue;
            }
            derived.extend(
                rule.canonical_finals
                    .iter()
                    .map(|final_part| format!("{initial}{final_part}")),
            );
        }

        for candidate in derived {
            enqueue_spelling_variant(candidate, edits + 1, &mut best_edits, &mut pending);
        }
    }

    best_edits.into_iter().collect()
}

fn enqueue_spelling_variant(
    spelling: String,
    edits: u8,
    best_edits: &mut BTreeMap<String, u8>,
    pending: &mut VecDeque<(String, u8)>,
) {
    if best_edits.get(&spelling).is_some_and(|best| *best <= edits) {
        return;
    }
    best_edits.insert(spelling.clone(), edits);
    pending.push_back((spelling, edits));
}

fn pinyin_initial(spelling: &str) -> &'static str {
    ENGINE_RULES
        .pinyin
        .initials
        .iter()
        .copied()
        .find(|initial| spelling.starts_with(initial))
        .unwrap_or("")
}

fn qwerty_row_neighbors_with_rules(byte: u8, rules: &SpellingRules) -> ([u8; 2], usize) {
    for row in &rules.parameters.pinyin.keyboard_rows {
        let row = row.as_bytes();
        if let Some(index) = row.iter().position(|key| *key == byte) {
            let left = index.checked_sub(1).map(|neighbor| row[neighbor]);
            let right = row.get(index + 1).copied();
            let mut neighbors = [0; 2];
            let mut count = 0;
            if let Some(left) = left {
                neighbors[count] = left;
                count += 1;
            }
            if let Some(right) = right {
                neighbors[count] = right;
                count += 1;
            }
            return (neighbors, count);
        }
    }
    ([0; 2], 0)
}

/// Input code length cap, in Unicode scalar values.
pub const MAX_CODE_LENGTH: usize = ENGINE_RULES.pinyin.max_code_length;

/// Normalizes ASCII letters while leaving fallback text unchanged.
pub fn normalize_code_char(ch: char) -> char {
    if ch.is_ascii_alphabetic() {
        ch.to_ascii_lowercase()
    } else {
        ch
    }
}

/// Returns whether a scalar belongs to full-Pinyin input.
pub fn contains_code_char(ch: char) -> bool {
    let ch = normalize_code_char(ch);
    ch.is_ascii_lowercase() || ch == ENGINE_RULES.pinyin.syllable_separator
}

/// Splits one normalized full-Pinyin code into its longest valid syllable path.
pub fn split_pinyin(code: &str) -> Option<Vec<String>> {
    if code.is_empty() || !code.chars().all(|ch| ch.is_ascii_lowercase()) {
        return None;
    }
    let mut memo = vec![None; code.len() + 1];
    split_from(code, 0, &mut memo)
}

/// Enumerates bounded valid syllable paths for an unseparated dictionary code.
///
/// The longest-syllable path is considered first. Ambiguous offsets retain up to
/// 256 distinct prefixes so abbreviation lookup can index common alternate splits
/// without allowing highly ambiguous codes to grow the index without bound.
#[doc(hidden)]
pub fn split_pinyin_paths(code: &str) -> Vec<Vec<String>> {
    if code.is_empty()
        || code.len() > MAX_CODE_LENGTH
        || !code.bytes().all(|byte| byte.is_ascii_lowercase())
    {
        return Vec::new();
    }

    let mut paths_by_offset = vec![Vec::<Vec<String>>::new(); code.len() + 1];
    paths_by_offset[0].push(Vec::new());
    for offset in 0..code.len() {
        if paths_by_offset[offset].is_empty() {
            continue;
        }
        let paths = std::mem::take(&mut paths_by_offset[offset]);
        let max_end = (offset + ENGINE_RULES.pinyin.max_syllable_length).min(code.len());
        for end in (offset + 1..=max_end).rev() {
            let syllable = &code[offset..end];
            if !PINYIN_SYLLABLES.contains(syllable) {
                continue;
            }
            for path in &paths {
                if paths_by_offset[end].len() >= ENGINE_RULES.pinyin.max_split_paths_per_offset {
                    break;
                }
                let mut next = path.clone();
                next.push(syllable.to_owned());
                paths_by_offset[end].push(next);
            }
        }
    }
    std::mem::take(&mut paths_by_offset[code.len()])
}

/// Normalizes supported legacy spellings to the dictionary's canonical codes.
/// The supported u/v aliases are normalized within each syllable, without
/// crossing explicit apostrophe boundaries.
pub fn canonicalize_code(code: &str) -> String {
    rewrite_pinyin_aliases(code, false).0
}

/// Removes whitespace and apostrophe boundaries and lowercases ASCII letters.
pub fn strip_code_separators(code: &str) -> String {
    code.chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '\'')
        .map(normalize_code_char)
        .collect()
}

/// Flattens a source spelling into the dictionary's canonical code.
pub fn flatten_code(code: &str) -> String {
    canonicalize_code(&strip_code_separators(code))
}

/// Infers one deterministic reading for an unseparated source code.
///
/// The path whose syllable count matches the text length is preferred.
pub fn infer_reading(text: &str, code: &str) -> Option<Vec<String>> {
    if is_pinyin_syllable(code) {
        return Some(vec![code.to_owned()]);
    }
    let paths = split_pinyin_paths(code);
    paths
        .iter()
        .find(|path| path.len() == text.chars().count())
        .cloned()
        .or_else(|| paths.into_iter().next())
}

/// Returns the alternate u/v spelling for a code that uses a supported alias.
pub fn legacy_alias_code(code: &str) -> Option<String> {
    let (legacy, changed) = rewrite_pinyin_aliases(code, true);
    changed.then_some(legacy)
}

fn rewrite_pinyin_aliases(code: &str, to_alias: bool) -> (String, bool) {
    let chars: Vec<char> = code.chars().collect();
    let mut rewritten = String::with_capacity(code.len());
    let mut changed = false;
    let mut index = 0;
    while index < chars.len() {
        let initial = chars[index];
        let next = chars.get(index + 1).copied();

        let matching_rule = ENGINE_RULES.pinyin.uv_aliases.iter().find(|rule| {
            let (source_vowel, _) = alias_vowels(rule, to_alias);
            let suffix_length = rule.final_suffix.chars().count();
            let suffix_end = index + 2 + suffix_length;
            rule.initials.contains(initial)
                && next == Some(source_vowel)
                && chars
                    .get(index + 2..suffix_end)
                    .is_some_and(|suffix| suffix.iter().copied().eq(rule.final_suffix.chars()))
        });
        if let (Some(current), Some(rule)) = (next, matching_rule) {
            let (_, replacement) = alias_vowels(rule, to_alias);
            rewritten.push(initial);
            rewritten.push(replacement);
            let suffix_length = rule.final_suffix.chars().count();
            rewritten.extend(chars[index + 2..index + 2 + suffix_length].iter());
            changed |= current != replacement;
            index += 2 + suffix_length;
            continue;
        }

        rewritten.push(initial);
        index += 1;
    }
    (rewritten, changed)
}

fn alias_vowels(rule: &UvAliasRule, to_alias: bool) -> (char, char) {
    if to_alias {
        (rule.canonical_vowel, rule.legacy_vowel)
    } else {
        (rule.legacy_vowel, rule.canonical_vowel)
    }
}

/// Returns whether a valid full syllable has exactly one written vowel final.
pub fn is_single_vowel_syllable(syllable: &str) -> bool {
    if !PINYIN_SYLLABLES.contains(syllable) {
        return false;
    }
    let final_part = ENGINE_RULES
        .pinyin
        .single_vowel_initials
        .iter()
        .find_map(|initial| syllable.strip_prefix(initial))
        .unwrap_or(syllable);
    ENGINE_RULES
        .pinyin
        .single_vowel_finals
        .contains(&final_part)
}

/// Returns whether the input has a complete path containing multiple syllables.
pub fn has_multi_syllable_path(code: &str) -> bool {
    if code.is_empty() {
        return false;
    }
    let graph = PinyinGraph::new(code, 0);
    let mut reachable = vec![[false; 3]; graph.input_len() + 1];
    reachable[0][0] = true;
    for position in 0..graph.input_len() {
        for edge in graph.edges_from(position) {
            let increment = usize::from(edge.syllable.is_some());
            for syllable_count in 0..3 {
                if reachable[position][syllable_count] {
                    let next_count = (syllable_count + increment).min(2);
                    reachable[edge.end][next_count] = true;
                }
            }
        }
    }
    reachable[graph.input_len()][2]
}

/// Visits input-prefix lengths accepted by the built-in abbreviation rules for one syllable.
#[doc(hidden)]
pub fn for_each_abbreviation_prefix(syllable: &str, mut visit: impl FnMut(usize)) {
    if !syllable.is_ascii() {
        return;
    }
    for rule in ENGINE_RULES.pinyin.abbreviations {
        match rule {
            AbbreviationRule::FirstLetter if syllable.len() > 1 => visit(1),
            AbbreviationRule::InitialPrefixes(prefixes) => {
                for prefix in *prefixes {
                    if syllable.len() > prefix.len() && syllable.starts_with(prefix) {
                        visit(prefix.len());
                    }
                }
            }
            _ => {}
        }
    }
}

static PINYIN_SYLLABLES: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| ENGINE_RULES.pinyin.syllables.iter().copied().collect());

static PINYIN_STRICT_PREFIXES: LazyLock<BTreeMap<String, Vec<String>>> = LazyLock::new(|| {
    let mut prefixes = BTreeMap::<String, Vec<String>>::new();
    for syllable in ENGINE_RULES.pinyin.syllables.iter().copied() {
        for length in 1..syllable.len() {
            prefixes
                .entry(syllable[..length].to_owned())
                .or_default()
                .push(syllable.to_owned());
        }
    }
    for targets in prefixes.values_mut() {
        targets.sort();
        targets.dedup();
    }
    prefixes
});

/// Returns whether `syllable` is one complete canonical full-Pinyin syllable.
pub fn is_pinyin_syllable(syllable: &str) -> bool {
    PINYIN_SYLLABLES.contains(syllable)
}

fn split_from(
    code: &str,
    offset: usize,
    memo: &mut [Option<Option<Vec<String>>>],
) -> Option<Vec<String>> {
    if offset == code.len() {
        return Some(Vec::new());
    }
    if let Some(result) = &memo[offset] {
        return result.clone();
    }
    let mut best = None;
    let max_end = (offset + ENGINE_RULES.pinyin.max_syllable_length).min(code.len());
    for end in (offset + 1..=max_end).rev() {
        let syllable = &code[offset..end];
        if !PINYIN_SYLLABLES.contains(syllable) {
            continue;
        }
        let Some(mut rest) = split_from(code, end, memo) else {
            continue;
        };
        let mut result = vec![syllable.to_owned()];
        result.append(&mut rest);
        best = Some(result);
        break;
    }
    memo[offset] = Some(best.clone());
    best
}

#[cfg(test)]
mod tests;
