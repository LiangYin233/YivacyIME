//! Synchronous per-case diagnostic tracing for evaluation harness runs.
//!
//! One harness refresh runs per thread; `snapshot` detaches the active trace
//! before `Action::Commit` can trigger a follow-up refresh.

use serde_json::Map;
pub use serde_json::{Value, json};
use std::cell::RefCell;
use yivacy_types::Candidate;

thread_local! {
    static CASES: RefCell<Option<Vec<Value>>> = const { RefCell::new(None) };
    static CURRENT: RefCell<Option<Value>> = const { RefCell::new(None) };
}

/// Enables or disables thread-local diagnostic case collection.
pub fn enable(enabled: bool) {
    CASES.set(enabled.then(Vec::new));
}

/// Drains and returns all collected case diagnostic records for this thread.
pub fn take_cases() -> Vec<Value> {
    CASES.take().unwrap_or_default()
}

/// Mutates the active case trace when diagnostic recording is in progress.
pub fn update(record: impl FnOnce(&mut Value)) {
    CURRENT.with_borrow_mut(|active| {
        if let Some(trace) = active {
            record(trace);
        }
    });
}

/// Starts a fresh active trace for the final refresh of one evaluation case.
pub fn begin(id: &str, code: &str, expected: &str) {
    if CASES.with_borrow(Option::is_some) {
        CURRENT.set(Some(json!({
            "id": id,
            "code": code,
            "expected": expected,
            "input_length": code.chars().count(),
            "rerank_channel": "None",
            "skip_reason": "no_ranking",
            "in_rerank_batch": false,
            "exclusion_reason": "not_in_pre_rerank",
            "hysteresis_kept_original_top1": false,
            "exact_candidates": false,
            "beam_decoded": false,
            "prefix_candidates": false,
            "abbreviation_candidates": false,
            "post_merge": false,
            "pre_rerank_rank": null,
            "drop_reason": null,
            "post_rerank_trim_reason": null,
            "candidates": [],
        })));
    }
}

#[cfg(feature = "neural-reranker")]
#[derive(Clone, Copy, Default)]
pub(crate) struct TokenLoss {
    sum: f64,
    count: usize,
    eos: Option<f64>,
}

#[cfg(feature = "neural-reranker")]
impl TokenLoss {
    pub(crate) fn new(sum: f64, count: usize, eos: Option<f64>) -> Self {
        Self {
            sum: sum - eos.unwrap_or_default(),
            count: count.saturating_sub(usize::from(eos.is_some())),
            eos,
        }
    }

    pub(crate) fn record(self, text: &str, (mean, sum): (f32, f32)) {
        update(|trace| {
            trace["losses"][text] = json!({
                "lm_mean": mean,
                "lm_sum": sum,
                "lm_mean_no_eos": (self.count > 0).then(|| self.sum / self.count as f64),
                "lm_sum_no_eos": self.sum,
                "lm_token_count": self.count,
                "eos_nll": self.eos,
            });
        });
    }
}

#[cfg(feature = "neural-reranker")]
pub(crate) fn scores(field: &str, scores: &[f32]) {
    update(|trace| {
        for (index, score) in scores.iter().enumerate() {
            trace["scores"][index][field] = (*score).into();
        }
    });
}

/// Records the raw linear feature rows and LM components for offline refitting.
#[cfg(feature = "neural-reranker")]
pub(crate) fn linear_features(
    texts: &[&str],
    features: &[impl AsRef<[f32]>],
    scores: &[f32],
    lm_scores: &[(f32, f32, f32, f32, f32)],
    eos_policy: &str,
) {
    update(|trace| {
        trace["linear_eos_policy"] = eos_policy.into();
        trace["linear"] = json!(
            texts
                .iter()
                .zip(features)
                .zip(scores)
                .zip(lm_scores)
                .map(|(((text, row), score), lm)| json!({
                    "text": text,
                    "features": row.as_ref(),
                    "score": score,
                    "lm_mean": lm.0,
                    "lm_sum": lm.1,
                    "lm_mean_no_eos": lm.2,
                    "lm_sum_no_eos": lm.3,
                    "eos_nll": lm.4,
                }))
                .collect::<Vec<_>>()
        );
    });
}

