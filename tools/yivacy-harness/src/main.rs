use clap::Parser;
use std::path::{Path, PathBuf};

/// Runs a fixture script or evaluates cases against a dictionary image.
#[derive(Parser)]
#[command(name = "yivacy-harness")]
struct Args {
    /// Fixture script to run.
    #[arg(
        long,
        value_name = "fixture.json",
        required_unless_present = "evaluate",
        conflicts_with = "evaluate"
    )]
    script: Option<PathBuf>,
    /// Evaluation cases to run.
    #[arg(long, value_name = "cases.json", requires = "dictionary")]
    evaluate: Option<PathBuf>,
    #[arg(long, value_name = "dictionary.bin", requires = "evaluate")]
    dictionary: Option<PathBuf>,
    #[arg(long, value_name = "model.gram", requires = "evaluate")]
    gram: Option<PathBuf>,
    #[arg(long, value_name = "reranker_dir", requires = "evaluate")]
    reranker: Option<PathBuf>,
    #[arg(long, value_name = "onnxruntime.dll", requires = "reranker")]
    ort_dylib: Option<PathBuf>,
    #[arg(long, value_name = "report.json", requires = "evaluate")]
    report: Option<PathBuf>,
    #[cfg(feature = "evaluation-diagnostics")]
    #[arg(long, value_name = "path.json", requires = "evaluate")]
    diagnose: Option<PathBuf>,
    #[arg(long, value_name = "refreshes.jsonl", requires = "evaluate")]
    trace: Option<PathBuf>,
    #[arg(long, requires = "evaluate")]
    incremental: bool,
    #[arg(long, requires = "evaluate")]
    no_extensions: bool,
    /// Overrides `reranker.context_enabled` for left-context conditioning.
    #[arg(long, value_name = "bool", num_args = 1, requires = "evaluate")]
    reranker_context: Option<bool>,
}

fn main() {
    if let Err((code, message)) = run(Args::parse()) {
        eprintln!("{message}");
        std::process::exit(code);
    }
}

fn run(args: Args) -> Result<(), (i32, String)> {
    if args.evaluate.is_some() {
        return evaluate(args);
    }
    let path = args
        .script
        .expect("clap requires --script without --evaluate");
    let report = yivacy_harness::run_file(&path).map_err(|_| {
        (
            3,
            format!("harness script failed validation: {}", path.display()),
        )
    })?;
    let json = serde_json::to_string_pretty(&report)
        .map_err(|_| (10, "harness could not serialize its report".to_owned()))?;
    println!("{json}");
    Ok(())
}

