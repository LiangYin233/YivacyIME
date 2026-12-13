//! Bounded pinyin syllable graph construction and reading matching.

use crate::correction::build_syllable_variants_with_rules;
use crate::rules::{default_spelling_rules, SpellingRules};
use crate::trie::ReadingTrie;
use crate::{
    intern_syllable, MAX_PINYIN_SYLLABLE_LENGTH, PINYIN_RULES, PINYIN_STRICT_PREFIXES,
    PINYIN_SYLLABLES,
};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::sync::Arc;
use yivacy_rules::{ranking_defaults, PinyinParameters};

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
    /// True when produced by a configured abbreviation rule.
    pub is_abbreviation: bool,
    /// True when this full-spelling syllable participates in an ambiguous split seam.
    pub is_ambiguous_seam: bool,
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
        is_abbreviation: bool,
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
            is_abbreviation,
            is_ambiguous_seam: false,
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
                && max_correction_edits <= PinyinParameters::CORRECTION_EDIT_LIMIT
        }) {
            common_prefix.saturating_sub(max_syllable_slice_len(max_correction_edits))
        } else {
            0
        };
        let valid_correction_setting =
            max_correction_edits <= PinyinParameters::CORRECTION_EDIT_LIMIT;
        let mut edges_by_start: Vec<Arc<[PinyinGraphEdge]>> = Vec::with_capacity(chars.len() + 1);
        let mut abbreviation_edges_by_start = Vec::with_capacity(chars.len() + 1);
        let mut rebuilt_edges: Vec<Vec<PinyinGraphEdge>> =
            Vec::with_capacity(chars.len().saturating_sub(reusable_starts));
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
            rebuilt_edges.push(edges);
            abbreviation_edges_by_start.push(Arc::from(abbreviation_edges));
        }
        apply_ambiguous_seam_penalties(&edges_by_start, &mut rebuilt_edges, reusable_starts);
        for edges in rebuilt_edges {
            edges_by_start.push(Arc::from(edges));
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
    #[cfg(test)]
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
        if ascii_len < 2 {
            return results;
        }
        let mut swapped = [0u8; MAX_PINYIN_SYLLABLE_LENGTH * 2];
        for len in 2..=ascii_len {
            for swap_pos in 0..len - 1 {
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

    /// Matches every reading stored in `trie` against this graph in a single Dijkstra pass.
    ///
    /// Returns `None` if `should_cancel` triggers. Populated matches can be read via
    /// [`TrieSearchScratch::drain_matches`].
    pub fn match_reading_trie(
        &self,
        trie: &(impl ReadingTrie + ?Sized),
        min_edits: u8,
        max_edits: u8,
        max_states_per_start: usize,
        scratch: &mut TrieSearchScratch,
        mut should_cancel: impl FnMut() -> bool,
    ) -> Option<()> {
        scratch.matches.clear();
        if trie.is_empty()
            || self.input_len == 0
            || max_edits > crate::MAX_SENTENCE_CORRECTION_EDITS
            || max_states_per_start == 0
        {
            return Some(());
        }

        let root = trie.root();
        let root_priority = trie.subtree_max_priority(root);
        for start in 0..self.input_len {
            if should_cancel() {
                return None;
            }
            let has_start_edge = self.matching_edges_from(start).any(|edge| {
                edge.correction_edits <= max_edits
                    && match edge.syllable {
                        None => true,
                        Some(syllable) => trie.child(root, syllable).is_some_and(|child| {
                            !edge.is_partial
                                || (edge.end == self.input_len && trie.group_index(child).is_some())
                        }),
                    }
            }) || trie.non_pinyin_children(root).iter().any(
                |(token, child)| match self.match_literal_token(start, token) {
                    LiteralTokenMatch::None => false,
                    LiteralTokenMatch::Complete(_) => true,
                    LiteralTokenMatch::TerminalPartial { end, .. } => {
                        end == self.input_len && trie.group_index(*child).is_some()
                    }
                },
            );
            if !has_start_edge {
                continue;
            }

            scratch.reset_start(start, root, root_priority);
            let mut scheduled = 1usize;
            let mut visited = 0usize;

            while let Some(entry) = scratch.pending.pop() {
                let TrieQueueEntry {
                    penalty,
                    edits,
                    used_abbreviation,
                    corrected_syllables,
                    position,
                    trie_node,
                    ..
                } = entry;
                if scratch
                    .best_seen
                    .get(&(position, trie_node, corrected_syllables))
                    .is_some_and(|best| *best < (penalty, edits, used_abbreviation))
                {
                    continue;
                }
                if visited >= max_states_per_start {
                    break;
                }
                visited += 1;

                if edits >= min_edits {
                    if let Some(group_index) = trie.group_index(trie_node) {
                        scratch.record_best(
                            (group_index, start, position, false),
                            (penalty, edits, corrected_syllables, used_abbreviation),
                        );
                    }
                }

                for edge in self.matching_edges_from(position) {
                    let next_edits = edits.saturating_add(edge.correction_edits);
                    if next_edits > max_edits {
                        continue;
                    }
                    let next_corrected_syllables =
                        corrected_syllables.saturating_add(edge.correction_syllables);
                    let next_penalty = penalty.saturating_add(edge.match_penalty);
                    let Some(syllable) = edge.syllable else {
                        if next_edits >= min_edits {
                            if let Some(group_index) = trie.group_index(trie_node) {
                                scratch.record_best(
                                    (group_index, start, edge.end, false),
                                    (
                                        next_penalty,
                                        next_edits,
                                        next_corrected_syllables,
                                        used_abbreviation,
                                    ),
                                );
                            }
                        }
                        scratch.schedule(
                            &mut scheduled,
                            (edge.end, trie_node, next_corrected_syllables),
                            next_penalty,
                            next_edits,
                            used_abbreviation,
                            trie.subtree_max_priority(trie_node),
                            max_states_per_start,
                        );
                        continue;
                    };

                    let Some(child_node) = trie.child(trie_node, syllable) else {
                        continue;
                    };
                    if edge.is_partial {
                        if edge.end == self.input_len && next_edits >= min_edits {
                            if let Some(group_index) = trie.group_index(child_node) {
                                scratch.record_best(
                                    (group_index, start, edge.end, true),
                                    (
                                        next_penalty,
                                        next_edits,
                                        next_corrected_syllables,
                                        used_abbreviation,
                                    ),
                                );
                            }
                        }
                        continue;
                    }
                    let next_used_abbreviation = used_abbreviation || edge.is_abbreviation;
                    scratch.schedule(
                        &mut scheduled,
                        (edge.end, child_node, next_corrected_syllables),
                        next_penalty,
                        next_edits,
                        next_used_abbreviation,
                        trie.subtree_max_priority(child_node),
                        max_states_per_start,
                    );
                }

                for (token, child_node) in trie.non_pinyin_children(trie_node) {
                    match self.match_literal_token(position, token) {
                        LiteralTokenMatch::None => {}
                        LiteralTokenMatch::Complete(end) => {
                            scratch.schedule(
                                &mut scheduled,
                                (end, *child_node, corrected_syllables),
                                penalty,
                                edits,
                                used_abbreviation,
                                trie.subtree_max_priority(*child_node),
                                max_states_per_start,
                            );
                        }
                        LiteralTokenMatch::TerminalPartial { end, omitted } => {
                            if end == self.input_len && edits >= min_edits {
                                if let Some(group_index) = trie.group_index(*child_node) {
                                    let partial_penalty = penalty.saturating_add(
                                        (omitted as i32)
                                            .saturating_mul(
                                                ranking_defaults::SPELLING_OMISSION_PENALTY_Q16,
                                            )
                                            .saturating_add(
                                                ranking_defaults::PARTIAL_PREFIX_PENALTY_Q16,
                                            ),
                                    );
                                    scratch.record_best(
                                        (group_index, start, end, true),
                                        (
                                            partial_penalty,
                                            edits,
                                            corrected_syllables,
                                            used_abbreviation,
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        Some(())
    }

    pub fn match_literal_token(&self, position: usize, token: &str) -> LiteralTokenMatch {
        match_literal_token(&self.input_chars, position, token)
    }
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

fn max_syllable_slice_len(max_correction_edits: u8) -> usize {
    MAX_PINYIN_SYLLABLE_LENGTH + usize::from(max_correction_edits)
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
            false,
        ));
        return (edges, abbreviation_edges);
    }
    if !chars[start].is_ascii_lowercase() {
        return (edges, abbreviation_edges);
    }

    let max_slice_len = max_syllable_slice_len(max_correction_edits);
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
        let edits = if query.len() == 1 && (start != 0 || chars.len() < 3) {
            0
        } else {
            max_correction_edits
        };
        let variants = build_syllable_variants_with_rules(query, edits, rules);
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
                            false,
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
                            ranking_defaults::SPELLING_ABBREVIATION_PENALTY_Q16,
                            false,
                            false,
                            true,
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
                                .saturating_mul(ranking_defaults::SPELLING_OMISSION_PENALTY_Q16)
                                .saturating_add(ranking_defaults::PARTIAL_PREFIX_PENALTY_Q16)
                                .saturating_add(match_penalty),
                            true,
                            false,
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

fn is_plain_full_syllable_edge(edge: &PinyinGraphEdge) -> bool {
    edge.correction_edits == 0 && !edge.is_partial && !edge.is_fuzzy && edge.syllable.is_some()
}

fn edges_at_position<'a>(
    reused: &'a [Arc<[PinyinGraphEdge]>],
    rebuilt: &'a [Vec<PinyinGraphEdge>],
    reusable_starts: usize,
    position: usize,
) -> &'a [PinyinGraphEdge] {
    if position < reusable_starts {
        reused[position].as_ref()
    } else {
        rebuilt[position - reusable_starts].as_slice()
    }
}

fn apply_ambiguous_seam_penalties(
    reused: &[Arc<[PinyinGraphEdge]>],
    rebuilt: &mut [Vec<PinyinGraphEdge>],
    reusable_starts: usize,
) {
    for offset in 0..rebuilt.len() {
        let j = reusable_starts + offset;
        let min_p = j.saturating_sub(MAX_PINYIN_SYLLABLE_LENGTH);
        let mut modified = false;
        let edge_count = rebuilt[offset].len();
        for edge_idx in 0..edge_count {
            let edge = rebuilt[offset][edge_idx];
            if !is_plain_full_syllable_edge(&edge) {
                continue;
            }
            let q = edge.end;
            let has_triangle = (min_p..j).any(|p| {
                let p_edges = edges_at_position(reused, rebuilt, reusable_starts, p);
                let mut has_pj = false;
                let mut has_pq = false;
                for pe in p_edges {
                    if !is_plain_full_syllable_edge(pe) {
                        continue;
                    }
                    if pe.end == j {
                        has_pj = true;
                    } else if pe.end == q {
                        has_pq = true;
                    }
                    if has_pj && has_pq {
                        return true;
                    }
                }
                false
            });
            if has_triangle {
                let target = &mut rebuilt[offset][edge_idx];
                target.is_ambiguous_seam = true;
                target.match_penalty = target
                    .match_penalty
                    .saturating_add(ranking_defaults::AMBIGUOUS_SEAM_PENALTY_Q16);
                modified = true;
            }
        }
        if modified {
            sort_edges_output(&mut rebuilt[offset]);
        }
    }
}

fn sort_edges_output(edges: &mut [PinyinGraphEdge]) {
    edges.sort_by(|left, right| {
        left.end
            .cmp(&right.end)
            .then_with(|| left.correction_edits.cmp(&right.correction_edits))
            .then_with(|| left.is_fuzzy.cmp(&right.is_fuzzy))
            .then_with(|| left.match_penalty.cmp(&right.match_penalty))
            .then_with(|| left.is_partial.cmp(&right.is_partial))
            .then_with(|| left.syllable.cmp(&right.syllable))
    });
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
    sort_edges_output(edges);
    abbreviation_edges.sort_by(|left, right| {
        left.end
            .cmp(&right.end)
            .then_with(|| left.correction_edits.cmp(&right.correction_edits))
            .then_with(|| left.match_penalty.cmp(&right.match_penalty))
            .then_with(|| left.syllable.cmp(&right.syllable))
    });
    abbreviation_edges.dedup();
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct TrieQueueEntry {
    penalty: i32,
    edits: u8,
    used_abbreviation: bool,
    subtree_max_priority: i32,
    corrected_syllables: u8,
    position: usize,
    trie_node: usize,
}

impl Ord for TrieQueueEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .penalty
            .cmp(&self.penalty)
            .then_with(|| other.edits.cmp(&self.edits))
            .then_with(|| other.used_abbreviation.cmp(&self.used_abbreviation))
            .then_with(|| self.subtree_max_priority.cmp(&other.subtree_max_priority))
            .then_with(|| other.corrected_syllables.cmp(&self.corrected_syllables))
            .then_with(|| other.position.cmp(&self.position))
            .then_with(|| other.trie_node.cmp(&self.trie_node))
    }
}

impl PartialOrd for TrieQueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

type TrieMatchMap = BTreeMap<(usize, usize, usize, bool), (i32, u8, u8, bool)>;

/// Reusable scratch allocations for [`PinyinGraph::match_reading_trie`].
#[derive(Default)]
pub struct TrieSearchScratch {
    matches: TrieMatchMap,
    pending: BinaryHeap<TrieQueueEntry>,
    best_seen: HashMap<(usize, usize, u8), (i32, u8, bool)>,
}

impl TrieSearchScratch {
    /// Drains all matches from the last [`PinyinGraph::match_reading_trie`] call as
    /// `(group_index, match)` pairs.
    pub fn drain_matches(&mut self) -> impl Iterator<Item = (usize, PinyinGraphMatch)> {
        std::mem::take(&mut self.matches).into_iter().map(
            |(
                (group_index, start, end, is_partial),
                (match_penalty, correction_edits, correction_syllables, used_abbreviation),
            )| {
                (
                    group_index,
                    PinyinGraphMatch {
                        start,
                        end,
                        correction_edits,
                        correction_syllables,
                        match_penalty,
                        is_partial,
                        used_abbreviation,
                    },
                )
            },
        )
    }

    fn reset_start(&mut self, start: usize, root: usize, root_priority: i32) {
        self.pending.clear();
        self.pending.push(TrieQueueEntry {
            penalty: 0,
            edits: 0,
            used_abbreviation: false,
            subtree_max_priority: root_priority,
            corrected_syllables: 0,
            position: start,
            trie_node: root,
        });
        self.best_seen.clear();
        self.best_seen
            .insert((start, root, 0u8), (0i32, 0u8, false));
    }

    fn record_best(&mut self, key: (usize, usize, usize, bool), value: (i32, u8, u8, bool)) {
        self.matches
            .entry(key)
            .and_modify(|best| *best = (*best).min(value))
            .or_insert(value);
    }

    #[allow(clippy::too_many_arguments)]
    fn schedule(
        &mut self,
        scheduled: &mut usize,
        state: (usize, usize, u8),
        penalty: i32,
        edits: u8,
        used_abbreviation: bool,
        subtree_max_priority: i32,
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
        self.pending.push(TrieQueueEntry {
            penalty,
            edits,
            used_abbreviation,
            subtree_max_priority,
            corrected_syllables: state.2,
            position: state.0,
            trie_node: state.1,
        });
    }
}
