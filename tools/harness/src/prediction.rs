//! Replayable evaluation of next-character and learned-word predictions.

use crate::evaluation::{
    EvaluationArtifact, EvaluationLearningEvent, RerankerBytes, engine_for_case, hash_artifacts,
    resolve_jobs, run_with_workers,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;
use yivacy_engine::{Engine, MemoryDictionary};
use yivacy_host::files::{RerankerFilePaths, mmap_file};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PredictionMode {
    #[default]
    Neural,
    Learned,
    Fusion,
}

fn default_top_k() -> usize {
    5
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PredictionCase {
    pub id: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub mechanisms: Vec<String>,
    #[serde(default)]
    pub mode: PredictionMode,
    pub left_context: String,
    pub expected: String,
    #[serde(default = "default_top_k")]
    pub top_k: usize,
    #[serde(default)]
    pub learning_events: Vec<EvaluationLearningEvent>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PredictionCaseResult {
    pub id: String,
    pub tag: String,
    pub domain: String,
    pub mechanisms: Vec<String>,
    pub mode: PredictionMode,
    pub left_context: String,
    pub expected: String,
    pub top_k: usize,
    pub expected_rank: Option<usize>,
    pub predictions: Vec<String>,
    pub elapsed_ms: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct PredictionSlice {
    pub total: usize,
    pub top1: usize,
    pub top3: usize,
    pub top5: usize,
    pub recalled: usize,
    pub mrr: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct PredictionReport {
    /// Full Git HEAD of the harness checkout at build time. Absent without Git metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_revision: Option<String>,
    /// Staged or unstaged changes to tracked files at build time, not untracked files.
    /// An absent field means unknown, not clean.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_dirty: Option<bool>,
    pub dictionary_rows: usize,
    pub reranker_enabled: bool,
    pub reranker_load_ms: f64,
    pub inputs: BTreeMap<&'static str, EvaluationArtifact>,
    pub total: usize,
    pub top1: usize,
    pub top3: usize,
    pub top5: usize,
    pub recalled: usize,
    pub mrr: f64,
    pub predict_p50_ms: f64,
    pub predict_p95_ms: f64,
    pub predict_max_ms: f64,
    pub slices: BTreeMap<String, PredictionSlice>,
    pub domain_slices: BTreeMap<String, PredictionSlice>,
    pub mechanism_slices: BTreeMap<String, PredictionSlice>,
    pub results: Vec<PredictionCaseResult>,
}

/// Everything one prediction evaluation run reads.
pub struct PredictionInputs<'a> {
    pub dictionary: &'a Path,
    pub reranker: Option<&'a RerankerFilePaths>,
    pub cases: &'a Path,
    /// Worker threads (0 = all available logical CPUs).
    pub jobs: usize,
}

pub fn evaluate_prediction_file(
    inputs: &PredictionInputs<'_>,
) -> Result<PredictionReport, Box<dyn std::error::Error>> {
    let case_bytes = std::fs::read(inputs.cases)?;
    let cases: Vec<PredictionCase> = serde_json::from_slice(&case_bytes)?;
    validate_prediction_cases(&cases)?;
    let needs_reranker = cases
        .iter()
        .any(|case| !matches!(case.mode, PredictionMode::Learned));
    if needs_reranker && inputs.reranker.is_none() {
        return Err("prediction fixtures with neural or fusion cases require --reranker".into());
    }
    let artifacts = hash_artifacts(
        inputs.cases,
        &case_bytes,
        inputs.dictionary,
        None,
        inputs.reranker,
    )?;
    let dict_bytes = mmap_file(inputs.dictionary)?;
    let dictionary = MemoryDictionary::from_shared(dict_bytes)
        .map_err(|error| format!("dictionary load failed: {error}"))?;
    let base_engine =
        Engine::from_parameters(dictionary, yivacy_engine::EngineParameters::default())
            .map_err(|error| format!("invalid engine parameters: {error}"))?;
    let worker_count = resolve_jobs(inputs.jobs).min(cases.len().max(1));
    let intra_threads = (worker_count > 1).then_some(1);
    let start = Instant::now();
    let reranker_bytes = inputs.reranker.map(RerankerBytes::read).transpose()?;
    let (reranker_engine, reranker_model) = if let Some(bytes) = &reranker_bytes {
        let model = if worker_count > 1 {
            bytes.open_shared_model(intra_threads)?
        } else {
            bytes.open_model(intra_threads)?
        };
        (
            Some(
                base_engine
                    .clone()
                    .with_reranker_model(std::sync::Arc::clone(&model)),
            ),
            Some(model),
        )
    } else {
        (None, None)
    };
    let reranker_load_ms = start.elapsed().as_secs_f64() * 1000.0;

    let (results, times) = if worker_count > 1 {
        let worker0 = reranker_engine.as_ref().unwrap_or(&base_engine);
        let shared_reranker = reranker_bytes.as_ref().zip(reranker_model.as_deref());
        let mut schedule: Vec<usize> = (0..cases.len()).collect();
        schedule.sort_by_key(|&index| {
            let case = &cases[index];
            (
                u8::from(matches!(case.mode, PredictionMode::Learned)),
                index,
            )
        });
        run_with_workers(
            worker0,
            shared_reranker,
            &schedule,
            worker_count,
            |worker_reranker, index, local_times| {
                let reranker_ref = reranker_engine.is_some().then_some(worker_reranker);
                let (result, elapsed_ms) =
                    run_single_prediction_case(&base_engine, reranker_ref, &cases[index])?;
                local_times.push(elapsed_ms);
                Ok(result)
            },
        )?
    } else {
        run_prediction_cases(&base_engine, reranker_engine.as_ref(), &cases)?
    };
    let mut report = build_prediction_report(base_engine.dictionary_size(), results, times);
    report.reranker_enabled = inputs.reranker.is_some();
    report.reranker_load_ms = reranker_load_ms;
    report.inputs = artifacts;
    Ok(report)
}

fn run_single_prediction_case(
    base_engine: &Engine,
    reranker_engine: Option<&Engine>,
    case: &PredictionCase,
) -> Result<(PredictionCaseResult, f64), String> {
    let engine = match case.mode {
        PredictionMode::Neural => reranker_engine
            .ok_or_else(|| "prediction fixture requires a reranker".to_owned())?
            .clone(),
        PredictionMode::Learned => engine_for_case(base_engine, &case.learning_events),
        PredictionMode::Fusion => engine_for_case(
            reranker_engine.ok_or_else(|| "prediction fixture requires a reranker".to_owned())?,
            &case.learning_events,
        ),
    };
    let start = Instant::now();
    let predictions = engine
        .predict_next(&case.left_context, case.top_k)
        .map_err(|error| format!("prediction for {}: {error}", case.id))?;
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let expected_rank = predictions
        .iter()
        .position(|prediction| prediction.text == case.expected)
        .map(|index| index + 1);
    Ok((
        PredictionCaseResult {
            id: case.id.clone(),
            tag: case.tag.clone(),
            domain: case.domain.clone(),
            mechanisms: case.mechanisms.clone(),
            mode: case.mode,
            left_context: case.left_context.clone(),
            expected: case.expected.clone(),
            top_k: case.top_k,
            expected_rank,
            predictions: predictions
                .into_iter()
                .map(|prediction| prediction.text)
                .collect(),
            elapsed_ms,
        },
        elapsed_ms,
    ))
}

fn run_prediction_cases(
    base_engine: &Engine,
    reranker_engine: Option<&Engine>,
    cases: &[PredictionCase],
) -> Result<(Vec<PredictionCaseResult>, Vec<f64>), Box<dyn std::error::Error>> {
    let mut results = Vec::with_capacity(cases.len());
    let mut times = Vec::with_capacity(cases.len());
    for case in cases {
        let (result, elapsed_ms) = run_single_prediction_case(base_engine, reranker_engine, case)?;
        times.push(elapsed_ms);
        results.push(result);
    }
    Ok((results, times))
}

pub(crate) fn validate_prediction_cases(cases: &[PredictionCase]) -> Result<(), String> {
    use std::collections::BTreeSet;

    if cases.is_empty() {
        return Err("prediction evaluation requires at least one case".into());
    }
    let mut ids = BTreeSet::new();
    for case in cases {
        if case.id.is_empty() || case.expected.is_empty() || case.left_context.is_empty() {
            return Err(format!(
                "prediction case {} requires an ID, left context and expected text",
                case.id
            ));
        }
        if !ids.insert(&case.id) {
            return Err(format!("duplicate case ID {}", case.id));
        }
        if case.top_k == 0 || case.top_k > 32 {
            return Err(format!(
                "prediction case {} requires top_k between 1 and 32",
                case.id
            ));
        }
        match case.mode {
            PredictionMode::Neural => {
                if !case.learning_events.is_empty() {
                    return Err(format!(
                        "neural prediction case {} must not declare learning events",
                        case.id
                    ));
                }
            }
            PredictionMode::Learned | PredictionMode::Fusion => {
                if case.learning_events.is_empty() {
                    return Err(format!(
                        "prediction case {} requires learning events for its source",
                        case.id
                    ));
                }
            }
        }
    }
    Ok(())
}

fn summarize_prediction_cases(cases: &[&PredictionCaseResult]) -> PredictionSlice {
    let top = |limit: usize| {
        cases
            .iter()
            .filter(|result| result.expected_rank.is_some_and(|rank| rank <= limit))
            .count()
    };
    let reciprocal_rank: f64 = cases
        .iter()
        .filter_map(|result| result.expected_rank)
        .map(|rank| 1.0 / rank as f64)
        .sum();
    PredictionSlice {
        total: cases.len(),
        top1: top(1),
        top3: top(3),
        top5: top(5),
        recalled: top(usize::MAX),
        mrr: if cases.is_empty() {
            0.0
        } else {
            reciprocal_rank / cases.len() as f64
        },
    }
}

fn summarize_prediction_groups(
    groups: &BTreeMap<String, Vec<&PredictionCaseResult>>,
) -> BTreeMap<String, PredictionSlice> {
    groups
        .iter()
        .map(|(name, cases)| (name.clone(), summarize_prediction_cases(cases)))
        .collect()
}

fn build_prediction_report(
    dictionary_rows: usize,
    cases: Vec<PredictionCaseResult>,
    mut times: Vec<f64>,
) -> PredictionReport {
    times.sort_by(f64::total_cmp);
    let mut by_tag: BTreeMap<String, Vec<&PredictionCaseResult>> = BTreeMap::new();
    let mut by_domain: BTreeMap<String, Vec<&PredictionCaseResult>> = BTreeMap::new();
    let mut by_mechanism: BTreeMap<String, Vec<&PredictionCaseResult>> = BTreeMap::new();
    for result in &cases {
        if !result.tag.is_empty() {
            by_tag.entry(result.tag.clone()).or_default().push(result);
        }
        if !result.domain.is_empty() {
            by_domain
                .entry(result.domain.clone())
                .or_default()
                .push(result);
        }
        for (index, mechanism) in result.mechanisms.iter().enumerate() {
            if !mechanism.is_empty() && !result.mechanisms[..index].contains(mechanism) {
                by_mechanism
                    .entry(mechanism.clone())
                    .or_default()
                    .push(result);
            }
        }
    }
    let total = summarize_prediction_cases(&cases.iter().collect::<Vec<_>>());
    PredictionReport {
        git_revision: option_env!("YIVACY_HARNESS_REVISION").map(str::to_owned),
        git_dirty: option_env!("YIVACY_HARNESS_DIRTY").and_then(|value| value.parse().ok()),
        dictionary_rows,
        reranker_enabled: false,
        reranker_load_ms: 0.0,
        inputs: BTreeMap::new(),
        total: total.total,
        top1: total.top1,
        top3: total.top3,
        top5: total.top5,
        recalled: total.recalled,
        mrr: total.mrr,
        predict_p50_ms: percentile(&times, 0.50),
        predict_p95_ms: percentile(&times, 0.95),
        predict_max_ms: *times.last().unwrap_or(&0.0),
        slices: summarize_prediction_groups(&by_tag),
        domain_slices: summarize_prediction_groups(&by_domain),
        mechanism_slices: summarize_prediction_groups(&by_mechanism),
        results: cases,
    }
}

fn percentile(sorted: &[f64], quantile: f64) -> f64 {
    let index = ((sorted.len() as f64 * quantile).ceil() as usize).saturating_sub(1);
    sorted.get(index).copied().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(prediction);
}
