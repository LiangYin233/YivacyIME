use super::selection::RecallSelection;
use super::{RecallOptions, empty_candidate, fill_candidate};
use crate::defaults::{decoder_defaults, ranking_defaults};
use crate::entry::{CandidateMatchKind, RankedEntry};
use crate::policy::Query;
use crate::scoring::PrefixScoreBounds;
use crate::unigram::DictionaryWeightScale;
use rustc_hash::FxHashSet as HashSet;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::ops::Range;
use std::sync::atomic::AtomicBool;
use yivacy_dict::{DictionaryEntryView, MemoryDictionary, PrefixIndexNode, PrefixIndexSummary};
use yivacy_types::{Candidate, is_cancelled, single_candidate_char};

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
    query: &Query<'_>,
    options: RecallOptions<'_>,
    bounds_for: impl Fn(&str) -> Option<PrefixScoreBounds>,
    rank: impl FnMut(&mut Candidate),
) -> Option<Vec<RankedEntry>> {
    let RecallOptions {
        limit,
        excluded_texts,
        has_context: _,
        cancellation,
    } = options;
    let code = query.raw;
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
    let stripped_code: Cow<'_, str> = if query.len != query.flat_len {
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
    let mut recall = PrefixRecall::new(
        dictionary,
        query.len,
        limit,
        excluded_texts,
        rank,
        cancellation,
    )
    .with_stripped_query(query.flat_len, &boundary_offsets);
    if query.len == 1 {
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
        // Both ranges compete in one selection. Only pinyin readings may
        // match through an alias, never a rewritten literal shortcut.
        let mut search = |prefix: &str, alias: bool| {
            recall.alias_input = alias.then_some(stripped_code.as_bytes());
            let keys = dictionary.prefix_code_range(prefix);
            if let Some(bounds) = bounds_for(prefix) {
                recall.collect(root, &keys, PrefixRowClass::Single)?;
                recall.search_words(root, &keys, &bounds)
            } else {
                recall.collect(root, &keys, PrefixRowClass::Any)
            }
        };
        search(&stripped_code, false)?;
        if query.canonical != code {
            if let Some(alias) = &query.flat_alias {
                search(alias, true)?;
            } else {
                search(
                    &yivacy_pinyin::strip_code_separators(&query.canonical),
                    true,
                )?;
            }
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
    alias_input: Option<&'a [u8]>,
    boundary_offsets: &'a [usize],
    excluded_texts: Option<&'a HashSet<&'a str>>,
    selection: RecallSelection,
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
            alias_input: None,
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

    fn accepts(&self, entry: DictionaryEntryView<'_>) -> bool {
        if self
            .excluded_texts
            .is_some_and(|texts| texts.contains(entry.text()))
            || !entry_respects_boundaries(entry, self.boundary_offsets)
        {
            return false;
        }
        let Some(mut raw) = self.alias_input else {
            return true;
        };
        if !entry.reading_is_authoritative() {
            return false;
        }
        for syllable in entry.syllables() {
            if raw.is_empty() {
                break;
            }
            let len = raw.len().min(syllable.len());
            if raw[..len] != syllable.as_bytes()[..len]
                && !yivacy_pinyin::syllable_accepts_uv_alias(syllable)
            {
                return false;
            }
            raw = &raw[len..];
        }
        true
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
                if !self.accepts(entry) {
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
                if single_candidate_char(text).is_some() || !self.accepts(entry) {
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(prefix);
}
