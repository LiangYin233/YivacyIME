//! Exact, abbreviation, and prefix candidate recall.

use yivacy_types::CandidateAttribute;

use super::analysis::{is_cancelled, lookup_edge_entries, SegmentationAnalysis};
use super::ranking::{multi_syllable_length_penalty, subtract_prefix_penalties};
use super::weights::{entry_score_q16, DictionaryWeightScale};
use std::cmp::Ordering;
use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, BinaryHeap, HashMap, HashSet};
use std::ops::Range;
use std::sync::atomic::AtomicBool;
use yivacy_dict::{DictionaryEntryView, MemoryDictionary, PrefixIndexNode, PrefixIndexSummary};
use yivacy_pinyin::SpellingRules;
use yivacy_rules::EngineParameters;

use yivacy_types::{Candidate, CandidateSource, SegmentKind};

/// Scores exact whole-input rows from the refresh graph, retaining authoritative
/// syllable distinctions and each row's spelling penalty.
pub fn exact_candidates_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    limit: usize,
    rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    exact_candidates_inner(dictionary, analysis, limit, rank, None, cancellation)
}

/// Scores exact whole-input rows and collects all exact dictionary texts in one pass.
pub(crate) fn exact_candidates_and_texts_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    limit: usize,
    rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<(Vec<Candidate>, BTreeSet<String>)> {
    let mut direct_texts = BTreeSet::new();
    let candidates = exact_candidates_inner(
        dictionary,
        analysis,
        limit,
        rank,
        Some(&mut direct_texts),
        cancellation,
    )?;
    Some((candidates, direct_texts))
}

fn exact_candidates_inner(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    limit: usize,
    mut rank: impl FnMut(&mut Candidate),
    mut direct_texts: Option<&mut BTreeSet<String>>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    let parameters = analysis.parameters();
    let limit = limit.min(parameters.decoder.max_word_candidates);
    let mut candidates = Vec::new();
    if (limit == 0 && direct_texts.is_none()) || analysis.code().is_empty() {
        return Some(candidates);
    }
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
        for entry in lookup_edge_entries(dictionary, edge, usize::MAX) {
            if is_cancelled(cancellation) {
                return None;
            }
            if let Some(texts) = direct_texts.as_deref_mut() {
                if !texts.contains(entry.text()) {
                    texts.insert(entry.text().to_owned());
                }
            }
            if limit == 0 {
                continue;
            }
            let mut candidate = recall_candidate(
                entry,
                consumed_code_len,
                entry.code(),
                entry_score_q16(
                    dictionary,
                    &parameters.ranking,
                    entry.weight(),
                    entry.text(),
                )
                .saturating_sub(edge.penalty_q16),
                if edge.penalty_q16 > 0 && edge.correction_edits == 0 {
                    vec![CandidateAttribute::Abbreviation]
                } else {
                    Vec::new()
                },
            );
            rank(&mut candidate);
            candidates.push(candidate);
        }
    }
    if limit > 0 {
        sort_dedup_and_limit_candidates(&mut candidates, limit);
        for (index, candidate) in candidates.iter_mut().enumerate() {
            candidate.id = (index as u32).saturating_add(1);
        }
    }
    (!is_cancelled(cancellation)).then_some(candidates)
}

