//! Exact, abbreviation, and prefix candidate recall.

use crate::analysis::{lookup_edge_entries, SegmentationAnalysis};
use crate::entry::{candidate_order, CandidateMatchKind, RankedEntry};
use crate::scoring::PrefixScoreBounds;
use crate::unigram::DictionaryWeightScale;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::hash_map::Entry;
use std::collections::BinaryHeap;
use std::ops::Range;
use std::sync::atomic::AtomicBool;
use yivacy_dict::{DictionaryEntryView, MemoryDictionary, PrefixIndexNode, PrefixIndexSummary};
use yivacy_pinyin::SpellingRules;
use yivacy_rules::{decoder_defaults, ranking_defaults};

use yivacy_types::{
    is_cancelled, single_candidate_char, Candidate, CandidateAttribute, CandidateSource,
    SegmentKind,
};

/// Scores exact whole-input rows from the refresh graph, retaining authoritative
/// syllable distinctions and each row's spelling penalty.
#[cfg(test)]
pub(crate) fn exact_candidates_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<RankedEntry>> {
    exact_candidates_inner(dictionary, analysis, rank, None, cancellation)
}

/// Scores exact whole-input rows and collects all exact dictionary texts in one pass.
pub(crate) fn exact_candidates_and_texts_with_analysis<'a>(
    dictionary: &'a MemoryDictionary,
    analysis: &SegmentationAnalysis,
    rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<(Vec<RankedEntry>, HashSet<&'a str>)> {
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

fn exact_candidates_inner<'a>(
    dictionary: &'a MemoryDictionary,
    analysis: &SegmentationAnalysis,
    rank: impl FnMut(&mut Candidate),
    mut direct_texts: Option<&mut HashSet<&'a str>>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<RankedEntry>> {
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
                texts.insert(entry.text());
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
    pub(crate) excluded_texts: Option<&'a HashSet<&'a str>>,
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
) -> Option<Vec<RankedEntry>> {
    abbreviation_candidates_inner(
        dictionary,
        abbreviation,
        rules,
        options,
        rank,
        #[cfg(test)]
        None,
    )
}

