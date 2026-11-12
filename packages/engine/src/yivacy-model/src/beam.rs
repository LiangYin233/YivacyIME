//! Beam-search configuration and candidate decoding.

use yivacy_types::CandidateAttribute;

use super::analysis::{
    edge_order, is_cancelled, reachable_from_start, SegmentEdge, SegmentationAnalysis,
};
use super::beam_path::{
    candidate_attributes, candidate_has_permanent_user_entry, expand_beam_entry, path_order,
    prune_paths, PartialPath, PruneScratch,
};
use super::beam_ranking::{rank_edge_entries, BeamRankCache, RankEdgeScratch};
use super::beam_scoring::{
    BeamModelSettings, BeamScoreCache, BeamScoringContext, PreparedEntryCache,
};
use super::learned::{
    add_learned_edges, share_learned_buckets, suppress_redundant_beam_abbreviations, BeamEdge,
    LearnedBucket,
};
use super::octagram::OctagramModel;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_dict::MemoryDictionary;
use yivacy_pinyin::PinyinGraph;
use yivacy_rules::decoder::{
    DECODER_RULES, DEFAULT_SEGMENT_BOUNDARY_PENALTY_UNITS, DEFAULT_USER_CONTEXT_WEIGHT_PERCENT,
};
use yivacy_types::{Candidate, CandidateSource, ContextScoreSnapshot, LearningToken, SegmentKind};

/// A decoded candidate paired with its internal word-level path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedCandidate {
    pub candidate: Candidate,
    pub token_path: Vec<LearningToken>,
}

/// Nested decode costs and work counts, populated with `benchmark-timings`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BeamStageTimings {
    #[cfg(feature = "benchmark-timings")]
    pub graph_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub prepare_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub score_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub expand_prune_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub finish_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub cleanup_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub prepared_rows: u64,
    #[cfg(feature = "benchmark-timings")]
    pub prepared_buckets: u64,
    #[cfg(feature = "benchmark-timings")]
    pub bucket_cache_hits: u64,
    #[cfg(feature = "benchmark-timings")]
    pub ranked_rows: u64,
    #[cfg(feature = "benchmark-timings")]
    pub rank_cache_hits: u64,
    #[cfg(feature = "benchmark-timings")]
    pub expanded_paths: u64,
}

/// Search limits and user-context tuning for one beam decode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BeamSearchSettings {
    /// Maximum number of partial paths retained at each input position.
    pub beam_width: usize,
    /// Maximum number of complete candidates returned.
    pub limit: usize,
    /// Percentage of the user-context score added to the path score.
    pub user_context_weight_percent: u8,
    /// Penalty applied for each additional word boundary.
    pub boundary_penalty_units: u8,
    /// Maximum paths retained for each two-word history.
    pub paths_per_context: usize,
}

impl BeamSearchSettings {
    /// Builds settings with the engine's default context tuning.
    pub const fn new(beam_width: usize, candidate_limit: usize) -> Self {
        Self {
            beam_width,
            limit: candidate_limit,
            user_context_weight_percent: DEFAULT_USER_CONTEXT_WEIGHT_PERCENT,
            boundary_penalty_units: DEFAULT_SEGMENT_BOUNDARY_PENALTY_UNITS,
            paths_per_context: DECODER_RULES.default_paths_per_context,
        }
    }

    /// Sets the user-context weight, word-boundary penalty, and context diversity.
    pub const fn with_context_settings(
        mut self,
        user_context_weight_percent: u8,
        boundary_penalty_units: u8,
        paths_per_context: usize,
    ) -> Self {
        self.user_context_weight_percent = user_context_weight_percent;
        self.boundary_penalty_units = boundary_penalty_units;
        self.paths_per_context = paths_per_context;
        self
    }
}

