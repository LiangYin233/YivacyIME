//! Repeatable per-case evaluation against a real dictionary and optional grammar.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
#[cfg(feature = "benchmark-timings")]
use yivacy_engine::CandidateStageTimings;
use yivacy_engine::{
    Action, Candidate, CandidateAttribute, CandidateSource, ContextScoreSnapshot, Engine,
    ExtensionConfig, LearningEvent, LearningSelectionSignal, LearningSink, LearningToken,
    LeftContext, MemoryDictionary, NeuralReranker, OctagramModel, PhraseLearningMode, Session,
    SnapshotStatus,
};
use yivacy_host::files::{mmap_file, RerankerFilePaths};
use yivacy_user::UserOverlay;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EvaluationCase {
    pub id: String,
    pub code: String,
    pub expected: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub learning_events: Vec<EvaluationLearningEvent>,
    #[serde(default)]
    pub before: Vec<ReplayStep>,
    /// Left context committed before the caret, injected via `set_left_context`.
    #[serde(default)]
    pub context: String,
    pub pair: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReplayStep {
    Type {
        code: String,
    },
    Backspace,
    Commit {
        expected: String,
    },
    Select {
        text: String,
        expected: Option<String>,
    },
    Literal {
        text: String,
    },
    Reset,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReplayCheck {
    pub step: usize,
    pub expected_commit: Option<String>,
    pub actual_commit: Option<String>,
    pub missing_candidate: Option<String>,
}

impl ReplayCheck {
    fn passed(&self) -> bool {
        self.missing_candidate.is_none() && self.actual_commit == self.expected_commit
    }
}

/// A committed phrase used to build an isolated user-learning snapshot for one case.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EvaluationLearningEvent {
    pub code: String,
    pub text: String,
    #[serde(default)]
    pub token_path: Vec<LearningToken>,
    #[serde(default = "one_repeat")]
    pub repeat: u16,
    #[serde(default)]
    pub changed_default: bool,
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
    pub expected_marked_onnx: bool,
    pub pair: Option<String>,
    pub replay: Vec<ReplayCheck>,
    pub replay_passed: bool,
    pub final_idle: bool,
    pub refreshes: usize,
    pub elapsed_ms: f64,
    pub refresh_max_ms: f64,
    pub committed: Option<String>,
}

impl CaseResult {
    fn committed_correctly(&self) -> bool {
        self.replay_passed && self.final_idle && self.committed.as_deref() == Some(&self.expected)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct EvaluationSlice {
    pub total: usize,
    pub replay_passed: usize,
    pub top1: usize,
    pub top3: usize,
    pub top5: usize,
    pub recalled: usize,
    pub correct_commits: usize,
    pub expected_marked_onnx: usize,
    pub case_refresh_max_p95_ms: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PairSummary {
    pub total: usize,
    pub replay_passed: usize,
    pub both_top1: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct EvaluationArtifact {
    pub path: PathBuf,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct EvaluationReport {
    /// Full Git HEAD of the harness checkout at build time. Absent without Git metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_revision: Option<String>,
    /// Staged or unstaged changes to tracked files at build time, not untracked files.
    /// An absent field means unknown, not clean.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_dirty: Option<bool>,
    pub dictionary_rows: usize,
    pub pack_read_ms: f64,
    pub grammar_load_ms: f64,
    pub grammar_enabled: bool,
    pub reranker_load_ms: f64,
    pub reranker_enabled: bool,
    pub reranker_context: bool,
    pub inputs: BTreeMap<&'static str, EvaluationArtifact>,
    pub incremental: bool,
    pub extensions: ExtensionConfig,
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
    pub slices: BTreeMap<String, EvaluationSlice>,
    pub pairs: PairSummary,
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
    pub decoded_merge: StageTimingSummary,
    pub learning_paths: StageTimingSummary,
    pub final_merge: StageTimingSummary,
    pub rerank: StageTimingSummary,
    pub cleanup: StageTimingSummary,
    pub snapshot: StageTimingSummary,
    pub beam: BTreeMap<String, StageTimingSummary>,
    pub work: BTreeMap<String, WorkCountSummary>,
    pub analysis: StageTimingSummary,
    pub exact_candidates: StageTimingSummary,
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
const BEAM_STAGE_COUNT: usize = 7;
#[cfg(feature = "benchmark-timings")]
const WORK_COUNT: usize = 13;

#[cfg(feature = "benchmark-timings")]
const BEAM_STAGE_NAMES: [&str; BEAM_STAGE_COUNT] = [
    "graph",
    "prepare",
    "score",
    "expand_prune",
    "finish",
    "cleanup",
    "other",
];

#[cfg(feature = "benchmark-timings")]
const WORK_NAMES: [&str; WORK_COUNT] = [
    "prefix_rows_scored",
    "abbreviation_rows_scored",
    "beam_prepared_rows",
    "beam_prepared_buckets",
    "beam_bucket_cache_hits",
    "beam_ranked_rows",
    "beam_pruned_rows",
    "beam_pruned_edges",
    "beam_rank_cache_hits",
    "beam_static_rank_cache_hits",
    "beam_static_rank_cache_lookups",
    "beam_dynamic_score_evals",
    "beam_expanded_paths",
];

#[cfg(feature = "benchmark-timings")]
#[derive(Default)]
struct StageTimingSamples {
    decoded_merge: Vec<f64>,
    learning_paths: Vec<f64>,
    final_merge: Vec<f64>,
    rerank: Vec<f64>,
    cleanup: Vec<f64>,
    snapshot: Vec<f64>,
    analysis: Vec<f64>,
    exact_candidates: Vec<f64>,
    decode_beam: Vec<f64>,
    abbreviation: Vec<f64>,
    prefix_recall: Vec<f64>,
    prefix_unit_candidates: Vec<f64>,
    beam: [Vec<f64>; BEAM_STAGE_COUNT],
    work: [WorkCountSummary; WORK_COUNT],
    other: Vec<f64>,
}

#[cfg(feature = "benchmark-timings")]
impl StageTimingSamples {
    fn record(&mut self, timings: CandidateStageTimings, elapsed_ns: u128) {
        let to_ms = |ns: u128| ns as f64 / 1_000_000.0;
        let mut stage_ns = 0u128;
        let mut push_stage = |samples: &mut Vec<f64>, value: u64| {
            let value = u128::from(value);
            samples.push(to_ms(value));
            stage_ns += value;
        };
        push_stage(&mut self.decoded_merge, timings.decoded_merge_ns);
        push_stage(&mut self.learning_paths, timings.learning_paths_ns);
        push_stage(&mut self.final_merge, timings.final_merge_ns);
        push_stage(&mut self.rerank, timings.rerank_ns);
        push_stage(&mut self.cleanup, timings.cleanup_ns);
        push_stage(&mut self.snapshot, timings.snapshot_ns);
        push_stage(&mut self.analysis, timings.analysis_ns);
        push_stage(&mut self.exact_candidates, timings.exact_candidates_ns);
        push_stage(&mut self.decode_beam, timings.decode_beam_ns);
        push_stage(&mut self.abbreviation, timings.abbreviation_ns);
        push_stage(&mut self.prefix_recall, timings.prefix_recall_ns);
        push_stage(
            &mut self.prefix_unit_candidates,
            timings.prefix_unit_candidates_ns,
        );
        let beam_values: [u64; BEAM_STAGE_COUNT - 1] = [
            timings.beam.graph_ns,
            timings.beam.prepare_ns,
            timings.beam.score_ns,
            timings.beam.expand_prune_ns,
            timings.beam.finish_ns,
            timings.beam.cleanup_ns,
        ];
        let beam_total = beam_values.iter().map(|v| u128::from(*v)).sum::<u128>();
        for (samples, value) in self.beam.iter_mut().zip(beam_values) {
            samples.push(to_ms(u128::from(value)));
        }
        self.beam[BEAM_STAGE_COUNT - 1].push(to_ms(
            u128::from(timings.decode_beam_ns).saturating_sub(beam_total),
        ));
        let work_values: [u64; WORK_COUNT] = [
            timings.prefix_rows_scored,
            timings.abbreviation_rows_scored,
            timings.beam.prepared_rows,
            timings.beam.prepared_buckets,
            timings.beam.bucket_cache_hits,
            timings.beam.ranked_rows,
            timings.beam.pruned_rows,
            timings.beam.pruned_edges,
            timings.beam.rank_cache_hits,
            timings.beam.static_rank_cache_hits,
            timings.beam.static_rank_cache_lookups,
            timings.beam.dynamic_score_evals,
            timings.beam.expanded_paths,
        ];
        for (count, value) in self.work.iter_mut().zip(work_values) {
            count.total += value;
            count.max_per_refresh = count.max_per_refresh.max(value);
        }
        self.other.push(to_ms(elapsed_ns.saturating_sub(stage_ns)));
    }

    fn finish(self) -> StageTimingReport {
        StageTimingReport {
            decoded_merge: summarize_times(self.decoded_merge),
            learning_paths: summarize_times(self.learning_paths),
            final_merge: summarize_times(self.final_merge),
            rerank: summarize_times(self.rerank),
            cleanup: summarize_times(self.cleanup),
            snapshot: summarize_times(self.snapshot),
            beam: BEAM_STAGE_NAMES
                .into_iter()
                .zip(self.beam)
                .map(|(name, values)| (name.to_owned(), summarize_times(values)))
                .collect(),
            work: WORK_NAMES
                .into_iter()
                .zip(self.work)
                .map(|(name, count)| (name.to_owned(), count))
                .collect(),
            analysis: summarize_times(self.analysis),
            exact_candidates: summarize_times(self.exact_candidates),
            decode_beam: summarize_times(self.decode_beam),
            abbreviation: summarize_times(self.abbreviation),
            prefix_recall: summarize_times(self.prefix_recall),
            prefix_unit_candidates: summarize_times(self.prefix_unit_candidates),
            other: summarize_times(self.other),
        }
    }
}

/// Everything one evaluation run reads.
pub struct EvaluationInputs<'a> {
    pub dictionary: &'a Path,
    pub grammar: Option<&'a Path>,
    pub reranker: Option<&'a RerankerFilePaths>,
    pub cases: &'a Path,
    pub incremental: bool,
    pub trace: Option<&'a Path>,
    pub extensions: ExtensionConfig,
    /// Overrides `reranker.context_enabled` for left-context conditioning.
    pub reranker_context: bool,
}

/// Evaluates a dictionary image and optionally streams every refresh's
/// candidates as JSONL.
pub fn evaluate_file_with_trace(
    inputs: &EvaluationInputs<'_>,
) -> Result<EvaluationReport, Box<dyn std::error::Error>> {
    let EvaluationInputs {
        dictionary,
        grammar,
        reranker,
        cases: cases_path,
        incremental,
        trace: trace_path,
        extensions,
        reranker_context,
    } = *inputs;
    let case_bytes = std::fs::read(cases_path)?;
    let cases: Vec<EvaluationCase> = serde_json::from_slice(&case_bytes)?;
    validate_cases(&cases)?;
    let mut artifacts = BTreeMap::from([(
        "cases",
        EvaluationArtifact {
            path: cases_path.to_owned(),
            sha256: yivacy_host::files::sha256_bytes(&case_bytes),
        },
    )]);
    let model_paths = reranker.into_iter().flat_map(|paths| {
        [
            ("onnx", Some(paths.onnx_path.as_path())),
            ("tokenizer", Some(paths.tokenizer_path.as_path())),
            ("weights", Some(paths.weights_path.as_path())),
            ("onnx_runtime", paths.dylib_path.as_deref()),
        ]
    });
    for (name, path) in [("dictionary", Some(dictionary)), ("grammar", grammar)]
        .into_iter()
        .chain(model_paths)
    {
        if let Some(path) = path {
            let sha256 = yivacy_host::files::sha256_file(path)
                .map_err(|error| format!("cannot hash {}: {error}", path.display()))?;
            artifacts.insert(
                name,
                EvaluationArtifact {
                    path: path.to_owned(),
                    sha256,
                },
            );
        }
    }
    let start = Instant::now();
    let dict_bytes = mmap_file(dictionary)?;
    let dictionary = MemoryDictionary::from_shared(dict_bytes)
        .map_err(|error| format!("dictionary load failed: {error}"))?;
    let pack_read_ms = start.elapsed().as_secs_f64() * 1000.0;
    let start = Instant::now();
    let mut parameters = yivacy_engine::EngineParameters::default();
    parameters.reranker.context_enabled = reranker_context;
    let mut engine = Engine::from_parameters(dictionary, parameters)
        .map_err(|error| format!("invalid engine parameters: {error}"))?;
    engine = engine.with_extension_config(extensions);
    if let Some(path) = grammar {
        let gram_bytes = mmap_file(path)?;
        let model = OctagramModel::from_shared(gram_bytes)
            .map_err(|error| format!("octagram load failed: {error}"))?;
        engine = engine.with_octagram_model(Arc::new(model));
    }
    let grammar_load_ms = start.elapsed().as_secs_f64() * 1000.0;
    let start = Instant::now();
    if let Some(paths) = reranker {
        let onnx = std::fs::read(&paths.onnx_path)?;
        let tokenizer = std::fs::read(&paths.tokenizer_path)?;
        let weights = std::fs::read(&paths.weights_path)?;
        let model = NeuralReranker::open_from_bytes(
            &onnx,
            &tokenizer,
            &weights,
            paths.dylib_path.as_deref(),
        )
        .map_err(|error| format!("reranker load failed: {error}"))?;
        engine = engine.with_reranker_model(Arc::new(model));
    }
    let reranker_load_ms = start.elapsed().as_secs_f64() * 1000.0;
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
    report.grammar_load_ms = grammar_load_ms;
    report.grammar_enabled = grammar.is_some();
    report.reranker_load_ms = reranker_load_ms;
    report.reranker_enabled = reranker.is_some();
    report.reranker_context = reranker_context;
    report.inputs = artifacts;
    Ok(report)
}

#[cfg(test)]
pub(crate) fn evaluate_engine(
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
    candidates: Vec<TraceCandidate<'a>>,
}

#[derive(Serialize)]
struct TraceCandidate<'a> {
    #[serde(flatten)]
    candidate: &'a Candidate,
    token_lens: Vec<usize>,
    reading: Vec<&'a str>,
}

fn write_refresh_trace(
    trace: &mut Option<&mut dyn Write>,
    case_id: &str,
    refresh_index: usize,
    session: &Session,
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(writer) = trace.as_mut() {
        let candidates = session
            .snapshot()
            .candidates
            .iter()
            .map(|candidate| {
                let path = session
                    .candidate_token_path(candidate.id)
                    .unwrap_or_default();
                TraceCandidate {
                    candidate,
                    token_lens: path
                        .iter()
                        .map(|token| token.text.chars().count())
                        .collect(),
                    reading: if path.iter().all(|token| !token.reading.is_empty()) {
                        path.iter()
                            .flat_map(|token| token.reading.iter().map(String::as_str))
                            .collect()
                    } else {
                        Vec::new()
                    },
                }
            })
            .collect();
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

fn validate_cases(cases: &[EvaluationCase]) -> Result<(), String> {
    use std::collections::BTreeSet;

    if cases.is_empty() {
        return Err("evaluation requires at least one case".into());
    }
    let mut ids = BTreeSet::new();
    let mut pairs: BTreeMap<&str, Vec<&EvaluationCase>> = BTreeMap::new();
    for case in cases {
        if case.code.is_empty() || case.expected.is_empty() || case.id.is_empty() {
            return Err(format!(
                "case {} requires an ID, input and expected text",
                case.id
            ));
        }
        if !ids.insert(&case.id) {
            return Err(format!("duplicate case ID {}", case.id));
        }
        if let Some(pair) = &case.pair {
            pairs.entry(pair).or_default().push(case);
        }
    }
    for (pair, members) in pairs {
        let [left, right] = members.as_slice() else {
            return Err(format!("pair {pair} must have two cases"));
        };
        if left.code != right.code
            || left.expected == right.expected
            || left.before.is_empty()
            || right.before.is_empty()
        {
            return Err(format!(
                "pair {pair} requires the same code, different targets and context"
            ));
        }
    }
    Ok(())
}

fn replay_before(
    session: &mut Session,
    steps: &[ReplayStep],
    incremental: bool,
) -> Result<Vec<ReplayCheck>, yivacy_engine::YivacyError> {
    let mut checks = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let (expected, result) = match step {
            ReplayStep::Type { code } => {
                if incremental {
                    for key in code.chars() {
                        session.handle(Action::InsertText(key.to_string()))?;
                    }
                } else {
                    session.handle(Action::InsertText(code.clone()))?;
                }
                continue;
            }
            ReplayStep::Backspace => {
                session.handle(Action::Backspace)?;
                continue;
            }
            ReplayStep::Reset => {
                session.handle(Action::Reset)?;
                continue;
            }
            ReplayStep::Commit { expected } => {
                (Some(expected.clone()), session.handle(Action::Commit)?)
            }
            ReplayStep::Literal { text } => (
                Some(text.clone()),
                session.handle(Action::CommitText(text.clone()))?,
            ),
            ReplayStep::Select { text, expected } => {
                let Some(candidate) = session
                    .snapshot()
                    .candidates
                    .iter()
                    .find(|candidate| candidate.text == *text)
                else {
                    checks.push(ReplayCheck {
                        step: index + 1,
                        expected_commit: expected.clone(),
                        actual_commit: None,
                        missing_candidate: Some(text.clone()),
                    });
                    break;
                };
                (expected.clone(), session.commit_candidate(candidate.id)?)
            }
        };
        let actual = result.committed.as_ref().map(|commit| commit.text.clone());
        checks.push(ReplayCheck {
            step: index + 1,
            expected_commit: expected,
            actual_commit: actual,
            missing_candidate: None,
        });
    }
    Ok(checks)
}

fn engine_for_case(engine: &Engine, learning_events: &[EvaluationLearningEvent]) -> Engine {
    if learning_events.is_empty() {
        return engine.clone();
    }
    let mut overlay = UserOverlay::default();
    for event in learning_events {
        let learning_event = LearningEvent {
            code: event.code.clone(),
            text: event.text.clone(),
            source: CandidateSource::Dictionary,
            token_path: event.token_path.clone(),
            selection_signals: vec![LearningSelectionSignal {
                rank: if event.changed_default { 2 } else { 1 },
                changed_default: event.changed_default,
            }],
            phrase_mode: PhraseLearningMode::FrequencyOnly,
            previous_word: None,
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
}

fn summarize_cases(cases: &[&CaseResult]) -> EvaluationSlice {
    let top = |limit| {
        cases
            .iter()
            .filter(|result| {
                result.replay_passed && result.expected_rank.is_some_and(|rank| rank <= limit)
            })
            .count()
    };
    let mut times: Vec<_> = cases
        .iter()
        .filter(|result| result.refreshes > 0)
        .map(|result| result.refresh_max_ms)
        .collect();
    times.sort_by(f64::total_cmp);
    EvaluationSlice {
        total: cases.len(),
        replay_passed: cases.iter().filter(|result| result.replay_passed).count(),
        top1: top(1),
        top3: top(3),
        top5: top(5),
        recalled: top(usize::MAX),
        correct_commits: cases
            .iter()
            .filter(|result| result.committed_correctly())
            .count(),
        expected_marked_onnx: cases
            .iter()
            .filter(|result| result.replay_passed && result.expected_marked_onnx)
            .count(),
        case_refresh_max_p95_ms: (!times.is_empty()).then(|| percentile(&times, 0.95)),
    }
}

fn summarize_pairs(results: &[CaseResult]) -> PairSummary {
    let mut pairs: BTreeMap<&str, Vec<&CaseResult>> = BTreeMap::new();
    for result in results {
        if let Some(pair) = &result.pair {
            pairs.entry(pair).or_default().push(result);
        }
    }
    PairSummary {
        total: pairs.len(),
        replay_passed: pairs
            .values()
            .filter(|pair| pair.iter().all(|case| case.replay_passed))
            .count(),
        both_top1: pairs
            .values()
            .filter(|pair| {
                pair.iter()
                    .all(|case| case.replay_passed && case.expected_rank == Some(1))
            })
            .count(),
    }
}

fn build_evaluation_report(
    engine: &Engine,
    cases: Vec<CaseResult>,
    mut refresh_times: Vec<f64>,
    incremental: bool,
    stage_timings: Option<StageTimingReport>,
) -> EvaluationReport {
    refresh_times.sort_by(f64::total_cmp);
    let mut cases_by_tag: BTreeMap<String, Vec<&CaseResult>> = BTreeMap::new();
    for result in &cases {
        cases_by_tag
            .entry(result.tag.clone())
            .or_default()
            .push(result);
    }
    let slices = cases_by_tag
        .into_iter()
        .map(|(tag, cases)| (tag, summarize_cases(&cases)))
        .collect();
    let total = summarize_cases(&cases.iter().collect::<Vec<_>>());
    let pairs = summarize_pairs(&cases);
    EvaluationReport {
        git_revision: option_env!("YIVACY_HARNESS_REVISION").map(str::to_owned),
        git_dirty: option_env!("YIVACY_HARNESS_DIRTY").and_then(|value| value.parse().ok()),
        dictionary_rows: engine.dictionary_size(),
        pack_read_ms: 0.0,
        grammar_load_ms: 0.0,
        grammar_enabled: false,
        reranker_load_ms: 0.0,
        reranker_enabled: false,
        reranker_context: false,
        inputs: BTreeMap::new(),
        incremental,
        extensions: engine.extension_config(),
        total: total.total,
        top1: total.top1,
        top3: total.top3,
        top5: total.top5,
        recalled: total.recalled,
        correct_commits: total.correct_commits,
        refresh_count: refresh_times.len(),
        refresh_p50_ms: percentile(&refresh_times, 0.50),
        refresh_p95_ms: percentile(&refresh_times, 0.95),
        refresh_p99_ms: percentile(&refresh_times, 0.99),
        refresh_max_ms: *refresh_times.last().unwrap_or(&0.0),
        stage_timings,
        slices,
        pairs,
        results: cases,
    }
}

fn evaluate_engine_inner(
    engine: &Engine,
    cases: &[EvaluationCase],
    incremental: bool,
    mut trace: Option<&mut dyn Write>,
) -> Result<EvaluationReport, Box<dyn std::error::Error>> {
    let mut results = Vec::with_capacity(cases.len());
    let mut refresh_times = Vec::new();
    #[cfg(feature = "benchmark-timings")]
    let mut stage_samples = StageTimingSamples::default();
    for case in cases {
        let case_engine = engine_for_case(engine, &case.learning_events);
        let mut session = case_engine.new_session();
        if !case.context.is_empty() {
            session.set_left_context(LeftContext::Provided(&case.context))?;
        }
        let replay = replay_before(&mut session, &case.before, incremental)
            .map_err(|error| format!("replay for {}: {error}", case.id))?;
        let ready = replay.iter().all(|check| check.missing_candidate.is_none())
            && session.snapshot().status == SnapshotStatus::Idle;
        let replay_passed = ready && replay.iter().all(ReplayCheck::passed);
        #[cfg(feature = "evaluation-diagnostics")]
        let mut snapshot_trace = None;
        let case_start = Instant::now();
        let mut refresh_max_ms = 0.0_f64;
        let mut step_count = 0;
        let mut char_buf = [0u8; 4];
        let mut run_step =
            |step_index: usize, text: &str| -> Result<(), Box<dyn std::error::Error>> {
                let _ = session.edit(Action::InsertText(text.to_owned()))?;
                #[cfg(feature = "evaluation-diagnostics")]
                if !incremental || step_index == case.code.chars().count() {
                    yivacy_engine::diagnostics::begin(&case.id, &case.code, &case.expected);
                }
                let start = Instant::now();
                session.refresh_candidates()?;
                let elapsed = start.elapsed();
                let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
                refresh_max_ms = refresh_max_ms.max(elapsed_ms);
                refresh_times.push(elapsed_ms);
                step_count += 1;
                #[cfg(feature = "benchmark-timings")]
                stage_samples.record(session.take_candidate_stage_timings(), elapsed.as_nanos());
                write_refresh_trace(&mut trace, &case.id, step_index, &session)?;
                Ok(())
            };
        let (expected_rank, expected_marked_onnx, committed, final_idle) = if ready {
            if incremental {
                for (index, letter) in case.code.chars().enumerate() {
                    run_step(index + 1, letter.encode_utf8(&mut char_buf))?;
                }
            } else {
                run_step(1, &case.code)?;
            }
            let input_length = case.code.chars().count();
            let matched =
                session
                    .snapshot()
                    .candidates
                    .iter()
                    .enumerate()
                    .find(|(_, candidate)| {
                        candidate.text == case.expected
                            && usize::from(candidate.consumed_code_len) == input_length
                    });
            let rank = matched.map(|(index, _)| index + 1);
            let onnx = matched
                .is_some_and(|(_, candidate)| candidate.has_attribute(CandidateAttribute::Onnx));
            #[cfg(feature = "evaluation-diagnostics")]
            {
                snapshot_trace =
                    yivacy_engine::diagnostics::snapshot(&session.snapshot().candidates);
            }
            let committed = session
                .handle(Action::Commit)?
                .committed
                .as_ref()
                .map(|commit| commit.text.clone());
            (
                rank,
                onnx,
                committed,
                session.snapshot().status == SnapshotStatus::Idle,
            )
        } else {
            (None, false, None, false)
        };
        let elapsed_ms = case_start.elapsed().as_secs_f64() * 1000.0;
        #[cfg(feature = "evaluation-diagnostics")]
        yivacy_engine::diagnostics::finish(
            snapshot_trace,
            serde_json::json!({
                "id": case.id,
                "tag": case.tag,
                "pair": case.pair,
                "context": case.context,
                "code": case.code,
                "expected": case.expected,
                "expected_rank": expected_rank,
                "expected_marked_onnx": expected_marked_onnx,
                "committed": committed,
                "replay_passed": replay_passed,
                "top5_texts": [],
            }),
        );
        results.push(CaseResult {
            id: case.id.clone(),
            tag: case.tag.clone(),
            code: case.code.clone(),
            expected: case.expected.clone(),
            expected_rank,
            expected_marked_onnx,
            pair: case.pair.clone(),
            replay,
            replay_passed,
            final_idle,
            refreshes: step_count,
            elapsed_ms,
            refresh_max_ms,
            committed,
        });
    }
    #[cfg(feature = "benchmark-timings")]
    let stage_timings = Some(stage_samples.finish());
    #[cfg(not(feature = "benchmark-timings"))]
    let stage_timings = None;
    Ok(build_evaluation_report(
        engine,
        results,
        refresh_times,
        incremental,
        stage_timings,
    ))
}

fn percentile(sorted: &[f64], quantile: f64) -> f64 {
    let index = ((sorted.len() as f64 * quantile).ceil() as usize).saturating_sub(1);
    sorted.get(index).copied().unwrap_or_default()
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

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(evaluation);
}