#[inline]
fn abbreviation_candidates_inner(
    dictionary: &MemoryDictionary,
    abbreviation: &str,
    rules: &SpellingRules,
    options: RecallOptions<'_>,
    rank: impl FnMut(&mut Candidate),
    #[cfg(test)] test_search: Option<(usize, bool)>,
) -> Option<Vec<RankedEntry>> {
    let (single_initial_limit, force_general_search) =
        (decoder_defaults::MAX_ABBREVIATION_CODES, false);
    #[cfg(test)]
    let (single_initial_limit, force_general_search) =
        test_search.unwrap_or((single_initial_limit, force_general_search));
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
    let mut search_general = true;
    if let Some(initial) = abbreviation.chars().next().filter(|_| single_initial) {
        let mut terminals = dictionary.single_syllable_terminals_for_initial(initial);
        search_general = false;
        for (code, key_id) in terminals.by_ref().take(single_initial_limit) {
            if is_cancelled(cancellation) {
                return None;
            }
            let mut accepted = false;
            rules.for_each_abbreviation_prefix(code, |length| {
                accepted |= length == 1;
            });
            if !accepted {
                continue;
            }
            search_general |= dictionary.key_code(key_id) != code;
            let spelling_penalty = ranking_defaults::SPELLING_ABBREVIATION_PENALTY_Q16;
            for entry in dictionary.lookup(code, usize::MAX) {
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
                    code,
                    spelling_penalty,
                    vec![CandidateAttribute::Abbreviation],
                    CandidateMatchKind::Abbreviation,
                );
            }
        }
        // One input character normally reaches only one terminal. The flattened lookup
        // above already covers those rows, unless capped or the trie key names another code.
        search_general |= terminals.next().is_some();
    }
    let spelling_matches = if force_general_search || search_general {
        let spelling_limit = if has_context {
            usize::MAX
        } else {
            (limit * 4).max(64)
        };
        dictionary.codes_matching_spelling(
            abbreviation,
            rules,
            decoder_defaults::MAX_SPELLING_STATES,
            spelling_limit,
            cancellation,
        )?
    } else {
        Vec::new()
    };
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
    candidates: &mut Vec<RankedEntry>,
    limit: usize,
) {
    if candidates.len() <= limit {
        return;
    }
    let word_count = candidates
        .iter()
        .filter(|item| !yivacy_types::is_single_candidate_char(&item.candidate.text))
        .count();
    if word_count <= limit {
        return;
    }
    let mut groups: Vec<(usize, Vec<usize>)> = Vec::new();
    for (index, item) in candidates.iter().enumerate() {
        if yivacy_types::is_single_candidate_char(&item.candidate.text) {
            continue;
        }
        let syl_len = item
            .key_id
            .map_or(0, |key_id| dictionary.key_syllables(key_id).len());
        if let Some((_, indices)) = groups.iter_mut().find(|(len, _)| *len == syl_len) {
            indices.push(index);
        } else {
            groups.push((syl_len, vec![index]));
        }
    }
    let mut reserved = vec![false; candidates.len()];
    let mut remaining = limit;
    for round in 0..ABBREVIATION_STRATA_RESERVE {
        for (_, indices) in &groups {
            if remaining == 0 {
                break;
            }
            if let Some(&index) = indices.get(round) {
                reserved[index] = true;
                remaining -= 1;
            }
        }
    }
    let mut index = 0;
    candidates.retain(|item| {
        let keep = reserved[index] || yivacy_types::is_single_candidate_char(&item.candidate.text);
        index += 1;
        if keep || remaining == 0 {
            keep
        } else {
            remaining -= 1;
            true
        }
    });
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

    fn match_kind(&self, entry: DictionaryEntryView<'_>) -> CandidateMatchKind {
        if !entry.reading_is_authoritative() && entry.code().chars().count() == self.stripped_len {
            CandidateMatchKind::FullSpelling
        } else {
            CandidateMatchKind::PrefixCompletion
        }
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
) -> Option<Vec<RankedEntry>> {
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
    let mut boundary_offsets = Vec::new();
    let stripped_code: Cow<'_, str> = if code.contains('\'') {
        let mut stripped = String::with_capacity(code.len());
        for ch in code.chars() {
            if ch == '\'' {
                if !stripped.is_empty() && boundary_offsets.last().copied() != Some(stripped.len())
                {
                    boundary_offsets.push(stripped.len());
                }
            } else {
                stripped.push(ch);
            }
        }
        Cow::Owned(stripped)
    } else {
        Cow::Borrowed(code)
    };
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
                    &dictionary.exact_code_range(full_code),
                    PrefixRowClass::Single,
                )?;
            }
        }
    } else {
        let keys = dictionary.prefix_code_range(&stripped_code);
        if let Some(bounds) = bounds {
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
    excluded_texts: Option<&'a HashSet<&'a str>>,
    selection: RecallSelection<'a>,
    scratch: Candidate,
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
        excluded_texts: Option<&'a HashSet<&'a str>>,
        rank: Rank,
        cancellation: Option<&'a AtomicBool>,
    ) -> Self {
        Self {
            scoring: PrefixBaseScore::new(dictionary, input_len),
            boundary_offsets: &[],
            excluded_texts,
            selection: RecallSelection::new(limit),
            scratch: empty_candidate(),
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
        node: PrefixIndexNode<'a>,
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
                let text = entry.text();
                if !entry_respects_boundaries(entry, self.boundary_offsets)
                    || self.is_excluded(text)
                {
                    continue;
                }
                let single_char = single_candidate_char(text);
                if class.matches(single_char.is_some()) {
                    let score = self
                        .scoring
                        .row_score(entry.weight(), entry.code().chars().count());
                    self.insert(entry, single_char, score);
                }
            }
        }
        Some(())
    }

    fn insert(
        &mut self,
        entry: DictionaryEntryView<'a>,
        single_char: Option<char>,
        base_score: i32,
    ) {
        let match_kind = self.scoring.match_kind(entry);
        fill_candidate(
            &mut self.scratch,
            entry,
            self.scoring.consumed_code_len,
            entry.code(),
            base_score,
        );
        (self.rank)(&mut self.scratch);
        self.selection.insert_with_scratch(
            entry.text(),
            single_char,
            entry.key_id(),
            match_kind,
            &mut self.scratch,
        );
    }

    fn search_words(
        &mut self,
        root: PrefixIndexNode<'a>,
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
                let text = entry.text();
                if single_candidate_char(text).is_some()
                    || !entry_respects_boundaries(entry, self.boundary_offsets)
                    || self.is_excluded(text)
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
                self.insert(entry, None, score);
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
) -> Option<Vec<RankedEntry>> {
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
    let mut scratch = empty_candidate();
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
            let text = entry.text();
            if edge.penalize_embedded_ascii && text.is_ascii() {
                continue;
            }
            let raw_score = weight_scale
                .score_q16(entry.weight())
                .saturating_sub(edge.penalty_q16);
            let single_char = single_candidate_char(text);
            if !has_context {
                let adjusted = raw_score.saturating_sub(uncovered_penalty);
                if let Some(ch) = single_char {
                    if selection.single_is_strictly_better(ch, consumed_code_len, adjusted) {
                        continue;
                    }
                } else if selection.word_floor().is_some_and(|floor| adjusted < floor) {
                    continue;
                }
            }
            fill_candidate(
                &mut scratch,
                entry,
                consumed_code_len,
                entry.code(),
                raw_score,
            );
            rank(&mut scratch);
            selection.insert_with_scratch(
                text,
                single_char,
                entry.key_id(),
                CandidateMatchKind::PartialSelection,
                &mut scratch,
            );
        }
    }
    (!is_cancelled(cancellation)).then(|| selection.finish_unsorted())
}

