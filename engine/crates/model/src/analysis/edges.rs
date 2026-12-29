use super::{
    EdgePayload, SegmentEdge, can_reach_end, has_zero_penalty_full_spelling_path,
    is_exact_fuzzy_edge, is_zero_penalty_full_spelling_edge, lookup_edge_entries,
    pure_pinyin_full_spelling_ends, reachable_from_start,
};
use crate::defaults::{decoder_defaults, ranking_defaults};
use crate::unigram::DictionaryWeightScale;
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::cmp::Ordering;
use std::sync::atomic::AtomicBool;
use yivacy_dict::MemoryDictionary;
use yivacy_pinyin::PinyinGraph;
use yivacy_types::{SegmentKind, is_cancelled};

#[derive(Clone, Copy)]
pub(super) enum PinyinGraphEdgeMode {
    Exact,
    Corrections {
        max_edits: u8,
        edit_penalty_q16: i32,
    },
}

fn is_apostrophe_delimited_edge(chars: &[char], start: usize, end: usize) -> bool {
    (start > 0 && chars[start - 1] == '\'')
        || chars.get(start).copied() == Some('\'')
        || (end > 0 && chars[end - 1] == '\'')
        || chars.get(end).copied() == Some('\'')
}

fn span_covered_by_pinyin(
    pinyin_ends_by_start: &[Vec<usize>],
    start: usize,
    end: usize,
    reachable: &mut [bool],
) -> bool {
    reachable[start..=end].fill(false);
    reachable[start] = true;
    for pos in start..end {
        if reachable[pos] {
            for &next in &pinyin_ends_by_start[pos] {
                if next <= end {
                    reachable[next] = true;
                }
            }
        }
    }
    reachable[end]
}

fn mark_embedded_literal_edges(
    dictionary: &MemoryDictionary,
    chars: &[char],
    edges: &mut [SegmentEdge],
) -> bool {
    let input_len = chars.len();
    if input_len == 0 {
        return false;
    }
    let mut exact_ends_by_start = vec![Vec::new(); input_len];
    for edge in &*edges {
        if edge.kind == SegmentKind::Exact
            && edge.start < input_len
            && edge.end > edge.start
            && edge.end <= input_len
        {
            exact_ends_by_start[edge.start].push(edge.end);
        }
    }
    let pinyin_ends_by_start = pure_pinyin_full_spelling_ends(dictionary, input_len, edges.iter());
    let pinyin_full_spelling_coverage =
        reachable_from_start(input_len, &pinyin_ends_by_start, |end| end, |_| true)[input_len];
    let mut reachable = Vec::new();
    let mut covering_literal_spans = Vec::new();
    if !pinyin_full_spelling_coverage {
        reachable.resize(input_len + 1, false);
        let exact_from_start =
            reachable_from_start(input_len, &exact_ends_by_start, |end| end, |_| true);
        let exact_to_end = can_reach_end(input_len, &exact_ends_by_start, |&end| end, |_| true);
        for edge in &*edges {
            if edge.kind == SegmentKind::Exact
                && !edge.has_reading()
                && edge.end > edge.start + 1
                && exact_from_start[edge.start]
                && exact_to_end[edge.end]
                && !span_covered_by_pinyin(
                    &pinyin_ends_by_start,
                    edge.start,
                    edge.end,
                    &mut reachable,
                )
            {
                covering_literal_spans.push((edge.start, edge.end));
            }
        }
    }
    for edge in edges {
        if edge.kind != SegmentKind::Exact
            || edge.has_reading()
            || (edge.start == 0 && edge.end == input_len)
        {
            continue;
        }
        if is_apostrophe_delimited_edge(chars, edge.start, edge.end) {
            edge.penalize_embedded_ascii = false;
            edge.reserve_embedded_ascii = true;
            continue;
        }
        let span_len = edge.end.saturating_sub(edge.start);
        let subword_fragment = covering_literal_spans.iter().any(|&(start, end)| {
            start <= edge.start && edge.end <= end && (start < edge.start || edge.end < end)
        });
        let covered_by_pinyin = !pinyin_full_spelling_coverage
            && span_covered_by_pinyin(&pinyin_ends_by_start, edge.start, edge.end, &mut reachable);
        edge.penalize_embedded_ascii =
            span_len == 1 || pinyin_full_spelling_coverage || covered_by_pinyin || subword_fragment;
        edge.reserve_embedded_ascii = !subword_fragment
            && if edge.penalize_embedded_ascii {
                span_len >= decoder_defaults::MIN_PENALIZED_ASCII_LEN
                    && !yivacy_pinyin::is_pinyin_syllable(edge.code_str(dictionary))
            } else {
                span_len >= decoder_defaults::MIN_EMBEDDED_ASCII_LEN
            };
    }
    pinyin_full_spelling_coverage
}