/// Decodes complete paths from one refresh analysis.
#[cfg(test)]
pub(crate) fn beam_candidates_with_analysis(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    search: BeamSearchSettings,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn ContextScoreSnapshot>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<DecodedCandidate>> {
    beam_candidates_with_analysis_and_timings(
        dictionary,
        analysis,
        search,
        octagram,
        initial_context,
        user_context,
        cancellation,
        &mut BeamStageTimings::default(),
    )
}

/// Decodes with nested phase measurements for the runtime benchmark report.
#[allow(clippy::too_many_arguments)]
pub fn beam_candidates_with_analysis_and_timings(
    dictionary: &MemoryDictionary,
    analysis: &SegmentationAnalysis,
    search: BeamSearchSettings,
    octagram: Option<&OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn ContextScoreSnapshot>,
    cancellation: Option<&AtomicBool>,
    #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
    timings: &mut BeamStageTimings,
) -> Option<Vec<DecodedCandidate>> {
    let code = analysis.code();
    let scoring = BeamScoringContext {
        octagram,
        initial_context,
        user_context,
    };
    let settings = BeamModelSettings::for_dictionary(search, dictionary);
    if code.is_empty() || settings.search.beam_width == 0 || settings.search.limit == 0 {
        return Some(Vec::new());
    }
    if is_cancelled(cancellation) {
        return None;
    }
    let chars: Vec<char> = code.chars().collect();
    let max_correction_edits = analysis
        .correction_graph
        .as_ref()
        .map_or(0, PinyinGraph::max_correction_edits);
    let mut edges_by_start = yivacy_rules::measure_stage!(timings, graph_ns, {
        build_beam_edges(
            dictionary,
            analysis,
            chars.len(),
            max_correction_edits,
            &scoring,
            cancellation,
        )?
    });

    let expanded = expand_positions(
        dictionary,
        search,
        &settings,
        &scoring,
        initial_context,
        max_correction_edits,
        &mut edges_by_start,
        timings,
        cancellation,
    )?;
    let ExpandedBeams {
        mut beams,
        prepared_entries,
    } = expanded;
    let candidates = yivacy_rules::measure_stage!(timings, finish_ns, {
        collect_decoded(
            &mut beams,
            code,
            max_correction_edits,
            dictionary,
            search,
            &scoring,
            cancellation,
        )?
    });
    #[cfg(feature = "benchmark-timings")]
    {
        timings.prepared_rows = prepared_entries.row_count() as u64;
        timings.prepared_buckets = prepared_entries.bucket_count() as u64;
        timings.bucket_cache_hits = prepared_entries.bucket_cache_hits;
    }
    yivacy_rules::measure_stage!(timings, cleanup_ns, {
        drop(prepared_entries);
        drop(beams);
        drop(edges_by_start);
    });
    Some(candidates)
}

/// Builds the per-position search edges from the analysis graphs.
fn build_beam_edges<'d>(
    dictionary: &'d MemoryDictionary,
    analysis: &SegmentationAnalysis,
    code_len: usize,
    max_correction_edits: u8,
    scoring: &BeamScoringContext<'_>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Vec<BeamEdge<'d>>>> {
    let full_spelling_coverage = has_zero_penalty_full_spelling_path(code_len, &analysis.edges);
    let mut edges_by_start: Vec<Vec<BeamEdge<'d>>> = (0..code_len).map(|_| Vec::new()).collect();
    for edge in analysis.edges.iter().cloned() {
        if is_cancelled(cancellation) {
            return None;
        }
        if full_spelling_coverage
            && !is_zero_penalty_full_spelling_edge(&edge)
            && !ends_input_with_reading(&edge, code_len)
        {
            continue;
        }
        if is_search_edge(&edge, code_len) {
            let start = edge.start;
            edges_by_start[start].push(beam_edge(edge));
        }
    }
    if max_correction_edits > 0 {
        let mut correction_edges = analysis
            .correction_edges
            .iter()
            .filter(|edge| is_search_edge(edge, code_len))
            .cloned()
            .collect::<Vec<_>>();
        correction_edges.sort_by(edge_order);
        correction_edges.truncate(dictionary.parameters().decoder.max_segment_edges);
        for edge in correction_edges {
            let start = edge.start;
            edges_by_start[start].push(beam_edge(edge));
        }
    }
    if let Some(user_context) = scoring.user_context {
        add_learned_edges(
            dictionary,
            &analysis.pinyin_graph,
            analysis.correction_graph.as_ref(),
            user_context.learned_word_index(),
            &mut edges_by_start,
            cancellation,
        )?;
    }
    share_learned_buckets(&mut edges_by_start);
    suppress_redundant_beam_abbreviations(&mut edges_by_start);
    for edges in &mut edges_by_start {
        edges.sort_by(|left, right| edge_order(&left.edge, &right.edge));
    }
    Some(edges_by_start)
}

/// True when a partial edge ends this input and carries a reading, so the
/// decoded path can stop there.
fn ends_input_with_reading(edge: &SegmentEdge, code_len: usize) -> bool {
    edge.kind == SegmentKind::Partial && edge.reading.is_some() && edge.end == code_len
}

/// True when the edge may start a search path from its own start position.
fn is_search_edge(edge: &SegmentEdge, code_len: usize) -> bool {
    (edge.kind == SegmentKind::Exact || ends_input_with_reading(edge, code_len))
        && edge.start < code_len
}

/// Wraps one analysis edge in the empty search state the expansion fills in.
fn beam_edge<'d>(edge: SegmentEdge) -> BeamEdge<'d> {
    let shared_code = Arc::from(edge.code.as_str());
    BeamEdge {
        edge,
        learned_entries: Vec::new(),
        learned_bucket: LearnedBucket::empty(),
        learned_metadata: Vec::new(),
        dictionary_entries: Arc::from([]),
        shared_code,
    }
}

/// Beams that reached their final positions, plus the cache the caller reports.
struct ExpandedBeams<'cache> {
    beams: Vec<Vec<PartialPath>>,
    prepared_entries: PreparedEntryCache<'cache>,
}

