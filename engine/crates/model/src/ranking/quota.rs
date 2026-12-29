//! Bucket quotas, sentence deduplication, shape reservation, and post-rerank trimming.

use super::CandidateRanker;
use super::policy::{CandidateRole, is_full_ascii_sentence};
use crate::defaults::display::{
    self, MAX_EXTRA_MIXED_SENTENCE_CANDIDATES, MAX_MIXED_CASE_VARIANTS,
    MAX_MIXED_TAIL_STEM_VARIANTS, MAX_SENTENCES_PER_STEM, MIXED_TAIL_HOMOPHONE_MARGIN_Q16,
};
use crate::defaults::{decoder_defaults, ranking_defaults};
use crate::entry::RankedEntry;
use rustc_hash::FxHashMap as HashMap;
use std::borrow::Cow;
use std::ops::Range;
use yivacy_types::CandidateAttribute;

fn sentence_syllable_count(entry: &RankedEntry) -> usize {
    entry
        .token_path
        .iter()
        .map(|token| token.reading.len().max(1))
        .sum()
}

struct SentenceQuota<'a> {
    remaining: usize,
    extra_ascii: usize,
    stems: Vec<&'a str>,
    shapes: SentenceSlots,
}

impl<'a> SentenceQuota<'a> {
    fn new(limit: usize, extra_ascii: usize, reserve_shape: bool) -> Self {
        Self {
            remaining: limit,
            extra_ascii,
            stems: Vec::new(),
            shapes: SentenceSlots::new(limit, reserve_shape),
        }
    }

    fn stem_count(&self, stem: &str) -> usize {
        self.stems.iter().filter(|&&s| s == stem).count()
    }

    // Only a viable sentence can occupy the deferred slot.
    fn defer(&mut self, pos: usize, entry: &RankedEntry) -> bool {
        if !self.shapes.should_defer(entry)
            || sentence_stem_prefix(&entry.candidate.text)
                .is_some_and(|stem| self.stem_count(stem) >= MAX_SENTENCES_PER_STEM)
        {
            return false;
        }
        self.shapes.deferred.get_or_insert(pos);
        true
    }

    fn accept(
        &mut self,
        entry: &'a RankedEntry,
        ascii: bool,
        defer_stem_dedup: bool,
    ) -> Result<(), &'static str> {
        if self.remaining == 0 && ascii && self.extra_ascii > 0 {
            self.extra_ascii -= 1;
            return Ok(());
        }
        if !ascii && let Some(stem) = sentence_stem_prefix(&entry.candidate.text) {
            let count = self.stem_count(stem);
            // Tail variants enter the rerank batch without consuming another slot.
            if defer_stem_dedup && count > 0 {
                self.shapes.record(entry);
                return Ok(());
            }
            if count >= MAX_SENTENCES_PER_STEM {
                return Err("stem_dedup");
            }
            if self.remaining > 0 {
                self.stems.push(stem);
            }
        }
        if self.remaining == 0 {
            return Err("role_quota");
        }
        self.remaining -= 1;
        if !ascii {
            self.shapes.record(entry);
        }
        Ok(())
    }

    fn accept_protected(&mut self, text: &'a str, ascii: bool) -> Result<(), &'static str> {
        if !ascii && let Some(stem) = sentence_stem_prefix(text) {
            if self.stem_count(stem) >= MAX_SENTENCES_PER_STEM {
                return Err("stem_dedup");
            }
            self.stems.push(stem);
        }
        Ok(())
    }
}

fn sentence_stem_prefix(text: &str) -> Option<&str> {
    let (last, _) = text.char_indices().next_back()?;
    let stem = &text[..last];
    stem.chars().nth(2).map(|_| stem)
}

