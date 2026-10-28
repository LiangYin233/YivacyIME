use std::path::PathBuf;

fn main() {
    if let Err((code, message)) = run() {
        eprintln!("{message}");
        std::process::exit(code);
    }
}

fn run() -> Result<(), (i32, String)> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args
        .first()
        .is_some_and(|argument| argument == "--evaluate")
    {
        return evaluate(&args);
    }
    if args.len() != 2 || !matches!(args[0].as_str(), "--script" | "--tsf-script") {
        return Err((
            2,
            "usage: yivacy-harness --script <fixture.json> | --tsf-script <fixture.json>"
                .to_owned(),
        ));
    }
    let path = PathBuf::from(&args[1]);
    let json = if args[0] == "--tsf-script" {
        let report = yivacy_harness::run_tsf_file(&path).map_err(|_| {
            (
                3,
                format!("TSF harness script failed validation: {}", path.display()),
            )
        })?;
        serde_json::to_string_pretty(&report)
    } else {
        let report = yivacy_harness::run_file(&path).map_err(|_| {
            (
                3,
                format!("harness script failed validation: {}", path.display()),
            )
        })?;
        serde_json::to_string_pretty(&report)
    }
    .map_err(|_| (10, "harness could not serialize its report".to_owned()))?;
    println!("{json}");
    Ok(())
}

fn evaluate(args: &[String]) -> Result<(), (i32, String)> {
    let usage = "usage: yivacy-harness --evaluate <cases.json> --pack <dictionary.yvp> [--gram <model.gram>] [--report <report.json>] [--trace <refreshes.jsonl>] [--incremental] [--no-extensions]";
    let mut pack = None;
    let mut gram = None;
    let mut report_path = None;
    let mut trace_path = None;
    let mut incremental = false;
    let mut extensions = yivacy_engine::ExtensionConfig::default();
    let mut index = 2;
    while index < args.len() {
        let flag = args[index].as_str();
        if flag == "--incremental" {
            incremental = true;
            index += 1;
            continue;
        }
        if flag == "--no-extensions" {
            extensions.emoji_enabled = false;
            extensions.opencc_profile = yivacy_engine::OpenCcProfile::Unchanged;
            index += 1;
            continue;
        }
        let value = args.get(index + 1).ok_or((2, usage.to_owned()))?;
        match flag {
            "--pack" => pack = Some(PathBuf::from(value)),
            "--gram" => gram = Some(PathBuf::from(value)),
            "--report" => report_path = Some(PathBuf::from(value)),
            "--trace" => trace_path = Some(PathBuf::from(value)),
            _ => return Err((2, usage.to_owned())),
        }
        index += 2;
    }
    let cases = args.get(1).ok_or((2, usage.to_owned()))?;
    let pack = pack.ok_or((2, usage.to_owned()))?;
    let report = yivacy_harness::evaluation::evaluate_file_with_trace(
        &pack,
        gram.as_deref(),
        std::path::Path::new(cases),
        incremental,
        trace_path.as_deref(),
        extensions,
    )
    .map_err(|error| (3, format!("evaluation failed: {error}")))?;
    let json = serde_json::to_string_pretty(&report)
        .map_err(|error| (10, format!("could not serialize evaluation: {error}")))?;
    if let Some(path) = report_path {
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
                "stage_p95_ms analysis={:.3} segments={:.3} exact={:.3} direct_texts={:.3} decode_beam={:.3} abbreviation={:.3} prefix={:.3} prefix_units={:.3} other={:.3}",
                stages.analysis.p95_ms,
                stages.segments.p95_ms,
                stages.exact_candidates.p95_ms,
                stages.direct_texts.p95_ms,
                stages.decode_beam.p95_ms,
                stages.abbreviation.p95_ms,
                stages.prefix_recall.p95_ms,
                stages.prefix_unit_candidates.p95_ms,
                stages.other.p95_ms,
            );
            println!(
                "postprocess_p95_ms classification={:.3} decoded_merge={:.3} learning_paths={:.3} final_merge={:.3} cleanup={:.3} snapshot={:.3}",
                stages.classification.p95_ms, stages.decoded_merge.p95_ms,
                stages.learning_paths.p95_ms, stages.final_merge.p95_ms,
                stages.cleanup.p95_ms, stages.snapshot.p95_ms,
            );
            println!(
                "beam_p95_ms prepare={:.3} score={:.3} expand_prune={:.3} cleanup={:.3}",
                stages.beam["prepare"].p95_ms,
                stages.beam["score"].p95_ms,
                stages.beam["expand_prune"].p95_ms,
                stages.beam["cleanup"].p95_ms,
            );
        }
    } else {
        println!("{json}");
    }
    Ok(())
}
