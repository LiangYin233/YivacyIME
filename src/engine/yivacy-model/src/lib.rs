//! Deterministic bounded segmentation, recall, and beam ranking for the portable runtime.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use yivacy_dict::MemoryDictionary;
use yivacy_types::{Candidate, CandidateSource, Segment, SegmentKind, YivacyError};

/// Hard limit for the segmentation DAG emitted for one input.
pub const MAX_SEGMENT_EDGES: usize = 256;
/// Hard limit for exact entries expanded from one dictionary edge.
pub const MAX_EDGE_ENTRIES: usize = 32;
/// Hard limit for exact prefix recall on a partial final syllable.
pub const MAX_PREFIX_ENTRIES: usize = 16;
/// Hard limit for dictionary code keys inspected by one prefix query.
pub const MAX_PREFIX_CODES: usize = 64;
/// Hard limit for one visible candidate snapshot.
pub const MAX_CANDIDATES: usize = 64;
/// Hard limit for exact abbreviation code keys inspected by one lookup.
pub const MAX_ABBREVIATION_CODES: usize = 64;
/// Penalty for adding another word boundary in an unmodeled sentence path.
const SEGMENT_BOUNDARY_PENALTY_Q16: i32 = 131_072;

/// Maximum number of context entries retained by one immutable model snapshot.
pub const MAX_CONTEXT_ENTRIES: usize = 65_536;
/// Missing-context penalty used after unigram fallback.
const UNKNOWN_CONTEXT_PENALTY_Q16: i32 = -196_608;

/// Optional immutable Katz-style context model.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ContextModel {
    unigram: BTreeMap<String, i32>,
    bigram: BTreeMap<(String, String), i32>,
    trigram: BTreeMap<(String, String, String), i32>,
}

impl ContextModel {
    /// Builds a bounded deterministic model from quantized Q16 scores.
    pub fn new(
        unigram: impl IntoIterator<Item = (String, i32)>,
        bigram: impl IntoIterator<Item = ((String, String), i32)>,
        trigram: impl IntoIterator<Item = ((String, String, String), i32)>,
    ) -> Self {
        let mut model = Self::default();
        for (word, score) in unigram.into_iter().take(MAX_CONTEXT_ENTRIES) {
            model
                .unigram
                .entry(word)
                .and_modify(|current| *current = (*current).max(score))
                .or_insert(score);
        }
        for ((previous, word), score) in bigram.into_iter().take(MAX_CONTEXT_ENTRIES) {
            model
                .bigram
                .entry((previous, word))
                .and_modify(|current| *current = (*current).max(score))
                .or_insert(score);
        }
        for ((previous2, previous1, word), score) in trigram.into_iter().take(MAX_CONTEXT_ENTRIES) {
            model
                .trigram
                .entry((previous2, previous1, word))
                .and_modify(|current| *current = (*current).max(score))
                .or_insert(score);
        }
        model
    }

    /// Returns trigram -> bigram -> unigram -> unknown penalty.
    pub fn score_q16(&self, previous2: &str, previous1: &str, word: &str) -> i32 {
        self.trigram
            .get(&(previous2.to_owned(), previous1.to_owned(), word.to_owned()))
            .copied()
            .or_else(|| {
                self.bigram
                    .get(&(previous1.to_owned(), word.to_owned()))
                    .copied()
            })
            .or_else(|| self.unigram.get(word).copied())
            .unwrap_or(UNKNOWN_CONTEXT_PENALTY_Q16)
    }
}
/// One bounded edge in the input segmentation DAG.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SegmentEdge {
    pub start: usize,
    pub end: usize,
    pub code: String,
    pub kind: SegmentKind,
    pub penalty_q16: i32,
}

/// Converts one code query to immutable, deterministically sorted candidates.
pub fn exact_candidates(dictionary: &MemoryDictionary, code: &str, limit: usize) -> Vec<Candidate> {
    dictionary
        .lookup(code, limit.min(MAX_EDGE_ENTRIES))
        .iter()
        .enumerate()
        .map(|(index, entry)| Candidate {
            id: (index as u32).saturating_add(1),
            text: entry.text.clone(),
            code: entry.code.clone(),
            source: CandidateSource::Dictionary,
            score_q16: entry_score_q16(entry.weight, &entry.text),
            annotation: None,
        })
        .collect()
}

