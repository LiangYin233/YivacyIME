//! Preserve alternative readings of an abbreviated word when the rest of
//! the input spells complete words. The normal beam can lose these readings
//! both at the shared edge budget and at the terminal score floor.

use crate::analysis::{
    SegmentationAnalysis, edge_reading_is_pure_pinyin, is_zero_penalty_full_spelling_edge,
    lookup_edge_entries,
};
use crate::defaults::decoder_defaults;
use crate::entry::{CandidateMatchKind, RankedEntry};
use crate::scoring::{BeamModelSettings, segment_boundary_penalty_q16};
use std::sync::atomic::AtomicBool;
use yivacy_dict::{DictionaryEntryView, MemoryDictionary};
use yivacy_types::{
    Candidate, CandidateAttribute, CandidateSource, LearningToken, is_cancelled, retain_top_sorted,
};

// Short initial pairs often coincide with a transposed full spelling.
const MIN_HEAD_SYLLABLES: usize = 3;
const MIN_WORD_SYLLABLES: usize = 2;

#[derive(Clone, Copy)]
struct Suffix<'a> {
    word: DictionaryEntryView<'a>,
    end: usize,
    min_weight: i32,
}

/// Work backwards over complete dictionary edges. Prefer the path with
/// the strongest weakest word, so an uncommon whole phrase cannot hide a
/// sequence of common words just because it crosses fewer boundaries.
fn spelled_suffixes<'a>(
    dictionary: &'a MemoryDictionary,
    analysis: &SegmentationAnalysis,
) -> Vec<Option<Suffix<'a>>> {
    let len = analysis.pinyin_graph.input_len();
    let mut edges: Vec<_> = analysis
        .edges
        .iter()
        .filter(|edge| {
            edge.start >= MIN_HEAD_SYLLABLES
                && is_zero_penalty_full_spelling_edge(edge)
                && edge.syllable_len() >= Some(MIN_WORD_SYLLABLES)
                && edge_reading_is_pure_pinyin(dictionary, edge)
        })
        .collect();
    edges.sort_by_key(|edge| std::cmp::Reverse(edge.start));
    let mut tails: Vec<Option<Suffix<'a>>> = vec![None; len + 1];
    for edge in edges {
        let Some(word) = lookup_edge_entries(dictionary, edge, 1).next() else {
            continue;
        };
        let min_weight = if edge.end == len {
            word.weight()
        } else if let Some(next) = tails[edge.end] {
            word.weight().min(next.min_weight)
        } else {
            continue;
        };
        if tails[edge.start].is_none_or(|old| min_weight > old.min_weight) {
            tails[edge.start] = Some(Suffix {
                word,
                end: edge.end,
                min_weight,
            });
        }
    }
    tails
}

fn token(word: DictionaryEntryView<'_>) -> LearningToken {
    LearningToken {
        code: word.code().to_owned(),
        text: word.text().to_owned(),
        reading: word.syllables().map(str::to_owned).collect(),
    }
}

pub(crate) fn mixed_spelling_candidates(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    settings: &BeamModelSettings,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<RankedEntry>> {
    let len = analysis.pinyin_graph.input_len();
    if analysis.full_spelling_coverage || len < MIN_HEAD_SYLLABLES + MIN_WORD_SYLLABLES {
        return Some(Vec::new());
    }
    let tails = spelled_suffixes(dictionary, analysis);
    if tails.iter().all(Option::is_none) {
        return Some(Vec::new());
    }
    // The cached start bucket still has the readings removed by the global
    // segmentation budget. Keep one leading row per reading at the earliest
    // valid boundary (the longest fully spelled suffix).
    let mut cut = len;
    let mut heads = Vec::new();
    let scale = settings.weight_scale;
    for head in analysis.pinyin_match_cache.leading_matches() {
        if is_cancelled(cancellation) {
            return None;
        }
        if !head.is_abbreviation
            || head.is_partial
            || head.is_fuzzy
            || head.end > cut
            || tails[head.end].is_none()
            || dictionary.key_syllables(head.key_id).len() < MIN_HEAD_SYLLABLES
        {
            continue;
        }
        let Some(word) = dictionary.lookup_key(head.key_id, 1).next() else {
            continue;
        };
        if head.end < cut {
            cut = head.end;
            heads.clear();
        }
        heads.push((scale.score_q16(word.weight()) - head.match_penalty, word));
    }
    retain_top_sorted(
        &mut heads,
        decoder_defaults::MAX_MIXED_SPELLING_CANDIDATES,
        |a, b| b.0.cmp(&a.0).then_with(|| a.1.key_id().cmp(&b.1.key_id())),
    );
    let mut suffix = Vec::new();
    let mut suffix_score = 0;
    while let Some(next) = tails[cut] {
        suffix.push(token(next.word));
        suffix_score +=
            scale.score_q16(next.word.weight()) - segment_boundary_penalty_q16(1, settings);
        cut = next.end;
    }
    let mut candidates = Vec::with_capacity(heads.len());
    for (score, word) in heads {
        let mut path = Vec::with_capacity(1 + suffix.len());
        path.push(token(word));
        path.extend_from_slice(&suffix);
        let candidate = Candidate {
            id: 0,
            code: analysis.code().to_owned(),
            text: path.iter().map(|t| t.text.as_str()).collect(),
            consumed_code_len: len as u16,
            source: CandidateSource::Dictionary,
            score_q16: score + suffix_score,
            attributes: vec![CandidateAttribute::Abbreviation],
            annotation: None,
        };
        let mut entry = RankedEntry::decoded(
            candidate,
            CandidateMatchKind::Abbreviation,
            path,
            false,
            false,
        );
        entry.mixed_spelling = true;
        candidates.push(entry);
    }
    Some(candidates)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(mixed);
}