/// Encodes a composed sentence's token-length layout (token count and up to
/// four leading token char lengths) to distinguish splits like `[2, 1]` and `[1, 2]`.
fn token_shape_key(entry: &RankedEntry) -> Option<u32> {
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
pub(super) struct SentenceSlots {
    limit: usize,
    seen: usize,
    reserve: bool,
    first_shape: Option<u32>,
    deferred: Option<usize>,
}

impl SentenceSlots {
    pub(super) fn new(limit: usize, reserve: bool) -> Self {
        Self {
            limit,
            seen: 0,
            reserve: reserve && limit >= 2,
            first_shape: None,
            deferred: None,
        }
    }

    fn should_defer(&self, entry: &RankedEntry) -> bool {
        self.reserve && self.seen + 1 == self.limit && self.first_shape == token_shape_key(entry)
    }

    pub(super) fn record(&mut self, entry: &RankedEntry) {
        if self.reserve {
            let shape = token_shape_key(entry);
            if self.seen == 0 {
                self.first_shape = shape;
            }
            self.reserve = shape.is_some() && shape == self.first_shape;
        }
        self.seen += 1;
    }

    pub(super) fn admit(&mut self, index: usize, entry: &RankedEntry) -> bool {
        if self.seen >= self.limit {
            return false;
        }
        if self.should_defer(entry) {
            self.deferred.get_or_insert(index);
            return false;
        }
        self.record(entry);
        true
    }

    pub(super) fn backfill(&self) -> Option<usize> {
        self.deferred.filter(|_| self.seen < self.limit)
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
    /// Classifies merged winners by index and retains each role within its own quota.
    pub(super) fn apply_bucket_quotas_indexed(
        &self,
        candidates: &[RankedEntry],
        heads: &[u32],
        min_sentence_limit: Option<usize>,
        defer_stem_dedup: bool,
    ) -> (Vec<(u32, CandidateRole)>, display::SentenceLimit) {
        let mut tagged: Vec<(u32, CandidateRole)> = Vec::with_capacity(heads.len());
        let mut sentence_limit = None;
        let mut has_complete_non_prefix = false;
        let mut best_exact_full_word_score: Option<i32> = None;
        let mut best_non_penalized_sentence_score: Option<i32> = None;
        for &idx in heads {
            let entry = &candidates[idx as usize];
            let role = self.classify_candidate(entry);
            tagged.push((idx, role));
            if sentence_limit.is_none() && self.counts_toward_sentence_quota(entry) {
                sentence_limit = Some(
                    if sentence_syllable_count(entry) >= display::LONG_SENTENCE_MIN_SYLLABLES {
                        display::LONG_SENTENCES
                    } else {
                        display::SHORT_SENTENCES
                    },
                );
            }
            if !has_complete_non_prefix {
                has_complete_non_prefix = matches!(
                    role,
                    CandidateRole::ExactWord | CandidateRole::ComposedSentence
                ) || (self.query.is_canonical_syllable()
                    && role == CandidateRole::SingleChar
                    && !entry.candidate.is_abbreviation()
                    && entry.candidate.code.chars().count() == self.query.flat_len);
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
            display::MAX_PREFIX_CANDIDATES
        } else {
            decoder_defaults::MAX_PREFIX_ENTRIES.max(display::MAX_PREFIX_CANDIDATES)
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
        let sentence_limit = sentence_limit.unwrap_or(display::SHORT_SENTENCES);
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
        let mut sentences = SentenceQuota::new(
            sentence_limit
                .slots
                .max(min_sentence_limit.unwrap_or_default()),
            MAX_EXTRA_MIXED_SENTENCE_CANDIDATES,
            min_sentence_limit.is_none() && sentence_limit.reserve_shape,
        );
        let mut prefixes = 0usize;
        let mut mixed_dedup = MixedSentenceDedup::default();
        let mut keep = vec![false; tagged.len()];
        for (pos, &(idx, role)) in tagged.iter().enumerate() {
            let entry = &candidates[idx as usize];
            if entry.candidate.has_attribute(CandidateAttribute::Pinned) {
                keep[pos] = true;
                continue;
            }
            let counts_as_sentence = self.counts_toward_sentence_quota(entry);
            let is_ascii_reserved = is_full_ascii_sentence(&entry.candidate, role, self.query.len);
            let mut mixed_key = None;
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
                } else if best_exact_full_word_score.is_some_and(|best_word| {
                    entry.candidate.score_q16 < best_word.saturating_sub(junk_sentence_margin)
                }) {
                    #[cfg(feature = "evaluation-diagnostics")]
                    super::diagnostics::drop_entry(entry, "junk_sentence_margin");
                    continue;
                }
            }
            if counts_as_sentence {
                if role == CandidateRole::ComposedSentence
                    && !is_ascii_reserved
                    && sentences.defer(pos, entry)
                {
                    continue;
                }
                match sentences.accept(entry, is_ascii_reserved, defer_stem_dedup) {
                    Ok(()) => {
                        if let Some(key) = mixed_key {
                            mixed_dedup.record(key, entry.candidate.score_q16);
                        }
                        keep[pos] = true;
                    }
                    Err(_reason) => {
                        #[cfg(feature = "evaluation-diagnostics")]
                        super::diagnostics::drop_sentence(&entry.candidate.text, _reason);
                    }
                }
            } else if role == CandidateRole::PrefixCompletion {
                if prefixes < prefix_limit {
                    prefixes += 1;
                    keep[pos] = true;
                } else {
                    #[cfg(feature = "evaluation-diagnostics")]
                    super::diagnostics::drop_entry(entry, "role_quota");
                }
            } else {
                keep[pos] = true;
            }
        }
        // Backfill the reserved slot if no alternate segmentation shape existed.
        if let Some(pos) = sentences.shapes.deferred {
            let entry = &candidates[tagged[pos].0 as usize];
            let result = if sentences.shapes.backfill().is_some() {
                sentences.accept(entry, false, defer_stem_dedup)
            } else {
                Err("shape_reserve")
            };
            keep[pos] = result.is_ok();
            #[cfg(feature = "evaluation-diagnostics")]
            if let Err(reason) = result {
                super::diagnostics::drop_sentence(&entry.candidate.text, reason);
            }
        }
        let mut keep_iter = keep.into_iter();
        tagged.retain(|_| keep_iter.next().expect("one decision per candidate"));
        (tagged, sentence_limit)
    }

    pub(super) fn trim_final_sentences(
        &self,
        ranked: &mut Vec<RankedEntry>,
        limit: display::SentenceLimit,
        protected: &[String],
    ) {
        let is_protected_sentence = |entry: &RankedEntry| {
            entry.candidate.has_attribute(CandidateAttribute::Onnx)
                && protected.iter().any(|text| text == &entry.candidate.text)
        };
        let sentence_limit = limit.slots;
        let reserved = ranked
            .iter()
            .filter(|entry| {
                self.counts_toward_sentence_quota(entry)
                    && !entry.candidate.has_attribute(CandidateAttribute::Pinned)
                    && is_protected_sentence(entry)
            })
            .count()
            .min(sentence_limit);
        let ordinary_limit = sentence_limit.saturating_sub(reserved);
        let mut rejected = vec![None; ranked.len()];
        let mut sentences = SentenceQuota::new(ordinary_limit, 0, limit.reserve_shape);
        let mut kept_protected = 0usize;
        for (pos, (entry, rejection)) in ranked.iter().zip(&mut rejected).enumerate() {
            if !self.counts_toward_sentence_quota(entry)
                || entry.candidate.has_attribute(CandidateAttribute::Pinned)
            {
                continue;
            }
            let ascii_reserved = is_full_ascii_sentence(
                &entry.candidate,
                CandidateRole::ComposedSentence,
                self.query.len,
            );
            if is_protected_sentence(entry) {
                *rejection = if kept_protected >= sentence_limit {
                    Some("role_quota")
                } else {
                    sentences
                        .accept_protected(&entry.candidate.text, ascii_reserved)
                        .err()
                };
                kept_protected += usize::from(rejection.is_none());
                continue;
            }
            *rejection = if !ascii_reserved && sentences.defer(pos, entry) {
                Some("shape_reserve")
            } else {
                sentences.accept(entry, ascii_reserved, false).err()
            };
        }
        if sentences.remaining > 0
            && let Some(pos) = sentences.shapes.backfill()
        {
            rejected[pos] = sentences.accept(&ranked[pos], false, false).err();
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
