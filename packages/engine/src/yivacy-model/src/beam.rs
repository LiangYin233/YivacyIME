//! Deep beam-search lattice and candidate decoding.

mod path;
mod ranking;

use super::analysis::{
    edge_order, has_zero_penalty_full_spelling_path, is_zero_penalty_full_spelling_edge,
    SegmentEdge, SegmentationAnalysis,
};
use super::learned::{
    add_learned_edges, share_learned_buckets, suppress_redundant_beam_abbreviations, BeamEdge,
    BeamEdgeView, LearnedBucket, LearnedEdgeDraft, PreparedBeamEdgeData,
};
use super::octagram::OctagramModel;
use super::scoring::{
    candidate_attributes, BeamModelSettings, BeamScoreCache, BeamScoringContext,
    PreparedEntryCache, PreparedEntryMetadata,
};
use path::{
    candidate_has_permanent_user_entry, path_order, prune_paths, PartialPath, PruneScratch,
};
use ranking::{rank_edge_entries, BeamRankCache, EdgeRankRequest, RankEdgeScratch};
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_dict::MemoryDictionary;
use yivacy_pinyin::PinyinGraph;
use yivacy_rules::{DecoderParameters, EngineParameters, RankingParameters};
#[cfg(test)]
use yivacy_types::ContextScoreSnapshot;
use yivacy_types::{
    is_cancelled, Candidate, CandidateAttribute, CandidateSource, LearningToken, SegmentKind,
};

#[cfg(test)]
pub(super) use path::{
    prune_paths as test_prune_paths, PartialPath as TestPartialPath,
    PruneScratch as TestPruneScratch, SharedLearningToken, SharedPathNode,
};
#[cfg(test)]
pub(super) use ranking::{
    beam_rank_cache_key, cached_bucket_prefix_bounds, rank_edge_entries as test_rank_edge_entries,
    rank_relative_scored_entries_with_limit, rank_scored_entries_with_limit,
    relative_rank_is_exact, BeamRankCache as TestBeamRankCache,
    EdgeRankRequest as TestEdgeRankRequest, PreparedTextGroups,
    RankEdgeScratch as TestRankEdgeScratch, RelativeScoredBeamEntry, ScoredBeamEntry,
};

/// A decoded candidate paired with its internal word-level path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecodedCandidate {
    pub(crate) candidate: Candidate,
    pub(crate) token_path: Vec<LearningToken>,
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
pub(crate) struct BeamSearchSettings {
    /// Maximum number of partial paths retained at each input position.
    pub(crate) beam_width: usize,
    /// Maximum number of complete candidates returned.
    pub(crate) limit: usize,
    /// Percentage of the user-context score added to the path score.
    pub(crate) user_context_weight_percent: u8,
    /// Penalty applied for each additional word boundary.
    pub(crate) boundary_penalty_units: u8,
    /// Maximum paths retained for each two-word history.
    pub(crate) paths_per_context: usize,
}

impl BeamSearchSettings {
    /// Builds settings with the engine's default context tuning.
    pub(crate) const fn new(beam_width: usize, candidate_limit: usize) -> Self {
        Self {
            beam_width,
            limit: candidate_limit,
            user_context_weight_percent: RankingParameters::DEFAULT.user_context_weight_percent,
            boundary_penalty_units: RankingParameters::DEFAULT.boundary_penalty_units,
            paths_per_context: DecoderParameters::DEFAULT.paths_per_context,
        }
    }