fn evaluate(args: Args) -> Result<(), (i32, String)> {
    let cases = args.evaluate.expect("evaluation mode has cases");
    let dictionary = args
        .dictionary
        .expect("clap requires --dictionary with --evaluate");
    let mut extensions = yivacy_engine::ExtensionConfig::default();
    if args.no_extensions {
        extensions.emoji_enabled = false;
        extensions.symbol_enabled = false;
        extensions.opencc_profile = yivacy_engine::OpenCcProfile::Unchanged;
    }
    let reranker_paths = args.reranker.as_deref().map(|dir| {
        let resolved_dylib = resolve_ort_dylib(dir, args.ort_dylib.as_deref());
        yivacy_host::files::RerankerFilePaths::from_dir(dir, resolved_dylib)
    });
    #[cfg(feature = "evaluation-diagnostics")]
    yivacy_engine::diagnostics::enable(args.diagnose.is_some());
    let report = yivacy_harness::evaluation::evaluate_file_with_trace(
        &yivacy_harness::evaluation::EvaluationInputs {
            dictionary: &dictionary,
            grammar: args.gram.as_deref(),
            reranker: reranker_paths.as_ref(),
            cases: &cases,
            incremental: args.incremental,
            trace: args.trace.as_deref(),
            extensions,
            reranker_context: args.reranker_context.unwrap_or(
                yivacy_engine::EngineParameters::default()
                    .reranker
                    .context_enabled,
            ),
        },
    )
    .map_err(|error| (3, format!("evaluation failed: {error}")))?;
    #[cfg(feature = "evaluation-diagnostics")]
    if let Some(path) = args.diagnose {
        let data = serde_json::to_vec(&yivacy_engine::diagnostics::take_cases())
            .map_err(|error| (10, error.to_string()))?;
        std::fs::write(path, data)
            .map_err(|error| (10, format!("could not write diagnostics: {error}")))?;
    }
    let json = serde_json::to_string_pretty(&report)
        .map_err(|error| (10, format!("could not serialize evaluation: {error}")))?;
    if let Some(path) = args.report {
        std::fs::write(path, &json)
            .map_err(|error| (10, format!("could not write report: {error}")))?;
        println!(
            "cases={} top1={} top3={} top5={} recalled={} refresh_p95_ms={:.3} refresh_max_ms={:.3}",
            report.total,
            report.top1,
            report.top3,
            report.top5,
            report.recalled,
            report.refresh_p95_ms,
            report.refresh_max_ms,
        );
        if let Some(stages) = &report.stage_timings {
            println!(
                "stage_p95_ms analysis={:.3} exact={:.3} decode_beam={:.3} abbreviation={:.3} prefix={:.3} prefix_units={:.3} other={:.3}",
                stages.analysis.p95_ms,
                stages.exact_candidates.p95_ms,
                stages.decode_beam.p95_ms,
                stages.abbreviation.p95_ms,
                stages.prefix_recall.p95_ms,
                stages.prefix_unit_candidates.p95_ms,
                stages.other.p95_ms,
            );
            println!(
                "postprocess_p95_ms decoded_merge={:.3} learning_paths={:.3} final_merge={:.3} rerank={:.3} cleanup={:.3} snapshot={:.3}",
                stages.decoded_merge.p95_ms,
                stages.learning_paths.p95_ms, stages.final_merge.p95_ms,
                stages.rerank.p95_ms, stages.cleanup.p95_ms, stages.snapshot.p95_ms,
            );
            println!(
                "beam_p95_ms prepare={:.3} score={:.3} expand_prune={:.3} cleanup={:.3}",
                stages.beam["prepare"].p95_ms,
                stages.beam["score"].p95_ms,
                stages.beam["expand_prune"].p95_ms,
                stages.beam["cleanup"].p95_ms,
            );
            let static_hits = stages.work["beam_static_rank_cache_hits"].total;
            let static_lookups = stages.work["beam_static_rank_cache_lookups"].total;
            let static_hit_rate = if static_lookups == 0 {
                0.0
            } else {
                static_hits as f64 / static_lookups as f64 * 100.0
            };
            let ranked_rows = stages.work["beam_ranked_rows"].total;
            let pruned_rows = stages.work["beam_pruned_rows"].total;
            let pruned_edges = stages.work["beam_pruned_edges"].total;
            let total_rows = ranked_rows + pruned_rows;
            let prune_rate = if total_rows == 0 {
                0.0
            } else {
                pruned_rows as f64 / total_rows as f64 * 100.0
            };
            println!(
                "beam_work ranked_rows={} pruned_rows={} ({:.2}%) pruned_edges={} rank_hits={} static_hits={}/{} ({:.2}%) dynamic_evals={} expanded_paths={}",
                ranked_rows,
                pruned_rows,
                prune_rate,
                pruned_edges,
                stages.work["beam_rank_cache_hits"].total,
                static_hits,
                static_lookups,
                static_hit_rate,
                stages.work["beam_dynamic_score_evals"].total,
                stages.work["beam_expanded_paths"].total,
            );
        }
    } else {
        println!("{json}");
    }
    Ok(())
}

fn resolve_ort_dylib(reranker_dir: &Path, explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return Some(path.to_path_buf());
    }
    if let Some(path) = std::env::var_os("ORT_DYLIB_PATH")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
    {
        return Some(path);
    }
    let in_reranker = reranker_dir.join("onnxruntime.dll");
    if in_reranker.is_file() {
        return Some(in_reranker);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(sibling) = exe.parent().map(|dir| dir.join("onnxruntime.dll")) {
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    let staged = Path::new("build/onnxruntime/onnxruntime.dll");
    staged.is_file().then(|| staged.to_path_buf())
}