fn collect_literal_edges(
    dictionary: &MemoryDictionary,
    chars: &[char],
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<SegmentEdge>> {
    let mut edges = Vec::new();
    for start in 0..chars.len() {
        if is_cancelled(cancellation) {
            return None;
        }
        let mut last_literal_key_id = None;
        let mut key = String::with_capacity(chars.len() - start);
        let mut prefix_bounds = 0..dictionary.key_count();
        for end in (start + 1)..=chars.len() {
            if is_cancelled(cancellation) {
                return None;
            }
            let ch = chars[end - 1];
            if ch == '\'' {
                if let Some(key_id) = last_literal_key_id {
                    edges.push(SegmentEdge::dictionary_literal(start, end, key_id));
                }
                continue;
            }
            key.push(ch);
            let (exact_range, next_prefix_bounds) =
                dictionary.narrow_code_prefix(prefix_bounds, &key);
            prefix_bounds = next_prefix_bounds;
            let literal_key_id = exact_range
                .into_iter()
                .find(|&key_id| !dictionary.key_is_authoritative(key_id as u32))
                .map(|key_id| key_id as u32);
            if prefix_bounds.is_empty() {
                // No dictionary code can match a longer substring from this
                // start, so stop scanning the remaining suffixes.
                break;
            }
            last_literal_key_id = literal_key_id;
            if let Some(key_id) = literal_key_id {
                edges.push(SegmentEdge::dictionary_literal(start, end, key_id));
            }
        }
    }
    Some(edges)
}

fn apply_segment_edge_budget(
    dictionary: &MemoryDictionary,
    mut ranked_edges: Vec<SegmentEdge>,
    input_len: usize,
    full_spelling_coverage: bool,
    max_segment_edges: usize,
    cancellation: Option<&AtomicBool>,
) -> Option<(Vec<SegmentEdge>, bool)> {
    let mut post_full_spelling = full_spelling_coverage;
    if ranked_edges.len() > max_segment_edges {
        ranked_edges = if full_spelling_coverage {
            // Full spelling takes secondary edges in priority order. Mixed
            // pruning ranks its own buckets and needs only the final sort.
            ranked_edges.sort_by(|left, right| edge_order(dictionary, left, right));
            let (pruned, primary_pruned) = retain_full_spelling_budget(
                dictionary,
                ranked_edges,
                input_len,
                max_segment_edges,
                cancellation,
            )?;
            if primary_pruned {
                post_full_spelling =
                    has_zero_penalty_full_spelling_path(dictionary, input_len, &pruned);
            }
            pruned
        } else {
            prune_mixed_segment_edges(
                dictionary,
                ranked_edges,
                input_len,
                max_segment_edges,
                cancellation,
            )?
        };
    }
    ranked_edges.sort_by(|left, right| edge_order(dictionary, left, right));
    Some((ranked_edges, post_full_spelling))
}

pub(super) fn segment_edges_inner_with_graph(
    dictionary: &MemoryDictionary,
    code: &str,
    graph: &PinyinGraph,
    max_segment_edges: usize,
    cancellation: Option<&AtomicBool>,
    previous_match_cache: Option<&yivacy_dict::PinyinGraphMatchCache>,
) -> Option<(Vec<SegmentEdge>, bool, yivacy_dict::PinyinGraphMatchCache)> {
    if code.is_empty() {
        return Some((
            Vec::new(),
            false,
            yivacy_dict::PinyinGraphMatchCache::default(),
        ));
    }
    if is_cancelled(cancellation) {
        return None;
    }
    let chars: Vec<char> = code.chars().collect();
    let mut edges = collect_literal_edges(dictionary, &chars, cancellation)?;
    let (pinyin_edges, pinyin_match_cache) = pinyin_code_edges_with_graph(
        dictionary,
        graph,
        PinyinGraphEdgeMode::Exact,
        cancellation,
        previous_match_cache,
    )?;
    edges.extend(pinyin_edges);
    if is_cancelled(cancellation) {
        return None;
    }
    let full_spelling_coverage = mark_embedded_literal_edges(dictionary, &chars, &mut edges);
    edges.retain(|edge| {
        edge.kind != SegmentKind::Exact
            || edge.has_reading()
            || lookup_edge_entries(dictionary, edge, 1).next().is_some()
    });
    if is_cancelled(cancellation) {
        return None;
    }
    let (budgeted, full_spelling_coverage) = apply_segment_edge_budget(
        dictionary,
        edges,
        chars.len(),
        full_spelling_coverage,
        max_segment_edges,
        cancellation,
    )?;
    Some((budgeted, full_spelling_coverage, pinyin_match_cache))
}

/// Keeps all zero-penalty full-spelling edges when they fit, or prunes them
/// by start-position round-robin and static entry score while protecting a
/// complete full-spelling route.
fn retain_full_spelling_budget(
    dictionary: &MemoryDictionary,
    ranked_edges: Vec<SegmentEdge>,
    input_len: usize,
    max_segment_edges: usize,
    cancellation: Option<&AtomicBool>,
) -> Option<(Vec<SegmentEdge>, bool)> {
    let mut primary = Vec::new();
    let mut fuzzy_exact = Vec::new();
    let mut other_secondary = Vec::new();
    for edge in ranked_edges {
        if is_cancelled(cancellation) {
            return None;
        }
        if is_zero_penalty_full_spelling_edge(&edge) {
            primary.push(edge);
        } else if is_exact_fuzzy_edge(&edge) {
            fuzzy_exact.push(edge);
        } else {
            other_secondary.push(edge);
        }
    }
    if primary.len() + fuzzy_exact.len() <= max_segment_edges {
        primary.extend(fuzzy_exact);
        let remaining = max_segment_edges - primary.len();
        primary.extend(other_secondary.into_iter().take(remaining));
        return Some((primary, false));
    }
    let min_fuzzy_budget =
        (max_segment_edges / decoder_defaults::FUZZY_EDGE_SHARE_DIVISOR).min(fuzzy_exact.len());
    let (mut kept, pruned_primary) = if primary.len() + min_fuzzy_budget <= max_segment_edges {
        (primary, false)
    } else {
        let primary_budget = max_segment_edges - min_fuzzy_budget;
        (
            prune_mixed_segment_edges(
                dictionary,
                primary,
                input_len,
                primary_budget,
                cancellation,
            )?,
            true,
        )
    };
    let fuzzy_budget = max_segment_edges.saturating_sub(kept.len());
    if !fuzzy_exact.is_empty() && fuzzy_budget > 0 {
        if fuzzy_exact.len() <= fuzzy_budget {
            kept.extend(fuzzy_exact);
        } else {
            kept.extend(prune_mixed_segment_edges(
                dictionary,
                fuzzy_exact,
                input_len,
                fuzzy_budget,
                cancellation,
            )?);
        }
    }
    Some((kept, pruned_primary))
}

pub(crate) fn prune_mixed_segment_edges(
    dictionary: &MemoryDictionary,
    edges: Vec<SegmentEdge>,
    input_len: usize,
    limit: usize,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<SegmentEdge>> {
    if is_cancelled(cancellation) {
        return None;
    }
    if limit == 0 {
        return Some(Vec::new());
    }
    let mut by_start = vec![Vec::new(); input_len];
    let mut scores = Vec::with_capacity(edges.len());
    let weight_scale = DictionaryWeightScale::new(dictionary);
    for (index, edge) in edges.iter().enumerate() {
        if is_cancelled(cancellation) {
            return None;
        }
        by_start[edge.start].push(index);
        scores.push(best_edge_score(dictionary, weight_scale, edge));
    }
    let reachable = reachable_from_start(
        input_len,
        &by_start,
        |index| edges[index].end,
        |index| edges[index].is_search_edge(input_len),
    );
    let can_complete = can_reach_end(
        input_len,
        &by_start,
        |&index| edges[index].end,
        |&index| edges[index].is_search_edge(input_len),
    );
    for (start, bucket) in by_start.iter_mut().enumerate() {
        if can_complete[0] {
            bucket.retain(|index| {
                reachable[start]
                    && edges[*index].is_search_edge(input_len)
                    && can_complete[edges[*index].end]
            });
        }
        bucket.sort_by(|left, right| {
            scores[*right]
                .cmp(&scores[*left])
                .then_with(|| edge_order(dictionary, &edges[*left], &edges[*right]))
        });
        // Give different consumed spans a turn before retaining homophonic
        // alternatives for one span at the same input position.
        let mut seen_ends = HashSet::default();
        let (mut spans, alternatives): (Vec<_>, Vec<_>) = bucket
            .drain(..)
            .partition(|index| seen_ends.insert(edges[*index].end));
        spans.extend(alternatives);
        *bucket = spans;
    }
    let mut selected = HashSet::default();
    if can_complete[0] {
        let mut position = 0;
        while position < input_len && selected.len() < limit {
            let index = *by_start[position]
                .first()
                .expect("a completable position has an outgoing edge");
            selected.insert(index);
            position = edges[index].end;
        }
    }
    let mut round = 0;
    loop {
        if is_cancelled(cancellation) {
            return None;
        }
        let mut found = false;
        for bucket in &by_start {
            if selected.len() >= limit {
                break;
            }
            if let Some(index) = bucket.get(round) {
                selected.insert(*index);
                found = true;
            }
        }
        if !found || selected.len() >= limit {
            break;
        }
        round += 1;
    }
    Some(
        edges
            .into_iter()
            .enumerate()
            .filter_map(|(index, edge)| selected.contains(&index).then_some(edge))
            .collect(),
    )
}

pub(super) fn append_cross_boundary_transposition_edges(
    dictionary: &MemoryDictionary,
    graph: &PinyinGraph,
    penalty_q16: i32,
    edges: &mut Vec<SegmentEdge>,
    cancellation: Option<&AtomicBool>,
) -> Option<()> {
    let mut best_by_key: HashMap<(usize, usize, &str), (usize, i32, u8)> = HashMap::default();
    for (index, edge) in edges.iter().enumerate() {
        let key_id = edge
            .key_id()
            .expect("correction edges are dictionary-backed");
        let key = (edge.start, edge.end, dictionary.key_code(key_id));
        let score = (edge.penalty_q16, edge.correction_edits);
        best_by_key
            .entry(key)
            .and_modify(|existing| {
                if score < (existing.1, existing.2) {
                    *existing = (index, score.0, score.1);
                }
            })
            .or_insert((index, score.0, score.1));
    }
    for start in 0..graph.input_len() {
        if is_cancelled(cancellation) {
            return None;
        }
        for (end, [first, second]) in graph.cross_boundary_transpositions(start) {
            if is_cancelled(cancellation) {
                return None;
            }
            let code = format!("{first}{second}");
            let existing = best_by_key.get(&(start, end, code.as_str())).copied();
            if existing.is_some_and(|(_, pen, edits)| (pen, edits) <= (penalty_q16, 1)) {
                continue;
            }
            let reading = vec![first.to_owned(), second.to_owned()];
            let Some(key_id) = dictionary
                .resolve_edge_key_id(&code, Some(&reading))
                .filter(|&id| dictionary.lookup_key(id, 1).next().is_some())
            else {
                continue;
            };
            let edge = SegmentEdge {
                start,
                end,
                payload: EdgePayload::Dictionary {
                    key_id,
                    authoritative: true,
                    syllable_len: 2,
                },
                kind: SegmentKind::Exact,
                penalty_q16,
                correction_edits: 1,
                is_abbreviation: false,
                is_fuzzy: false,
                penalize_embedded_ascii: false,
                reserve_embedded_ascii: false,
            };
            let target_idx = match existing {
                Some((idx, _, _)) => {
                    edges[idx] = edge;
                    idx
                }
                None => {
                    let idx = edges.len();
                    edges.push(edge);
                    idx
                }
            };
            best_by_key.insert(
                (start, end, dictionary.key_code(key_id)),
                (target_idx, penalty_q16, 1),
            );
        }
    }
    Some(())
}

pub(super) fn pinyin_code_edges_with_graph(
    dictionary: &MemoryDictionary,
    graph: &PinyinGraph,
    mode: PinyinGraphEdgeMode,
    cancellation: Option<&AtomicBool>,
    previous_match_cache: Option<&yivacy_dict::PinyinGraphMatchCache>,
) -> Option<(Vec<SegmentEdge>, yivacy_dict::PinyinGraphMatchCache)> {
    if is_cancelled(cancellation) {
        return None;
    }
    let (matches, cache, edit_penalty_q16) = match mode {
        PinyinGraphEdgeMode::Corrections {
            max_edits,
            edit_penalty_q16,
        } => {
            let (matches, cache) = dictionary.correction_codes_matching_pinyin_graph(
                graph,
                max_edits,
                decoder_defaults::MAX_PINYIN_GRAPH_STATES_PER_START,
                decoder_defaults::MAX_PINYIN_CODE_MATCHES,
                previous_match_cache,
                cancellation,
            )?;
            (matches, cache, edit_penalty_q16)
        }
        PinyinGraphEdgeMode::Exact => {
            let (matches, cache) = dictionary.codes_matching_pinyin_graph(
                graph,
                0,
                decoder_defaults::MAX_PINYIN_GRAPH_STATES_PER_START,
                decoder_defaults::MAX_PINYIN_CODE_MATCHES,
                previous_match_cache,
                cancellation,
            )?;
            (matches, cache, 0)
        }
    };
    if is_cancelled(cancellation) {
        return None;
    }
    Some((
        matches
            .into_iter()
            .filter(|matched| matched.correction_edits == 0 || matched.end - matched.start > 1)
            .map(|matched| SegmentEdge {
                start: matched.start,
                end: matched.end,
                payload: EdgePayload::Dictionary {
                    key_id: matched.key_id,
                    authoritative: true,
                    syllable_len: u8::try_from(dictionary.key_syllables(matched.key_id).len())
                        .unwrap_or(u8::MAX),
                },
                kind: if matched.is_partial {
                    SegmentKind::Partial
                } else {
                    SegmentKind::Exact
                },
                penalty_q16: i32::from(matched.correction_syllables)
                    .saturating_mul(edit_penalty_q16)
                    .saturating_add(matched.match_penalty),
                correction_edits: matched.correction_edits,
                is_abbreviation: matched.is_abbreviation,
                is_fuzzy: matched.is_fuzzy,
                penalize_embedded_ascii: false,
                reserve_embedded_ascii: false,
            })
            .collect(),
        cache,
    ))
}

fn best_edge_score(
    dictionary: &MemoryDictionary,
    weight_scale: DictionaryWeightScale,
    edge: &SegmentEdge,
) -> i32 {
    // Rows are weight-ordered. Only the ASCII penalty can make a later row win.
    let limit = if edge.penalize_embedded_ascii {
        usize::MAX
    } else {
        1
    };
    lookup_edge_entries(dictionary, edge, limit)
        .map(|entry| {
            let score = weight_scale.score_q16(entry.weight());
            if edge.penalize_embedded_ascii && entry.text().is_ascii() {
                score.saturating_sub(ranking_defaults::EMBEDDED_LITERAL_PENALTY_Q16)
            } else {
                score
            }
        })
        .max()
        .unwrap_or(i32::MIN)
        .saturating_sub(edge.penalty_q16)
}

fn kind_rank(kind: SegmentKind) -> u8 {
    match kind {
        SegmentKind::Exact => 0,
        SegmentKind::Partial => 1,
    }
}

pub(super) fn compare_edge_readings(
    dictionary: &MemoryDictionary,
    left: &SegmentEdge,
    right: &SegmentEdge,
) -> Ordering {
    match (
        left.reading_iter(dictionary),
        right.reading_iter(dictionary),
    ) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(left_syls), Some(right_syls)) => left_syls.cmp(right_syls),
    }
}

pub(crate) fn edge_order(
    dictionary: &MemoryDictionary,
    left: &SegmentEdge,
    right: &SegmentEdge,
) -> Ordering {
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
        .then_with(|| match (left.key_id(), right.key_id()) {
            // The compiled image assigns ids in (code, syllables) order.
            (Some(a), Some(b)) => a.cmp(&b),
            _ => left
                .code_str(dictionary)
                .cmp(right.code_str(dictionary))
                .then_with(|| compare_edge_readings(dictionary, left, right)),
        })
}
