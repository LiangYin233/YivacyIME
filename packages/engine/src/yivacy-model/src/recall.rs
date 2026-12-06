//! Exact, abbreviation, and prefix candidate recall.

use crate::analysis::{lookup_edge_entries, CandidateMatchKind, SegmentationAnalysis};
use crate::scoring::{subtract_prefix_penalties, DictionaryWeightScale};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::cmp::Ordering;
use std::collections::hash_map::Entry;
use std::collections::BinaryHeap;
use std::ops::Range;
use std::sync::atomic::AtomicBool;
use yivacy_dict::{DictionaryEntryView, MemoryDictionary, PrefixIndexNode, PrefixIndexSummary};
use yivacy_pinyin::SpellingRules;
use yivacy_rules::{decoder_defaults, ranking_defaults};

use yivacy_types::{is_cancelled, Candidate, CandidateAttribute, CandidateSource, SegmentKind};

/// One recalled dictionary candidate carrying its source key identity and match kind.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecalledCandidate {
    pub(crate) candidate: Candidate,
    pub(crate) key_id: Option<u32>,
    pub(crate) match_kind: CandidateMatchKind,
}

pub(crate) fn is_ascii_word_text(text: &str) -> bool {
    text.bytes().any(|byte| byte.is_ascii_alphabetic())
}

/// Scores exact whole-input rows from the refresh graph, retaining authoritative
/// syllable distinctions and each row's spelling penalty.
#[cfg(test)]
pub(crate) fn exact_candidates_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<RecalledCandidate>> {
    exact_candidates_inner(dictionary, analysis, rank, None, cancellation)
}

/// Scores exact whole-input rows and collects all exact dictionary texts in one pass.
pub(crate) fn exact_candidates_and_texts_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<(Vec<RecalledCandidate>, HashSet<String>)> {
    let mut direct_texts = HashSet::default();
    let candidates = exact_candidates_inner(
        dictionary,
        analysis,
        rank,
        Some(&mut direct_texts),
        cancellation,
    )?;
    Some((candidates, direct_texts))
}

fn exact_candidates_inner(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    rank: impl FnMut(&mut Candidate),
    mut direct_texts: Option<&mut HashSet<String>>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<RecalledCandidate>> {
    if analysis.code().is_empty() {
        return Some(Vec::new());
    }
    analysis.assert_dictionary(dictionary);
    let mut collector = RecallCollector::new(dictionary, rank);
    let input_len = analysis.pinyin_graph.input_len();
    let consumed_code_len = u16::try_from(input_len).unwrap_or(u16::MAX);
    for edge in analysis
        .edges
        .iter()
        .filter(|edge| edge.start == 0 && edge.end == input_len && edge.kind == SegmentKind::Exact)
    {
        if is_cancelled(cancellation) {
            return None;
        }
        let match_kind = if edge.is_abbreviation {
            CandidateMatchKind::Abbreviation
        } else {
            CandidateMatchKind::FullSpelling
        };
        for entry in lookup_edge_entries(dictionary, edge, usize::MAX) {
            if is_cancelled(cancellation) {
                return None;
            }
            if let Some(texts) = direct_texts.as_deref_mut() {
                if !texts.contains(entry.text()) {
                    texts.insert(entry.text().to_owned());
                }
            }
            let attributes = if edge.is_abbreviation {
                vec![CandidateAttribute::Abbreviation]
            } else {
                Vec::new()
            };
            collector.push_entry(
                entry,
                consumed_code_len,
                entry.code(),
                edge.penalty_q16,
                attributes,
                match_kind,
            );
        }
    }
    sort_and_dedup_candidates(&mut collector.candidates);
    for (index, item) in collector.candidates.iter_mut().enumerate() {
        item.candidate.id = (index as u32).saturating_add(1);
    }
    (!is_cancelled(cancellation)).then_some(collector.candidates)
}

/// Shared options for supplemental abbreviation and prefix recall.
pub(crate) struct RecallOptions<'a> {
    pub(crate) limit: usize,
    pub(crate) excluded_texts: Option<&'a HashSet<String>>,
    pub(crate) has_context: bool,
    pub(crate) cancellation: Option<&'a AtomicBool>,
}

