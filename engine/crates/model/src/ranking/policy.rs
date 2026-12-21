//! Display roles, bucket quotas, deduplication, and section layout.
//!
//! Everything here decides *which* candidates the user sees and in what order;
//! it never scores or reranks them. [`CandidateRole`] is the single
//! classification used by the quota, layout, and post-rerank trim stages.

use super::merge::gather_entries;
use super::CandidateRanker;
use crate::entry::RankedEntry;
use rustc_hash::FxHashMap as HashMap;
use std::borrow::Cow;
use std::ops::Range;
use yivacy_rules::{decoder_defaults, ranking_defaults};
use yivacy_types::{
    Candidate, CandidateAttribute, CandidateSource, ContextScoreSnapshot, LearningToken,
};

const MAX_EXTRA_MIXED_SENTENCE_CANDIDATES: usize = 2;
const MAX_RESERVED_FRONT_ASCII_WORDS: usize = 2;
const MAX_MIXED_CASE_VARIANTS: usize = 2;
const MAX_MIXED_TAIL_STEM_VARIANTS: usize = 2;
const MIXED_TAIL_HOMOPHONE_MARGIN_Q16: i32 = 24_576;
const SINGLE_SYLLABLE_LEADING_EXACT: usize = 5;
const SINGLE_SYLLABLE_INTERLEAVED_ABBREVIATIONS: usize = 2;
const MAX_SENTENCES_PER_STEM: usize = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CandidateRole {
    SingleChar,
    Correction,
    ComposedSentence,
    PartialWord,
    PrefixCompletion,
    ExactWord,
}

fn sentence_syllable_count(entry: &RankedEntry) -> usize {
    entry
        .token_path
        .iter()
        .map(|token| token.reading.len().max(1))
        .sum()
}

#[derive(Default)]
pub(super) struct SentenceQuota<'a> {
    remaining: usize,
    reserved_ascii: usize,
    stems: Vec<(&'a str, u8)>,
}

impl<'a> SentenceQuota<'a> {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            remaining: limit,
            ..Self::default()
        }
    }

    pub(super) fn reset(&mut self, limit: usize) {
        self.remaining = limit;
        self.reserved_ascii = 0;
        self.stems.clear();
    }

    fn stem(text: &'a str, ascii: bool) -> Option<&'a str> {
        (!ascii).then(|| sentence_stem_prefix(text)).flatten()
    }

    fn stem_count(&self, stem: &str) -> u8 {
        self.stems
            .iter()
            .find(|(prefix, _)| *prefix == stem)
            .map_or(0, |(_, n)| *n)
    }

    fn push_stem(&mut self, stem: Option<&'a str>) {
        if let Some(prefix) = stem {
            if let Some((_, n)) = self
                .stems
                .iter_mut()
                .find(|(existing, _)| *existing == prefix)
            {
                *n = n.saturating_add(1);
            } else {
                self.stems.push((prefix, 1));
            }
        }
    }

    pub(super) fn stem_allowed(&self, text: &'a str, ascii: bool) -> bool {
        Self::stem(text, ascii)
            .is_none_or(|stem| usize::from(self.stem_count(stem)) < MAX_SENTENCES_PER_STEM)
    }

    pub(super) fn accept(
        &mut self,
        text: &'a str,
        ascii: bool,
        defer_stem_dedup: bool,
        allow_ascii_reserve: bool,
    ) -> Result<(), &'static str> {
        let stem = Self::stem(text, ascii);
        if let Some(stem) = stem {
            let count = self.stem_count(stem);
            // Tail variants enter the rerank batch without consuming another stem slot.
            if defer_stem_dedup && count > 0 {
                return Ok(());
            }
            if usize::from(count) >= MAX_SENTENCES_PER_STEM {
                return Err("stem_dedup");
            }
        }
        if self.remaining == 0 {
            if !allow_ascii_reserve
                || !ascii
                || self.reserved_ascii >= MAX_EXTRA_MIXED_SENTENCE_CANDIDATES
            {
                return Err("role_quota");
            }
            self.reserved_ascii += 1;
            return Ok(());
        }
        self.remaining -= 1;
        self.push_stem(stem);
        Ok(())
    }

    /// Applies the post-rerank stem cap for a pre-reserved protected sentence.
    pub(super) fn accept_protected(
        &mut self,
        text: &'a str,
        ascii: bool,
    ) -> Result<(), &'static str> {
        let stem = Self::stem(text, ascii);
        if stem.is_some_and(|stem| usize::from(self.stem_count(stem)) >= MAX_SENTENCES_PER_STEM) {
            return Err("stem_dedup");
        }
        self.push_stem(stem);
        Ok(())
    }
}

