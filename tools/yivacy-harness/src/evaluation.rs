//! Repeatable cold-session evaluation against a real dictionary and optional grammar.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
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
    pub results: Vec<CaseResult>,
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
    for case in cases {
        if case.code.is_empty() || case.expected.is_empty() {
            return Err(format!("case {} has empty input or expected text", case.id).into());
        }
        let mut session = engine.new_session()?;
        let case_start = Instant::now();
        if incremental {
            for letter in case.code.chars() {
                session.edit(Action::InsertText(letter.to_string()))?;
                let start = Instant::now();
                session.refresh_candidates()?;
                refresh_times.push(start.elapsed().as_secs_f64() * 1000.0);
            }
        } else {
            session.edit(Action::InsertText(case.code.clone()))?;
            let start = Instant::now();
            session.refresh_candidates()?;
            refresh_times.push(start.elapsed().as_secs_f64() * 1000.0);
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
            committed,
        });
    }
    refresh_times.sort_by(f64::total_cmp);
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
        results,
    })
}

fn percentile(sorted: &[f64], quantile: f64) -> f64 {
    sorted[((sorted.len() as f64 * quantile).ceil() as usize).saturating_sub(1)]
}