/// Recalls complete entries through bounded mixed spelling paths.
pub(crate) fn abbreviation_candidates(
    dictionary: &MemoryDictionary,
    abbreviation: &str,
    rules: &SpellingRules,
    options: RecallOptions<'_>,
    rank: impl FnMut(&mut Candidate),
) -> Option<Vec<RecalledCandidate>> {
    let RecallOptions {
        limit,
        excluded_texts,
        has_context,
        cancellation,
    } = options;
    let limit = limit.min(decoder_defaults::MAX_PREFIX_ENTRIES);
    if abbreviation.is_empty() || limit == 0 {
        return Some(Vec::new());
    }
    if is_cancelled(cancellation) {
        return None;
    }
    let mut collector = RecallCollector::new(dictionary, rank);
    let input_len = abbreviation.chars().count();
    let consumed_code_len = u16::try_from(input_len).unwrap_or(u16::MAX);
    let single_initial = input_len == 1;
    if single_initial {
        if let Some(initial) = abbreviation.chars().next() {
            for code in dictionary
                .single_syllable_codes_for_initial(initial)
                .take(decoder_defaults::MAX_ABBREVIATION_CODES)
            {
                if is_cancelled(cancellation) {
                    return None;
                }
                let mut accepted = false;
                rules.for_each_abbreviation_prefix(&code, |length| {
                    accepted |= length == 1;
                });
                if !accepted {
                    continue;
                }
                let spelling_penalty = ranking_defaults::SPELLING_ABBREVIATION_PENALTY_Q16;
                for entry in dictionary.lookup(&code, usize::MAX) {
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    if !yivacy_types::is_single_candidate_char(entry.text())
                        || excluded_texts.is_some_and(|texts| texts.contains(entry.text()))
                    {
                        continue;
                    }
                    collector.push_entry(
                        entry,
                        consumed_code_len,
                        &code,
                        spelling_penalty,
                        vec![CandidateAttribute::Abbreviation],
                        CandidateMatchKind::Abbreviation,
                    );
                }
            }
        }
    }
    let spelling_limit = if has_context {
        usize::MAX
    } else {
        (limit * 4).max(64)
    };
    let spelling_matches = dictionary.codes_matching_spelling(
        abbreviation,
        rules,
        decoder_defaults::MAX_SPELLING_STATES,
        spelling_limit,
        cancellation,
    )?;
    if is_cancelled(cancellation) {
        return None;
    }
    for spelling_match in spelling_matches {
        if is_cancelled(cancellation) {
            return None;
        }
        let spelling_penalty = spelling_match.match_penalty;
        for entry in dictionary.lookup_key(spelling_match.key_id, usize::MAX) {
            if is_cancelled(cancellation) {
                return None;
            }
            if (single_initial && !yivacy_types::is_single_candidate_char(entry.text()))
                || excluded_texts.is_some_and(|texts| texts.contains(entry.text()))
            {
                continue;
            }
            collector.push_entry(
                entry,
                consumed_code_len,
                entry.code(),
                spelling_penalty,
                vec![CandidateAttribute::Abbreviation],
                CandidateMatchKind::Abbreviation,
            );
        }
    }
    sort_and_dedup_candidates(&mut collector.candidates);
    retain_stratified_abbreviation_words(dictionary, &mut collector.candidates, limit);
    (!is_cancelled(cancellation)).then_some(collector.candidates)
}

const ABBREVIATION_STRATA_RESERVE: usize = 2;