pub(super) fn sentence_stem_prefix(text: &str) -> Option<&str> {
    let mut char_count = 0usize;
    let mut last_idx = 0usize;
    for (idx, _) in text.char_indices() {
        last_idx = idx;
        char_count += 1;
    }
    if char_count < 4 {
        return None;
    }
    Some(&text[..last_idx])
}

/// Encodes a composed sentence's token-length layout (token count and up to
/// four leading token char lengths) to distinguish splits like `[2, 1]` and `[1, 2]`.
pub(super) fn token_shape_key(entry: &RankedEntry) -> Option<u32> {
    if entry.token_path.len() < 2 {
        return None;
    }
    let mut key = (entry.token_path.len().min(15) as u32) << 28;
    for (shift, token) in entry.token_path.iter().take(4).enumerate() {
        let len = token.text.chars().count().min(127) as u32;
        key |= len << (shift * 7);
    }
    Some(key)
}

/// Reserves the last short-sentence slot for an alternate segmentation shape
/// when every leading candidate shares the same token-length layout.
pub(super) struct ShortSentenceShapeReserve {
    limit: usize,
    seen: usize,
    first_shape: Option<u32>,
    has_alt_shape: bool,
    deferred: Option<usize>,
}

impl ShortSentenceShapeReserve {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit,
            seen: 0,
            first_shape: None,
            has_alt_shape: false,
            deferred: None,
        }
    }

    pub(super) fn should_defer(&self, shape: Option<u32>) -> bool {
        self.limit >= 2
            && self.seen + 1 == self.limit
            && !self.has_alt_shape
            && self.first_shape.is_some()
            && shape == self.first_shape
    }

    pub(super) fn defer(&mut self, index: usize) {
        self.deferred.get_or_insert(index);
    }

    pub(super) fn record(&mut self, shape: Option<u32>) {
        if self.seen == 0 {
            self.first_shape = shape;
        } else if shape != self.first_shape {
            self.has_alt_shape = true;
        }
        self.seen += 1;
    }

    pub(super) fn needs_backfill(&self) -> bool {
        self.seen < self.limit
    }

    pub(super) fn take_deferred(&mut self) -> Option<usize> {
        self.deferred.take()
    }
}

fn contains_ascii_letter(text: &str) -> bool {
    text.bytes().any(|byte| byte.is_ascii_alphabetic())
}

fn mixed_trailing_ascii_tail_range(text: &str) -> Option<Range<usize>> {
    let trimmed = text.trim_end();
    let tail_len = trimmed
        .bytes()
        .rev()
        .take_while(|byte| byte.is_ascii_alphanumeric())
        .count();
    if tail_len == 0 || tail_len == trimmed.len() {
        return None;
    }
    let start = trimmed.len() - tail_len;
    if trimmed[..start].is_ascii() {
        return None;
    }
    Some(start..trimmed.len())
}

struct MixedSentenceKey<'a> {
    folded: Cow<'a, str>,
    tail: Option<Range<usize>>,
}

impl<'a> MixedSentenceKey<'a> {
    fn from_text(text: &'a str) -> Self {
        let folded = if text.bytes().any(|byte| byte.is_ascii_uppercase()) {
            Cow::Owned(text.to_ascii_lowercase())
        } else {
            Cow::Borrowed(text)
        };
        let tail = mixed_trailing_ascii_tail_range(&folded);
        Self { folded, tail }
    }

