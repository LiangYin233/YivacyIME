//! Recover abbreviated heads lost at the edge budget or beam cutoff. The
//! suffix reading comes from full spelling or a matching dictionary phrase.

use crate::analysis::{
    SegmentEdge, SegmentationAnalysis, edge_reading_is_pure_pinyin,
    is_zero_penalty_full_spelling_edge, lookup_edge_entries,
};
use crate::defaults::decoder_defaults;
use crate::entry::{CandidateMatchKind, RankedEntry};
use crate::scoring::{BeamModelSettings, segment_boundary_penalty_q16};
use std::sync::atomic::AtomicBool;
use yivacy_dict::{DictionaryEntryView, MemoryDictionary};
use yivacy_rules::PINYIN_RULES;
use yivacy_types::{
    Candidate, CandidateAttribute, CandidateSource, LearningToken, SegmentKind, is_cancelled,
    retain_top_sorted,
};

// Short initial pairs often coincide with a transposed full spelling.
const MIN_HEAD_SYLLABLES: usize = 3;
const MIN_WORD_SYLLABLES: usize = 2;

#[derive(Clone, Copy)]
struct Suffix<'a> {
    word: DictionaryEntryView<'a>,
    end: usize,
    min_weight: i32,
    penalty: i32,
}

/// Work backwards over complete dictionary edges. Prefer the path with
/// the strongest weakest word, so an uncommon whole phrase cannot hide a
/// sequence of common words just because it crosses fewer boundaries.
fn best_suffixes<'a>(
    dictionary: &'a MemoryDictionary,
    len: usize,
    mut edges: Vec<&SegmentEdge>,
) -> Vec<Option<Suffix<'a>>> {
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
                penalty: edge.penalty_q16,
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
    let spelled: Vec<_> = analysis
        .edges
        .iter()
        .filter(|edge| {
            edge.start >= MIN_HEAD_SYLLABLES
                && is_zero_penalty_full_spelling_edge(edge)
                && edge.syllable_len() >= Some(MIN_WORD_SYLLABLES)
                && edge_reading_is_pure_pinyin(dictionary, edge)
        })
        .collect();
    if spelled.iter().any(|edge| edge.end == len) {
        let tails = best_suffixes(dictionary, len, spelled);
        let rows =
            candidates_for_suffix(dictionary, analysis, settings, &tails, None, cancellation)?;
        if !rows.is_empty() {
            return Some(rows);
        }
    }
    resegment_initials(dictionary, analysis, settings, cancellation)
}

fn resegment_initials(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    settings: &BeamModelSettings,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<RankedEntry>> {
    let len = analysis.pinyin_graph.input_len();
    if len < MIN_HEAD_SYLLABLES + 2 * MIN_WORD_SYLLABLES {
        return Some(Vec::new());
    }

    // Keep graph offsets for connectivity and count only letters for syllable alignment.
    let mut initials = vec![0; len + 1];
    for (i, ch) in analysis.code().chars().enumerate() {
        initials[i + 1] = initials[i] + usize::from(ch != PINYIN_RULES.syllable_separator);
    }
    // A single initial identifies many unrelated syllables. Only combine
    // words that reproduce one complete, attested reading of the suffix.
    let words: Vec<_> = analysis
        .edges
        .iter()
        .filter(|edge| {
            initials[edge.start] >= MIN_HEAD_SYLLABLES
                && initials[edge.end] - initials[edge.start] >= MIN_WORD_SYLLABLES
                && edge.kind == SegmentKind::Exact
                && edge.is_abbreviation
                && !edge.is_fuzzy
                && edge.correction_edits == 0
                && edge.syllable_len() == Some(initials[edge.end] - initials[edge.start])
                && edge_reading_is_pure_pinyin(dictionary, edge)
        })
        .collect();
    let mut paths = Vec::new();
    for &phrase in &words {
        let offset = initials[phrase.start];
        if phrase.end != len || initials[len] - offset < 2 * MIN_WORD_SYLLABLES {
            continue;
        }
        if is_cancelled(cancellation) {
            return None;
        }
        let reading: Vec<_> = phrase.reading_iter(dictionary)?.collect();
        let parts = words
            .iter()
            .copied()
            .filter(|edge| {
                edge.start >= phrase.start
                    && edge.reading_iter(dictionary).is_some_and(|syllables| {
                        let span = initials[edge.start] - offset..initials[edge.end] - offset;
                        syllables.eq(reading[span].iter().copied())
                    })
            })
            .collect();
        let tails = best_suffixes(dictionary, len, parts);
        // The unsplit phrase already competes in the ordinary beam.
        if tails[phrase.start].is_none_or(|tail| tail.end == len) {
            continue;
        }
        let group = candidates_for_suffix(
            dictionary,
            analysis,
            settings,
            &tails,
            Some((phrase.start, offset)),
            cancellation,
        )?;
        paths.extend(group.into_iter().enumerate());
    }
    // Give each cut a turn before spending the shared budget on more heads.
    paths.sort_by_key(|(rank, entry)| (*rank, std::cmp::Reverse(entry.candidate.score_q16)));
    // A separator can be consumed by either adjacent edge.
    let mut selected: Vec<RankedEntry> = Vec::new();
    for (_, entry) in paths {
        if !selected
            .iter()
            .any(|old| old.candidate.text == entry.candidate.text)
        {
            selected.push(entry);
            if selected.len() == decoder_defaults::MAX_MIXED_SPELLING_CANDIDATES {
                break;
            }
        }
    }
    Some(selected)
}

fn candidates_for_suffix(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    settings: &BeamModelSettings,
    tails: &[Option<Suffix<'_>>],
    abbreviated_cut: Option<(usize, usize)>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<RankedEntry>> {
    let len = analysis.pinyin_graph.input_len();
    // The cached start bucket still has the readings removed by the global
    // segmentation budget. Use the phrase's exact boundary for initials,
    // otherwise choose the longest fully spelled suffix.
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
            || abbreviated_cut
                .is_some_and(|(start, _)| head.end != start || head.correction_edits != 0)
        {
            continue;
        }
        let syllables = dictionary.key_syllables(head.key_id).len();
        if syllables < MIN_HEAD_SYLLABLES
            || abbreviated_cut.is_some_and(|(_, count)| syllables != count)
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
        suffix_score += scale.score_q16(next.word.weight())
            - next.penalty
            - segment_boundary_penalty_q16(1, settings);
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