/// Keeps all single characters and distributes word quota across distinct target
/// syllable counts before filling remaining capacity by global score order.
fn retain_stratified_abbreviation_words(
    dictionary: &MemoryDictionary,
    candidates: &mut Vec<RecalledCandidate>,
    limit: usize,
) {
    let mut singles = Vec::new();
    let mut words = Vec::new();
    for item in candidates.drain(..) {
        if yivacy_types::is_single_candidate_char(&item.candidate.text) {
            singles.push(item);
        } else {
            words.push(item);
        }
    }
    if words.len() > limit {
        let mut groups: Vec<(usize, Vec<usize>)> = Vec::new();
        for (index, item) in words.iter().enumerate() {
            let syl_len = item
                .key_id
                .map_or(0, |key_id| dictionary.key_syllables(key_id).len());
            if let Some((_, indices)) = groups.iter_mut().find(|(len, _)| *len == syl_len) {
                indices.push(index);
            } else {
                groups.push((syl_len, vec![index]));
            }
        }
        if groups.len() > 1 {
            let mut keep = vec![false; words.len()];
            let mut kept_count = 0usize;
            for round in 0..ABBREVIATION_STRATA_RESERVE {
                for (_, indices) in &groups {
                    if kept_count >= limit {
                        break;
                    }
                    if let Some(&idx) = indices.get(round) {
                        if !keep[idx] {
                            keep[idx] = true;
                            kept_count += 1;
                        }
                    }
                }
            }
            for item_keep in &mut keep {
                if kept_count >= limit {
                    break;
                }
                if !*item_keep {
                    *item_keep = true;
                    kept_count += 1;
                }
            }
            let mut idx = 0usize;
            words.retain(|_| {
                let retained = keep[idx];
                idx += 1;
                retained
            });
        } else {
            words.truncate(limit);
        }
    }
    candidates.extend(singles);
    candidates.extend(words);
    candidates.sort_by(|left, right| recall_order(&left.candidate, &right.candidate));
}

struct PrefixBaseScore {
    weight_scale: DictionaryWeightScale,
    stripped_len: usize,
    consumed_code_len: u16,
}

impl PrefixBaseScore {
    fn new(dictionary: &MemoryDictionary, input_len: usize) -> Self {
        Self {
            weight_scale: DictionaryWeightScale::new(dictionary),
            stripped_len: input_len,
            consumed_code_len: u16::try_from(input_len).unwrap_or(u16::MAX),
        }
    }

    fn row_score(&self, weight: i32, code_len: usize) -> i32 {
        self.score(self.weight_scale.score_q16(weight), code_len)
    }

    fn score(&self, weight_score: i32, code_len: usize) -> i32 {
        let remaining =
            i32::try_from(code_len.saturating_sub(self.stripped_len)).unwrap_or(i32::MAX);
        weight_score.saturating_sub(
            remaining.saturating_mul(ranking_defaults::PREFIX_COMPLETION_PENALTY_PER_LETTER_Q16),
        )
    }

    fn candidate(&self, entry: DictionaryEntryView<'_>, base_score: i32) -> RecalledCandidate {
        let match_kind = if !entry.reading_is_authoritative()
            && entry.code().chars().count() == self.stripped_len
        {
            CandidateMatchKind::FullSpelling
        } else {
            CandidateMatchKind::PrefixCompletion
        };
        RecalledCandidate {
            candidate: recall_candidate(
                entry,
                self.consumed_code_len,
                entry.code(),
                base_score,
                Vec::new(),
            ),
            key_id: Some(entry.key_id()),
            match_kind,
        }
    }
}

/// Runtime adjustments that bound the score of prefix rows.
pub(crate) struct PrefixScoreBounds {
    pub(crate) context_adjustment_upper_q16: i32,
    pub(crate) flattened_code_len: usize,
    pub(crate) complete_code_exists: bool,
}

impl PrefixScoreBounds {
    fn supports(&self) -> bool {
        ranking_defaults::Q16_SCORE_UNIT >= 0
            && ranking_defaults::PREFIX_COMPLETION_PENALTY_PER_LETTER_Q16 >= 0
            && ranking_defaults::COMPLETE_CODE_EXTENSION_PENALTY_Q16 >= 0
    }