    fn tail_str(&self) -> Option<&str> {
        self.tail.as_ref().map(|range| &self.folded[range.clone()])
    }
}

struct TailStats {
    best_score_q16: i32,
    distinct_stems: usize,
}

#[derive(Default)]
struct MixedSentenceDedup {
    case_counts: HashMap<String, usize>,
    tails: HashMap<String, TailStats>,
}

impl MixedSentenceDedup {
    fn allows(&self, key: &MixedSentenceKey<'_>, score_q16: i32) -> bool {
        if let Some(&count) = self.case_counts.get(key.folded.as_ref()) {
            return count < MAX_MIXED_CASE_VARIANTS;
        }
        let Some(tail) = key.tail_str() else {
            return true;
        };
        let Some(stats) = self.tails.get(tail) else {
            return true;
        };
        stats.distinct_stems < MAX_MIXED_TAIL_STEM_VARIANTS
            && score_q16
                >= stats
                    .best_score_q16
                    .saturating_sub(MIXED_TAIL_HOMOPHONE_MARGIN_Q16)
    }

    fn record(&mut self, key: MixedSentenceKey<'_>, score_q16: i32) {
        let MixedSentenceKey { folded, tail } = key;
        if let Some(count) = self.case_counts.get_mut(folded.as_ref()) {
            *count += 1;
            return;
        }
        if let Some(range) = tail {
            let tail_str = &folded[range];
            if let Some(stats) = self.tails.get_mut(tail_str) {
                stats.distinct_stems += 1;
            } else {
                self.tails.insert(
                    tail_str.to_owned(),
                    TailStats {
                        best_score_q16: score_q16,
                        distinct_stems: 1,
                    },
                );
            }
        }
        self.case_counts.insert(folded.into_owned(), 1);
    }
}

fn is_full_ascii_dictionary_candidate(candidate: &Candidate, input_code_len: usize) -> bool {
    candidate.source == CandidateSource::Dictionary
        && usize::from(candidate.consumed_code_len) == input_code_len
        && !candidate.is_abbreviation()
        && !candidate.is_correction()
        && contains_ascii_letter(&candidate.text)
}

pub(super) fn is_exact_ascii_word(
    candidate: &Candidate,
    role: CandidateRole,
    input_code_len: usize,
) -> bool {
    role == CandidateRole::ExactWord
        && is_full_ascii_dictionary_candidate(candidate, input_code_len)
}

pub(super) fn is_full_ascii_sentence(
    candidate: &Candidate,
    role: CandidateRole,
    input_code_len: usize,
) -> bool {
    role == CandidateRole::ComposedSentence
        && is_full_ascii_dictionary_candidate(candidate, input_code_len)
}

pub(super) fn promote_exact_ascii_words_by<T>(
    arranged: &mut Vec<(T, CandidateRole)>,
    front_limit: usize,
    max_reserved: usize,
    is_promoted: impl Fn(&T, CandidateRole) -> bool,
) {
    let front_end = front_limit.min(arranged.len());
    let max_reserved = max_reserved.min(front_end.saturating_sub(1));
    if max_reserved == 0 {
        return;
    }
    let already_in_front = arranged[..front_end]
        .iter()
        .filter(|(item, role)| is_promoted(item, *role))
        .count();
    let needed = max_reserved.saturating_sub(already_in_front);
    if needed == 0 {
        return;
    }
    let promote_indices: Vec<usize> = arranged
        .iter()
        .enumerate()
        .skip(front_end)
        .filter_map(|(index, (item, role))| is_promoted(item, *role).then_some(index))
        .take(needed)
        .collect();
    if promote_indices.is_empty() {
        return;
    }
    let mut displaced_indices: Vec<usize> = (0..front_end)
        .rev()
        .filter(|&index| !is_promoted(&arranged[index].0, arranged[index].1))
        .take(promote_indices.len())
        .collect();
    displaced_indices.reverse();

    let promoted = take_at(arranged, &promote_indices);
    let displaced = take_at(arranged, &displaced_indices);
    // Promoted words take the last front slots; displaced entries follow them.
    let insert_at = front_end - displaced.len();
    arranged.splice(insert_at..insert_at, promoted.into_iter().chain(displaced));
}