/// Expands the beam one input position at a time.
///
/// The ranking scratch borrows strings out of `edges_by_start`, so it cannot
/// live in a state struct that outlives this loop: its lifetime is the borrow
/// of the edges, not the dictionary.
#[allow(clippy::too_many_arguments)]
fn expand_positions<'cache>(
    dictionary: &'cache MemoryDictionary,
    search: BeamSearchSettings,
    settings: &BeamModelSettings,
    scoring: &BeamScoringContext<'_>,
    initial_context: &[LearningToken],
    max_correction_edits: u8,
    edges_by_start: &mut [Vec<BeamEdge<'cache>>],
    #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
    timings: &mut BeamStageTimings,
    cancellation: Option<&AtomicBool>,
) -> Option<ExpandedBeams<'cache>> {
    let code_len = edges_by_start.len();
    let mut score_cache = BeamScoreCache::new(dictionary.parameters().cache.max_beam_user_scores);
    let mut prepared_entries = PreparedEntryCache::default();
    let mut rank_scratch = RankEdgeScratch::new();
    let mut rank_cache = BeamRankCache::default();
    let mut prune_scratch = PruneScratch::default();
    let mut beams: Vec<Vec<PartialPath>> = vec![Vec::new(); code_len + 1];
    let mut pending_prune = vec![false; code_len + 1];
    let mut retained_score_floors = vec![None; code_len + 1];
    beams[0].push(prepared_entries.root_path(initial_context));
    for (position, search_edges) in edges_by_start
        .iter_mut()
        .map(Some)
        .chain(std::iter::once(None))
        .enumerate()
    {
        if is_cancelled(cancellation) {
            return None;
        }
        // Forward edges finish appending before a position is read. The
        // terminal position needs the same prune before results are collected.
        if pending_prune[position] {
            yivacy_rules::measure_stage!(timings, expand_prune_ns, {
                prune_paths(
                    &mut beams[position],
                    search.beam_width,
                    search.paths_per_context,
                    &mut prune_scratch,
                );
            });
        }
        let Some(search_edges) = search_edges else {
            break;
        };
        rank_cache.begin_position();
        let current = std::mem::take(&mut beams[position]);
        if current.is_empty() {
            continue;
        }
        yivacy_rules::measure_stage!(timings, prepare_ns, {
            for search_edge in search_edges.iter_mut() {
                if is_cancelled(cancellation) {
                    return None;
                }
                search_edge.dictionary_entries = prepared_entries.get_or_prepare_bucket(
                    dictionary,
                    &search_edge.edge,
                    settings,
                    scoring.octagram,
                );
                search_edge.learned_metadata = search_edge
                    .learned_bucket
                    .iter()
                    .map(|entry| prepared_entries.get_or_prepare(entry, settings, scoring.octagram))
                    .collect();
            }
        });
        for path in current {
            if is_cancelled(cancellation) {
                return None;
            }
            let prepared_context = scoring.prepared_octagram_context(&path, Some(&mut score_cache));
            for search_edge in search_edges.iter() {
                if is_cancelled(cancellation) {
                    return None;
                }
                if path
                    .correction_edits
                    .saturating_add(search_edge.edge.correction_edits)
                    > max_correction_edits
                {
                    continue;
                }
                let rank_status = yivacy_rules::measure_stage!(
                    timings,
                    score_ns,
                    rank_edge_entries(
                        scoring,
                        &path,
                        search_edge,
                        search_edge.edge.end == code_len,
                        settings,
                        &mut score_cache,
                        &mut rank_cache,
                        prepared_context.as_ref(),
                        &mut rank_scratch,
                        cancellation,
                    )
                )?;
                #[cfg(feature = "benchmark-timings")]
                {
                    timings.ranked_rows += rank_status.scanned_rows as u64;
                    timings.rank_cache_hits += u64::from(rank_status.cache_hit);
                }
                #[cfg(not(feature = "benchmark-timings"))]
                let _ = rank_status;
                yivacy_rules::measure_stage!(timings, expand_prune_ns, {
                    let end = search_edge.edge.end;
                    for scored in rank_scratch.ranked_entries.drain(..) {
                        // A full destination beam already has enough eligible
                        // paths ahead of this entry and the rest of this edge.
                        if retained_score_floors[end].is_some_and(|floor| scored.scores.0 < floor) {
                            break;
                        }
                        #[cfg(feature = "benchmark-timings")]
                        {
                            timings.expanded_paths += 1;
                        }
                        let pruned = expand_beam_entry(
                            &mut beams,
                            &path,
                            &search_edge.edge,
                            &search_edge.shared_code,
                            scored.metadata,
                            search,
                            &mut prune_scratch,
                            cancellation,
                            scored.scores,
                        )?;
                        pending_prune[end] = !pruned;
                        if pruned && beams[end].len() == search.beam_width {
                            retained_score_floors[end] =
                                beams[end].last().map(|path| path.score_q16);
                        }
                    }
                });
            }
        }
    }
    Some(ExpandedBeams {
        beams,
        prepared_entries,
    })
}