    fn apply(&self, mut score: i32, code_len: usize) -> i32 {
        score = score.saturating_add(self.context_adjustment_upper_q16);
        subtract_prefix_penalties(
            score,
            self.complete_code_exists && code_len > self.flattened_code_len,
        )
    }
}

/// Recalls entries whose code begins with the query.
///
/// Passing bounds certifies that ranking stays at or below the upper score.
pub(crate) fn prefix_candidates(
    dictionary: &MemoryDictionary,
    code: &str,
    options: RecallOptions<'_>,
    bounds: Option<PrefixScoreBounds>,
    rank: impl FnMut(&mut Candidate),
) -> Option<Vec<RecalledCandidate>> {
    let RecallOptions {
        limit,
        excluded_texts,
        has_context: _,
        cancellation,
    } = options;
    let limit = limit.min(decoder_defaults::MAX_PREFIX_ENTRIES);
    if code.is_empty() || limit == 0 {
        return Some(Vec::new());
    }
    if is_cancelled(cancellation) {
        return None;
    }
    let Some(root) = dictionary.prefix_index_root() else {
        return Some(Vec::new());
    };
    let mut stripped_code = String::with_capacity(code.len());
    let mut boundary_offsets = Vec::new();
    for ch in code.chars() {
        if ch == '\'' {
            if !stripped_code.is_empty()
                && boundary_offsets.last().copied() != Some(stripped_code.len())
            {
                boundary_offsets.push(stripped_code.len());
            }
        } else {
            stripped_code.push(ch);
        }
    }
    if stripped_code.is_empty() {
        return Some(Vec::new());
    }
    let input_len = code.chars().count();
    let stripped_len = stripped_code.chars().count();
    let mut recall = PrefixRecall::new(
        dictionary,
        input_len,
        limit,
        excluded_texts,
        rank,
        cancellation,
    )
    .with_stripped_query(stripped_len, &boundary_offsets);
    if input_len == 1 {
        if let Some(initial) = code.chars().next() {
            for full_code in dictionary
                .single_syllable_codes_for_initial(initial)
                .take(decoder_defaults::MAX_PREFIX_CODES)
            {
                recall.collect(
                    root,
                    &dictionary.exact_code_range(&full_code),
                    PrefixRowClass::Single,
                )?;
            }
        }
    } else {
        let keys = dictionary.prefix_code_range(&stripped_code);
        if let Some(bounds) = bounds.filter(|bounds| bounds.supports()) {
            recall.collect(root, &keys, PrefixRowClass::Single)?;
            recall.search_words(root, &keys, &bounds)?;
        } else {
            // Context scoring can raise any row's score. Visit all matching
            // rows in lexical order when a score bound is unavailable.
            recall.collect(root, &keys, PrefixRowClass::Any)?;
        }
    }
    let candidates = recall.selection.finish();
    (!is_cancelled(cancellation)).then_some(candidates)
}

#[derive(Clone, Copy)]
enum PrefixRowClass {
    Any,
    Single,
}

impl PrefixRowClass {
    fn may_match(self, summary: PrefixIndexSummary) -> bool {
        match self {
            Self::Any => true,
            Self::Single => summary.contains_single,
        }
    }

    fn matches(self, is_single_char: bool) -> bool {
        match self {
            Self::Any => true,
            Self::Single => is_single_char,
        }
    }
}