/// Removes the items at the ascending `indices`, returning them in order.
fn take_at<T>(items: &mut Vec<T>, indices: &[usize]) -> Vec<T> {
    let mut taken: Vec<T> = indices
        .iter()
        .rev()
        .map(|&index| items.remove(index))
        .collect();
    taken.reverse();
    taken
}

fn has_entry_learning_preference(model: &dyn ContextScoreSnapshot, code: &str, text: &str) -> bool {
    model.phrase_bonus_q16(code, text) > 0 || model.is_permanent_phrase(code, text)
}

pub(super) fn candidate_has_learning_preference(
    candidate: &Candidate,
    token_path: Option<&[LearningToken]>,
    user_context: Option<&dyn ContextScoreSnapshot>,
) -> bool {
    let Some(model) = user_context else {
        return false;
    };
    let tokens = token_path.unwrap_or_default();
    yivacy_types::with_candidate_code(&candidate.code, tokens, |code| {
        has_entry_learning_preference(model, code, &candidate.text)
    }) || tokens.iter().any(|token| {
        yivacy_types::with_candidate_code(&token.code, std::slice::from_ref(token), |code| {
            has_entry_learning_preference(model, code, &token.text)
        })
    })
}

impl<'a> CandidateRanker<'a> {
    fn is_composed_sentence(&self, entry: &RankedEntry) -> bool {
        usize::from(entry.candidate.consumed_code_len) == self.input_code_len
            && !self.direct_texts.contains(entry.candidate.text.as_str())
            && entry.token_path.len() > 1
    }

    pub(super) fn counts_toward_sentence_quota(&self, entry: &RankedEntry) -> bool {
        !yivacy_types::is_single_candidate_char(&entry.candidate.text)
            && self.is_composed_sentence(entry)
    }

    fn sentence_bucket_limit_indexed(
        &self,
        candidates: &[RankedEntry],
        tagged: &[(u32, CandidateRole)],
    ) -> usize {
        let is_long = tagged
            .iter()
            .find(|&&(idx, _)| self.counts_toward_sentence_quota(&candidates[idx as usize]))
            .is_some_and(|&(idx, _)| {
                sentence_syllable_count(&candidates[idx as usize])
                    >= decoder_defaults::LONG_SENTENCE_MIN_SYLLABLES
            });
        if is_long {
            decoder_defaults::MAX_LONG_SENTENCE_CANDIDATES
        } else {
            decoder_defaults::MAX_SHORT_SENTENCE_CANDIDATES
        }
    }

    pub(super) fn classify_candidate(&self, entry: &RankedEntry) -> CandidateRole {
        if yivacy_types::is_single_candidate_char(&entry.candidate.text) {
            return CandidateRole::SingleChar;
        }
        self.classify_structural_role(entry)
    }

    /// Never yields [`CandidateRole::SingleChar`].
    fn classify_structural_role(&self, entry: &RankedEntry) -> CandidateRole {
        let candidate = &entry.candidate;
        if candidate.is_correction() {
            return CandidateRole::Correction;
        }
        if usize::from(candidate.consumed_code_len) < self.input_code_len {
            return CandidateRole::PartialWord;
        }
        if self.is_composed_sentence(entry) {
            return CandidateRole::ComposedSentence;
        }
        if !candidate.is_abbreviation() && entry.is_prefix_completion {
            return CandidateRole::PrefixCompletion;
        }
        CandidateRole::ExactWord
    }