    /// Sets the user-context weight, word-boundary penalty, and context diversity.
    pub(crate) const fn with_context_settings(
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

    pub(super) fn model_settings(
        self,
        dictionary: &MemoryDictionary,
        parameters: Arc<EngineParameters>,
    ) -> BeamModelSettings {
        BeamModelSettings::for_dictionary(
            dictionary,
            parameters,
            self.user_context_weight_percent,
            self.boundary_penalty_units,
        )
    }
}

/// Encapsulates beam expansion, batch pruning, and score-floor invariants.
pub(super) struct BeamLattice {
    beams: Vec<Vec<PartialPath>>,
    pending_prune: Vec<bool>,
    retained_score_floors: Vec<Option<i32>>,
    prune_scratch: PruneScratch,
    search: BeamSearchSettings,
    parameters: Arc<EngineParameters>,
    max_correction_edits: u8,
}

impl BeamLattice {
    fn new(
        code_len: usize,
        search: BeamSearchSettings,
        parameters: Arc<EngineParameters>,
        max_correction_edits: u8,
        root: PartialPath,
    ) -> Self {
        let mut beams = vec![Vec::new(); code_len + 1];
        beams[0].push(root);
        Self {
            beams,
            pending_prune: vec![false; code_len + 1],
            retained_score_floors: vec![None; code_len + 1],
            prune_scratch: PruneScratch::default(),
            search,
            parameters,
            max_correction_edits,
        }
    }

    fn prune_if_pending(&mut self, position: usize) {
        if self.pending_prune[position] {
            prune_paths(
                &mut self.beams[position],
                self.search.beam_width,
                self.search.paths_per_context,
                &mut self.prune_scratch,
            );
            self.pending_prune[position] = false;
        }
    }

    fn accepts_score(&self, position: usize, score_q16: i32) -> bool {
        self.retained_score_floors[position].is_none_or(|floor| score_q16 >= floor)
    }

    fn push_and_maybe_prune(&mut self, end: usize, path: PartialPath) {
        let target = &mut self.beams[end];
        target.push(path);
        let threshold = self
            .search
            .beam_width
            .saturating_mul(self.parameters.decoder.prune_batch_multiplier)
            .max(self.parameters.decoder.prune_batch_minimum);
        if target.len() >= threshold {
            prune_paths(
                target,
                self.search.beam_width,
                self.search.paths_per_context,
                &mut self.prune_scratch,
            );
            self.pending_prune[end] = false;
            if target.len() == self.search.beam_width {
                self.retained_score_floors[end] = target.last().map(|path| path.score_q16);
            }
        } else {
            self.pending_prune[end] = true;
        }
    }

    /// Decodes complete paths reusing a caller-owned prepared-entry cache.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn decode<'cache>(
        dictionary: &'cache MemoryDictionary,
        analysis: &SegmentationAnalysis,
        search: BeamSearchSettings,
        settings: &BeamModelSettings,
        scoring: &BeamScoringContext<'_>,
        prepared_entries: &mut PreparedEntryCache<'cache>,
        cancellation: Option<&AtomicBool>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut BeamStageTimings,
    ) -> Option<Vec<DecodedCandidate>> {
        let code = analysis.code();
        let parameters = analysis.parameters();
        if code.is_empty() || search.beam_width == 0 || search.limit == 0 {
            return Some(Vec::new());
        }
        if is_cancelled(cancellation) {
            return None;
        }
        let code_len = code.chars().count();
        let max_correction_edits = analysis
            .correction_graph
            .as_ref()
            .map_or(0, PinyinGraph::max_correction_edits);
        let edges_by_start = yivacy_rules::measure_stage!(timings, graph_ns, {
            build_beam_edges(
                analysis,
                code_len,
                max_correction_edits,
                parameters,
                scoring,
                cancellation,
            )?
        });

        let root = PartialPath::root(scoring.initial_context, &mut |text| {
            prepared_entries.intern_text_id(text)
        });
        let mut lattice = Self::new(
            code_len,
            search,
            Arc::clone(parameters),
            max_correction_edits,
            root,
        );
        lattice.expand_positions(
            dictionary,
            settings,
            scoring,
            &edges_by_start,
            prepared_entries,
            timings,
            cancellation,
        )?;
        let candidates = yivacy_rules::measure_stage!(timings, finish_ns, {
            lattice.collect_decoded(code, scoring, cancellation)?
        });
        #[cfg(feature = "benchmark-timings")]
        {
            timings.prepared_rows = prepared_entries.row_count() as u64;
            timings.prepared_buckets = prepared_entries.bucket_count() as u64;
            timings.bucket_cache_hits = prepared_entries.bucket_cache_hits;
        }
        yivacy_rules::measure_stage!(timings, cleanup_ns, {
            drop(lattice);
            drop(edges_by_start);
        });
        Some(candidates)
    }