fn entry_respects_boundaries(entry: DictionaryEntryView<'_>, boundary_offsets: &[usize]) -> bool {
    if boundary_offsets.is_empty() || !entry.reading_is_authoritative() {
        return true;
    }
    let mut boundary_idx = 0usize;
    let mut offset = 0usize;
    for syllable in entry.syllables() {
        offset += syllable.len();
        if boundary_offsets
            .get(boundary_idx)
            .is_some_and(|&boundary| boundary < offset)
        {
            return false;
        }
        if boundary_offsets
            .get(boundary_idx)
            .is_some_and(|&boundary| boundary == offset)
        {
            boundary_idx += 1;
            if boundary_idx == boundary_offsets.len() {
                return true;
            }
        }
    }
    false
}

struct PrefixRecall<'a, Rank> {
    scoring: PrefixBaseScore,
    boundary_offsets: &'a [usize],
    excluded_texts: Option<&'a HashSet<String>>,
    selection: RecallSelection,
    rank: Rank,
    cancellation: Option<&'a AtomicBool>,
    #[cfg(test)]
    visited_word_rows: usize,
}

impl<'a, Rank: FnMut(&mut Candidate)> PrefixRecall<'a, Rank> {
    fn new(
        dictionary: &'a MemoryDictionary,
        input_len: usize,
        limit: usize,
        excluded_texts: Option<&'a HashSet<String>>,
        rank: Rank,
        cancellation: Option<&'a AtomicBool>,
    ) -> Self {
        Self {
            scoring: PrefixBaseScore::new(dictionary, input_len),
            boundary_offsets: &[],
            excluded_texts,
            selection: RecallSelection::new(limit),
            rank,
            cancellation,
            #[cfg(test)]
            visited_word_rows: 0,
        }
    }

    fn is_excluded(&self, text: &str) -> bool {
        self.excluded_texts
            .is_some_and(|texts| texts.contains(text))
    }

    fn with_stripped_query(mut self, stripped_len: usize, boundary_offsets: &'a [usize]) -> Self {
        self.scoring.stripped_len = stripped_len;
        self.boundary_offsets = boundary_offsets;
        self
    }

    fn collect(
        &mut self,
        node: PrefixIndexNode<'_>,
        keys: &Range<usize>,
        class: PrefixRowClass,
    ) -> Option<()> {
        if !overlaps_prefix_keys(node, keys) || !class.may_match(node.summary()) {
            return Some(());
        }
        if is_cancelled(self.cancellation) {
            return None;
        }
        if let Some(children) = node.children() {
            for child in children {
                self.collect(child, keys, class)?;
            }
        } else {
            for entry in node.rows(keys.clone()) {
                if is_cancelled(self.cancellation) {
                    return None;
                }
                if !entry_respects_boundaries(entry, self.boundary_offsets)
                    || self.is_excluded(entry.text())
                {
                    continue;
                }
                let is_single = yivacy_types::is_single_candidate_char(entry.text());
                if class.matches(is_single) {
                    let score = self
                        .scoring
                        .row_score(entry.weight(), entry.code().chars().count());
                    self.insert(entry, score);
                }
            }
        }
        Some(())
    }

    fn insert(&mut self, entry: DictionaryEntryView<'_>, base_score: i32) {
        let mut item = self.scoring.candidate(entry, base_score);
        (self.rank)(&mut item.candidate);
        self.selection.insert(item);
    }

    fn search_words(
        &mut self,
        root: PrefixIndexNode<'_>,
        keys: &Range<usize>,
        bounds: &PrefixScoreBounds,
    ) -> Option<()> {
        let mut pending = BinaryHeap::new();
        if let Some(root) = pending_prefix(root, keys, &self.scoring, bounds) {
            pending.push(root);
        }
        while let Some(PendingPrefix { upper_score, node }) = pending.pop() {
            if is_cancelled(self.cancellation) {
                return None;
            }
            if self
                .selection
                .word_floor()
                .is_some_and(|floor| upper_score < floor)
            {
                break;
            }
            if let Some(children) = node.children() {
                let floor = self.selection.word_floor();
                pending.extend(children.into_iter().filter_map(|child| {
                    pending_prefix(child, keys, &self.scoring, bounds)
                        .filter(|child| floor.is_none_or(|floor| child.upper_score >= floor))
                }));
                continue;
            }
            for entry in node.rows(keys.clone()) {
                #[cfg(test)]
                {
                    self.visited_word_rows += 1;
                }
                if is_cancelled(self.cancellation) {
                    return None;
                }
                if yivacy_types::is_single_candidate_char(entry.text())
                    || !entry_respects_boundaries(entry, self.boundary_offsets)
                    || self.is_excluded(entry.text())
                {
                    continue;
                }
                let code_len = entry.code().chars().count();
                let score = self.scoring.row_score(entry.weight(), code_len);
                let upper_score = bounds.apply(score, code_len);
                if self
                    .selection
                    .word_floor()
                    .is_some_and(|floor| upper_score < floor)
                {
                    continue;
                }
                self.insert(entry, score);
            }
        }
        Some(())
    }
}

