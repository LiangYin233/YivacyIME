//! Bucket quotas, sentence deduplication, shape reservation, and post-rerank trimming.

use super::policy::{is_full_ascii_sentence, CandidateRole};
use super::CandidateRanker;
use crate::entry::RankedEntry;
use rustc_hash::FxHashMap as HashMap;
use std::borrow::Cow;
use std::ops::Range;
use yivacy_rules::{decoder_defaults, ranking_defaults};
use yivacy_types::CandidateAttribute;

const MAX_EXTRA_MIXED_SENTENCE_CANDIDATES: usize = 2;
const MAX_MIXED_CASE_VARIANTS: usize = 2;
const MAX_MIXED_TAIL_STEM_VARIANTS: usize = 2;
const MIXED_TAIL_HOMOPHONE_MARGIN_Q16: i32 = 24_576;
const MAX_SENTENCES_PER_STEM: usize = 2;

fn sentence_syllable_count(entry: &RankedEntry) -> usize {
    entry
        .token_path
        .iter()
        .map(|token| token.reading.len().max(1))
        .sum()
}

#[derive(Default)]
struct SentenceQuota<'a> {
    remaining: usize,
    reserved_ascii: usize,
    stems: Vec<(&'a str, u8)>,
}

impl<'a> SentenceQuota<'a> {
    fn new(limit: usize) -> Self {
        Self {
            remaining: limit,
            ..Self::default()
        }
    }

    fn reset(&mut self, limit: usize) {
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

    fn stem_allowed(&self, text: &'a str, ascii: bool) -> bool {
        Self::stem(text, ascii)
            .is_none_or(|stem| usize::from(self.stem_count(stem)) < MAX_SENTENCES_PER_STEM)
    }

    fn accept(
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
    fn accept_protected(&mut self, text: &'a str, ascii: bool) -> Result<(), &'static str> {
        let stem = Self::stem(text, ascii);
        if stem.is_some_and(|stem| usize::from(self.stem_count(stem)) >= MAX_SENTENCES_PER_STEM) {
            return Err("stem_dedup");
        }
        self.push_stem(stem);
        Ok(())
    }
}

fn sentence_stem_prefix(text: &str) -> Option<&str> {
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

impl<'a> CandidateRanker<'a> {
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

    pub(super) fn trim_final_sentences(
        &self,
        ranked: &mut Vec<RankedEntry>,
        sentence_limit: usize,
        protected: &[String],
    ) {
        let is_protected_sentence = |entry: &RankedEntry| {
            entry.candidate.has_attribute(CandidateAttribute::Onnx)
                && protected.iter().any(|text| text == &entry.candidate.text)
        };
        let use_shape_reserve = sentence_limit == decoder_defaults::MAX_SHORT_SENTENCE_CANDIDATES
            && sentence_limit >= 2;
        let mut reserved = ranked
            .iter()
            .filter(|entry| {
                self.counts_toward_sentence_quota(entry)
                    && !entry.candidate.has_attribute(CandidateAttribute::Pinned)
                    && is_protected_sentence(entry)
            })
            .count()
            .min(sentence_limit);
        let mut rejected = vec![None; ranked.len()];
        let mut quota = SentenceQuota::new(0);
        loop {
            let ordinary_limit = sentence_limit.saturating_sub(reserved);
            quota.reset(ordinary_limit);
            let mut shape_tracker =
                ShortSentenceShapeReserve::new(if use_shape_reserve { ordinary_limit } else { 0 });
            let mut kept_protected = 0usize;
            let mut kept_ordinary = 0usize;
            for (pos, (entry, rejection)) in ranked.iter().zip(&mut rejected).enumerate() {
                if !self.counts_toward_sentence_quota(entry)
                    || entry.candidate.has_attribute(CandidateAttribute::Pinned)
                {
                    *rejection = None;
                    continue;
                }
                let candidate = &entry.candidate;
                let ascii_reserved = is_full_ascii_sentence(
                    candidate,
                    CandidateRole::ComposedSentence,
                    self.input_code_len,
                );
                if is_protected_sentence(entry) {
                    *rejection = if kept_protected >= sentence_limit {
                        Some("role_quota")
                    } else {
                        quota
                            .accept_protected(&candidate.text, ascii_reserved)
                            .err()
                    };
                    kept_protected += usize::from(rejection.is_none());
                    continue;
                }
                if use_shape_reserve && !ascii_reserved {
                    let shape = token_shape_key(entry);
                    if shape_tracker.should_defer(shape)
                        && quota.stem_allowed(&candidate.text, ascii_reserved)
                    {
                        shape_tracker.defer(pos);
                        *rejection = Some("shape_reserve");
                        continue;
                    }
                    let result = quota.accept(&candidate.text, ascii_reserved, false, false);
                    if result.is_ok() {
                        shape_tracker.record(shape);
                        kept_ordinary += 1;
                    }
                    *rejection = result.err();
                } else {
                    let result = quota.accept(&candidate.text, ascii_reserved, false, false);
                    if result.is_ok() {
                        kept_ordinary += 1;
                    }
                    *rejection = result.err();
                }
            }
            if let Some(pos) = shape_tracker.take_deferred() {
                if kept_ordinary < ordinary_limit {
                    rejected[pos] = quota
                        .accept(&ranked[pos].candidate.text, false, false, false)
                        .err();
                }
            }
            if kept_protected == reserved {
                break;
            }
            // Backfill slots lost to stem deduplication, preserving rank-order dedup.
            // Increasing the ordinary quota can only reduce the protected survivors.
            reserved = kept_protected;
        }
        let mut rejected = rejected.into_iter();
        ranked.retain(|_entry| {
            let reason = rejected.next().expect("one trim result per candidate");
            #[cfg(feature = "evaluation-diagnostics")]
            if let Some(reason) = reason {
                super::diagnostics::record_post_rerank_trim(_entry, reason);
            }
            reason.is_none()
        });
    }
}