/// Recalls complete entries through bounded mixed spelling paths.
pub fn abbreviation_candidates(
    dictionary: &MemoryDictionary,
    abbreviation: &str,
    parameters: &EngineParameters,
    rules: &SpellingRules,
    limit: usize,
    mut rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    let limit = limit.min(parameters.decoder.max_prefix_entries);
    if abbreviation.is_empty() || limit == 0 {
        return Some(Vec::new());
    }
    if is_cancelled(cancellation) {
        return None;
    }
    let mut candidates = Vec::new();
    let input_len = abbreviation.chars().count();
    let consumed_code_len = u16::try_from(input_len).unwrap_or(u16::MAX);
    let single_initial = input_len == 1;
    if single_initial {
        if let Some(initial) = abbreviation.chars().next() {
            for code in dictionary
                .single_syllable_codes_for_initial(initial)
                .take(parameters.decoder.max_abbreviation_codes)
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
                let spelling_penalty = parameters.ranking.spelling_abbreviation_penalty_q16;
                for entry in dictionary.lookup(&code, usize::MAX) {
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    if entry.text().chars().count() != 1 {
                        continue;
                    }
                    let mut candidate = recall_candidate(
                        entry,
                        consumed_code_len,
                        &code,
                        entry_score_q16(
                            dictionary,
                            &parameters.ranking,
                            entry.weight(),
                            entry.text(),
                        )
                        .saturating_sub(spelling_penalty),
                        vec![CandidateAttribute::Abbreviation],
                    );
                    rank(&mut candidate);
                    candidates.push(candidate);
                }
            }
        }
    }
    let spelling_matches = match cancellation {
        Some(token) => dictionary.codes_matching_spelling_cancellable(
            abbreviation,
            rules,
            parameters.decoder.max_spelling_states,
            usize::MAX,
            token,
        )?,
        None => dictionary.codes_matching_spelling(
            abbreviation,
            rules,
            parameters.decoder.max_spelling_states,
            usize::MAX,
        ),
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
            if single_initial && entry.text().chars().count() != 1 {
                continue;
            }
            let mut candidate = recall_candidate(
                entry,
                consumed_code_len,
                &spelling_match.code,
                entry_score_q16(
                    dictionary,
                    &parameters.ranking,
                    entry.weight(),
                    entry.text(),
                )
                .saturating_sub(spelling_penalty),
                vec![CandidateAttribute::Abbreviation],
            );
            rank(&mut candidate);
            candidates.push(candidate);
        }
    }
    sort_dedup_and_limit_candidates(&mut candidates, limit);
    (!is_cancelled(cancellation)).then_some(candidates)
}

struct PrefixBaseScore<'a> {
    parameters: &'a EngineParameters,
    weight_scale: DictionaryWeightScale,
    input_len: usize,
    consumed_code_len: u16,
}

impl<'a> PrefixBaseScore<'a> {
    fn new(
        dictionary: &'a MemoryDictionary,
        parameters: &'a EngineParameters,
        input_len: usize,
    ) -> Self {
        Self {
            parameters,
            weight_scale: DictionaryWeightScale::new(dictionary, &parameters.ranking),
            input_len,
            consumed_code_len: u16::try_from(input_len).unwrap_or(u16::MAX),
        }
    }

    fn row_score(&self, weight: i32, text_len: usize, code_len: usize) -> i32 {
        self.score(self.weight_scale.score_q16(weight), text_len, code_len)
    }

    fn score(&self, weight_score: i32, text_len: usize, code_len: usize) -> i32 {
        let remaining = i32::try_from(code_len.saturating_sub(self.input_len)).unwrap_or(i32::MAX);
        self.weight_scale
            .add_length_bonus(
                weight_score,
                text_len,
                self.parameters.ranking.length_bonus_per_character_q16,
            )
            .saturating_sub(
                remaining.saturating_mul(
                    self.parameters
                        .ranking
                        .prefix_completion_penalty_per_letter_q16,
                ),
            )
    }

    fn candidate(&self, entry: DictionaryEntryView<'_>, base_score: i32) -> Candidate {
        recall_candidate(
            entry,
            self.consumed_code_len,
            entry.code(),
            base_score,
            Vec::new(),
        )
    }
}

/// Runtime adjustments that bound the score of prefix rows.
pub struct PrefixScoreBounds {
    pub context_adjustment_upper_q16: i32,
    pub multi_syllable_query: bool,
    pub flattened_code_len: usize,
    pub complete_code_exists: bool,
}

impl PrefixScoreBounds {
    fn supports(&self, parameters: &EngineParameters) -> bool {
        let ranking = &parameters.ranking;
        ranking.q16_score_unit >= 0
            && ranking.length_bonus_per_character_q16 >= 0
            && ranking.prefix_completion_penalty_per_letter_q16 >= 0
            && (!self.multi_syllable_query || ranking.multi_syllable_length_discount_q16 >= 0)
            && ranking.complete_code_extension_penalty_q16 >= 0
    }

    fn apply(
        &self,
        mut score: i32,
        text_len: usize,
        code_len: usize,
        parameters: &EngineParameters,
    ) -> i32 {
        score = score.saturating_add(self.context_adjustment_upper_q16);
        if self.multi_syllable_query {
            score = score.saturating_sub(multi_syllable_length_penalty(text_len, parameters));
        }
        subtract_prefix_penalties(
            score,
            self.complete_code_exists && code_len > self.flattened_code_len,
            parameters,
        )
    }
}