fn overlaps_prefix_keys(node: PrefixIndexNode<'_>, keys: &Range<usize>) -> bool {
    let range = node.key_range();
    keys.start < keys.end && range.start < keys.end && keys.start < range.end
}

fn pending_prefix<'a>(
    node: PrefixIndexNode<'a>,
    keys: &Range<usize>,
    scoring: &PrefixBaseScore,
    bounds: &PrefixScoreBounds,
) -> Option<PendingPrefix<'a>> {
    if !overlaps_prefix_keys(node, keys) {
        return None;
    }
    let words = node.summary().words?;
    let mut weight_score = scoring.weight_scale.score_q16(words.max_weight);
    if words.has_zero_weight && words.max_weight > 0 {
        weight_score = weight_score.max(scoring.weight_scale.score_q16(0));
    }
    // Smallest deductions give an admissible upper bound across all rows in this subtree.
    let score = scoring.score(weight_score, words.min_code_len);
    let upper_score = bounds.apply(score, words.min_code_len);
    Some(PendingPrefix { upper_score, node })
}

struct PendingPrefix<'a> {
    upper_score: i32,
    node: PrefixIndexNode<'a>,
}

impl Ord for PendingPrefix<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.upper_score.cmp(&other.upper_score)
    }
}

impl PartialOrd for PendingPrefix<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for PendingPrefix<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for PendingPrefix<'_> {}

fn is_broken_syllable_boundary(analysis: &SegmentationAnalysis, boundary: usize) -> bool {
    let next_edges = analysis.pinyin_graph.edges_from(boundary);
    let has_ambiguous_seam = next_edges.iter().any(|edge| edge.is_ambiguous_seam);
    if !has_ambiguous_seam {
        return false;
    }
    !next_edges.iter().any(|edge| {
        edge.syllable.is_some()
            && edge.correction_edits == 0
            && !edge.is_partial
            && !edge.is_fuzzy
            && !edge.is_ambiguous_seam
    })
}

