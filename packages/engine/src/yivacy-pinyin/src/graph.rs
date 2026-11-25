//! Bounded pinyin syllable graph construction and reading matching.

use crate::correction::build_syllable_variants_with_rules;
use crate::rules::{default_spelling_rules, SpellingRules};
use crate::{
    intern_syllable, is_pinyin_syllable, MAX_PINYIN_SYLLABLE_LENGTH, PINYIN_RULES,
    PINYIN_STRICT_PREFIXES, PINYIN_SYLLABLES,
};
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::sync::Arc;

/// One legal full, abbreviated, partial, or apostrophe-boundary graph edge.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PinyinGraphEdge {
    /// Inclusive input offset in Unicode scalar values.
    pub start: usize,
    /// Exclusive input offset in Unicode scalar values.
    pub end: usize,
    /// Canonical target syllable; `None` marks a hard apostrophe boundary.
    pub syllable: Option<&'static str>,
    /// Number of spelling corrections used to produce this syllable.
    pub correction_edits: u8,
    /// Number of syllables whose spelling was corrected.
    pub correction_syllables: u8,
    /// Fixed abbreviation, fuzzy, or terminal-prefix completion cost in Q16 units.
    pub match_penalty: i32,
    /// True only for a strict syllable prefix at the end of the input.
    pub is_partial: bool,
    /// True when produced by an enabled fuzzy-pinyin equivalence.
    pub is_fuzzy: bool,
}