struct RecallCollector<F> {
    weight_scale: DictionaryWeightScale,
    rank: F,
    candidates: Vec<RankedEntry>,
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
        self.candidates.push(RankedEntry::recalled(
            candidate,
            Some(entry.key_id()),
            match_kind,
        ));
    }
}

fn empty_candidate() -> Candidate {
    Candidate {
        id: 0,
        text: String::new(),
        consumed_code_len: 0,
        code: String::new(),
        source: CandidateSource::Dictionary,
        score_q16: 0,
        attributes: Vec::new(),
        annotation: None,
    }
}

fn fill_candidate(
    candidate: &mut Candidate,
    entry: DictionaryEntryView<'_>,
    consumed_code_len: u16,
    code: &str,
    score_q16: i32,
) {
    candidate.id = 0;
    candidate.text.clear();
    candidate.text.push_str(entry.text());
    candidate.consumed_code_len = consumed_code_len;
    candidate.code.clear();
    candidate.code.push_str(code);
    candidate.source = CandidateSource::Dictionary;
    candidate.score_q16 = score_q16;
    candidate.attributes.clear();
    match entry.annotation() {
        Some(annotation) => {
            let dst = candidate.annotation.get_or_insert_with(String::new);
            dst.clear();
            dst.push_str(annotation);
        }
        None => candidate.annotation = None,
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

#[derive(Clone, Copy, Eq, PartialEq)]
enum DedupAction {
    Drop,
    Keep,
    NormalizeAttr,
    PromoteAndNormalize,
}

fn sort_and_dedup_candidates(candidates: &mut Vec<RankedEntry>) {
    if candidates.len() <= 1 {
        return;
    }
    candidates.sort_by(|left, right| recall_order(&left.candidate, &right.candidate));
    let mut actions = vec![DedupAction::Drop; candidates.len()];
    let mut identities: HashMap<(&str, u16), usize> =
        HashMap::with_capacity_and_hasher(candidates.len(), Default::default());
    for (idx, item) in candidates.iter().enumerate() {
        let key = (
            item.candidate.text.as_str(),
            item.candidate.consumed_code_len,
        );
        match identities.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(idx);
                actions[idx] = DedupAction::Keep;
            }
            Entry::Occupied(entry) => {
                let kept_idx = *entry.get();
                if item.match_kind == CandidateMatchKind::FullSpelling
                    && candidates[kept_idx].match_kind == CandidateMatchKind::Abbreviation
                {
                    actions[kept_idx] = DedupAction::PromoteAndNormalize;
                } else if actions[kept_idx] == DedupAction::Keep {
                    actions[kept_idx] = DedupAction::NormalizeAttr;
                }
            }
        }
    }
    drop(identities);
    let mut actions = actions.into_iter();
    candidates.retain_mut(|item| {
        let action = actions.next().expect("one dedup action per candidate");
        if action == DedupAction::Drop {
            return false;
        }
        if matches!(
            action,
            DedupAction::NormalizeAttr | DedupAction::PromoteAndNormalize
        ) {
            if action == DedupAction::PromoteAndNormalize {
                item.match_kind = CandidateMatchKind::FullSpelling;
            }
            item.candidate
                .attributes
                .retain(|attribute| *attribute != CandidateAttribute::Abbreviation);
            if item.match_kind == CandidateMatchKind::Abbreviation {
                item.candidate
                    .attributes
                    .push(CandidateAttribute::Abbreviation);
                item.candidate.attributes.sort_unstable();
            }
        }
        true
    });
}

