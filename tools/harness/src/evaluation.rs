//! Repeatable per-case evaluation against a real dictionary and optional grammar.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
#[cfg(feature = "benchmark-timings")]
use yivacy_engine::CandidateStageTimings;
use yivacy_engine::{
    Action, Candidate, CandidateAttribute, CandidateRefresh, CandidateSource, ContextScoreSnapshot,
    Engine, ExtensionConfig, ExtensionResources, LearningEvent, LearningSink, LearningToken,
    LeftContext, LocalDateTime, MemoryDictionary, NeuralReranker, OctagramModel,
    PhraseLearningMode, Session, SnapshotStatus, is_valid_entry_text, valid_entry_code,
    valid_reading,
};
use yivacy_host::files::{RerankerFilePaths, mmap_file};
use yivacy_user::{UserOverlay, learning_defaults};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContextKind {
    #[default]
    Provided,
    Host,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EvaluationCase {
    pub id: String,
    pub code: String,
    pub expected: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub mechanisms: Vec<String>,
    #[serde(default)]
    pub learning_events: Vec<EvaluationLearningEvent>,
    #[serde(default)]
    pub before: Vec<ReplayStep>,
    /// Left context committed before the caret, injected via `set_left_context`.
    #[serde(default)]
    pub context: String,
    /// Whether `context` is portable provided text or the host's authoritative prefix.
    #[serde(default)]
    pub context_kind: ContextKind,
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
    #[serde(default)]
    pub phrase_mode: PhraseLearningMode,
    /// Last committed word before this event, used to learn a context bigram.
    #[serde(default)]
    pub previous_word: Option<String>,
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
    pub domain: String,
    pub mechanisms: Vec<String>,
    pub context_source: String,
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
    pub domain_slices: BTreeMap<String, EvaluationSlice>,
    pub mechanism_slices: BTreeMap<String, EvaluationSlice>,
    pub context_source_slices: BTreeMap<String, EvaluationSlice>,
    pub pairs: PairSummary,
    pub pair_slices: BTreeMap<String, PairSummary>,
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
    /// None disables all extensions, including the uu selector.
    pub extensions: Option<ExtensionConfig>,
    /// Overrides `reranker.context_enabled` for left-context conditioning.
    pub reranker_context: bool,
    /// Worker threads (0 = all available logical CPUs).
    pub jobs: usize,
}

pub(crate) fn resolve_jobs(jobs: usize) -> usize {
    if jobs == 0 {
        std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
    } else {
        jobs
    }
}

pub(crate) struct RerankerBytes {
    onnx: Vec<u8>,
    tokenizer: Vec<u8>,
    weights: Vec<u8>,
    dylib: Option<PathBuf>,
}

impl RerankerBytes {
    pub(crate) fn read(paths: &RerankerFilePaths) -> std::io::Result<Self> {
        Ok(Self {
            onnx: std::fs::read(&paths.onnx_path)?,
            tokenizer: std::fs::read(&paths.tokenizer_path)?,
            weights: std::fs::read(&paths.weights_path)?,
            dylib: paths.dylib_path.clone(),
        })
    }

    pub(crate) fn open_model(
        &self,
        intra_threads: Option<usize>,
    ) -> Result<Arc<NeuralReranker>, String> {
        NeuralReranker::open_from_bytes_with_threads(
            &self.onnx,
            &self.tokenizer,
            &self.weights,
            self.dylib.as_deref(),
            intra_threads,
        )
        .map(Arc::new)
        .map_err(|error| format!("reranker load failed: {error}"))
    }

    pub(crate) fn open_shared_model(
        &self,
        intra_threads: Option<usize>,
    ) -> Result<Arc<NeuralReranker>, String> {
        NeuralReranker::open_shared_from_bytes(
            &self.onnx,
            &self.tokenizer,
            &self.weights,
            self.dylib.as_deref(),
            intra_threads,
        )
        .map(Arc::new)
        .map_err(|error| format!("reranker load failed: {error}"))
    }

    pub(crate) fn open_worker_model(
        &self,
        base: &NeuralReranker,
        intra_threads: Option<usize>,
    ) -> Result<Arc<NeuralReranker>, String> {
        base.open_worker_session(&self.onnx, self.dylib.as_deref(), intra_threads)
            .map(Arc::new)
            .map_err(|error| format!("reranker worker load failed: {error}"))
    }
}

/// Fixed clock used by extension-mode evaluation so date and time cases stay deterministic.
pub(crate) fn fixed_evaluation_clock() -> LocalDateTime {
    LocalDateTime {
        year: 2026,
        month: 12,
        day: 22,
        weekday: 2,
        hour: 10,
        minute: 30,
        second: 0,
        utc_offset_minutes: 480,
        unix_seconds: 1_797_906_600,
    }
}

fn configure_extensions(engine: Engine, extensions: Option<ExtensionConfig>) -> Engine {
    match extensions {
        Some(config) => engine.with_extension_resources(
            Arc::new(ExtensionResources::builtin_with_clock(
                fixed_evaluation_clock,
            )),
            config,
        ),
        None => engine.without_extensions(),
    }
}

pub(crate) fn hash_artifacts(
    cases_path: &Path,
    case_bytes: &[u8],
    dictionary: &Path,
    grammar: Option<&Path>,
    reranker: Option<&RerankerFilePaths>,
) -> Result<BTreeMap<&'static str, EvaluationArtifact>, String> {
    let mut artifacts = BTreeMap::from([(
        "cases",
        EvaluationArtifact {
            path: cases_path.to_owned(),
            sha256: yivacy_host::files::sha256_bytes(case_bytes),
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
    Ok(artifacts)
}

fn spawn_workers<T>(
    worker_count: usize,
    next_index: &AtomicUsize,
    schedule_len: usize,
    mut spawn: impl FnMut(usize) -> std::io::Result<T>,
) -> Result<Vec<T>, String> {
    (0..worker_count)
        .map(|id| {
            spawn(id).map_err(|error| {
                // Scoped workers already running will finish their current case and exit.
                next_index.store(schedule_len, Ordering::Relaxed);
                format!("failed to start evaluation worker {}: {error}", id + 1)
            })
        })
        .collect()
}

pub(crate) fn run_with_workers<R: Send, S>(
    worker_engine_0: &Engine,
    shared_reranker: Option<(&RerankerBytes, &NeuralReranker)>,
    schedule: &[usize],
    worker_count: usize,
    initialize: impl Fn(&Engine) -> S + Sync,
    eval_one: impl Fn(&Engine, &mut S, usize, &mut Vec<f64>) -> Result<R, String> + Sync,
) -> Result<(Vec<R>, Vec<f64>), String> {
    type WorkerOutput<T> = (Vec<(usize, T)>, Vec<f64>);

    let next_index = AtomicUsize::new(0);
    let (mut indexed_results, times) = std::thread::scope(|scope| {
        let handles = spawn_workers(worker_count, &next_index, schedule.len(), |worker_id| {
            let next_index = &next_index;
            let eval_one = &eval_one;
            let initialize = &initialize;
            std::thread::Builder::new().spawn_scoped(
                scope,
                move || -> Result<WorkerOutput<R>, String> {
                    let worker_engine = if worker_id == 0 {
                        worker_engine_0.clone()
                    } else if let Some((bytes, base_model)) = shared_reranker {
                        let model = bytes.open_worker_model(base_model, Some(1))?;
                        worker_engine_0.clone().with_reranker_model(model)
                    } else {
                        worker_engine_0.clone()
                    };
                    let mut state = initialize(&worker_engine);
                    let mut local_results = Vec::new();
                    let mut local_times = Vec::new();
                    loop {
                        let slot = next_index.fetch_add(1, Ordering::Relaxed);
                        let Some(&index) = schedule.get(slot) else {
                            break;
                        };
                        let result = eval_one(&worker_engine, &mut state, index, &mut local_times)?;
                        local_results.push((index, result));
                    }
                    Ok((local_results, local_times))
                },
            )
        })?;
        let mut all_results = Vec::with_capacity(schedule.len());
        let mut all_times = Vec::new();
        for handle in handles {
            let (mut local_results, mut local_times) = handle
                .join()
                .map_err(|_| "evaluation worker thread panicked".to_owned())??;
            all_results.append(&mut local_results);
            all_times.append(&mut local_times);
        }
        Ok::<_, String>((all_results, all_times))
    })?;
    indexed_results.sort_by_key(|(index, _)| *index);
    let results = indexed_results
        .into_iter()
        .map(|(_, result)| result)
        .collect();
    Ok((results, times))
}

#[cfg(not(any(feature = "evaluation-diagnostics", feature = "benchmark-timings")))]
fn schedule_evaluation_cases(cases: &[EvaluationCase]) -> Vec<usize> {
    let estimated_cost = |case: &EvaluationCase| -> usize {
        let before_cost: usize = case
            .before
            .iter()
            .map(|step| match step {
                ReplayStep::Type { code } => code.len(),
                ReplayStep::Select { text, .. } => text.len(),
                _ => 1,
            })
            .sum();
        case.code.len() + before_cost
    };
    let mut order: Vec<usize> = (0..cases.len()).collect();
    // Run unique-context cases first so no-context entries stay warm in the shared score cache,
    // and order each group longest-first to avoid tail stragglers across workers.
    order.sort_by_key(|&index| {
        let case = &cases[index];
        (
            u8::from(!case_has_context(case)),
            std::cmp::Reverse(estimated_cost(case)),
            index,
        )
    });
    order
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
        jobs,
    } = *inputs;
    let case_bytes = std::fs::read(cases_path)?;
    let cases: Vec<EvaluationCase> = serde_json::from_slice(&case_bytes)?;
    validate_cases(&cases)?;
    let artifacts = hash_artifacts(cases_path, &case_bytes, dictionary, grammar, reranker)?;
    let start = Instant::now();
    let dictionary = load_dictionary_mmap(dictionary)?;
    let pack_read_ms = start.elapsed().as_secs_f64() * 1000.0;
    let start = Instant::now();
    let mut parameters = yivacy_engine::EngineParameters::default();
    parameters.reranker.context_enabled = reranker_context;
    let mut engine = Engine::from_parameters(dictionary, parameters)
        .map_err(|error| format!("invalid engine parameters: {error}"))?;
    engine = configure_extensions(engine, extensions);
    if let Some(path) = grammar {
        let gram_bytes = mmap_file(path)?;
        let model = OctagramModel::from_shared(gram_bytes)
            .map_err(|error| format!("octagram load failed: {error}"))?;
        engine = engine.with_octagram_model(Arc::new(model));
    }
    let grammar_load_ms = start.elapsed().as_secs_f64() * 1000.0;
    let worker_count = resolve_jobs(jobs).min(cases.len().max(1));
    let parallel_eval = cfg!(not(any(
        feature = "evaluation-diagnostics",
        feature = "benchmark-timings"
    ))) && worker_count > 1
        && trace_path.is_none();
    let loaded_reranker = load_reranker_for_workers(reranker, parallel_eval)?;
    if let Some(model) = &loaded_reranker.model {
        engine = engine.with_reranker_model(Arc::clone(model));
    }
    let reranker_load_ms = loaded_reranker.load_ms;
    let shared_reranker = loaded_reranker
        .bytes
        .as_ref()
        .zip(loaded_reranker.model.as_deref());
    let mut trace = trace_path
        .map(std::fs::File::create)
        .transpose()?
        .map(BufWriter::new);
    let mut report = evaluate_engine_with_workers(
        &engine,
        shared_reranker,
        &cases,
        incremental,
        trace.as_mut().map(|writer| writer as &mut dyn Write),
        worker_count,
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

fn case_has_context(case: &EvaluationCase) -> bool {
    !case.before.is_empty() || !case.context.is_empty()
}

fn context_source_label(case: &EvaluationCase) -> &'static str {
    if !case.context.is_empty() {
        match case.context_kind {
            ContextKind::Host => "host",
            ContextKind::Provided => "provided",
        }
    } else if !case.before.is_empty() {
        "session"
    } else {
        "none"
    }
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
        if case.context_kind == ContextKind::Host && case.context.is_empty() {
            return Err(format!("case {} marks an empty host context", case.id));
        }
        for event in &case.learning_events {
            if event.phrase_mode == PhraseLearningMode::PromoteWhenMature
                && !has_valid_event_reading(event)
            {
                return Err(format!(
                    "case {} promote_when_mature event {} requires token_path readings matching {}",
                    case.id, event.text, event.code
                ));
            }
        }
        if case
            .mechanisms
            .iter()
            .any(|mechanism| mechanism == "phrase-promotion")
        {
            let has_promotion_event = case.learning_events.iter().any(|event| {
                event.phrase_mode == PhraseLearningMode::PromoteWhenMature
                    && event.code == case.code
                    && event.text == case.expected
                    && event.repeat >= minimum_promotion_repeat(&event.text)
                    && has_valid_event_reading(event)
            });
            if !has_promotion_event {
                return Err(format!(
                    "case {} phrase-promotion requires a mature promote_when_mature learning event with matching token_path reading",
                    case.id
                ));
            }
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
            || left.tag != right.tag
            || !case_has_context(left)
            || !case_has_context(right)
        {
            return Err(format!(
                "pair {pair} requires the same code, matching tag, different targets and context"
            ));
        }
    }
    Ok(())
}

fn replay_before(
    session: &mut Session,
    steps: &[ReplayStep],
) -> Result<Vec<ReplayCheck>, yivacy_engine::YivacyError> {
    let mut checks = Vec::new();
    let mut needs_refresh = false;
    for (index, step) in steps.iter().enumerate() {
        let (expected, result) = match step {
            ReplayStep::Type { code } => {
                let edit = session.edit(Action::InsertText(code.clone()))?;
                needs_refresh = !edit.snapshot.preedit.is_empty();
                continue;
            }
            ReplayStep::Backspace => {
                let edit = session.edit(Action::Backspace)?;
                needs_refresh = !edit.snapshot.preedit.is_empty();
                continue;
            }
            ReplayStep::Reset => {
                let _ = session.handle(Action::Reset)?;
                needs_refresh = false;
                continue;
            }
            ReplayStep::Commit { expected } => {
                if needs_refresh && !session.snapshot().preedit.is_empty() {
                    let _ = session.refresh_candidates()?;
                    needs_refresh = false;
                }
                (
                    Some(expected.clone()),
                    session.handle(Action::Commit)?.snapshot,
                )
            }
            ReplayStep::Literal { text } => {
                needs_refresh = false;
                (
                    Some(text.clone()),
                    session.handle(Action::CommitText(text.clone()))?.snapshot,
                )
            }
            ReplayStep::Select { text, expected } => {
                if needs_refresh && !session.snapshot().preedit.is_empty() {
                    let _ = session.refresh_candidates()?;
                }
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
                let snapshot = session
                    .select_candidate(candidate.id, CandidateRefresh::Deferred)?
                    .snapshot;
                needs_refresh = snapshot.status != SnapshotStatus::Idle;
                (expected.clone(), snapshot)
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

pub(crate) fn minimum_promotion_repeat(text: &str) -> u16 {
    let threshold = if text.chars().count() <= learning_defaults::SHORT_PHRASE_PROMOTION_MAX_CHARS {
        learning_defaults::SHORT_PHRASE_PROMOTION_THRESHOLD
    } else {
        learning_defaults::LONG_PHRASE_PROMOTION_THRESHOLD
    };
    u16::try_from(threshold).expect("promotion threshold fits in u16")
}

fn has_valid_event_reading(event: &EvaluationLearningEvent) -> bool {
    if event.token_path.is_empty()
        || event.token_path.iter().any(|token| {
            !valid_entry_code(&token.code)
                || !is_valid_entry_text(&token.text)
                || token.reading.is_empty()
        })
    {
        return false;
    }
    let reading: Vec<String> = event
        .token_path
        .iter()
        .flat_map(|token| token.reading.iter().cloned())
        .collect();
    let text: String = event
        .token_path
        .iter()
        .map(|token| token.text.as_str())
        .collect();
    valid_reading(&reading) && text == event.text && reading.concat() == event.code
}

pub(crate) fn build_case_overlay(learning_events: &[EvaluationLearningEvent]) -> UserOverlay {
    let mut overlay = UserOverlay::default();
    for event in learning_events {
        let token_path = if event.token_path.is_empty() {
            vec![LearningToken {
                code: event.code.clone(),
                text: event.text.clone(),
                reading: Vec::new(),
            }]
        } else {
            event.token_path.clone()
        };
        let learning_event = LearningEvent {
            code: event.code.clone(),
            text: event.text.clone(),
            source: CandidateSource::Dictionary,
            token_path,
            changed_default: event.changed_default,
            phrase_mode: event.phrase_mode,
            previous_word: event.previous_word.clone(),
        };
        for _ in 0..event.repeat {
            overlay.increment(&learning_event);
        }
    }
    overlay
}

pub(crate) fn engine_for_case(
    engine: &Engine,
    learning_events: &[EvaluationLearningEvent],
) -> Engine {
    if learning_events.is_empty() {
        return engine.clone();
    }
    let overlay = build_case_overlay(learning_events);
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

fn pair_summary(pairs: &BTreeMap<&str, Vec<&CaseResult>>) -> PairSummary {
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

fn summarize_pairs(results: &[CaseResult]) -> PairSummary {
    let mut pairs: BTreeMap<&str, Vec<&CaseResult>> = BTreeMap::new();
    for result in results {
        if let Some(pair) = &result.pair {
            pairs.entry(pair).or_default().push(result);
        }
    }
    pair_summary(&pairs)
}

fn pair_slices_by_tag(
    cases: &[CaseResult],
    key: impl Fn(&CaseResult) -> Option<&str>,
) -> BTreeMap<String, PairSummary> {
    let mut groups: BTreeMap<&str, BTreeMap<&str, Vec<&CaseResult>>> = BTreeMap::new();
    for result in cases {
        let (Some(pair), Some(slice)) = (result.pair.as_deref(), key(result)) else {
            continue;
        };
        groups
            .entry(slice)
            .or_default()
            .entry(pair)
            .or_default()
            .push(result);
    }
    groups
        .into_iter()
        .map(|(slice, pairs)| (slice.to_owned(), pair_summary(&pairs)))
        .collect()
}

fn build_evaluation_report(
    engine: &Engine,
    cases: Vec<CaseResult>,
    mut refresh_times: Vec<f64>,
    incremental: bool,
    stage_timings: Option<StageTimingReport>,
) -> EvaluationReport {
    refresh_times.sort_by(f64::total_cmp);
    let common = bucket_common_slices(&cases, |result| {
        (
            result.tag.as_str(),
            result.domain.as_str(),
            result.mechanisms.as_slice(),
        )
    });
    let mut cases_by_context_source: BTreeMap<String, Vec<&CaseResult>> = BTreeMap::new();
    for result in &cases {
        if !result.context_source.is_empty() {
            cases_by_context_source
                .entry(result.context_source.clone())
                .or_default()
                .push(result);
        }
    }
    let slices = summarize_groups(&common.by_tag, summarize_cases);
    let domain_slices = summarize_groups(&common.by_domain, summarize_cases);
    let mechanism_slices = summarize_groups(&common.by_mechanism, summarize_cases);
    let context_source_slices = summarize_groups(&cases_by_context_source, summarize_cases);
    let total = summarize_cases(&cases.iter().collect::<Vec<_>>());
    let pairs = summarize_pairs(&cases);
    let pair_slices = pair_slices_by_tag(&cases, |result| {
        (!result.tag.is_empty()).then_some(result.tag.as_str())
    });
    let (git_revision, git_dirty) = crate::git_state();
    EvaluationReport {
        git_revision,
        git_dirty,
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
        domain_slices,
        mechanism_slices,
        context_source_slices,
        pairs,
        pair_slices,
        results: cases,
    }
}

fn evaluate_single_case(
    engine: &Engine,
    case: &EvaluationCase,
    incremental: bool,
    trace: &mut Option<&mut dyn Write>,
    refresh_times: &mut Vec<f64>,
    #[cfg(feature = "benchmark-timings")] stage_samples: &mut StageTimingSamples,
) -> Result<CaseResult, Box<dyn std::error::Error + Send + Sync>> {
    let case_engine = engine_for_case(engine, &case.learning_events);
    let mut session = case_engine.new_session();
    if !case.context.is_empty() {
        let left_context = match case.context_kind {
            ContextKind::Provided => LeftContext::Provided(&case.context),
            ContextKind::Host => LeftContext::Host(&case.context),
        };
        session.set_left_context(left_context)?;
    }
    let replay = replay_before(&mut session, &case.before)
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
        |step_index: usize, text: &str| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let _ = session.edit(Action::InsertText(text.to_owned()))?;
            #[cfg(feature = "evaluation-diagnostics")]
            if !incremental || step_index == case.code.chars().count() {
                yivacy_engine::diagnostics::begin(&case.id, &case.code, &case.expected);
            }
            let start = Instant::now();
            let _ = session.refresh_candidates()?;
            let elapsed = start.elapsed();
            let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
            refresh_max_ms = refresh_max_ms.max(elapsed_ms);
            refresh_times.push(elapsed_ms);
            step_count += 1;
            #[cfg(feature = "benchmark-timings")]
            stage_samples.record(session.take_candidate_stage_timings(), elapsed.as_nanos());
            write_refresh_trace(trace, &case.id, step_index, &session)
                .map_err(|error| error.to_string())?;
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
        let matched = session
            .snapshot()
            .candidates
            .iter()
            .enumerate()
            .find(|(_, candidate)| {
                candidate.text == case.expected
                    && usize::from(candidate.consumed_code_len) == input_length
            });
        let rank = matched.map(|(index, _)| index + 1);
        let onnx =
            matched.is_some_and(|(_, candidate)| candidate.has_attribute(CandidateAttribute::Onnx));
        #[cfg(feature = "evaluation-diagnostics")]
        {
            snapshot_trace = yivacy_engine::diagnostics::snapshot(&session.snapshot().candidates);
        }
        let committed = session
            .handle(Action::Commit)?
            .snapshot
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
    Ok(CaseResult {
        id: case.id.clone(),
        tag: case.tag.clone(),
        domain: case.domain.clone(),
        mechanisms: case.mechanisms.clone(),
        context_source: context_source_label(case).to_owned(),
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
    })
}

fn evaluate_engine_with_workers(
    engine: &Engine,
    shared_reranker: Option<(&RerankerBytes, &NeuralReranker)>,
    cases: &[EvaluationCase],
    incremental: bool,
    trace: Option<&mut dyn Write>,
    worker_count: usize,
) -> Result<EvaluationReport, Box<dyn std::error::Error>> {
    #[cfg(any(feature = "evaluation-diagnostics", feature = "benchmark-timings"))]
    {
        let _ = (shared_reranker, worker_count);
        evaluate_engine_inner(engine, cases, incremental, trace)
    }
    #[cfg(not(any(feature = "evaluation-diagnostics", feature = "benchmark-timings")))]
    {
        if worker_count <= 1 || trace.is_some() {
            return evaluate_engine_inner(engine, cases, incremental, trace);
        }
        let schedule = schedule_evaluation_cases(cases);
        let (results, refresh_times) = run_with_workers(
            engine,
            shared_reranker,
            &schedule,
            worker_count,
            |_| (),
            |worker_engine, _, index, local_times| {
                evaluate_single_case(
                    worker_engine,
                    &cases[index],
                    incremental,
                    &mut None,
                    local_times,
                )
                .map_err(|error| error.to_string())
            },
        )?;
        Ok(build_evaluation_report(
            engine,
            results,
            refresh_times,
            incremental,
            None,
        ))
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
        let result = evaluate_single_case(
            engine,
            case,
            incremental,
            &mut trace,
            &mut refresh_times,
            #[cfg(feature = "benchmark-timings")]
            &mut stage_samples,
        )
        .map_err(|error| error.to_string())?;
        results.push(result);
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

pub(crate) struct LoadedReranker {
    pub(crate) bytes: Option<RerankerBytes>,
    pub(crate) model: Option<Arc<yivacy_engine::NeuralReranker>>,
    pub(crate) load_ms: f64,
}

pub(crate) fn load_reranker_for_workers(
    reranker: Option<&RerankerFilePaths>,
    parallel: bool,
) -> Result<LoadedReranker, Box<dyn std::error::Error>> {
    let intra_threads = parallel.then_some(1);
    let start = Instant::now();
    let bytes = reranker.map(RerankerBytes::read).transpose()?;
    let model = if let Some(bytes) = &bytes {
        let model = if parallel {
            bytes.open_shared_model(intra_threads)?
        } else {
            bytes.open_model(intra_threads)?
        };
        Some(model)
    } else {
        None
    };
    Ok(LoadedReranker {
        bytes,
        model,
        load_ms: start.elapsed().as_secs_f64() * 1000.0,
    })
}

pub(crate) fn load_dictionary_mmap(
    path: &Path,
) -> Result<MemoryDictionary, Box<dyn std::error::Error>> {
    let dict_bytes = mmap_file(path)?;
    Ok(MemoryDictionary::from_shared(dict_bytes)
        .map_err(|error| format!("dictionary load failed: {error}"))?)
}

pub(crate) struct CommonSlices<'a, T> {
    pub(crate) by_tag: BTreeMap<String, Vec<&'a T>>,
    pub(crate) by_domain: BTreeMap<String, Vec<&'a T>>,
    pub(crate) by_mechanism: BTreeMap<String, Vec<&'a T>>,
}

pub(crate) fn bucket_common_slices<'a, T>(
    items: &'a [T],
    meta: impl Fn(&'a T) -> (&'a str, &'a str, &'a [String]),
) -> CommonSlices<'a, T> {
    let mut by_tag: BTreeMap<String, Vec<&'a T>> = BTreeMap::new();
    let mut by_domain: BTreeMap<String, Vec<&'a T>> = BTreeMap::new();
    let mut by_mechanism: BTreeMap<String, Vec<&'a T>> = BTreeMap::new();
    for item in items {
        let (tag, domain, mechanisms) = meta(item);
        if !tag.is_empty() {
            by_tag.entry(tag.to_owned()).or_default().push(item);
        }
        if !domain.is_empty() {
            by_domain.entry(domain.to_owned()).or_default().push(item);
        }
        for (index, mechanism) in mechanisms.iter().enumerate() {
            if !mechanism.is_empty() && !mechanisms[..index].contains(mechanism) {
                by_mechanism
                    .entry(mechanism.clone())
                    .or_default()
                    .push(item);
            }
        }
    }
    CommonSlices {
        by_tag,
        by_domain,
        by_mechanism,
    }
}

pub(crate) fn summarize_groups<'a, T, S>(
    groups: &BTreeMap<String, Vec<&'a T>>,
    summarize: impl Fn(&[&'a T]) -> S,
) -> BTreeMap<String, S> {
    groups
        .iter()
        .map(|(name, items)| (name.clone(), summarize(items)))
        .collect()
}

pub(crate) fn percentile(sorted: &[f64], quantile: f64) -> f64 {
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