    /// Classifies merged winners by index and retains each role within its own quota.
    pub(super) fn apply_bucket_quotas_indexed(
        &self,
        candidates: &[RankedEntry],
        heads: &[u32],
        min_sentence_limit: Option<usize>,
        defer_stem_dedup: bool,
    ) -> (Vec<(u32, CandidateRole)>, usize) {
        let mut tagged: Vec<(u32, CandidateRole)> = Vec::with_capacity(heads.len());
        let mut has_complete_non_prefix = false;
        let mut best_exact_full_word_score: Option<i32> = None;
        let mut best_non_penalized_sentence_score: Option<i32> = None;
        for &idx in heads {
            let entry = &candidates[idx as usize];
            let role = self.classify_candidate(entry);
            tagged.push((idx, role));
            if !has_complete_non_prefix {
                has_complete_non_prefix = matches!(
                    role,
                    CandidateRole::ExactWord | CandidateRole::ComposedSentence
                ) || (self.single_canonical_syllable
                    && role == CandidateRole::SingleChar
                    && !entry.candidate.is_abbreviation()
                    && entry.candidate.code.chars().count() == self.flattened_code_len);
            }
            if role == CandidateRole::ExactWord && !entry.candidate.is_abbreviation() {
                best_exact_full_word_score = Some(
                    best_exact_full_word_score.map_or(entry.candidate.score_q16, |best| {
                        best.max(entry.candidate.score_q16)
                    }),
                );
            } else if role == CandidateRole::ComposedSentence
                && !entry.uses_penalized_embedded_literal
            {
                best_non_penalized_sentence_score = Some(
                    best_non_penalized_sentence_score.map_or(entry.candidate.score_q16, |best| {
                        best.max(entry.candidate.score_q16)
                    }),
                );
            }
        }
        let prefix_limit = if has_complete_non_prefix {
            decoder_defaults::MAX_PREFIX_CANDIDATES
        } else {
            decoder_defaults::MAX_PREFIX_ENTRIES.max(decoder_defaults::MAX_PREFIX_CANDIDATES)
        };
        let best_complete_score = best_exact_full_word_score
            .into_iter()
            .chain(best_non_penalized_sentence_score)
            .max();
        #[cfg(feature = "evaluation-diagnostics")]
        yivacy_lm::diagnostics::update(|trace| {
            trace["best_exact_full_word_score"] = best_exact_full_word_score.into();
            for &(idx, role) in &tagged {
                let entry = &candidates[idx as usize];
                if super::diagnostics::matches(trace, entry) {
                    trace["role"] = format!("{role:?}").into();
                    break;
                }
            }
        });
        let sentence_limit = self.sentence_bucket_limit_indexed(candidates, &tagged);
        let effective_sentence_limit =
            min_sentence_limit.map_or(sentence_limit, |min_limit| sentence_limit.max(min_limit));
        let junk_sentence_margin = if self.has_ranking_context()
            || self.reranker.is_some_and(|binding| {
                binding.params.enabled
                    && binding.params.context_enabled
                    && !binding.context.is_empty()
            }) {
            ranking_defaults::CONTEXTUAL_JUNK_SENTENCE_MARGIN_Q16
        } else {
            ranking_defaults::JUNK_SENTENCE_MARGIN_Q16
        };
        let mut sentences = SentenceQuota::new(effective_sentence_limit);
        let mut prefixes = 0usize;
        let mut mixed_dedup = MixedSentenceDedup::default();
        let reserve_alt_shape = min_sentence_limit.is_none()
            && sentence_limit == decoder_defaults::MAX_SHORT_SENTENCE_CANDIDATES
            && effective_sentence_limit >= 2;
        let mut shape_reserve = ShortSentenceShapeReserve::new(if reserve_alt_shape {
            effective_sentence_limit
        } else {
            0
        });
        let mut keep = vec![false; tagged.len()];
        for (pos, &(idx, role)) in tagged.iter().enumerate() {
            let entry = &candidates[idx as usize];
            if entry.candidate.has_attribute(CandidateAttribute::Pinned) {
                keep[pos] = true;
                continue;
            }
            let counts_as_sentence = self.counts_toward_sentence_quota(entry);
            let is_ascii_reserved =
                is_full_ascii_sentence(&entry.candidate, role, self.input_code_len);
            let mut mixed_key = None;
            let mut shape = None;
            if role == CandidateRole::ComposedSentence {
                if is_ascii_reserved {
                    if entry.uses_penalized_embedded_literal
                        && !entry.has_reservable_embedded_ascii
                        && best_complete_score.is_some()
                    {
                        #[cfg(feature = "evaluation-diagnostics")]
                        super::diagnostics::drop_entry(entry, "embedded_literal");
                        continue;
                    }
                    let (effective_score, margin) = if entry.uses_penalized_embedded_literal {
                        (
                            entry
                                .candidate
                                .score_q16
                                .saturating_add(ranking_defaults::EMBEDDED_LITERAL_PENALTY_Q16),
                            ranking_defaults::PENALIZED_EMBEDDED_ASCII_MARGIN_Q16,
                        )
                    } else {
                        (entry.candidate.score_q16, junk_sentence_margin)
                    };
                    if best_complete_score
                        .is_some_and(|best| effective_score < best.saturating_sub(margin))
                    {
                        #[cfg(feature = "evaluation-diagnostics")]
                        super::diagnostics::drop_entry(
                            entry,
                            if entry.uses_penalized_embedded_literal {
                                "embedded_margin"
                            } else {
                                "junk_sentence_margin"
                            },
                        );
                        continue;
                    }
                    let key = MixedSentenceKey::from_text(&entry.candidate.text);
                    if !mixed_dedup.allows(&key, entry.candidate.score_q16) {
                        #[cfg(feature = "evaluation-diagnostics")]
                        super::diagnostics::drop_entry(entry, "mixed_dedup");
                        continue;
                    }
                    mixed_key = Some(key);
                } else {
                    if best_exact_full_word_score.is_some_and(|best_word| {
                        entry.candidate.score_q16 < best_word.saturating_sub(junk_sentence_margin)
                    }) {
                        #[cfg(feature = "evaluation-diagnostics")]
                        super::diagnostics::drop_entry(entry, "junk_sentence_margin");
                        continue;
                    }
                    if reserve_alt_shape {
                        shape = token_shape_key(entry);
                        if shape_reserve.should_defer(shape)
                            && sentences.stem_allowed(&entry.candidate.text, false)
                        {
                            shape_reserve.defer(pos);
                            continue;
                        }
                    }
                }
            }
            let accepted = if counts_as_sentence {
                sentences.accept(
                    &entry.candidate.text,
                    is_ascii_reserved,
                    defer_stem_dedup,
                    true,
                )
            } else if role == CandidateRole::PrefixCompletion {
                if prefixes >= prefix_limit {
                    Err("role_quota")
                } else {
                    prefixes += 1;
                    Ok(())
                }
            } else {
                Ok(())
            };
            if accepted.is_ok() {
                if let Some(key) = mixed_key {
                    mixed_dedup.record(key, entry.candidate.score_q16);
                } else if counts_as_sentence && reserve_alt_shape {
                    shape_reserve.record(shape.or_else(|| token_shape_key(entry)));
                }
                keep[pos] = true;
            }
            #[cfg(feature = "evaluation-diagnostics")]
            if let Err(reason) = accepted {
                if counts_as_sentence {
                    super::diagnostics::drop_sentence(&entry.candidate.text, reason);
                } else {
                    super::diagnostics::drop_entry(entry, reason);
                }
            }
        }
        // Backfill the reserved slot if no alternate segmentation shape existed.
        if let Some(pos) = shape_reserve.take_deferred() {
            let entry = &candidates[tagged[pos].0 as usize];
            if shape_reserve.needs_backfill() {
                match sentences.accept(&entry.candidate.text, false, defer_stem_dedup, true) {
                    Ok(()) => {
                        keep[pos] = true;
                    }
                    #[cfg(feature = "evaluation-diagnostics")]
                    Err(reason) => {
                        super::diagnostics::drop_sentence(&entry.candidate.text, reason);
                    }
                    #[cfg(not(feature = "evaluation-diagnostics"))]
                    Err(_) => {}
                }
            } else {
                #[cfg(feature = "evaluation-diagnostics")]
                super::diagnostics::drop_sentence(&entry.candidate.text, "shape_reserve");
            }
        }
        let mut keep_iter = keep.into_iter();
        tagged.retain(|_| keep_iter.next().expect("one decision per candidate"));
        (tagged, sentence_limit)
    }

