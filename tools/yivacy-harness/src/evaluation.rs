//! Repeatable cold-session evaluation against a real dictionary and optional grammar.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
#[cfg(feature = "benchmark-timings")]
use yivacy_engine::CandidateStageTimings;
use yivacy_engine::{
    load_dictionary_pack, Action, Candidate, Engine, MemoryDictionary, OctagramModel,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct EvaluationCase {
    pub id: String,
    pub code: String,
    pub expected: String,
    #[serde(default)]
    pub tag: String,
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
    pub analysis: StageTimingSummary,
    pub segments: StageTimingSummary,
    pub exact_candidates: StageTimingSummary,
    pub direct_texts: StageTimingSummary,
    pub normal_beam: StageTimingSummary,
    pub abbreviation: StageTimingSummary,
    pub prefix_recall: StageTimingSummary,
    pub correction_beam: StageTimingSummary,
    pub prefix_unit_candidates: StageTimingSummary,
    pub other: StageTimingSummary,
}

#[cfg(feature = "benchmark-timings")]
#[derive(Default)]
struct StageTimingSamples {
    analysis: Vec<f64>,
    segments: Vec<f64>,
    exact_candidates: Vec<f64>,
    direct_texts: Vec<f64>,
    normal_beam: Vec<f64>,
    abbreviation: Vec<f64>,
    prefix_recall: Vec<f64>,
    correction_beam: Vec<f64>,
    prefix_unit_candidates: Vec<f64>,
    other: Vec<f64>,
}

#[cfg(feature = "benchmark-timings")]
impl StageTimingSamples {
    fn record(&mut self, timings: CandidateStageTimings, elapsed_ns: u128) {
        let values = [
            timings.analysis_ns,
            timings.segments_ns,
            timings.exact_candidates_ns,
            timings.direct_texts_ns,
            timings.normal_beam_ns,
            timings.abbreviation_ns,
            timings.prefix_recall_ns,
            timings.correction_beam_ns,
            timings.prefix_unit_candidates_ns,
        ];
        let stage_ns = values
            .into_iter()
            .map(u128::from)
            .sum::<u128>()
            .saturating_sub(u128::from(timings.beam_overlap_ns));
        let to_ms = |ns: u128| ns as f64 / 1_000_000.0;
        self.analysis.push(to_ms(u128::from(timings.analysis_ns)));
        self.segments.push(to_ms(u128::from(timings.segments_ns)));
        self.exact_candidates
            .push(to_ms(u128::from(timings.exact_candidates_ns)));
        self.direct_texts
            .push(to_ms(u128::from(timings.direct_texts_ns)));
        self.normal_beam
            .push(to_ms(u128::from(timings.normal_beam_ns)));
        self.abbreviation
            .push(to_ms(u128::from(timings.abbreviation_ns)));
        self.prefix_recall
            .push(to_ms(u128::from(timings.prefix_recall_ns)));
        if timings.correction_beam_invocations > 0 {
            self.correction_beam
                .push(to_ms(u128::from(timings.correction_beam_ns)));
        }
        self.prefix_unit_candidates
            .push(to_ms(u128::from(timings.prefix_unit_candidates_ns)));
        self.other.push(to_ms(elapsed_ns.saturating_sub(stage_ns)));
    }

    fn finish(self) -> StageTimingReport {
        StageTimingReport {
            analysis: summarize_times(self.analysis),
            segments: summarize_times(self.segments),
            exact_candidates: summarize_times(self.exact_candidates),
            direct_texts: summarize_times(self.direct_texts),
            normal_beam: summarize_times(self.normal_beam),
            abbreviation: summarize_times(self.abbreviation),
            prefix_recall: summarize_times(self.prefix_recall),
            correction_beam: summarize_times(self.correction_beam),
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
    let cases: Vec<EvaluationCase> = serde_json::from_slice(&std::fs::read(cases)?)?;
    let start = Instant::now();
    let entries = load_dictionary_pack(pack)?;
    let pack_read_ms = start.elapsed().as_secs_f64() * 1000.0;
    let start = Instant::now();
    let dictionary = MemoryDictionary::new(entries);
    let index_build_ms = start.elapsed().as_secs_f64() * 1000.0;
    let start = Instant::now();
    let mut engine = Engine::with_dictionary(dictionary);
    if let Some(path) = grammar {
        engine = engine.with_octagram_model(Arc::new(OctagramModel::open(path)?));
    }
    let grammar_load_ms = start.elapsed().as_secs_f64() * 1000.0;
    let mut report = evaluate_engine(&engine, &cases, incremental)?;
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
        let mut session = engine.new_session()?;
        let case_start = Instant::now();
        let mut refresh_max_ms = 0.0_f64;
        if incremental {
            for letter in case.code.chars() {
                session.edit(Action::InsertText(letter.to_string()))?;
                let start = Instant::now();
                session.refresh_candidates()?;
                let elapsed = start.elapsed();
                refresh_max_ms = refresh_max_ms.max(elapsed.as_secs_f64() * 1000.0);
                refresh_times.push(elapsed.as_secs_f64() * 1000.0);
                #[cfg(feature = "benchmark-timings")]
                stage_samples.record(session.take_candidate_stage_timings(), elapsed.as_nanos());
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
        let committed = session
            .handle(Action::Commit)?
            .committed
            .map(|commit| commit.text);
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
