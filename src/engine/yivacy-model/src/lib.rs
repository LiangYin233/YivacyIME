//! Deterministic bounded segmentation, recall, and beam ranking for the portable runtime.

use std::cmp::Ordering;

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
            score_q16: weight_q16(entry.weight),
            annotation: None,
        })
        .collect()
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
                score_q16: weight_q16(entry.weight),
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
pub fn beam_candidates(
    dictionary: &MemoryDictionary,
    code: &str,
    beam_width: usize,
    limit: usize,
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
                        score_q16: path.score_q16.saturating_add(weight_q16(entry.weight)),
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

fn weight_q16(weight: i32) -> i32 {
    i64::from(weight.max(0))
        .saturating_mul(1 << 16)
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

#[cfg(test)]
mod tests {
    use super::{
        beam_candidates, best_segments, exact_candidates, prefix_candidates, segment_edges,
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
        assert_eq!(candidates[0].score_q16, 20 << 16);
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
        assert_eq!(candidates[0].score_q16, (10 + 20) << 16);
        assert_eq!(candidates[0].code, "cijie");
        assert!(beam_candidates(&dictionary, "cij", 8, 8).is_empty());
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