    fn is_complete_exact_non_abbr(&self, entry: &RankedEntry, role: CandidateRole) -> bool {
        matches!(
            role,
            CandidateRole::ExactWord | CandidateRole::ComposedSentence
        ) && !entry.candidate.is_abbreviation()
            && !entry.uses_penalized_embedded_literal
    }

    fn display_tier_gates_indexed(
        &self,
        candidates: &[RankedEntry],
        tagged: &[(u32, CandidateRole)],
    ) -> (bool, bool) {
        let has_separator = self.analysis.code().contains('\'');
        let mut has_complete_exact = false;
        let mut demote_corrections = self.analysis.full_spelling_coverage;
        for &(idx, role) in tagged {
            let entry = &candidates[idx as usize];
            if !self.is_complete_exact_non_abbr(entry, role) {
                continue;
            }
            has_complete_exact = true;
            if role == CandidateRole::ExactWord
                || has_separator
                || !contains_ascii_letter(&entry.candidate.text)
            {
                demote_corrections = true;
                break;
            }
        }
        (has_complete_exact, demote_corrections)
    }

    fn display_tier(
        &self,
        entry: &RankedEntry,
        role: CandidateRole,
        has_complete_exact_non_abbr: bool,
        demote_corrections: bool,
    ) -> u8 {
        let role = if role == CandidateRole::SingleChar {
            self.classify_structural_role(entry)
        } else {
            role
        };
        match role {
            CandidateRole::ExactWord | CandidateRole::ComposedSentence => {
                if !has_complete_exact_non_abbr {
                    return 0;
                }
                let literal = role == CandidateRole::ComposedSentence
                    && entry.uses_penalized_embedded_literal;
                let abbreviation = self.analysis.full_spelling_coverage
                    && entry.candidate.is_abbreviation()
                    && !candidate_has_learning_preference(
                        &entry.candidate,
                        entry.token_path_opt(),
                        self.scoring.user_context,
                    );
                u8::from(literal || abbreviation)
            }
            CandidateRole::PrefixCompletion => {
                let learned = !self.single_syllable_query
                    && candidate_has_learning_preference(
                        &entry.candidate,
                        entry.token_path_opt(),
                        self.scoring.user_context,
                    );
                if learned {
                    2
                } else {
                    3
                }
            }
            CandidateRole::Correction => {
                if self.analysis.weak_full_spelling
                    && self.reranker.is_some_and(|binding| binding.params.enabled)
                {
                    1
                } else if demote_corrections {
                    4
                } else {
                    0
                }
            }
            CandidateRole::PartialWord => 5,
            CandidateRole::SingleChar => unreachable!("structural role never yields SingleChar"),
        }
    }