/// Recalls complete dictionary entries indexed by a bounded abbreviation form.
pub fn abbreviation_candidates(
    dictionary: &MemoryDictionary,
    abbreviation: &str,
    limit: usize,
) -> Vec<Candidate> {
    let limit = limit.min(MAX_PREFIX_ENTRIES);
    if abbreviation.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut candidates = Vec::new();
    for code in dictionary
        .codes_for_abbreviation(abbreviation)
        .take(MAX_ABBREVIATION_CODES)
    {
        for entry in dictionary.lookup(code, MAX_EDGE_ENTRIES) {
            candidates.push(Candidate {
                id: 0,
                text: entry.text.clone(),
                code: abbreviation.to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: entry_score_q16(entry.weight, &entry.text),
                annotation: Some("abbrev".to_owned()),
            });
            candidates.sort_by(candidate_order);
            if candidates.len() > limit {
                candidates.truncate(limit);
            }
        }
    }
    candidates.sort_by(candidate_order);
    candidates
}

/// Recalls dictionary entries whose complete code begins with an unfinished input.
/// The query is only intended for a final partial segment and is never a complete
/// commit path by itself.
pub fn prefix_candidates(
    dictionary: &MemoryDictionary,
    code: &str,
    limit: usize,
) -> Vec<Candidate> {
    let limit = limit.min(MAX_PREFIX_ENTRIES);
    if code.is_empty() || limit == 0 {
        return Vec::new();
    }

    let mut candidates = Vec::new();
    for full_code in dictionary.codes_with_prefix(code).take(MAX_PREFIX_CODES) {
        for entry in dictionary.lookup(full_code, MAX_EDGE_ENTRIES) {
            candidates.push(Candidate {
                id: 0,
                text: entry.text.clone(),
                code: entry.code.clone(),
                source: CandidateSource::Dictionary,
                score_q16: entry_score_q16(entry.weight, &entry.text),
                annotation: None,
            });
            candidates.sort_by(candidate_order);
            if candidates.len() > limit {
                candidates.truncate(limit);
            }
        }
    }
    candidates.sort_by(candidate_order);
    candidates
}

/// Generates exact, final-partial, and raw edges with a deterministic cap.
/// Dictionary keys are used as the profile's compact syllable trie for now; the
/// scan remains bounded in retained memory and never guesses polyphone readings.
pub fn segment_edges(dictionary: &MemoryDictionary, code: &str) -> Vec<SegmentEdge> {
    if code.is_empty() {
        return Vec::new();
    }
    let chars: Vec<char> = code.chars().collect();
    let mut edges = Vec::new();
    for start in 0..chars.len() {
        let mut has_exact_tail = false;
        for end in (start + 1)..=chars.len() {
            let key: String = chars[start..end].iter().collect();
            if dictionary.lookup(&key, 1).is_empty() {
                continue;
            }
            has_exact_tail |= end == chars.len();
            push_edge(
                &mut edges,
                SegmentEdge {
                    start,
                    end,
                    code: key,
                    kind: SegmentKind::Exact,
                    penalty_q16: 0,
                },
            );
        }

        // Only the suffix at the current input end may be partial. A complete
        // exact edge wins over a prefix edge for the same range.
        if !has_exact_tail {
            let suffix: String = chars[start..].iter().collect();
            if dictionary.codes_with_prefix(&suffix).next().is_some() {
                push_edge(
                    &mut edges,
                    SegmentEdge {
                        start,
                        end: chars.len(),
                        code: suffix,
                        kind: SegmentKind::Partial,
                        penalty_q16: 1 << 12,
                    },
                );
            }
        }

        // Raw edges preserve coverage and provide the explicit fallback path.
        push_edge(
            &mut edges,
            SegmentEdge {
                start,
                end: start + 1,
                code: chars[start].to_string(),
                kind: SegmentKind::Raw,
                penalty_q16: 1 << 16,
            },
        );
    }
    edges.sort_by(edge_order);
    let mut raw_edges = Vec::new();
    let mut ranked_edges = Vec::with_capacity(edges.len());
    for edge in edges {
        if edge.kind == SegmentKind::Raw {
            raw_edges.push(edge);
        } else {
            ranked_edges.push(edge);
        }
    }
    let non_raw_limit = MAX_SEGMENT_EDGES.saturating_sub(raw_edges.len());
    ranked_edges.truncate(non_raw_limit);
    ranked_edges.extend(raw_edges);
    ranked_edges.sort_by(edge_order);
    ranked_edges.truncate(MAX_SEGMENT_EDGES);
    ranked_edges
}