/// Turns the paths that reached the end of the input into candidates.
fn collect_decoded(
    beams: &mut [Vec<PartialPath>],
    code: &str,
    max_correction_edits: u8,
    dictionary: &MemoryDictionary,
    search: BeamSearchSettings,
    scoring: &BeamScoringContext<'_>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<DecodedCandidate>> {
    let complete_index = beams.len() - 1;
    let mut complete = std::mem::take(&mut beams[complete_index]);
    complete.sort_by(path_order);
    let mut candidates: Vec<DecodedCandidate> = Vec::new();
    let candidate_limit = search.limit.min(
        dictionary.parameters().decoder.max_word_candidates
            + if max_correction_edits > 0 {
                dictionary.parameters().decoder.max_correction_candidates
            } else {
                0
            },
    );
    for path in complete {
        if is_cancelled(cancellation) {
            return None;
        }
        if candidates.len() >= candidate_limit {
            break;
        }
        if candidates
            .iter()
            .any(|candidate| candidate.candidate.text == path.shared.full_text())
        {
            continue;
        }
        let text = path.shared.full_text().to_owned();
        let token_path = path.shared.learning_tokens();
        let permanent_user_entry =
            candidate_has_permanent_user_entry(scoring.user_context, code, &text, &token_path);
        candidates.push(DecodedCandidate {
            candidate: Candidate {
                id: (candidates.len() as u32).saturating_add(1),
                text,
                consumed_code_len: u16::try_from(code.chars().count()).unwrap_or(u16::MAX),
                code: code.to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: path.score_q16,
                attributes: {
                    let mut attributes = candidate_attributes(
                        path.octagram_score_q16,
                        permanent_user_entry,
                        path.abbreviation_used,
                    );
                    if path.correction_edits > 0 {
                        attributes.insert(0, CandidateAttribute::Correction);
                    }
                    attributes
                },
                annotation: None,
            },
            token_path,
        });
    }
    Some(candidates)
}

pub(super) fn is_zero_penalty_full_spelling_edge(edge: &SegmentEdge) -> bool {
    edge.kind == SegmentKind::Exact && edge.correction_edits == 0 && edge.penalty_q16 == 0
}

pub(super) fn has_zero_penalty_full_spelling_path(input_len: usize, edges: &[SegmentEdge]) -> bool {
    if input_len == 0 {
        return false;
    }
    let mut ends_by_start = vec![Vec::new(); input_len];
    for edge in edges {
        if is_zero_penalty_full_spelling_edge(edge)
            && edge.start < input_len
            && edge.end > edge.start
            && edge.end <= input_len
        {
            ends_by_start[edge.start].push(edge.end);
        }
    }
    let reachable = reachable_from_start(input_len, &ends_by_start, |end| end, |_| true);
    reachable[input_len]
}