/// Recalls entries whose code begins with the query.
///
/// Passing bounds certifies that ranking stays at or below the upper score.
pub fn prefix_candidates(
    dictionary: &MemoryDictionary,
    code: &str,
    parameters: &EngineParameters,
    limit: usize,
    rank: impl FnMut(&mut Candidate),
    bounds: Option<PrefixScoreBounds>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    let limit = limit.min(parameters.decoder.max_prefix_entries);
    if code.is_empty() || limit == 0 {
        return Some(Vec::new());
    }
    if is_cancelled(cancellation) {
        return None;
    }
    let Some(root) = dictionary.prefix_index_root() else {
        return Some(Vec::new());
    };
    let input_len = code.chars().count();
    let mut recall =
        PrefixRecall::new(dictionary, parameters, input_len, limit, rank, cancellation);
    if input_len == 1 {
        for full_code in dictionary
            .single_syllable_codes_for_initial(code.chars().next().expect("single char exists"))
            .take(parameters.decoder.max_prefix_codes)
        {
            recall.collect(
                root,
                &dictionary.exact_code_range(&full_code),
                PrefixRowClass::Single,
            )?;
        }
    } else {
        let keys = dictionary.prefix_code_range(code);
        if let Some(bounds) = bounds.filter(|bounds| bounds.supports(parameters)) {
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

    fn matches(self, text_len: usize) -> bool {
        match self {
            Self::Any => true,
            Self::Single => text_len == 1,
        }
    }
}

struct PrefixRecall<'a, Rank> {
    scoring: PrefixBaseScore<'a>,
    selection: RecallSelection,
    rank: Rank,
    cancellation: Option<&'a AtomicBool>,
    #[cfg(test)]
    visited_word_rows: usize,
}

impl<'a, Rank: FnMut(&mut Candidate)> PrefixRecall<'a, Rank> {
    fn new(
        dictionary: &'a MemoryDictionary,
        parameters: &'a EngineParameters,
        input_len: usize,
        limit: usize,
        rank: Rank,
        cancellation: Option<&'a AtomicBool>,
    ) -> Self {
        Self {
            scoring: PrefixBaseScore::new(dictionary, parameters, input_len),
            selection: RecallSelection::new(limit),
            rank,
            cancellation,
            #[cfg(test)]
            visited_word_rows: 0,
        }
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
                let text_len = entry.text().chars().count();
                if class.matches(text_len) {
                    let score = self.scoring.row_score(
                        entry.weight(),
                        text_len,
                        entry.code().chars().count(),
                    );
                    self.insert(entry, score);
                }
            }
        }
        Some(())
    }

    fn insert(&mut self, entry: DictionaryEntryView<'_>, base_score: i32) {
        let mut candidate = self.scoring.candidate(entry, base_score);
        (self.rank)(&mut candidate);
        self.selection.insert(candidate);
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
                let text_len = entry.text().chars().count();
                if text_len == 1 {
                    continue;
                }
                let code_len = entry.code().chars().count();
                let score = self.scoring.row_score(entry.weight(), text_len, code_len);
                let upper_score = bounds.apply(score, text_len, code_len, self.scoring.parameters);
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
    scoring: &PrefixBaseScore<'_>,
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
    // The largest length bonus and smallest deductions can come from
    // different rows. Applying both in scoring order bounds every row.
    let score = scoring.score(weight_score, words.max_text_len, words.min_code_len);
    let upper_score = bounds.apply(
        score,
        words.min_text_len,
        words.min_code_len,
        scoring.parameters,
    );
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

/// Scores leading choices from the refresh's shared analysis before pruning.
pub fn prefix_unit_candidates_with_ranking(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    limit: usize,
    mut rank: impl FnMut(&mut Candidate),
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Candidate>> {
    let code = analysis.code();
    if code.is_empty() || limit == 0 {
        return Some(Vec::new());
    }
    if is_cancelled(cancellation) {
        return None;
    }
    let parameters = analysis.parameters();
    let code_len = code.chars().count();
    let limit = limit.min(parameters.decoder.max_word_candidates);
    let mut candidates = Vec::new();
    let edges = &analysis.edges;
    for edge in edges
        .iter()
        .filter(|edge| edge.start == 0 && edge.end < code_len && edge.kind == SegmentKind::Exact)
    {
        if is_cancelled(cancellation) {
            return None;
        }
        let consumed_code_len = u16::try_from(edge.end).unwrap_or(u16::MAX);
        for entry in lookup_edge_entries(dictionary, edge, usize::MAX) {
            if is_cancelled(cancellation) {
                return None;
            }
            let mut candidate = recall_candidate(
                entry,
                consumed_code_len,
                entry.code(),
                entry_score_q16(
                    dictionary,
                    &parameters.ranking,
                    entry.weight(),
                    entry.text(),
                )
                .saturating_sub(edge.penalty_q16),
                Vec::new(),
            );
            rank(&mut candidate);
            candidates.push(candidate);
        }
    }
    sort_dedup_and_limit_candidates(&mut candidates, limit);
    (!is_cancelled(cancellation)).then_some(candidates)
}

/// Keeps every single-character candidate and up to `limit` word or phrase candidates.
/// The input must already be in the desired display order.
pub fn retain_candidate_budget(candidates: &mut Vec<Candidate>, limit: usize) {
    let mut retained_words = 0;
    candidates.retain(|candidate| {
        if candidate.text.chars().count() == 1 {
            true
        } else if retained_words < limit {
            retained_words += 1;
            true
        } else {
            false
        }
    });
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
        annotation: None,
    }
}

fn sort_dedup_and_limit_candidates(candidates: &mut Vec<Candidate>, limit: usize) {
    candidates.sort_by(recall_order);
    let mut identities = HashSet::new();
    candidates.retain(|candidate| {
        identities.insert((candidate.text.clone(), candidate.consumed_code_len))
    });
    retain_candidate_budget(candidates, limit);
}

fn recall_order(left: &Candidate, right: &Candidate) -> Ordering {
    candidate_order(left, right).then_with(|| right.consumed_code_len.cmp(&left.consumed_code_len))
}

/// Retains all distinct single characters and the best word identities while scanning.
pub(super) struct RecallSelection {
    singles: HashMap<(String, u16), Candidate>,
    words: Vec<Candidate>,
    limit: usize,
}

impl RecallSelection {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            singles: HashMap::new(),
            words: Vec::with_capacity(limit),
            limit,
        }
    }

    pub(super) fn insert(&mut self, candidate: Candidate) {
        if candidate.text.chars().count() == 1 {
            let identity = (candidate.text.clone(), candidate.consumed_code_len);
            match self.singles.entry(identity) {
                Entry::Occupied(mut entry) => {
                    if recall_order(&candidate, entry.get()).is_lt() {
                        entry.insert(candidate);
                    }
                }
                Entry::Vacant(entry) => {
                    entry.insert(candidate);
                }
            }
            return;
        }
        if self.words.len() == self.limit
            && !recall_order(&candidate, self.words.last().expect("full word selection")).is_lt()
        {
            return;
        }
        if let Some(index) = self.words.iter().position(|existing| {
            existing.text == candidate.text
                && existing.consumed_code_len == candidate.consumed_code_len
        }) {
            if !recall_order(&candidate, &self.words[index]).is_lt() {
                return;
            }
            self.words.remove(index);
        }
        let index = self
            .words
            .partition_point(|existing| !recall_order(&candidate, existing).is_lt());
        self.words.insert(index, candidate);
        self.words.truncate(self.limit);
    }

    fn word_floor(&self) -> Option<i32> {
        (self.words.len() == self.limit)
            .then(|| self.words.last().expect("full word selection").score_q16)
    }

    pub(super) fn finish(self) -> Vec<Candidate> {
        let mut result: Vec<_> = self.singles.into_values().chain(self.words).collect();
        result.sort_by(recall_order);
        result
    }
}

/// Orders candidates by descending score, then by the shared tie-breakers.
pub fn candidate_order(left: &Candidate, right: &Candidate) -> Ordering {
    right
        .score_q16
        .cmp(&left.score_q16)
        .then_with(|| right.code.chars().count().cmp(&left.code.chars().count()))
        .then_with(|| left.text.cmp(&right.text))
        .then_with(|| left.code.cmp(&right.code))
        .then_with(|| left.attributes.cmp(&right.attributes))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(recall);
}