/// Chooses one stable full-coverage view of the DAG for a snapshot.
pub fn best_segments(
    dictionary: &MemoryDictionary,
    code: &str,
) -> Result<Vec<Segment>, YivacyError> {
    if code.is_empty() {
        return Ok(Vec::new());
    }
    let chars: Vec<char> = code.chars().collect();
    let edges = segment_edges(dictionary, code);
    let mut by_start = vec![Vec::new(); chars.len()];
    for edge in edges {
        if edge.start < chars.len() {
            by_start[edge.start].push(edge);
        }
    }
    for values in &mut by_start {
        values.sort_by(edge_order);
    }

    #[derive(Clone)]
    struct State {
        cost: i32,
        edge_indexes: Vec<(usize, usize)>,
    }
    let mut states: Vec<Option<State>> = vec![None; chars.len() + 1];
    states[0] = Some(State {
        cost: 0,
        edge_indexes: Vec::new(),
    });
    for start in 0..chars.len() {
        let Some(state) = states[start].clone() else {
            continue;
        };
        for (edge_index, edge) in by_start[start].iter().enumerate() {
            let next = edge.end;
            if next > chars.len() {
                continue;
            }
            let candidate = State {
                cost: state.cost.saturating_add(edge.penalty_q16),
                edge_indexes: state
                    .edge_indexes
                    .iter()
                    .copied()
                    .chain(std::iter::once((start, edge_index)))
                    .collect(),
            };
            let replace = states[next].as_ref().is_none_or(|current| {
                candidate.cost < current.cost
                    || (candidate.cost == current.cost
                        && candidate.edge_indexes.len() < current.edge_indexes.len())
            });
            if replace {
                states[next] = Some(candidate);
            }
        }
    }

    let Some(state) = states[chars.len()].as_ref() else {
        return Ok(Vec::new());
    };
    let mut segments = Vec::with_capacity(state.edge_indexes.len());
    for (start, edge_index) in &state.edge_indexes {
        let edge = &by_start[*start][*edge_index];
        segments.push(Segment {
            start: u16::try_from(edge.start)
                .map_err(|_| yivacy_types::ErrorCode::InputTooLong)
                .map_err(YivacyError::new)?,
            end: u16::try_from(edge.end)
                .map_err(|_| yivacy_types::ErrorCode::InputTooLong)
                .map_err(YivacyError::new)?,
            code: edge.code.clone(),
            kind: edge.kind,
        });
    }
    Ok(segments)
}

#[derive(Clone, Debug)]
struct PartialPath {
    text: String,
    score_q16: i32,
    edge_count: u16,
    last_word: String,
    previous_word: String,
}

/// Finds complete multi-entry paths through a code string with a fixed beam.
/// Partial edges are intentionally excluded from final paths.
/// Finds complete paths with the deterministic no-model fallback scorer.
pub fn beam_candidates(
    dictionary: &MemoryDictionary,
    code: &str,
    beam_width: usize,
    limit: usize,
) -> Vec<Candidate> {
    beam_candidates_with_context(dictionary, code, beam_width, limit, None)
}

/// Finds complete paths with optional trigram/bigram/unigram context scores.
pub fn beam_candidates_with_context(
    dictionary: &MemoryDictionary,
    code: &str,
    beam_width: usize,
    limit: usize,
    context: Option<&ContextModel>,
) -> Vec<Candidate> {
    if code.is_empty() || beam_width == 0 || limit == 0 {
        return Vec::new();
    }
    let chars: Vec<char> = code.chars().collect();
    let mut edges_by_start: Vec<Vec<SegmentEdge>> = vec![Vec::new(); chars.len()];
    for edge in segment_edges(dictionary, code) {
        if edge.kind == SegmentKind::Exact && edge.start < chars.len() {
            edges_by_start[edge.start].push(edge);
        }
    }
    for edges in &mut edges_by_start {
        edges.sort_by(edge_order);
    }

    let mut beams: Vec<Vec<PartialPath>> = vec![Vec::new(); chars.len() + 1];
    beams[0].push(PartialPath {
        text: String::new(),
        score_q16: 0,
        edge_count: 0,
        last_word: String::new(),
        previous_word: String::new(),
    });
    for position in 0..chars.len() {
        let current = std::mem::take(&mut beams[position]);
        if current.is_empty() {
            continue;
        }
        for path in current {
            for edge in &edges_by_start[position] {
                for entry in dictionary.lookup(&edge.code, MAX_EDGE_ENTRIES) {
                    let end = edge.end;
                    let mut text = path.text.clone();
                    text.push_str(&entry.text);
                    beams[end].push(PartialPath {
                        text,
                        score_q16: path
                            .score_q16
                            .saturating_add(entry_score_q16(entry.weight, &entry.text))
                            .saturating_add(context.map_or(0, |model| {
                                model.score_q16(&path.previous_word, &path.last_word, &entry.text)
                            }))
                            .saturating_sub(if path.edge_count == 0 {
                                0
                            } else {
                                SEGMENT_BOUNDARY_PENALTY_Q16
                            }),
                        edge_count: path.edge_count.saturating_add(1),
                        last_word: entry.text.clone(),
                        previous_word: path.last_word.clone(),
                    });
                    prune_paths(&mut beams[end], beam_width);
                }
            }
        }
    }

    let mut complete = beams[chars.len()].clone();
    complete.sort_by(path_order);
    let mut candidates = Vec::new();
    for path in complete.into_iter().take(limit.min(MAX_CANDIDATES)) {
        if candidates
            .iter()
            .any(|candidate: &Candidate| candidate.text == path.text)
        {
            continue;
        }
        candidates.push(Candidate {
            id: (candidates.len() as u32).saturating_add(1),
            text: path.text,
            code: code.to_owned(),
            source: CandidateSource::Dictionary,
            score_q16: path.score_q16,
            annotation: None,
        });
    }
    candidates
}

