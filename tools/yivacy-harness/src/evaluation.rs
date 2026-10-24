//! Repeatable per-case evaluation against a real dictionary and optional grammar.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
#[cfg(feature = "benchmark-timings")]
use yivacy_engine::CandidateStageTimings;
use yivacy_engine::{
    load_dictionary_pack, Action, Candidate, CandidateSource, ContextScoreSnapshot, Engine,
    LearningEvent, LearningSelectionSignal, LearningSink, LearningToken, OctagramModel,
    UserOverlay,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EvaluationCase {
    pub id: String,
    pub code: String,
    pub expected: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub learning_events: Vec<EvaluationLearningEvent>,
}

/// A committed phrase used to build an isolated user-learning snapshot for one case.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EvaluationLearningEvent {
    pub code: String,
    pub text: String,
    #[serde(default)]
    pub token_path: Vec<EvaluationLearningToken>,
    #[serde(default = "one_repeat")]
    pub repeat: u16,
    #[serde(default)]
    pub changed_default: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EvaluationLearningToken {
    pub code: String,
    pub text: String,
    #[serde(default)]
    pub reading: Vec<String>,
}

fn one_repeat() -> u16 {
    1
}

struct EvaluationLearningSink(Arc<dyn ContextScoreSnapshot>);

impl LearningSink for EvaluationLearningSink {
    fn record(&self, _event: LearningEvent) -> bool {
        false
    }

    fn context_score_snapshot(&self) -> Option<Arc<dyn ContextScoreSnapshot>> {
        Some(Arc::clone(&self.0))
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct CaseResult {
    pub id: String,
    pub tag: String,
    pub code: String,
    pub expected: String,
    pub expected_rank: Option<usize>,
    pub candidates: Vec<Candidate>,
    pub refreshes: usize,
    pub elapsed_ms: f64,
    pub refresh_max_ms: f64,
    pub committed: Option<String>,
    pub commit_result: Option<yivacy_engine::CommitResult>,
}

#[derive(Clone, Debug, Serialize)]
pub struct EvaluationReport {
    pub dictionary_rows: usize,
    pub pack_read_ms: f64,
    pub index_build_ms: f64,
    pub grammar_load_ms: f64,
    pub grammar_enabled: bool,
    pub incremental: bool,
    pub total: usize,
    pub top1: usize,
    pub top3: usize,
    pub top5: usize,
    pub recalled: usize,
    pub correct_commits: usize,
    pub refresh_count: usize,
    pub refresh_p50_ms: f64,
    pub refresh_p95_ms: f64,
    pub refresh_p99_ms: f64,
    pub refresh_max_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage_timings: Option<StageTimingReport>,
    pub results: Vec<CaseResult>,
}

#[derive(Clone, Debug, Serialize)]
pub struct StageTimingSummary {
    pub sample_count: usize,
    pub total_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct StageTimingReport {
    pub classification: StageTimingSummary,
    pub decoded_merge: StageTimingSummary,
    pub learning_paths: StageTimingSummary,
    pub final_merge: StageTimingSummary,
    pub cleanup: StageTimingSummary,
    pub snapshot: StageTimingSummary,
    pub beam: BTreeMap<String, StageTimingSummary>,
    pub work: BTreeMap<String, WorkCountSummary>,
    pub analysis: StageTimingSummary,
    pub segments: StageTimingSummary,
    pub exact_candidates: StageTimingSummary,
    pub direct_texts: StageTimingSummary,
    pub decode_beam: StageTimingSummary,
    pub abbreviation: StageTimingSummary,
    pub prefix_recall: StageTimingSummary,
    pub prefix_unit_candidates: StageTimingSummary,
    pub other: StageTimingSummary,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct WorkCountSummary {
    pub total: u64,
    pub max_per_refresh: u64,
}

#[cfg(feature = "benchmark-timings")]
#[derive(Default)]
struct StageTimingSamples {
    classification: Vec<f64>,
    decoded_merge: Vec<f64>,
    learning_paths: Vec<f64>,
    final_merge: Vec<f64>,
    cleanup: Vec<f64>,
    snapshot: Vec<f64>,
    beam: BTreeMap<&'static str, Vec<f64>>,
    work: BTreeMap<&'static str, WorkCountSummary>,
    analysis: Vec<f64>,
    segments: Vec<f64>,
    exact_candidates: Vec<f64>,
    direct_texts: Vec<f64>,
    decode_beam: Vec<f64>,
    abbreviation: Vec<f64>,
    prefix_recall: Vec<f64>,
    prefix_unit_candidates: Vec<f64>,
    other: Vec<f64>,
}

#[cfg(feature = "benchmark-timings")]
impl StageTimingSamples {
    fn record(&mut self, timings: CandidateStageTimings, elapsed_ns: u128) {
        let values = [
            timings.classification_ns,
            timings.decoded_merge_ns,
            timings.learning_paths_ns,
            timings.final_merge_ns,
            timings.cleanup_ns,
            timings.snapshot_ns,
            timings.analysis_ns,
            timings.segments_ns,
            timings.exact_candidates_ns,
            timings.direct_texts_ns,
            timings.decode_beam_ns,
            timings.abbreviation_ns,
            timings.prefix_recall_ns,
            timings.prefix_unit_candidates_ns,
        ];
        let stage_ns = values.into_iter().map(u128::from).sum::<u128>();
        let to_ms = |ns: u128| ns as f64 / 1_000_000.0;
        self.classification
            .push(to_ms(u128::from(timings.classification_ns)));
        self.decoded_merge
            .push(to_ms(u128::from(timings.decoded_merge_ns)));
        self.learning_paths
            .push(to_ms(u128::from(timings.learning_paths_ns)));
        self.final_merge
            .push(to_ms(u128::from(timings.final_merge_ns)));
        self.cleanup.push(to_ms(u128::from(timings.cleanup_ns)));
        self.snapshot.push(to_ms(u128::from(timings.snapshot_ns)));
        let beam_values = [
            ("graph", timings.beam.graph_ns),
            ("prepare", timings.beam.prepare_ns),
            ("score", timings.beam.score_ns),
            ("expand_prune", timings.beam.expand_prune_ns),
            ("finish", timings.beam.finish_ns),
            ("cleanup", timings.beam.cleanup_ns),
        ];
        let beam_total = beam_values
            .iter()
            .map(|(_, value)| u128::from(*value))
            .sum::<u128>();
        for (name, value) in beam_values {
            self.beam
                .entry(name)
                .or_default()
                .push(to_ms(u128::from(value)));
        }
        self.beam.entry("other").or_default().push(to_ms(
            u128::from(timings.decode_beam_ns).saturating_sub(beam_total),
        ));
        for (name, value) in [
            ("learning_bucket_scans", timings.learning_bucket_scans),
            ("learning_rows_scanned", timings.learning_rows_scanned),
            ("prefix_rows_scored", timings.prefix_rows_scored),
            ("abbreviation_rows_scored", timings.abbreviation_rows_scored),
            ("beam_prepared_rows", timings.beam.prepared_rows),
            ("beam_prepared_buckets", timings.beam.prepared_buckets),
            ("beam_bucket_cache_hits", timings.beam.bucket_cache_hits),
            ("beam_ranked_rows", timings.beam.ranked_rows),
            ("beam_rank_cache_hits", timings.beam.rank_cache_hits),
            ("beam_expanded_paths", timings.beam.expanded_paths),
        ] {
            let count = self.work.entry(name).or_default();
            count.total += value;
            count.max_per_refresh = count.max_per_refresh.max(value);
        }
        self.analysis.push(to_ms(u128::from(timings.analysis_ns)));
        self.segments.push(to_ms(u128::from(timings.segments_ns)));
        self.exact_candidates
            .push(to_ms(u128::from(timings.exact_candidates_ns)));
        self.direct_texts
            .push(to_ms(u128::from(timings.direct_texts_ns)));
        self.decode_beam
            .push(to_ms(u128::from(timings.decode_beam_ns)));
        self.abbreviation
            .push(to_ms(u128::from(timings.abbreviation_ns)));
        self.prefix_recall
            .push(to_ms(u128::from(timings.prefix_recall_ns)));
        self.prefix_unit_candidates
            .push(to_ms(u128::from(timings.prefix_unit_candidates_ns)));
        self.other.push(to_ms(elapsed_ns.saturating_sub(stage_ns)));
    }

    fn finish(self) -> StageTimingReport {
        StageTimingReport {
            classification: summarize_times(self.classification),
            decoded_merge: summarize_times(self.decoded_merge),
            learning_paths: summarize_times(self.learning_paths),
            final_merge: summarize_times(self.final_merge),
            cleanup: summarize_times(self.cleanup),
            snapshot: summarize_times(self.snapshot),
            beam: self
                .beam
                .into_iter()
                .map(|(name, values)| (name.to_owned(), summarize_times(values)))
                .collect(),
            work: self
                .work
                .into_iter()
                .map(|(name, count)| (name.to_owned(), count))
                .collect(),
            analysis: summarize_times(self.analysis),
            segments: summarize_times(self.segments),
            exact_candidates: summarize_times(self.exact_candidates),
            direct_texts: summarize_times(self.direct_texts),
            decode_beam: summarize_times(self.decode_beam),
            abbreviation: summarize_times(self.abbreviation),
            prefix_recall: summarize_times(self.prefix_recall),
            prefix_unit_candidates: summarize_times(self.prefix_unit_candidates),
            other: summarize_times(self.other),
        }
    }
}

pub fn evaluate_file(
    pack: &Path,
    grammar: Option<&Path>,
    cases: &Path,
    incremental: bool,
) -> Result<EvaluationReport, Box<dyn std::error::Error>> {
    evaluate_file_with_trace(pack, grammar, cases, incremental, None)
}

/// Evaluates a pack and optionally streams every refresh's candidates as JSONL.
pub fn evaluate_file_with_trace(
    pack: &Path,
    grammar: Option<&Path>,
    cases: &Path,
    incremental: bool,
    trace_path: Option<&Path>,
) -> Result<EvaluationReport, Box<dyn std::error::Error>> {
    let cases: Vec<EvaluationCase> = serde_json::from_slice(&std::fs::read(cases)?)?;
    let start = Instant::now();
    let dictionary = load_dictionary_pack(pack)?;
    let pack_read_ms = start.elapsed().as_secs_f64() * 1000.0;
    let index_build_ms = 0.0;
    let start = Instant::now();
    let mut engine = Engine::with_dictionary(dictionary);
    if let Some(path) = grammar {
        engine = engine.with_octagram_model(Arc::new(OctagramModel::open(path)?));
    }
    let grammar_load_ms = start.elapsed().as_secs_f64() * 1000.0;
    let mut trace = trace_path
        .map(std::fs::File::create)
        .transpose()?
        .map(BufWriter::new);
    let mut report = evaluate_engine_inner(
        &engine,
        &cases,
        incremental,
        trace.as_mut().map(|writer| writer as &mut dyn Write),
    )?;
    if let Some(writer) = &mut trace {
        writer.flush()?;
    }
    report.pack_read_ms = pack_read_ms;
    report.index_build_ms = index_build_ms;
    report.grammar_load_ms = grammar_load_ms;
    report.grammar_enabled = grammar.is_some();
    Ok(report)
}

pub fn evaluate_engine(
    engine: &Engine,
    cases: &[EvaluationCase],
    incremental: bool,
) -> Result<EvaluationReport, Box<dyn std::error::Error>> {
    evaluate_engine_inner(engine, cases, incremental, None)
}

#[derive(Serialize)]
struct RefreshTrace<'a> {
    case_id: &'a str,
    refresh_index: usize,
    candidates: &'a [Candidate],
}

fn write_refresh_trace(
    trace: &mut Option<&mut dyn Write>,
    case_id: &str,
    refresh_index: usize,
    candidates: &[Candidate],
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(writer) = trace.as_mut() {
        serde_json::to_writer(
            &mut **writer,
            &RefreshTrace {
                case_id,
                refresh_index,
                candidates,
            },
        )?;
        writer.write_all(b"\n")?;
    }
    Ok(())
}

fn evaluate_engine_inner(
    engine: &Engine,
    cases: &[EvaluationCase],
    incremental: bool,
    mut trace: Option<&mut dyn Write>,
) -> Result<EvaluationReport, Box<dyn std::error::Error>> {
    if cases.is_empty() {
        return Err("evaluation requires at least one case".into());
    }
    let mut results = Vec::with_capacity(cases.len());
    let mut refresh_times = Vec::new();
    #[cfg(feature = "benchmark-timings")]
    let mut stage_samples = StageTimingSamples::default();
    for case in cases {
        if case.code.is_empty() || case.expected.is_empty() {
            return Err(format!("case {} has empty input or expected text", case.id).into());
        }
        let case_engine = if case.learning_events.is_empty() {
            engine.clone()
        } else {
            let mut overlay = UserOverlay::default();
            for event in &case.learning_events {
                let token_path = event
                    .token_path
                    .iter()
                    .map(|token| LearningToken {
                        code: token.code.clone(),
                        text: token.text.clone(),
                        reading: token.reading.clone(),
                    })
                    .collect();
                let learning_event = LearningEvent {
                    code: event.code.clone(),
                    text: event.text.clone(),
                    source: CandidateSource::Dictionary,
                    token_path,
                    selection_signals: vec![LearningSelectionSignal {
                        rank: if event.changed_default { 2 } else { 1 },
                        changed_default: event.changed_default,
                    }],
                    permanent: false,
                };
                for _ in 0..event.repeat {
                    overlay.increment(&learning_event);
                }
            }
            engine
                .clone()
                .with_learning_sink(Arc::new(EvaluationLearningSink(
                    overlay.context_score_snapshot(),
                )))
        };
        let mut session = case_engine.new_session()?;
        let case_start = Instant::now();
        let mut refresh_max_ms = 0.0_f64;
        if incremental {
            for (index, letter) in case.code.chars().enumerate() {
                session.edit(Action::InsertText(letter.to_string()))?;
                let start = Instant::now();
                session.refresh_candidates()?;
                let elapsed = start.elapsed();
                refresh_max_ms = refresh_max_ms.max(elapsed.as_secs_f64() * 1000.0);
                refresh_times.push(elapsed.as_secs_f64() * 1000.0);
                #[cfg(feature = "benchmark-timings")]
                stage_samples.record(session.take_candidate_stage_timings(), elapsed.as_nanos());
                write_refresh_trace(
                    &mut trace,
                    &case.id,
                    index + 1,
                    &session.snapshot().candidates,
                )?;
            }
        } else {
            session.edit(Action::InsertText(case.code.clone()))?;
            let start = Instant::now();
            session.refresh_candidates()?;
            let elapsed = start.elapsed();
            refresh_max_ms = refresh_max_ms.max(elapsed.as_secs_f64() * 1000.0);
            refresh_times.push(elapsed.as_secs_f64() * 1000.0);
            #[cfg(feature = "benchmark-timings")]
            stage_samples.record(session.take_candidate_stage_timings(), elapsed.as_nanos());
            write_refresh_trace(&mut trace, &case.id, 1, &session.snapshot().candidates)?;
        }
        let elapsed_ms = case_start.elapsed().as_secs_f64() * 1000.0;
        let candidates = session.snapshot().candidates.clone();
        let input_length = case.code.chars().count();
        let expected_rank = candidates
            .iter()
            .position(|candidate| {
                candidate.text == case.expected
                    && usize::from(candidate.consumed_code_len) == input_length
            })
            .map(|index| index + 1);
        let commit_result = session.handle(Action::Commit)?.committed;
        let committed = commit_result.as_ref().map(|commit| commit.text.clone());
        results.push(CaseResult {
            id: case.id.clone(),
            tag: case.tag.clone(),
            code: case.code.clone(),
            expected: case.expected.clone(),
            expected_rank,
            candidates,
            refreshes: if incremental { input_length } else { 1 },
            elapsed_ms,
            refresh_max_ms,
            committed,
            commit_result,
        });
    }
    refresh_times.sort_by(f64::total_cmp);
    #[cfg(feature = "benchmark-timings")]
    let stage_timings = Some(stage_samples.finish());
    #[cfg(not(feature = "benchmark-timings"))]
    let stage_timings = None;
    let top = |limit| {
        results
            .iter()
            .filter(|result| result.expected_rank.is_some_and(|rank| rank <= limit))
            .count()
    };
    Ok(EvaluationReport {
        dictionary_rows: engine.dictionary_size(),
        pack_read_ms: 0.0,
        index_build_ms: 0.0,
        grammar_load_ms: 0.0,
        grammar_enabled: false,
        incremental,
        total: results.len(),
        top1: top(1),
        top3: top(3),
        top5: top(5),
        recalled: top(usize::MAX),
        correct_commits: results
            .iter()
            .filter(|result| result.committed.as_deref() == Some(result.expected.as_str()))
            .count(),
        refresh_count: refresh_times.len(),
        refresh_p50_ms: percentile(&refresh_times, 0.50),
        refresh_p95_ms: percentile(&refresh_times, 0.95),
        refresh_p99_ms: percentile(&refresh_times, 0.99),
        refresh_max_ms: *refresh_times.last().unwrap_or(&0.0),
        stage_timings,
        results,
    })
}

fn percentile(sorted: &[f64], quantile: f64) -> f64 {
    sorted[((sorted.len() as f64 * quantile).ceil() as usize).saturating_sub(1)]
}

#[cfg(feature = "benchmark-timings")]
fn summarize_times(mut values: Vec<f64>) -> StageTimingSummary {
    values.sort_by(f64::total_cmp);
    if values.is_empty() {
        return StageTimingSummary {
            sample_count: 0,
            total_ms: 0.0,
            p50_ms: 0.0,
            p95_ms: 0.0,
            p99_ms: 0.0,
            max_ms: 0.0,
        };
    }
    StageTimingSummary {
        sample_count: values.len(),
        total_ms: values.iter().sum(),
        p50_ms: percentile(&values, 0.50),
        p95_ms: percentile(&values, 0.95),
        p99_ms: percentile(&values, 0.99),
        max_ms: *values.last().unwrap_or(&0.0),
    }
}