/// Builds the base JSON row for one candidate before merging structural and LM scores.
pub fn candidate_row(candidate: &Candidate) -> Value {
    json!({
        "text": candidate.text,
        "code": candidate.code,
        "score_q16": candidate.score_q16,
        "attributes": candidate
            .attributes
            .iter()
            .map(|attr| format!("{attr:?}"))
            .collect::<Vec<_>>(),
        "consumed": candidate.consumed_code_len,
        "pre_rerank_rank": null,
        "final_rank": null,
        "lm_mean": null,
        "lm_sum": null,
        "lm_mean_no_eos": null,
        "lm_sum_no_eos": null,
        "lm_token_count": null,
        "eos_nll": null,
        "char_logit": null,
        "rerank_score": null,
        "left_context": null,
    })
}

/// Detaches the active trace and joins final candidate ranks, structural fields, and LM scores.
pub fn snapshot(candidates: &[Candidate]) -> Option<Value> {
    let mut trace = CURRENT.take()?;
    trace["top5_texts"] = json!(
        candidates
            .iter()
            .take(5)
            .map(|c| &c.text)
            .collect::<Vec<_>>()
    );
    let mut rows_val = trace["candidates"].take();
    let rows = rows_val.as_array_mut()?;
    for (i, candidate) in candidates.iter().enumerate() {
        let mut current = candidate_row(candidate);
        current["final_rank"] = (i + 1).into();
        if let Some(row) = rows.iter_mut().find(|row| {
            row["final_rank"].is_null()
                && row["text"] == candidate.text
                && row["consumed"] == candidate.consumed_code_len
                && row["code"] == candidate.code
        }) {
            row["final_rank"] = current["final_rank"].take();
            row["attributes"] = current["attributes"].take();
        } else if i < 5
            || (candidate.text == trace["expected"]
                && trace["input_length"] == candidate.consumed_code_len)
        {
            rows.push(current);
        }
    }
    rows.retain(|row| {
        row["pre_rerank_rank"] == 1
            || row["final_rank"].as_u64().is_some_and(|rank| rank <= 5)
            || (row["text"] == trace["expected"] && row["consumed"] == trace["input_length"])
    });
    for row in rows.iter_mut() {
        let Some(text) = row["text"].as_str() else {
            continue;
        };
        let Some(consumed) = row["consumed"].as_u64() else {
            continue;
        };
        let structure_key = format!("{consumed}:{text}");
        let mut extra: Map<String, Value> = trace["structure"][&structure_key]
            .as_object()
            .cloned()
            .unwrap_or_default();
        if let Some(index) = trace["batch"].as_array().and_then(|batch| {
            batch
                .iter()
                .position(|rank| rank == &row["pre_rerank_rank"])
        }) {
            extra.insert("left_context".to_owned(), trace["left_context"].clone());
            for scores in [&trace["scores"][index], &trace["losses"][text]] {
                if let Some(fields) = scores.as_object() {
                    extra.extend(fields.clone());
                }
            }
        }
        if let Some(map) = row.as_object_mut() {
            map.extend(extra);
        }
    }
    rows.sort_by_key(|row| row["final_rank"].as_u64().unwrap_or(u64::MAX));
    trace["candidates"] = std::mem::take(rows).into();
    if let Some(trace_map) = trace.as_object_mut() {
        for field in ["losses", "scores", "structure", "batch", "input_length"] {
            trace_map.remove(field);
        }
    }
    Some(trace)
}

/// Appends the completed case record (compact for top-1 commits, detailed for failures).
pub fn finish(mut trace: Option<Value>, summary: Value) {
    CASES.with_borrow_mut(|cases| {
        if let Some(cases) = cases {
            let mut result = summary;
            if let Some(detail) = trace.as_mut() {
                result["top5_texts"] = detail["top5_texts"].take();
                let failed =
                    result["expected_rank"] != 1 || result["committed"] != result["expected"];
                if let (Some(detail_map), Some(result_map)) =
                    (detail.as_object_mut(), result.as_object_mut())
                {
                    if failed {
                        detail_map.remove("top5_texts");
                        result_map.extend(std::mem::take(detail_map));
                    } else {
                        for field in ["linear", "linear_eos_policy", "rerank_channel"] {
                            if let Some(value) = detail_map.remove(field) {
                                result_map.insert(field.to_owned(), value);
                            }
                        }
                    }
                }
            }
            cases.push(result);
        }
    });
}