fn push_edge(edges: &mut Vec<SegmentEdge>, edge: SegmentEdge) {
    edges.push(edge);
}

fn kind_rank(kind: SegmentKind) -> u8 {
    match kind {
        SegmentKind::Exact => 0,
        SegmentKind::Partial => 1,
        SegmentKind::Raw => 2,
    }
}

fn edge_order(left: &SegmentEdge, right: &SegmentEdge) -> Ordering {
    kind_rank(left.kind)
        .cmp(&kind_rank(right.kind))
        .then_with(|| left.penalty_q16.cmp(&right.penalty_q16))
        .then_with(|| {
            right
                .end
                .saturating_sub(right.start)
                .cmp(&left.end.saturating_sub(left.start))
        })
        .then_with(|| left.start.cmp(&right.start))
        .then_with(|| left.code.cmp(&right.code))
}

fn path_order(left: &PartialPath, right: &PartialPath) -> Ordering {
    right
        .score_q16
        .cmp(&left.score_q16)
        .then_with(|| right.edge_count.cmp(&left.edge_count))
        .then_with(|| left.text.cmp(&right.text))
        .then_with(|| left.last_word.cmp(&right.last_word))
        .then_with(|| left.previous_word.cmp(&right.previous_word))
}

fn prune_paths(paths: &mut Vec<PartialPath>, beam_width: usize) {
    paths.sort_by(path_order);
    let mut unique = Vec::with_capacity(paths.len().min(beam_width));
    for path in paths.drain(..) {
        if unique.iter().any(|kept: &PartialPath| {
            kept.last_word == path.last_word && kept.previous_word == path.previous_word
        }) {
            continue;
        }
        unique.push(path);
        if unique.len() == beam_width {
            break;
        }
    }
    *paths = unique;
}

fn candidate_order(left: &Candidate, right: &Candidate) -> Ordering {
    right
        .score_q16
        .cmp(&left.score_q16)
        .then_with(|| right.code.chars().count().cmp(&left.code.chars().count()))
        .then_with(|| left.text.cmp(&right.text))
        .then_with(|| left.code.cmp(&right.code))
}

fn entry_score_q16(weight: i32, text: &str) -> i32 {
    let length_bonus = text.chars().count().saturating_sub(1).min(8) as i32 * 16_384;
    weight_q16(weight).saturating_add(length_bonus)
}

fn weight_q16(weight: i32) -> i32 {
    let value = weight.max(0) as u32;
    if value == 0 {
        return 0;
    }
    let exponent = u32::BITS - value.leading_zeros() - 1;
    let base = i32::try_from(exponent)
        .unwrap_or(i32::MAX)
        .saturating_mul(4_096);
    let remainder = value.saturating_sub(1u32 << exponent);
    let fraction = (remainder >> exponent.saturating_sub(4))
        .min(15)
        .saturating_mul(256);
    base.saturating_add(i32::try_from(fraction).unwrap_or(i32::MAX))
}

#[cfg(test)]
mod tests {
    use super::{
        abbreviation_candidates, beam_candidates, best_segments, exact_candidates,
        prefix_candidates, segment_edges, ContextModel,
    };
    use yivacy_dict::{DictionaryEntry, MemoryDictionary};
    use yivacy_types::SegmentKind;