    #[allow(clippy::too_many_arguments)]
    fn expand_positions<'cache, 'user>(
        &mut self,
        dictionary: &'cache MemoryDictionary,
        settings: &BeamModelSettings,
        scoring: &BeamScoringContext<'user>,
        edges_by_start: &[Vec<BeamEdge<'user>>],
        prepared_entries: &mut PreparedEntryCache<'cache>,
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_variables))]
        timings: &mut BeamStageTimings,
        cancellation: Option<&AtomicBool>,
    ) -> Option<()> {
        let code_len = edges_by_start.len();
        let mut prepared_by_position: Vec<Vec<PreparedBeamEdgeData<'cache>>> =
            (0..code_len).map(|_| Vec::new()).collect();
        let mut prepared_iter = prepared_by_position.iter_mut();
        let mut learned_prepared = HashMap::<usize, Arc<PreparedEntryMetadata>>::new();
        let mut score_cache = BeamScoreCache::from_cache(&settings.parameters.cache);
        let mut rank_scratch = RankEdgeScratch::new();
        let mut rank_cache = BeamRankCache::default();

        for (position, search_edges) in edges_by_start
            .iter()
            .map(Some)
            .chain(std::iter::once(None))
            .enumerate()
        {
            if is_cancelled(cancellation) {
                return None;
            }
            // Forward edges finish appending before a position is read. The
            // terminal position needs the same prune before results are collected.
            if self.pending_prune[position] {
                yivacy_rules::measure_stage!(timings, expand_prune_ns, {
                    self.prune_if_pending(position);
                });
            }
            let Some(search_edges) = search_edges else {
                break;
            };
            let prepared_edges = prepared_iter
                .next()
                .expect("each input position should have prepared edge storage");
            rank_cache.begin_position();
            let current = std::mem::take(&mut self.beams[position]);
            if current.is_empty() {
                continue;
            }
            yivacy_rules::measure_stage!(timings, prepare_ns, {
                prepared_edges.reserve(search_edges.len());
                for search_edge in search_edges {
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    let dictionary_entries = prepared_entries.get_or_prepare_bucket(
                        dictionary,
                        &search_edge.edge,
                        settings,
                        scoring.octagram,
                    );
                    let learned_metadata = prepare_learned_metadata(
                        search_edge.learned_bucket.as_ref(),
                        prepared_entries,
                        &mut learned_prepared,
                        settings,
                        scoring.octagram,
                    );
                    prepared_edges.push(PreparedBeamEdgeData {
                        dictionary_entries,
                        learned_metadata,
                    });
                }
            });
            let prepared_edges: &[PreparedBeamEdgeData<'cache>] = &*prepared_edges;
            for path in current {
                if is_cancelled(cancellation) {
                    return None;
                }
                let prepared_context =
                    scoring.prepared_octagram_context(&path, Some(&mut score_cache));
                for (search_edge, prepared_data) in search_edges.iter().zip(prepared_edges.iter()) {
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    if path
                        .correction_edits
                        .saturating_add(search_edge.edge.correction_edits)
                        > self.max_correction_edits
                    {
                        continue;
                    }
                    let edge_view = BeamEdgeView {
                        beam_edge: search_edge,
                        dictionary_entries: &prepared_data.dictionary_entries,
                        learned_metadata: &prepared_data.learned_metadata,
                    };
                    let request = EdgeRankRequest {
                        scoring,
                        path: &path,
                        edge: edge_view,
                        ends_input: search_edge.edge.end == code_len,
                        settings,
                        prepared_context: prepared_context.as_ref(),
                    };
                    let rank_status = yivacy_rules::measure_stage!(
                        timings,
                        score_ns,
                        rank_edge_entries(
                            &request,
                            &mut score_cache,
                            &mut rank_cache,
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
                        for scored in rank_scratch.drain_ranked() {
                            // A full destination beam already has enough eligible
                            // paths ahead of this entry and the rest of this edge.
                            if !self.accepts_score(end, scored.scores.0) {
                                break;
                            }
                            #[cfg(feature = "benchmark-timings")]
                            {
                                timings.expanded_paths += 1;
                            }
                            let next_path = path.extend_edge(
                                &search_edge.edge,
                                &search_edge.shared_code,
                                scored.metadata,
                                scored.scores,
                            );
                            self.push_and_maybe_prune(end, next_path);
                        }
                    });
                }
            }
        }
        Some(())
    }

    /// Turns the paths that reached the end of the input into candidates.
    fn collect_decoded(
        &mut self,
        code: &str,
        scoring: &BeamScoringContext<'_>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<DecodedCandidate>> {
        let complete_index = self.beams.len() - 1;
        let mut complete = std::mem::take(&mut self.beams[complete_index]);
        complete.sort_by(path_order);
        let mut candidates: Vec<DecodedCandidate> = Vec::new();
        let candidate_limit = self.search.limit.min(
            self.parameters.decoder.max_word_candidates
                + if self.max_correction_edits > 0 {
                    self.parameters.decoder.max_correction_candidates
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
    let settings = search.model_settings(dictionary, Arc::clone(analysis.parameters()));
    let scoring = BeamScoringContext {
        octagram,
        initial_context,
        user_context,
    };
    let mut prepared_entries = PreparedEntryCache::default();
    let mut timings = BeamStageTimings::default();
    BeamLattice::decode(
        dictionary,
        analysis,
        search,
        &settings,
        &scoring,
        &mut prepared_entries,
        cancellation,
        &mut timings,
    )
}

/// Builds the per-position search edges from the analysis graphs.
fn build_beam_edges<'user>(
    analysis: &SegmentationAnalysis,
    code_len: usize,
    max_correction_edits: u8,
    parameters: &EngineParameters,
    scoring: &BeamScoringContext<'user>,
    cancellation: Option<&AtomicBool>,
) -> Option<Vec<Vec<BeamEdge<'user>>>> {
    let full_spelling_coverage = has_zero_penalty_full_spelling_path(code_len, &analysis.edges);
    let mut drafts_by_start: Vec<Vec<LearnedEdgeDraft<'user>>> =
        (0..code_len).map(|_| Vec::new()).collect();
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
            drafts_by_start[start].push(beam_edge_draft(edge));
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
        correction_edges.truncate(parameters.decoder.max_segment_edges);
        for edge in correction_edges {
            let start = edge.start;
            drafts_by_start[start].push(beam_edge_draft(edge));
        }
    }
    if let Some(user_context) = scoring.user_context {
        add_learned_edges(
            &analysis.pinyin_graph,
            analysis.correction_graph.as_ref(),
            user_context.learned_word_index(),
            parameters,
            &mut drafts_by_start,
            cancellation,
        )?;
    }
    let mut edges_by_start = share_learned_buckets(drafts_by_start);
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

/// Wraps one analysis edge in a staging draft before learned buckets are shared.
fn beam_edge_draft<'a>(edge: SegmentEdge) -> LearnedEdgeDraft<'a> {
    let shared_code = Arc::from(edge.code.as_str());
    LearnedEdgeDraft {
        edge,
        learned_words: Vec::new(),
        shared_code,
    }
}

/// Prepares metadata once per distinct learned word referenced by an edge bucket.
fn prepare_learned_metadata(
    learned_bucket: Option<&Arc<LearnedBucket<'_>>>,
    prepared_entries: &mut PreparedEntryCache<'_>,
    learned_prepared: &mut HashMap<usize, Arc<PreparedEntryMetadata>>,
    settings: &BeamModelSettings,
    octagram: Option<&OctagramModel>,
) -> Vec<Arc<PreparedEntryMetadata>> {
    let Some(bucket) = learned_bucket else {
        return Vec::new();
    };
    bucket
        .words()
        .iter()
        .map(|&word| {
            let key = std::ptr::from_ref(word) as usize;
            if let Some(metadata) = learned_prepared.get(&key) {
                return Arc::clone(metadata);
            }
            let metadata = prepared_entries.prepare_learned_word(word, settings, octagram);
            learned_prepared.insert(key, Arc::clone(&metadata));
            metadata
        })
        .collect()
}