    /// Lays out the final candidate order over compact `(index, role)` pairs
    /// and gathers the surviving [`RankedEntry`] structs once at the end.
    pub(super) fn arrange_candidate_sections_indexed(
        &self,
        candidates: Vec<RankedEntry>,
        mut tagged: Vec<(u32, CandidateRole)>,
    ) -> Vec<RankedEntry> {
        let len = tagged.len();
        let mut arranged: Vec<(u32, CandidateRole)> = if self.single_canonical_syllable {
            #[cfg(feature = "evaluation-diagnostics")]
            yivacy_lm::diagnostics::update(|trace| {
                trace["arrange_rule"] = "single_canonical_syllable".into();
                trace["display_tier"] = yivacy_lm::diagnostics::Value::Null;
            });
            tagged.sort_by_key(|&(idx, role)| {
                let candidate = &candidates[idx as usize].candidate;
                if self.is_exact_single_syllable_match(candidate, role) {
                    0u8
                } else if !candidate.is_correction() && candidate.is_abbreviation() {
                    1
                } else if role == CandidateRole::PrefixCompletion {
                    3
                } else if role == CandidateRole::Correction {
                    4
                } else {
                    2
                }
            });
            let exact_len = tagged
                .iter()
                .take_while(|&&(idx, role)| {
                    self.is_exact_single_syllable_match(&candidates[idx as usize].candidate, role)
                })
                .count();
            if exact_len > SINGLE_SYLLABLE_LEADING_EXACT {
                let abbr_len = tagged[exact_len..]
                    .iter()
                    .take_while(|&&(idx, _)| {
                        let candidate = &candidates[idx as usize].candidate;
                        !candidate.is_correction() && candidate.is_abbreviation()
                    })
                    .count();
                let mut out = Vec::with_capacity(len);
                out.extend_from_slice(&tagged[..SINGLE_SYLLABLE_LEADING_EXACT]);
                let mut promoted_abbrs = 0usize;
                let mut rest_abbrs = Vec::with_capacity(abbr_len);
                for &item in &tagged[exact_len..exact_len + abbr_len] {
                    let is_abbr_word = !yivacy_types::is_single_candidate_char(
                        &candidates[item.0 as usize].candidate.text,
                    );
                    if is_abbr_word && promoted_abbrs < SINGLE_SYLLABLE_INTERLEAVED_ABBREVIATIONS {
                        promoted_abbrs += 1;
                        out.push(item);
                    } else {
                        rest_abbrs.push(item);
                    }
                }
                out.extend_from_slice(&tagged[SINGLE_SYLLABLE_LEADING_EXACT..exact_len]);
                out.extend(rest_abbrs);
                out.extend_from_slice(&tagged[exact_len + abbr_len..]);
                out
            } else {
                tagged
            }
        } else if self.single_syllable_query {
            #[cfg(feature = "evaluation-diagnostics")]
            yivacy_lm::diagnostics::update(|trace| {
                trace["arrange_rule"] = "single_initial".into();
                trace["display_tier"] = yivacy_lm::diagnostics::Value::Null;
            });
            tagged
        } else {
            let (has_complete_exact_non_abbr, demote_corrections) =
                self.display_tier_gates_indexed(&candidates, &tagged);
            #[cfg(feature = "evaluation-diagnostics")]
            yivacy_lm::diagnostics::update(|trace| {
                trace["arrange_rule"] = "display_tier".into();
                trace["display_tier"] = yivacy_lm::diagnostics::Value::Null;
                for &(idx, role) in &tagged {
                    let entry = &candidates[idx as usize];
                    if super::diagnostics::matches(trace, entry) {
                        trace["display_tier"] = self
                            .display_tier(
                                entry,
                                role,
                                has_complete_exact_non_abbr,
                                demote_corrections,
                            )
                            .into();
                        break;
                    }
                }
            });
            tagged.sort_by_key(|&(idx, role)| {
                self.display_tier(
                    &candidates[idx as usize],
                    role,
                    has_complete_exact_non_abbr,
                    demote_corrections,
                )
            });
            tagged
        };
        if self.input_code_len >= 2 {
            let max_reserved = if self.single_canonical_syllable {
                1
            } else {
                MAX_RESERVED_FRONT_ASCII_WORDS
            };
            let input_code_len = self.input_code_len;
            promote_exact_ascii_words_by(
                &mut arranged,
                decoder_defaults::WORDS_BEFORE_SINGLE_CHARS,
                max_reserved,
                |&idx, role| {
                    is_exact_ascii_word(&candidates[idx as usize].candidate, role, input_code_len)
                },
            );
        }
        gather_entries(candidates, arranged.into_iter().map(|(idx, _)| idx))
    }

    fn is_exact_single_syllable_match(&self, candidate: &Candidate, role: CandidateRole) -> bool {
        usize::from(candidate.consumed_code_len) == self.input_code_len
            && !candidate.is_abbreviation()
            && !candidate.is_correction()
            && matches!(role, CandidateRole::SingleChar | CandidateRole::ExactWord)
            && !contains_ascii_letter(&candidate.text)
            && (candidate.code == self.analysis.code() || candidate.code == self.canonical_code)
    }
}