impl PinyinGraphEdge {
    #[allow(clippy::too_many_arguments)]
    fn new(
        start: usize,
        end: usize,
        syllable: Option<&'static str>,
        correction_edits: u8,
        match_penalty: i32,
        is_partial: bool,
        is_fuzzy: bool,
    ) -> Self {
        Self {
            start,
            end,
            syllable,
            correction_edits,
            correction_syllables: u8::from(correction_edits > 0),
            match_penalty,
            is_partial,
            is_fuzzy,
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
    /// True when at least one non-fuzzy syllable was matched via abbreviation.
    pub used_abbreviation: bool,
}

/// All legal bounded pinyin paths through one input string.
#[derive(Clone, Debug, PartialEq)]
pub struct PinyinGraph {
    rules: Arc<SpellingRules>,
    input: String,
    input_chars: Box<[char]>,
    max_correction_edits: u8,
    input_len: usize,
    pub(crate) edges_by_start: Vec<Arc<[PinyinGraphEdge]>>,
    pub(crate) abbreviation_edges_by_start: Vec<Arc<[PinyinGraphEdge]>>,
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
        if let Some(old) = previous
            .filter(|old| old.input == code && old.max_correction_edits == max_correction_edits)
        {
            return old.clone();
        }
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

    /// Returns whether the input has a complete path containing multiple syllables.
    pub fn has_multi_syllable_path(&self) -> bool {
        if self.input_len == 0 {
            return false;
        }
        let mut reachable = vec![[false; 3]; self.input_len + 1];
        reachable[0][0] = true;
        for position in 0..self.input_len {
            for edge in self.edges_from(position) {
                if edge.correction_edits > 0 {
                    continue;
                }
                let increment = usize::from(edge.syllable.is_some());
                for syllable_count in 0..3 {
                    if reachable[position][syllable_count] {
                        let next_count = (syllable_count + increment).min(2);
                        reachable[edge.end][next_count] = true;
                    }
                }
            }
        }
        reachable[self.input_len][2]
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
                    (match_penalty, correction_edits, correction_syllables, used_abbreviation),
                )| PinyinGraphMatch {
                    start,
                    end,
                    correction_edits,
                    correction_syllables,
                    match_penalty,
                    is_partial,
                    used_abbreviation,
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

    /// Returns `(penalty, used_abbreviation)` for a complete zero-edit match across the entire input.
    pub fn matches_reading_full_span(
        &self,
        reading: &[String],
        max_states_per_start: usize,
    ) -> Option<(i32, bool)> {
        if reading.is_empty()
            || self.input_len == 0
            || reading.len() > self.input_len
            || max_states_per_start == 0
            || !self.has_viable_reading_start(0, reading, 0)
        {
            return None;
        }

        let mut pending = BinaryHeap::new();
        let mut best_seen = HashMap::new();
        pending.push(std::cmp::Reverse((0i32, false, 0usize, 0usize)));
        best_seen.insert((0usize, 0usize), (0i32, false));
        let mut scheduled = 1usize;
        let mut visited = 0usize;

        while let Some(std::cmp::Reverse((penalty, used_abbr, position, reading_index))) =
            pending.pop()
        {
            if best_seen
                .get(&(position, reading_index))
                .is_some_and(|&best| best < (penalty, used_abbr))
            {
                continue;
            }
            if visited >= max_states_per_start {
                break;
            }
            visited += 1;
            if reading_index == reading.len() && position == self.input_len {
                return Some((penalty, used_abbr));
            }

            for edge in self.matching_edges_from(position) {
                if edge.correction_edits > 0 || edge.is_partial {
                    continue;
                }
                let next_reading_index = match edge.syllable {
                    None => reading_index,
                    Some(syllable)
                        if reading_index < reading.len() && reading[reading_index] == syllable =>
                    {
                        reading_index + 1
                    }
                    Some(_) => continue,
                };
                let next_used_abbr = used_abbr || (!edge.is_fuzzy && edge.match_penalty > 0);
                schedule_full_span_state(
                    &mut pending,
                    &mut best_seen,
                    &mut scheduled,
                    (edge.end, next_reading_index),
                    (penalty.saturating_add(edge.match_penalty), next_used_abbr),
                    max_states_per_start,
                );
            }
            if let Some(token) = reading
                .get(reading_index)
                .filter(|t| !is_pinyin_syllable(t))
            {
                if let LiteralTokenMatch::Complete(end) =
                    match_literal_token(&self.input_chars, position, token)
                {
                    schedule_full_span_state(
                        &mut pending,
                        &mut best_seen,
                        &mut scheduled,
                        (end, reading_index + 1),
                        (penalty, used_abbr),
                        max_states_per_start,
                    );
                }
            }
        }
        None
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
            let Some(syllable) = edge.syllable else {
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
        scratch.reset_start(start);
        let mut scheduled = 1usize;
        let mut visited = 0usize;

        while let Some(std::cmp::Reverse((
            penalty,
            edits,
            used_abbreviation,
            corrected_syllables,
            position,
            reading_index,
        ))) = scratch.pending.pop()
        {
            if scratch
                .best_seen
                .get(&(position, reading_index, corrected_syllables))
                .is_some_and(|best| *best < (penalty, edits, used_abbreviation))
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
                    (penalty, edits, corrected_syllables, used_abbreviation),
                );
            }

            let state = ReadingSearchState {
                start,
                position,
                reading_index,
                penalty,
                edits,
                corrected_syllables,
                used_abbreviation,
            };
            self.expand_graph_edges(
                state,
                reading,
                max_edits,
                max_states_per_start,
                &mut scheduled,
                scratch,
            );
            self.expand_literal_token(
                state,
                reading,
                max_states_per_start,
                &mut scheduled,
                scratch,
            );
        }
    }

    fn expand_graph_edges(
        &self,
        state: ReadingSearchState,
        reading: &[String],
        max_edits: u8,
        max_states_per_start: usize,
        scheduled: &mut usize,
        scratch: &mut ReadingSearchScratch,
    ) {
        for edge in self.matching_edges_from(state.position) {
            let next_edits = state.edits.saturating_add(edge.correction_edits);
            if next_edits > max_edits {
                continue;
            }
            let next_corrected_syllables = state
                .corrected_syllables
                .saturating_add(edge.correction_syllables);
            let next_penalty = state.penalty.saturating_add(edge.match_penalty);
            let Some(syllable) = edge.syllable else {
                if state.reading_index == reading.len() {
                    scratch.record_best(
                        (state.start, edge.end, false),
                        (
                            next_penalty,
                            next_edits,
                            next_corrected_syllables,
                            state.used_abbreviation,
                        ),
                    );
                }
                scratch.schedule(
                    scheduled,
                    (edge.end, state.reading_index, next_corrected_syllables),
                    next_penalty,
                    next_edits,
                    state.used_abbreviation,
                    max_states_per_start,
                );
                continue;
            };

            if state.reading_index == reading.len() || reading[state.reading_index] != syllable {
                continue;
            }
            if edge.is_partial {
                if state.reading_index + 1 == reading.len() && edge.end == self.input_len {
                    scratch.record_best(
                        (state.start, edge.end, true),
                        (
                            next_penalty,
                            next_edits,
                            next_corrected_syllables,
                            state.used_abbreviation,
                        ),
                    );
                }
                continue;
            }
            let next_used_abbreviation =
                state.used_abbreviation || (!edge.is_fuzzy && edge.match_penalty > 0);
            scratch.schedule(
                scheduled,
                (edge.end, state.reading_index + 1, next_corrected_syllables),
                next_penalty,
                next_edits,
                next_used_abbreviation,
                max_states_per_start,
            );
        }
    }

    fn expand_literal_token(
        &self,
        state: ReadingSearchState,
        reading: &[String],
        max_states_per_start: usize,
        scheduled: &mut usize,
        scratch: &mut ReadingSearchScratch,
    ) {
        let Some(token) = reading.get(state.reading_index) else {
            return;
        };
        if is_pinyin_syllable(token) {
            return;
        }
        match match_literal_token(&self.input_chars, state.position, token) {
            LiteralTokenMatch::None => {}
            LiteralTokenMatch::Complete(end) => {
                scratch.schedule(
                    scheduled,
                    (end, state.reading_index + 1, state.corrected_syllables),
                    state.penalty,
                    state.edits,
                    state.used_abbreviation,
                    max_states_per_start,
                );
            }
            LiteralTokenMatch::TerminalPartial { end, omitted } => {
                if state.reading_index + 1 == reading.len() && end == self.input_len {
                    let partial_penalty = state.penalty.saturating_add(
                        (omitted as i32)
                            .saturating_mul(self.rules.spelling_omission_penalty_q16())
                            .saturating_add(self.rules.partial_prefix_penalty_q16()),
                    );
                    scratch.record_best(
                        (state.start, end, true),
                        (
                            partial_penalty,
                            state.edits,
                            state.corrected_syllables,
                            state.used_abbreviation,
                        ),
                    );
                }
            }
        }
    }

    pub fn match_literal_token(&self, position: usize, token: &str) -> LiteralTokenMatch {
        match_literal_token(&self.input_chars, position, token)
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

#[derive(Clone, Copy)]
struct ReadingSearchState {
    start: usize,
    position: usize,
    reading_index: usize,
    penalty: i32,
    edits: u8,
    corrected_syllables: u8,
    used_abbreviation: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LiteralTokenMatch {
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
        edges.push(PinyinGraphEdge::new(
            start,
            start + 1,
            None,
            0,
            0,
            false,
            false,
        ));
        return (edges, abbreviation_edges);
    }
    if !chars[start].is_ascii_lowercase() {
        return (edges, abbreviation_edges);
    }

    let max_slice_len = MAX_PINYIN_SYLLABLE_LENGTH + usize::from(max_correction_edits > 0);
    let mut end = start;
    let mut typed = String::new();
    let mut normalized_buf = String::new();
    while end < chars.len() && chars[end].is_ascii_lowercase() && end - start < max_slice_len {
        typed.push(chars[end]);
        end += 1;
        let query = if typed
            .as_bytes()
            .first()
            .is_some_and(|b| matches!(b, b'j' | b'q' | b'x' | b'y'))
            && typed.contains('v')
        {
            normalized_buf.clear();
            normalized_buf.extend(typed.chars().map(|ch| if ch == 'v' { 'u' } else { ch }));
            normalized_buf.as_str()
        } else {
            typed.as_str()
        };
        let variants = build_syllable_variants_with_rules(query, max_correction_edits, rules);
        for (variant, correction_edits, match_penalty) in variants {
            let canonical = match variant.as_ref() {
                "lue" => "lve",
                "nue" => "nve",
                other => other,
            };
            if let Some(syllable) = intern_syllable(canonical) {
                edges.push(PinyinGraphEdge::new(
                    start,
                    end,
                    Some(syllable),
                    correction_edits,
                    match_penalty,
                    false,
                    false,
                ));
                if correction_edits == 0 && rules.fuzzy.is_any_enabled() {
                    for &fuzzy_target in rules.fuzzy_equivalents(syllable) {
                        edges.push(PinyinGraphEdge::new(
                            start,
                            end,
                            Some(fuzzy_target),
                            0,
                            rules.fuzzy_penalty_q16,
                            false,
                            true,
                        ));
                    }
                }
            }

            if correction_edits == 0 {
                if let Some(targets) = rules.abbreviations.get(canonical) {
                    for &target in targets {
                        abbreviation_edges.push(PinyinGraphEdge::new(
                            start,
                            end,
                            Some(target),
                            correction_edits,
                            rules.spelling_abbreviation_penalty_q16(),
                            false,
                            false,
                        ));
                    }
                }
            }

            if end == chars.len() && (correction_edits == 0 || canonical.len() >= 2) {
                if let Some(targets) = PINYIN_STRICT_PREFIXES.get(canonical) {
                    for &target in targets {
                        edges.push(PinyinGraphEdge::new(
                            start,
                            end,
                            Some(target),
                            correction_edits,
                            (target.len().saturating_sub(canonical.len()) as i32)
                                .saturating_mul(rules.spelling_omission_penalty_q16())
                                .saturating_add(rules.partial_prefix_penalty_q16())
                                .saturating_add(match_penalty),
                            true,
                            false,
                        ));
                    }
                }
            }
        }
    }
    dedup_and_sort_edges(&mut edges, &mut abbreviation_edges);
    (edges, abbreviation_edges)
}

fn dedup_and_sort_edges(
    edges: &mut Vec<PinyinGraphEdge>,
    abbreviation_edges: &mut Vec<PinyinGraphEdge>,
) {
    // Group identical `(end, is_partial, syllable)` keys with lowest penalty
    // first so `dedup_by` retains the cheapest variant before restoring output order.
    edges.sort_by(|left, right| {
        left.end
            .cmp(&right.end)
            .then_with(|| left.is_partial.cmp(&right.is_partial))
            .then_with(|| left.syllable.cmp(&right.syllable))
            .then_with(|| left.correction_edits.cmp(&right.correction_edits))
            .then_with(|| left.is_fuzzy.cmp(&right.is_fuzzy))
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
            .then_with(|| left.is_fuzzy.cmp(&right.is_fuzzy))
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
}

type ReadingSearchQueue = BinaryHeap<std::cmp::Reverse<(i32, u8, bool, u8, usize, usize)>>;
type ReadingMatchMap = BTreeMap<(usize, usize, bool), (i32, u8, u8, bool)>;

#[derive(Default)]
struct ReadingSearchScratch {
    matches: ReadingMatchMap,
    pending: ReadingSearchQueue,
    best_seen: HashMap<(usize, usize, u8), (i32, u8, bool)>,
}

impl ReadingSearchScratch {
    fn reset_start(&mut self, start: usize) {
        self.pending.clear();
        self.pending
            .push(std::cmp::Reverse((0i32, 0u8, false, 0u8, start, 0usize)));
        self.best_seen.clear();
        self.best_seen
            .insert((start, 0usize, 0u8), (0i32, 0u8, false));
    }

    fn record_best(&mut self, key: (usize, usize, bool), value: (i32, u8, u8, bool)) {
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
        used_abbreviation: bool,
        max_states: usize,
    ) {
        let score = (penalty, edits, used_abbreviation);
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
            penalty,
            edits,
            used_abbreviation,
            state.2,
            state.0,
            state.1,
        )));
    }
}

fn schedule_full_span_state(
    pending: &mut BinaryHeap<std::cmp::Reverse<(i32, bool, usize, usize)>>,
    best_seen: &mut HashMap<(usize, usize), (i32, bool)>,
    scheduled: &mut usize,
    state: (usize, usize),
    score: (i32, bool),
    max_states: usize,
) {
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
    pending.push(std::cmp::Reverse((score.0, score.1, state.0, state.1)));
}
