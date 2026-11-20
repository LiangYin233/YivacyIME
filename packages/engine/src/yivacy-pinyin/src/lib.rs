//! Full-Pinyin parsing, segmentation, and correction primitives.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::LazyLock;
use yivacy_rules::{
    AbbreviationConfig, EngineParameters, FinalDerivationConfig, InitialDerivationConfig,
    MissingVowelConfig, PinyinParameters, PINYIN_RULES,
};

/// Maximum number of letters in one built-in pinyin syllable.
pub const MAX_PINYIN_SYLLABLE_LENGTH: usize = PINYIN_RULES.max_syllable_length;

/// Returns whether a complete dictionary spelling is erased from pinyin lookup.
#[doc(hidden)]
pub fn is_erased_spelling(spelling: &str) -> bool {
    PINYIN_RULES.erased_spellings.contains(&spelling)
}

const LENGTH_CHANGING_CORRECTION_PENALTY_Q16: i32 = 32_768;
const CROSS_ROW_NEIGHBOR_PENALTY_Q16: i32 = 20_480;

/// Compiled runtime spelling rules consumed by pinyin graphs and dictionary queries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpellingRules {
    correction_edit_limit: u8,
    max_sentence_correction_edits: u8,
    abbreviation_configs: Vec<AbbreviationConfig>,
    keyboard_rows: Vec<String>,
    deduplicate_letters: String,
    final_spelling_derivations: Vec<FinalDerivationConfig>,
    initial_spelling_derivations: Vec<InitialDerivationConfig>,
    missing_vowel_derivations: Vec<MissingVowelConfig>,
    spelling_abbreviation_penalty_q16: i32,
    spelling_omission_penalty_q16: i32,
    partial_prefix_penalty_q16: i32,
    abbreviations: BTreeMap<String, Vec<String>>,
    one_edit_variants: HashMap<String, Vec<(String, i32)>>,
}
impl SpellingRules {
    pub fn new(parameters: &EngineParameters) -> Self {
        let mut abbreviations = BTreeMap::<String, Vec<String>>::new();
        for syllable in PINYIN_RULES.syllables.iter().copied() {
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
        let one_edit_variants = build_one_edit_table(parameters, &abbreviations);
        Self {
            correction_edit_limit: parameters.pinyin.correction_edit_limit,
            max_sentence_correction_edits: parameters.pinyin.max_sentence_correction_edits,
            abbreviation_configs: parameters.pinyin.abbreviations.clone(),
            keyboard_rows: parameters.pinyin.keyboard_rows.clone(),
            deduplicate_letters: parameters.pinyin.deduplicate_letters.clone(),
            final_spelling_derivations: parameters.pinyin.final_spelling_derivations.clone(),
            initial_spelling_derivations: parameters.pinyin.initial_spelling_derivations.clone(),
            missing_vowel_derivations: parameters.pinyin.missing_vowel_derivations.clone(),
            spelling_abbreviation_penalty_q16: parameters.ranking.spelling_abbreviation_penalty_q16,
            spelling_omission_penalty_q16: parameters.ranking.spelling_omission_penalty_q16,
            partial_prefix_penalty_q16: parameters.ranking.partial_prefix_penalty_q16,
            abbreviations,
            one_edit_variants,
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
    pub fn correction_edit_limit(&self) -> u8 {
        self.correction_edit_limit
    }
    pub fn max_sentence_correction_edits(&self) -> u8 {
        self.max_sentence_correction_edits
    }
    pub fn effective_max_correction_edits(&self) -> u8 {
        self.max_sentence_correction_edits
            .max(self.correction_edit_limit)
    }
    pub fn spelling_abbreviation_penalty_q16(&self) -> i32 {
        self.spelling_abbreviation_penalty_q16
    }
    pub fn spelling_omission_penalty_q16(&self) -> i32 {
        self.spelling_omission_penalty_q16
    }
    pub fn partial_prefix_penalty_q16(&self) -> i32 {
        self.partial_prefix_penalty_q16
    }
    pub fn for_each_abbreviation_prefix(&self, syllable: &str, visit: impl FnMut(usize)) {
        Self::visit_prefixes(&self.abbreviation_configs, syllable, visit)
    }
}
impl Default for SpellingRules {
    fn default() -> Self {
        Self::new(&EngineParameters::default())
    }
}
pub fn default_spelling_rules() -> Arc<SpellingRules> {
    static DEFAULT: LazyLock<Arc<SpellingRules>> =
        LazyLock::new(|| Arc::new(SpellingRules::default()));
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

impl PinyinGraphEdge {
    fn new(
        start: usize,
        end: usize,
        syllable: Option<String>,
        correction_edits: u8,
        match_penalty: i32,
        is_partial: bool,
    ) -> Self {
        Self {
            start,
            end,
            syllable,
            correction_edits,
            correction_syllables: u8::from(correction_edits > 0),
            match_penalty,
            is_partial,
        }
    }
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
    input_chars: Box<[char]>,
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

    pub fn rules(&self) -> &Arc<SpellingRules> {
        &self.rules
    }

    pub fn new_incremental_with_rules(
        code: &str,
        max_correction_edits: u8,
        previous: Option<&Self>,
        rules: Arc<SpellingRules>,
    ) -> Self {
        let previous = previous.filter(|old| Arc::ptr_eq(&old.rules, &rules) || old.rules == rules);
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
                && max_correction_edits <= rules.correction_edit_limit
        }) {
            common_prefix
                .saturating_sub(MAX_PINYIN_SYLLABLE_LENGTH + usize::from(max_correction_edits > 0))
        } else {
            0
        };
        let valid_correction_setting = max_correction_edits <= rules.correction_edit_limit;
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
            input_chars: chars.into_boxed_slice(),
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

    /// Returns whether any input position begins a complete or terminal-partial
    /// literal match for `token`.
    #[must_use]
    pub fn has_literal_token_match(&self, token: &str) -> bool {
        (0..self.input_len).any(|position| {
            !matches!(
                match_literal_token(&self.input_chars, position, token),
                LiteralTokenMatch::None
            )
        })
    }

    /// Finds adjacent two-letter transpositions at `start` that cross a two-syllable boundary.
    ///
    /// Single-syllable transpositions are already represented in the graph edges; this surfaces
    /// swaps between the trailing letter of the first syllable and the leading letter of the second.
    pub fn cross_boundary_transpositions(&self, start: usize) -> Vec<(usize, [&'static str; 2])> {
        let mut results = Vec::new();
        if start >= self.input_chars.len() || !self.input_chars[start].is_ascii_lowercase() {
            return results;
        }
        let max_len = (MAX_PINYIN_SYLLABLE_LENGTH * 2).min(self.input_chars.len() - start);
        let mut raw = [0u8; MAX_PINYIN_SYLLABLE_LENGTH * 2];
        let mut ascii_len = 0usize;
        while ascii_len < max_len && self.input_chars[start + ascii_len].is_ascii_lowercase() {
            raw[ascii_len] = self.input_chars[start + ascii_len] as u8;
            ascii_len += 1;
        }
        if ascii_len < 4 {
            return results;
        }
        let mut swapped = [0u8; MAX_PINYIN_SYLLABLE_LENGTH * 2];
        for len in 4..=ascii_len {
            for swap_pos in 1..len.saturating_sub(2) {
                if raw[swap_pos] == raw[swap_pos + 1] {
                    continue;
                }
                let split = swap_pos + 1;
                if split > MAX_PINYIN_SYLLABLE_LENGTH || len - split > MAX_PINYIN_SYLLABLE_LENGTH {
                    continue;
                }
                swapped[..len].copy_from_slice(&raw[..len]);
                swapped.swap(swap_pos, swap_pos + 1);
                let Ok(left) = std::str::from_utf8(&swapped[..split]) else {
                    continue;
                };
                let Ok(right) = std::str::from_utf8(&swapped[split..len]) else {
                    continue;
                };
                if let (Some(&first), Some(&second)) =
                    (PINYIN_SYLLABLES.get(left), PINYIN_SYLLABLES.get(right))
                {
                    results.push((start + len, [first, second]));
                }
            }
        }
        results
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
            || max_edits > self.rules.effective_max_correction_edits()
            || max_states_per_start == 0
            || limit == 0
        {
            return Vec::new();
        }

        let mut scratch = ReadingSearchScratch::default();
        for start in 0..self.input_len {
            if !self.has_viable_reading_start(start, reading, max_edits) {
                continue;
            }
            self.search_reading_from_start(
                start,
                reading,
                max_edits,
                max_states_per_start,
                &mut scratch,
            );
        }

        let mut result: Vec<_> = scratch
            .matches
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

    fn has_viable_reading_start(&self, start: usize, reading: &[String], max_edits: u8) -> bool {
        let first = &reading[0];
        if !is_pinyin_syllable(first) {
            if self.input_chars.get(start) == Some(&PINYIN_RULES.syllable_separator) {
                return true;
            }
            return match match_literal_token(&self.input_chars, start, first) {
                LiteralTokenMatch::None => false,
                LiteralTokenMatch::Complete(_) => true,
                LiteralTokenMatch::TerminalPartial { end, .. } => {
                    reading.len() == 1 && end == self.input_len
                }
            };
        }
        self.matching_edges_from(start).any(|edge| {
            if edge.correction_edits > max_edits {
                return false;
            }
            let Some(syllable) = edge.syllable.as_deref() else {
                return true;
            };
            syllable == first
                && (!edge.is_partial || (reading.len() == 1 && edge.end == self.input_len))
        })
    }

    fn search_reading_from_start(
        &self,
        start: usize,
        reading: &[String],
        max_edits: u8,
        max_states_per_start: usize,
        scratch: &mut ReadingSearchScratch,
    ) {
        scratch.pending.clear();
        scratch
            .pending
            .push(std::cmp::Reverse((0i32, 0u8, 0u8, start, 0usize)));
        scratch.best_seen.clear();
        scratch.best_seen.insert((start, 0usize, 0u8), (0i32, 0u8));
        let mut scheduled = 1usize;
        let mut visited = 0usize;

        while let Some(std::cmp::Reverse((
            penalty,
            edits,
            corrected_syllables,
            position,
            reading_index,
        ))) = scratch.pending.pop()
        {
            if scratch
                .best_seen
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
                scratch.record_best(
                    (start, position, false),
                    (penalty, edits, corrected_syllables),
                );
            }

            for edge in self.matching_edges_from(position) {
                let next_edits = edits.saturating_add(edge.correction_edits);
                if next_edits > max_edits {
                    continue;
                }
                let next_corrected_syllables =
                    corrected_syllables.saturating_add(edge.correction_syllables);
                let next_penalty = penalty.saturating_add(edge.match_penalty);
                let Some(syllable) = edge.syllable.as_deref() else {
                    if reading_index == reading.len() {
                        scratch.record_best(
                            (start, edge.end, false),
                            (next_penalty, next_edits, next_corrected_syllables),
                        );
                    }
                    scratch.schedule(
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
                        scratch.record_best(
                            (start, edge.end, true),
                            (next_penalty, next_edits, next_corrected_syllables),
                        );
                    }
                    continue;
                }
                scratch.schedule(
                    &mut scheduled,
                    (edge.end, reading_index + 1, next_corrected_syllables),
                    next_penalty,
                    next_edits,
                    max_states_per_start,
                );
            }

            if let Some(token) = reading.get(reading_index) {
                if !is_pinyin_syllable(token) {
                    match match_literal_token(&self.input_chars, position, token) {
                        LiteralTokenMatch::None => {}
                        LiteralTokenMatch::Complete(end) => {
                            scratch.schedule(
                                &mut scheduled,
                                (end, reading_index + 1, corrected_syllables),
                                penalty,
                                edits,
                                max_states_per_start,
                            );
                        }
                        LiteralTokenMatch::TerminalPartial { end, omitted } => {
                            if reading_index + 1 == reading.len() && end == self.input_len {
                                let partial_penalty = penalty.saturating_add(
                                    (omitted as i32)
                                        .saturating_mul(self.rules.spelling_omission_penalty_q16)
                                        .saturating_add(self.rules.partial_prefix_penalty_q16),
                                );
                                scratch.record_best(
                                    (start, end, true),
                                    (partial_penalty, edits, corrected_syllables),
                                );
                            }
                        }
                    }
                }
            }
        }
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LiteralTokenMatch {
    None,
    Complete(usize),
    TerminalPartial { end: usize, omitted: usize },
}

fn match_literal_token(chars: &[char], position: usize, token: &str) -> LiteralTokenMatch {
    if token.is_empty()
        || position >= chars.len()
        || chars[position] == PINYIN_RULES.syllable_separator
    {
        return LiteralTokenMatch::None;
    }
    let token_len = token.chars().count();
    let mut cursor = position;
    for (matched, expected) in token.chars().enumerate() {
        if matched > 0 {
            while cursor < chars.len() && chars[cursor] == PINYIN_RULES.syllable_separator {
                cursor += 1;
            }
        }
        if cursor == chars.len() {
            return LiteralTokenMatch::TerminalPartial {
                end: cursor,
                omitted: token_len - matched,
            };
        }
        if chars[cursor] != expected {
            return LiteralTokenMatch::None;
        }
        cursor += 1;
    }
    LiteralTokenMatch::Complete(cursor)
}

fn build_graph_edges_for_start(
    chars: &[char],
    start: usize,
    max_correction_edits: u8,
    rules: &SpellingRules,
) -> (Vec<PinyinGraphEdge>, Vec<PinyinGraphEdge>) {
    let mut edges = Vec::new();
    let mut abbreviation_edges = Vec::new();
    if chars[start] == PINYIN_RULES.syllable_separator {
        edges.push(PinyinGraphEdge::new(start, start + 1, None, 0, 0, false));
        return (edges, abbreviation_edges);
    }
    if !chars[start].is_ascii_lowercase() {
        return (edges, abbreviation_edges);
    }

    let max_slice_len = MAX_PINYIN_SYLLABLE_LENGTH + usize::from(max_correction_edits > 0);
    let mut end = start;
    let mut typed = String::new();
    while end < chars.len() && chars[end].is_ascii_lowercase() && end - start < max_slice_len {
        typed.push(chars[end]);
        end += 1;
        let variants = build_syllable_variants_with_rules(&typed, max_correction_edits, rules);
        for (variant, correction_edits, match_penalty) in variants {
            let variant = canonicalize_code(&variant);
            if PINYIN_SYLLABLES.contains(variant.as_str()) {
                edges.push(PinyinGraphEdge::new(
                    start,
                    end,
                    Some(variant.clone()),
                    correction_edits,
                    match_penalty,
                    false,
                ));
            }

            if correction_edits == 0 {
                if let Some(targets) = rules.abbreviations.get(&variant) {
                    for target in targets {
                        abbreviation_edges.push(PinyinGraphEdge::new(
                            start,
                            end,
                            Some(target.clone()),
                            correction_edits,
                            rules.spelling_abbreviation_penalty_q16,
                            false,
                        ));
                    }
                }
            }

            if end == chars.len() && (correction_edits == 0 || variant.len() >= 2) {
                if let Some(targets) = PINYIN_STRICT_PREFIXES.get(&variant) {
                    for target in targets {
                        edges.push(PinyinGraphEdge::new(
                            start,
                            end,
                            Some(target.clone()),
                            correction_edits,
                            (target.len().saturating_sub(variant.len()) as i32)
                                .saturating_mul(rules.spelling_omission_penalty_q16)
                                .saturating_add(rules.partial_prefix_penalty_q16)
                                .saturating_add(match_penalty),
                            true,
                        ));
                    }
                }
            }
        }
    }
    edges.sort_by(|left, right| {
        left.end
            .cmp(&right.end)
            .then_with(|| left.is_partial.cmp(&right.is_partial))
            .then_with(|| left.syllable.cmp(&right.syllable))
            .then_with(|| left.correction_edits.cmp(&right.correction_edits))
            .then_with(|| left.match_penalty.cmp(&right.match_penalty))
    });
    edges.dedup_by(|right, left| {
        left.end == right.end
            && left.is_partial == right.is_partial
            && left.syllable == right.syllable
    });
    edges.sort_by(|left, right| {
        left.end
            .cmp(&right.end)
            .then_with(|| left.correction_edits.cmp(&right.correction_edits))
            .then_with(|| left.match_penalty.cmp(&right.match_penalty))
            .then_with(|| left.is_partial.cmp(&right.is_partial))
            .then_with(|| left.syllable.cmp(&right.syllable))
    });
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

type ReadingSearchQueue =
    std::collections::BinaryHeap<std::cmp::Reverse<(i32, u8, u8, usize, usize)>>;

#[derive(Default)]
struct ReadingSearchScratch {
    matches: BTreeMap<(usize, usize, bool), (i32, u8, u8)>,
    pending: ReadingSearchQueue,
    best_seen: HashMap<(usize, usize, u8), (i32, u8)>,
}

impl ReadingSearchScratch {
    fn record_best(&mut self, key: (usize, usize, bool), value: (i32, u8, u8)) {
        self.matches
            .entry(key)
            .and_modify(|best| *best = (*best).min(value))
            .or_insert(value);
    }

    fn schedule(
        &mut self,
        scheduled: &mut usize,
        state: (usize, usize, u8),
        penalty: i32,
        edits: u8,
        max_states: usize,
    ) {
        let score = (penalty, edits);
        if let Some(best) = self.best_seen.get_mut(&state) {
            if *best <= score {
                return;
            }
            *best = score;
        } else {
            if *scheduled >= max_states {
                return;
            }
            self.best_seen.insert(state, score);
            *scheduled += 1;
        }
        self.pending.push(std::cmp::Reverse((
            penalty, edits, state.2, state.0, state.1,
        )));
    }
}

fn insert_one_edit_variant(
    table: &mut HashMap<String, Vec<(String, i32)>>,
    typed: String,
    canonical: &str,
    match_penalty: i32,
) {
    if typed.is_empty()
        || typed == canonical
        || is_erased_spelling(canonical)
        || !PINYIN_SYLLABLES.contains(canonical)
    {
        return;
    }
    table
        .entry(typed)
        .or_default()
        .push((canonical.to_owned(), match_penalty));
}

fn build_one_edit_table(
    parameters: &EngineParameters,
    abbreviations: &BTreeMap<String, Vec<String>>,
) -> HashMap<String, Vec<(String, i32)>> {
    let mut table = HashMap::<String, Vec<(String, i32)>>::new();
    let keyboard_rows = &parameters.pinyin.keyboard_rows;
    let dedup_bytes = parameters.pinyin.deduplicate_letters.as_bytes();

    for syllable in PINYIN_RULES.syllables.iter().copied() {
        if syllable.len() < 2 || is_erased_spelling(syllable) {
            continue;
        }
        let bytes = syllable.as_bytes();
        // Adjacent transpositions.
        for pos in 0..bytes.len() - 1 {
            if bytes[pos] == bytes[pos + 1] {
                continue;
            }
            let mut candidate = bytes.to_vec();
            candidate.swap(pos, pos + 1);
            if let Ok(typed) = String::from_utf8(candidate) {
                insert_one_edit_variant(&mut table, typed, syllable, 0);
            }
        }
        // Staggered 2D QWERTY neighbor substitutions.
        for pos in 0..bytes.len() {
            let (neighbors, count) = qwerty_neighbors_in_rows(bytes[pos], keyboard_rows);
            for (neighbor, row_penalty) in neighbors.into_iter().take(count) {
                let mut candidate = bytes.to_vec();
                candidate[pos] = neighbor;
                if let Ok(typed) = String::from_utf8(candidate) {
                    insert_one_edit_variant(&mut table, typed, syllable, row_penalty);
                }
            }
        }
        // Repeated-letter insertions (typed pressed a key twice).
        for pos in 0..bytes.len() {
            if dedup_bytes.contains(&bytes[pos]) {
                let mut candidate = bytes.to_vec();
                candidate.insert(pos, bytes[pos]);
                if candidate.len() >= 3 {
                    if let Ok(typed) = String::from_utf8(candidate) {
                        insert_one_edit_variant(&mut table, typed, syllable, 0);
                    }
                }
            }
        }
        // Extra neighbor-key insertions (typed brushed a neighbor adjacent to an intended key).
        for pos in 0..=bytes.len() {
            let mut extra_keys = [0u8; 12];
            let mut extra_count = 0usize;
            for neighbor_pos in [pos.checked_sub(1), (pos < bytes.len()).then_some(pos)]
                .into_iter()
                .flatten()
            {
                let (neighbors, count) =
                    qwerty_neighbors_in_rows(bytes[neighbor_pos], keyboard_rows);
                for &(key, _) in neighbors.iter().take(count) {
                    if !extra_keys[..extra_count].contains(&key) {
                        extra_keys[extra_count] = key;
                        extra_count += 1;
                    }
                }
            }
            for &key in extra_keys.iter().take(extra_count) {
                let mut candidate = bytes.to_vec();
                candidate.insert(pos, key);
                if let Ok(typed) = String::from_utf8(candidate) {
                    if !PINYIN_SYLLABLES.contains(typed.as_str()) {
                        insert_one_edit_variant(
                            &mut table,
                            typed,
                            syllable,
                            LENGTH_CHANGING_CORRECTION_PENALTY_Q16,
                        );
                    }
                }
            }
        }
        // Missing-letter omissions (typed skipped one letter of a >=3-letter syllable).
        if bytes.len() >= 3 {
            for pos in 0..bytes.len() {
                let mut candidate = bytes.to_vec();
                candidate.remove(pos);
                if let Ok(typed) = String::from_utf8(candidate) {
                    if !abbreviations.contains_key(&typed) {
                        insert_one_edit_variant(
                            &mut table,
                            typed,
                            syllable,
                            LENGTH_CHANGING_CORRECTION_PENALTY_Q16,
                        );
                    }
                }
            }
        }
    }

    // Explicit Ice / Wanxiang typo derivations.
    for rule in &parameters.pinyin.final_spelling_derivations {
        for initial in &rule.initials {
            let canonical = format!("{initial}{}", rule.canonical_suffix);
            for misspelling in &rule.misspellings {
                insert_one_edit_variant(
                    &mut table,
                    format!("{initial}{misspelling}"),
                    &canonical,
                    0,
                );
            }
        }
    }
    for rule in &parameters.pinyin.initial_spelling_derivations {
        for final_part in &rule.finals {
            let canonical = format!("{}{final_part}", rule.canonical_initial);
            let typed = format!("{}{final_part}", rule.typed_initial);
            insert_one_edit_variant(&mut table, typed, &canonical, 0);
        }
    }
    for rule in &parameters.pinyin.missing_vowel_derivations {
        for initial in rule.initials.chars() {
            let typed = format!("{initial}{}", rule.misspelled_final);
            for final_part in &rule.canonical_finals {
                let canonical = format!("{initial}{final_part}");
                insert_one_edit_variant(&mut table, typed.clone(), &canonical, 0);
            }
        }
    }

    for targets in table.values_mut() {
        targets.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
        targets.dedup_by(|right, left| left.0 == right.0);
    }
    table
}

fn build_syllable_variants_with_rules(
    typed: &str,
    max_edits: u8,
    rules: &SpellingRules,
) -> Vec<(String, u8, i32)> {
    if max_edits == 0 {
        return vec![(typed.to_owned(), 0, 0)];
    }
    if max_edits == 1 {
        let mut variants =
            Vec::with_capacity(1 + rules.one_edit_variants.get(typed).map_or(0, Vec::len));
        variants.push((typed.to_owned(), 0, 0));
        if let Some(targets) = rules.one_edit_variants.get(typed) {
            variants.extend(
                targets
                    .iter()
                    .map(|(target, penalty)| (target.clone(), 1, *penalty)),
            );
        }
        return variants;
    }

    let mut best_edits = BTreeMap::from([(typed.to_owned(), (0u8, 0i32))]);
    let mut pending = VecDeque::from([(typed.to_owned(), 0u8, 0i32)]);

    while let Some((spelling, edits, match_penalty)) = pending.pop_front() {
        if best_edits
            .get(&spelling)
            .is_some_and(|best| *best < (edits, match_penalty))
            || edits >= max_edits
        {
            continue;
        }

        let bytes = spelling.as_bytes();
        if bytes.len() >= 3 {
            for position in 1..bytes.len() {
                if bytes[position - 1] == bytes[position]
                    && rules
                        .deduplicate_letters
                        .as_bytes()
                        .contains(&bytes[position])
                {
                    let mut candidate = bytes.to_vec();
                    candidate.remove(position);
                    let candidate = String::from_utf8(candidate)
                        .expect("doubling correction preserves ASCII pinyin");
                    enqueue_spelling_variant(
                        candidate,
                        edits + 1,
                        match_penalty,
                        &mut best_edits,
                        &mut pending,
                    );
                }
            }
        }
        if bytes.len() >= 2 {
            for position in 0..bytes.len() - 1 {
                if bytes[position] != bytes[position + 1] {
                    let mut candidate = bytes.to_vec();
                    candidate.swap(position, position + 1);
                    let candidate =
                        String::from_utf8(candidate).expect("transposition preserves ASCII pinyin");
                    enqueue_spelling_variant(
                        candidate,
                        edits + 1,
                        match_penalty,
                        &mut best_edits,
                        &mut pending,
                    );
                }
            }
            for position in 0..bytes.len() {
                let (neighbors, neighbor_count) =
                    qwerty_neighbors_in_rows(bytes[position], &rules.keyboard_rows);
                for (neighbor, row_penalty) in neighbors.into_iter().take(neighbor_count) {
                    let mut candidate = bytes.to_vec();
                    candidate[position] = neighbor;
                    let candidate = String::from_utf8(candidate)
                        .expect("keyboard substitutions preserve ASCII pinyin");
                    enqueue_spelling_variant(
                        candidate,
                        edits + 1,
                        match_penalty.saturating_add(row_penalty),
                        &mut best_edits,
                        &mut pending,
                    );
                }
            }
        }
        for candidate in collect_spelling_derivations(&spelling, rules) {
            enqueue_spelling_variant(
                candidate,
                edits + 1,
                match_penalty,
                &mut best_edits,
                &mut pending,
            );
        }
        if let Some(targets) = rules.one_edit_variants.get(&spelling) {
            for (target, step_penalty) in targets {
                enqueue_spelling_variant(
                    target.clone(),
                    edits + 1,
                    match_penalty.saturating_add(*step_penalty),
                    &mut best_edits,
                    &mut pending,
                );
            }
        }
    }

    best_edits
        .into_iter()
        .map(|(spelling, (edits, match_penalty))| (spelling, edits, match_penalty))
        .collect()
}

fn collect_spelling_derivations(spelling: &str, rules: &SpellingRules) -> Vec<String> {
    let initial = pinyin_initial(spelling);
    let body = &spelling[initial.len()..];
    let mut derived = Vec::new();
    for rule in &rules.final_spelling_derivations {
        if rule.initials.iter().any(|value| value == initial)
            && rule
                .misspellings
                .iter()
                .any(|misspelling| body == misspelling)
        {
            derived.push(format!("{initial}{}", rule.canonical_suffix));
        }
    }
    for rule in &rules.initial_spelling_derivations {
        let Some(final_part) = spelling.strip_prefix(rule.typed_initial.as_str()) else {
            continue;
        };
        if rule.finals.iter().any(|value| value == final_part) {
            derived.push(format!("{}{final_part}", rule.canonical_initial));
        }
    }
    for rule in &rules.missing_vowel_derivations {
        if initial.len() == 1 && rule.initials.contains(initial) && body == rule.misspelled_final {
            derived.extend(
                rule.canonical_finals
                    .iter()
                    .map(|final_part| format!("{initial}{final_part}")),
            );
        }
    }
    derived
}

fn enqueue_spelling_variant(
    spelling: String,
    edits: u8,
    match_penalty: i32,
    best_edits: &mut BTreeMap<String, (u8, i32)>,
    pending: &mut VecDeque<(String, u8, i32)>,
) {
    let score = (edits, match_penalty);
    if best_edits.get(&spelling).is_some_and(|best| *best <= score) {
        return;
    }
    best_edits.insert(spelling.clone(), score);
    pending.push_back((spelling, edits, match_penalty));
}

fn pinyin_initial(spelling: &str) -> &'static str {
    PINYIN_RULES
        .initials
        .iter()
        .copied()
        .find(|initial| spelling.starts_with(initial))
        .unwrap_or("")
}

fn qwerty_neighbors_in_rows(byte: u8, keyboard_rows: &[String]) -> ([(u8, i32); 6], usize) {
    for (row_index, row) in keyboard_rows.iter().enumerate() {
        let row_bytes = row.as_bytes();
        let Some(col) = row_bytes.iter().position(|key| *key == byte) else {
            continue;
        };
        let mut neighbors = [(0u8, 0i32); 6];
        let mut count = 0usize;
        let mut push = |key: Option<u8>, penalty: i32| {
            if let Some(key) = key {
                if !neighbors[..count]
                    .iter()
                    .any(|&(existing, _)| existing == key)
                {
                    neighbors[count] = (key, penalty);
                    count += 1;
                }
            }
        };
        push(col.checked_sub(1).map(|idx| row_bytes[idx]), 0);
        push(row_bytes.get(col + 1).copied(), 0);
        if let Some(upper) = row_index
            .checked_sub(1)
            .and_then(|idx| keyboard_rows.get(idx))
            .map(String::as_bytes)
        {
            push(upper.get(col).copied(), CROSS_ROW_NEIGHBOR_PENALTY_Q16);
            push(upper.get(col + 1).copied(), CROSS_ROW_NEIGHBOR_PENALTY_Q16);
        }
        if let Some(lower) = keyboard_rows.get(row_index + 1).map(String::as_bytes) {
            push(
                col.checked_sub(1).and_then(|idx| lower.get(idx).copied()),
                CROSS_ROW_NEIGHBOR_PENALTY_Q16,
            );
            push(lower.get(col).copied(), CROSS_ROW_NEIGHBOR_PENALTY_Q16);
        }
        return (neighbors, count);
    }
    ([(0, 0); 6], 0)
}

/// Input code length cap, in Unicode scalar values.
pub const MAX_CODE_LENGTH: usize = PinyinParameters::DEFAULT_MAX_CODE_LENGTH;

/// Normalizes ASCII letters while leaving fallback text unchanged.
pub fn normalize_code_char(ch: char) -> char {
    if ch.is_ascii_alphabetic() {
        ch.to_ascii_lowercase()
    } else {
        ch
    }
}

/// Splits one normalized full-Pinyin code into its longest valid syllable path.
pub fn split_pinyin(code: &str) -> Option<Vec<String>> {
    if code.is_empty() || !code.chars().all(|ch| ch.is_ascii_lowercase()) {
        return None;
    }
    let mut memo = vec![None; code.len() + 1];
    split_from(code, 0, &mut memo)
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
    let max_end = (offset + MAX_PINYIN_SYLLABLE_LENGTH).min(code.len());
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
        let max_end = (offset + MAX_PINYIN_SYLLABLE_LENGTH).min(code.len());
        for end in (offset + 1..=max_end).rev() {
            let syllable = &code[offset..end];
            if !PINYIN_SYLLABLES.contains(syllable) {
                continue;
            }
            for path in &paths {
                if paths_by_offset[end].len() >= PINYIN_RULES.max_split_paths_per_offset {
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

/// Normalizes supported input spellings to the dictionary's canonical codes.
/// The supported u/v aliases are normalized within each syllable, without
/// crossing explicit apostrophe boundaries.
pub fn canonicalize_code(code: &str) -> String {
    rewrite_pinyin_aliases(code)
}

/// Normalizes one spelling token, applying u/v aliases only when they yield a
/// valid canonical full-Pinyin syllable.
#[must_use]
pub fn canonicalize_syllable(token: &str) -> String {
    let stripped = strip_code_separators(token);
    let rewritten = rewrite_pinyin_aliases(&stripped);
    if rewritten != stripped && is_pinyin_syllable(&rewritten) {
        rewritten
    } else {
        stripped
    }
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

fn rewrite_pinyin_aliases(code: &str) -> String {
    let chars: Vec<char> = code.chars().collect();
    let mut rewritten = String::with_capacity(code.len());
    let mut index = 0;
    while index < chars.len() {
        let initial = chars[index];
        let next = chars.get(index + 1).copied();

        let matching_rule = PINYIN_RULES.uv_aliases.iter().find(|rule| {
            let suffix_length = rule.final_suffix.chars().count();
            let suffix_end = index + 2 + suffix_length;
            rule.initials.contains(initial)
                && next == Some(rule.typed_vowel)
                && chars
                    .get(index + 2..suffix_end)
                    .is_some_and(|suffix| suffix.iter().copied().eq(rule.final_suffix.chars()))
        });
        if let Some(rule) = matching_rule {
            rewritten.push(initial);
            rewritten.push(rule.canonical_vowel);
            let suffix_length = rule.final_suffix.chars().count();
            rewritten.extend(chars[index + 2..index + 2 + suffix_length].iter());
            index += 2 + suffix_length;
            continue;
        }

        rewritten.push(initial);
        index += 1;
    }
    rewritten
}

/// Returns whether a valid full syllable has exactly one written vowel final.
pub fn is_single_vowel_syllable(syllable: &str) -> bool {
    if !PINYIN_SYLLABLES.contains(syllable) {
        return false;
    }
    let final_part = PINYIN_RULES
        .single_vowel_initials
        .iter()
        .find_map(|initial| syllable.strip_prefix(initial))
        .unwrap_or(syllable);
    PINYIN_RULES.single_vowel_finals.contains(&final_part)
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

static PINYIN_SYLLABLES: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| PINYIN_RULES.syllables.iter().copied().collect());

static PINYIN_STRICT_PREFIXES: LazyLock<BTreeMap<String, Vec<String>>> = LazyLock::new(|| {
    let mut prefixes = BTreeMap::<String, Vec<String>>::new();
    for syllable in PINYIN_RULES.syllables.iter().copied() {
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

#[cfg(test)]
mod tests;