fn recall_order(left: &Candidate, right: &Candidate) -> Ordering {
    candidate_order(left, right).then_with(|| right.consumed_code_len.cmp(&left.consumed_code_len))
}

struct WordSlot<'a> {
    entry: RankedEntry,
    text: &'a str,
    heap_pos: usize,
}

/// Retains all distinct single characters and the best word identities while scanning.
/// `heap` is a max-heap ordered by [`recall_order`], so `heap[0]` is always the worst word.
pub(super) struct RecallSelection<'a> {
    singles: HashMap<(char, u16), RankedEntry>,
    words: Vec<WordSlot<'a>>,
    word_map: HashMap<(&'a str, u16), usize>,
    heap: Vec<usize>,
    limit: usize,
}

impl<'a> RecallSelection<'a> {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            singles: HashMap::default(),
            words: Vec::with_capacity(limit),
            word_map: HashMap::with_capacity_and_hasher(limit, Default::default()),
            heap: Vec::with_capacity(limit),
            limit,
        }
    }

    fn word_is_worse(&self, a_slot: usize, b_slot: usize) -> bool {
        recall_order(
            &self.words[a_slot].entry.candidate,
            &self.words[b_slot].entry.candidate,
        )
        .is_gt()
    }

    fn swap_heap(&mut self, a: usize, b: usize) {
        self.heap.swap(a, b);
        let slot_a = self.heap[a];
        let slot_b = self.heap[b];
        self.words[slot_a].heap_pos = a;
        self.words[slot_b].heap_pos = b;
    }

    fn sift_up(&mut self, mut pos: usize) {
        while pos > 0 {
            let parent = (pos - 1) / 2;
            if self.word_is_worse(self.heap[pos], self.heap[parent]) {
                self.swap_heap(pos, parent);
                pos = parent;
            } else {
                break;
            }
        }
    }

    fn sift_down(&mut self, mut pos: usize) {
        let len = self.heap.len();
        loop {
            let left = pos * 2 + 1;
            if left >= len {
                break;
            }
            let right = left + 1;
            let mut worst = left;
            if right < len && self.word_is_worse(self.heap[right], self.heap[left]) {
                worst = right;
            }
            if self.word_is_worse(self.heap[worst], self.heap[pos]) {
                self.swap_heap(pos, worst);
                pos = worst;
            } else {
                break;
            }
        }
    }

    pub(super) fn insert_with_scratch(
        &mut self,
        text: &'a str,
        single_char: Option<char>,
        key_id: u32,
        match_kind: CandidateMatchKind,
        scratch: &mut Candidate,
    ) {
        if let Some(ch) = single_char {
            let identity = (ch, scratch.consumed_code_len);
            match self.singles.entry(identity) {
                Entry::Occupied(mut entry) => {
                    if recall_order(scratch, &entry.get().candidate).is_lt() {
                        let slot = entry.get_mut();
                        std::mem::swap(&mut slot.candidate, scratch);
                        slot.key_id = Some(key_id);
                        slot.match_kind = match_kind;
                    }
                }
                Entry::Vacant(entry) => {
                    let candidate = std::mem::replace(scratch, empty_candidate());
                    entry.insert(RankedEntry::recalled(candidate, Some(key_id), match_kind));
                }
            }
            return;
        }
        if self.limit == 0 {
            return;
        }
        if self.words.len() == self.limit
            && !recall_order(scratch, &self.words[self.heap[0]].entry.candidate).is_lt()
        {
            return;
        }
        let identity = (text, scratch.consumed_code_len);
        if let Some(&slot_idx) = self.word_map.get(&identity) {
            if !recall_order(scratch, &self.words[slot_idx].entry.candidate).is_lt() {
                return;
            }
            let slot = &mut self.words[slot_idx];
            std::mem::swap(&mut slot.entry.candidate, scratch);
            slot.entry.key_id = Some(key_id);
            slot.entry.match_kind = match_kind;
            let pos = slot.heap_pos;
            self.sift_down(pos);
            return;
        }
        if self.words.len() < self.limit {
            let slot_idx = self.words.len();
            let heap_pos = self.heap.len();
            let candidate = std::mem::replace(scratch, empty_candidate());
            self.words.push(WordSlot {
                entry: RankedEntry::recalled(candidate, Some(key_id), match_kind),
                text,
                heap_pos,
            });
            self.word_map.insert(identity, slot_idx);
            self.heap.push(slot_idx);
            self.sift_up(heap_pos);
        } else {
            let evict_slot = self.heap[0];
            let old_key = (
                self.words[evict_slot].text,
                self.words[evict_slot].entry.candidate.consumed_code_len,
            );
            self.word_map.remove(&old_key);
            let slot = &mut self.words[evict_slot];
            std::mem::swap(&mut slot.entry.candidate, scratch);
            slot.entry.key_id = Some(key_id);
            slot.entry.match_kind = match_kind;
            slot.text = text;
            self.word_map.insert(identity, evict_slot);
            self.sift_down(0);
        }
    }

    #[inline]
    fn single_is_strictly_better(&self, ch: char, consumed_code_len: u16, score_q16: i32) -> bool {
        self.singles
            .get(&(ch, consumed_code_len))
            .is_some_and(|existing| existing.candidate.score_q16 > score_q16)
    }

    fn word_floor(&self) -> Option<i32> {
        (self.limit > 0 && self.words.len() == self.limit)
            .then(|| self.words[self.heap[0]].entry.candidate.score_q16)
    }

    pub(super) fn finish_unsorted(self) -> Vec<RankedEntry> {
        let mut result = Vec::with_capacity(self.singles.len() + self.words.len());
        result.extend(self.singles.into_values());
        result.extend(self.words.into_iter().map(|slot| slot.entry));
        result
    }

    pub(super) fn finish(self) -> Vec<RankedEntry> {
        let mut result = self.finish_unsorted();
        result.sort_by(|left, right| recall_order(&left.candidate, &right.candidate));
        result
    }
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(recall);
}