    #[test]
    fn candidate_order_and_scores_are_independent_of_insertion_order() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::new("书", "shu", 10),
            DictionaryEntry::new("树", "shu", 20),
        ]);
        let candidates = exact_candidates(&dictionary, "shu", 9);
        assert_eq!(
            candidates
                .iter()
                .map(|value| value.text.as_str())
                .collect::<Vec<_>>(),
            ["树", "书"]
        );
        assert!(candidates[0].score_q16 > candidates[1].score_q16);
        assert!(candidates[0].score_q16 < i32::MAX);
    }

    #[test]
    fn abbreviation_lookup_returns_complete_dictionary_text() {
        let dictionary = MemoryDictionary::new([DictionaryEntry::new("你好", "nihao", 332_885)]);
        let candidates = abbreviation_candidates(&dictionary, "nh", 16);
        assert_eq!(candidates[0].text, "你好");
        assert_eq!(candidates[0].annotation.as_deref(), Some("abbrev"));
        assert!(candidates[0].score_q16 < i32::MAX);
    }

    #[test]
    fn unfinished_code_uses_bounded_prefix_recall_and_partial_segment() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::new("书", "shu", 10),
            DictionaryEntry::new("数", "shua", 20),
        ]);
        let candidates = prefix_candidates(&dictionary, "sh", 16);
        assert_eq!(candidates[0].text, "数");
        assert!(segment_edges(&dictionary, "sh")
            .iter()
            .any(|edge| { edge.kind == SegmentKind::Partial && edge.start == 0 && edge.end == 2 }));
        assert_eq!(
            best_segments(&dictionary, "sh").unwrap()[0].kind,
            SegmentKind::Partial
        );
    }

    #[test]
    fn beam_composes_complete_multi_entry_paths_with_stable_ties() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::new("词", "ci", 10),
            DictionaryEntry::new("界", "jie", 20),
            DictionaryEntry::new("借", "jie", 5),
        ]);
        let candidates = beam_candidates(&dictionary, "cijie", 8, 8);
        assert_eq!(candidates[0].text, "词界");
        assert!(candidates[0].score_q16 < i32::MAX);
        assert!(candidates[0].score_q16 > i32::MIN);
        assert_eq!(candidates[0].code, "cijie");
        assert!(beam_candidates(&dictionary, "cij", 8, 8).is_empty());
    }

    #[test]
    fn long_sentence_prefers_semantic_phrase_path_over_single_character_frequency() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::new("今天", "jintian", 501_272),
            DictionaryEntry::new("今天是", "jintianshi", 208_995),
            DictionaryEntry::new("是", "shi", 31_422_712),
            DictionaryEntry::new("你", "ni", 1_422_192),
            DictionaryEntry::new("你的", "nide", 502_307),
            DictionaryEntry::new("的", "de", 76_938_354),
            DictionaryEntry::new("进", "jin", 2_706_350),
            DictionaryEntry::new("天", "tian", 6_797_499),
        ]);
        let candidates = beam_candidates(&dictionary, "jintianshinide", 64, 8);
        assert_eq!(candidates[0].text, "今天是你的");
    }

    #[test]
    fn context_model_falls_back_from_trigram_to_unknown() {
        let model = ContextModel::new(
            [("的".to_owned(), 12_000)],
            [(("是".to_owned(), "你的".to_owned()), 24_000)],
            [(
                ("今天".to_owned(), "是".to_owned(), "你的".to_owned()),
                48_000,
            )],
        );
        assert_eq!(model.score_q16("今天", "是", "你的"), 48_000);
        assert_eq!(model.score_q16("别的", "是", "你的"), 24_000);
        assert_eq!(model.score_q16("别的", "别的", "的"), 12_000);
        assert!(model.score_q16("别的", "别的", "未知") < 0);
    }

    #[test]
    fn best_segments_prefers_exact_edges_and_keeps_raw_tail() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::new("词", "ci", 10),
            DictionaryEntry::new("界", "jie", 10),
        ]);
        let segments = best_segments(&dictionary, "cijiex").unwrap();
        assert_eq!(
            segments
                .iter()
                .map(|segment| (segment.code.as_str(), segment.kind))
                .collect::<Vec<_>>(),
            vec![
                ("ci", SegmentKind::Exact),
                ("jie", SegmentKind::Exact),
                ("x", SegmentKind::Raw)
            ]
        );
    }
}