/// Scores leading choices from the refresh's shared analysis before pruning.
pub(crate) fn prefix_unit_candidates_with_ranking(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    limit: usize,
    has_context: bool,
    mut rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<RecalledCandidate>> {
    let code = analysis.code();
    if code.is_empty() || limit == 0 {
        return Some(Vec::new());
    }
    analysis.assert_dictionary(dictionary);
    if is_cancelled(cancellation) {
        return None;
    }
    let code_len = code.chars().count();
    let limit = limit.min(decoder_defaults::MAX_PARTIAL_WORD_CANDIDATES);
    let weight_scale = DictionaryWeightScale::new(dictionary);
    let mut selection = RecallSelection::new(limit);
    let edges = &analysis.edges;
    for edge in edges.iter().filter(|edge| {
        edge.start == 0
            && edge.end < code_len
            && edge.kind == SegmentKind::Exact
            && !(analysis.full_spelling_coverage && edge.is_abbreviation)
            && !is_broken_syllable_boundary(analysis, edge.end)
    }) {
        if is_cancelled(cancellation) {
            return None;
        }
        let consumed_code_len = u16::try_from(edge.end).unwrap_or(u16::MAX);
        let uncovered_penalty = (code_len.saturating_sub(edge.end) as i32)
            .saturating_mul(ranking_defaults::INCOMPLETE_CODE_PENALTY_Q16);
        for entry in lookup_edge_entries(dictionary, edge, usize::MAX) {
            if is_cancelled(cancellation) {
                return None;
            }
            if edge.penalize_embedded_ascii && entry.text().is_ascii() {
                continue;
            }
            let raw_score = weight_scale
                .score_q16(entry.weight())
                .saturating_sub(edge.penalty_q16);
            if !has_context && !yivacy_types::is_single_candidate_char(entry.text()) {
                let adjusted = raw_score.saturating_sub(uncovered_penalty);
                if selection.word_floor().is_some_and(|floor| adjusted < floor) {
                    continue;
                }
            }
            let mut candidate = recall_candidate(
                entry,
                consumed_code_len,
                entry.code(),
                raw_score,
                Vec::new(),
            );
            rank(&mut candidate);
            selection.insert(RecalledCandidate {
                candidate,
                key_id: Some(entry.key_id()),
                match_kind: CandidateMatchKind::PartialSelection,
            });
        }
    }
    (!is_cancelled(cancellation)).then(|| selection.finish())
}

/// Keeps every single-character candidate and up to `limit` word or phrase candidates.
/// The input must already be in the desired display order.
pub(crate) fn retain_candidate_budget_by<T>(
    items: &mut Vec<T>,
    limit: usize,
    mut as_candidate: impl FnMut(&T) -> &Candidate,
) {
    let mut retained_words = 0usize;
    items.retain(|item| {
        let candidate = as_candidate(item);
        if yivacy_types::is_single_candidate_char(&candidate.text) {
            true
        } else if retained_words < limit {
            retained_words += 1;
            true
        } else {
            false
        }
    });
}

struct RecallCollector<F> {
    weight_scale: DictionaryWeightScale,
    rank: F,
    candidates: Vec<RecalledCandidate>,
}

impl<F: FnMut(&mut Candidate)> RecallCollector<F> {
    fn new(dictionary: &MemoryDictionary, rank: F) -> Self {
        Self {
            weight_scale: DictionaryWeightScale::new(dictionary),
            rank,
            candidates: Vec::new(),
        }
    }

    fn push_entry(
        &mut self,
        entry: DictionaryEntryView<'_>,
        consumed_code_len: u16,
        code: &str,
        penalty_q16: i32,
        attributes: Vec<CandidateAttribute>,
        match_kind: CandidateMatchKind,
    ) {
        let score = self
            .weight_scale
            .score_q16(entry.weight())
            .saturating_sub(penalty_q16);
        let mut candidate = recall_candidate(entry, consumed_code_len, code, score, attributes);
        (self.rank)(&mut candidate);
        self.candidates.push(RecalledCandidate {
            candidate,
            key_id: Some(entry.key_id()),
            match_kind,
        });
    }
}

/// Builds one dictionary recall candidate; ids are assigned after ranking.
fn recall_candidate(
    entry: DictionaryEntryView<'_>,
    consumed_code_len: u16,
    code: &str,
    score_q16: i32,
    attributes: Vec<CandidateAttribute>,
) -> Candidate {
    Candidate {
        id: 0,
        text: entry.text().to_owned(),
        consumed_code_len,
        code: code.to_owned(),
        source: CandidateSource::Dictionary,
        score_q16,
        attributes,
        annotation: entry.annotation().map(str::to_owned),
    }
}

fn sort_and_dedup_candidates(candidates: &mut Vec<RecalledCandidate>) {
    candidates.sort_by(|left, right| recall_order(&left.candidate, &right.candidate));
    let mut identities: HashMap<(String, u16), usize> =
        HashMap::with_capacity_and_hasher(candidates.len(), Default::default());
    let mut deduped: Vec<RecalledCandidate> = Vec::with_capacity(candidates.len());
    for item in candidates.drain(..) {
        let key = (
            item.candidate.text.clone(),
            item.candidate.consumed_code_len,
        );
        if let Some(&kept_idx) = identities.get(&key) {
            if item.match_kind == CandidateMatchKind::FullSpelling
                && deduped[kept_idx].match_kind == CandidateMatchKind::Abbreviation
            {
                deduped[kept_idx].match_kind = CandidateMatchKind::FullSpelling;
            }
            let kept = &mut deduped[kept_idx];
            kept.candidate
                .attributes
                .retain(|attribute| *attribute != CandidateAttribute::Abbreviation);
            if kept.match_kind == CandidateMatchKind::Abbreviation {
                kept.candidate
                    .attributes
                    .push(CandidateAttribute::Abbreviation);
                kept.candidate.attributes.sort_unstable();
            }
        } else {
            identities.insert(key, deduped.len());
            deduped.push(item);
        }
    }
    *candidates = deduped;
}

fn recall_order(left: &Candidate, right: &Candidate) -> Ordering {
    candidate_order(left, right).then_with(|| right.consumed_code_len.cmp(&left.consumed_code_len))
}

/// Retains all distinct single characters and the best word identities while scanning.
pub(super) struct RecallSelection {
    singles: HashMap<(String, u16), RecalledCandidate>,
    words: Vec<RecalledCandidate>,
    limit: usize,
}

impl RecallSelection {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            singles: HashMap::default(),
            words: Vec::with_capacity(limit),
            limit,
        }
    }

    pub(super) fn insert(&mut self, item: RecalledCandidate) {
        if yivacy_types::is_single_candidate_char(&item.candidate.text) {
            let identity = (
                item.candidate.text.clone(),
                item.candidate.consumed_code_len,
            );
            match self.singles.entry(identity) {
                Entry::Occupied(mut entry) => {
                    if recall_order(&item.candidate, &entry.get().candidate).is_lt() {
                        entry.insert(item);
                    }
                }
                Entry::Vacant(entry) => {
                    entry.insert(item);
                }
            }
            return;
        }
        if self.words.len() == self.limit
            && !recall_order(
                &item.candidate,
                &self.words.last().expect("full word selection").candidate,
            )
            .is_lt()
        {
            return;
        }
        if let Some(index) = self.words.iter().position(|existing| {
            existing.candidate.text == item.candidate.text
                && existing.candidate.consumed_code_len == item.candidate.consumed_code_len
        }) {
            if !recall_order(&item.candidate, &self.words[index].candidate).is_lt() {
                return;
            }
            self.words.remove(index);
        }
        let index = self.words.partition_point(|existing| {
            !recall_order(&item.candidate, &existing.candidate).is_lt()
        });
        self.words.insert(index, item);
        self.words.truncate(self.limit);
    }

    fn word_floor(&self) -> Option<i32> {
        (self.words.len() == self.limit).then(|| {
            self.words
                .last()
                .expect("full word selection")
                .candidate
                .score_q16
        })
    }

    pub(super) fn finish(self) -> Vec<RecalledCandidate> {
        let mut result: Vec<_> = self.singles.into_values().chain(self.words).collect();
        result.sort_by(|left, right| recall_order(&left.candidate, &right.candidate));
        result
    }
}

/// Orders candidates by descending score, then by the shared tie-breakers.
pub(crate) fn candidate_order(left: &Candidate, right: &Candidate) -> Ordering {
    right
        .score_q16
        .cmp(&left.score_q16)
        .then_with(|| left.code.chars().count().cmp(&right.code.chars().count()))
        .then_with(|| left.text.cmp(&right.text))
        .then_with(|| left.code.cmp(&right.code))
        .then_with(|| left.attributes.cmp(&right.attributes))
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(recall);
}
