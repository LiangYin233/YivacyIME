use crate::host_file;
use std::path::Path;
use yivacy_rime_import::{build_directory, build_file, BuildReport, DiagnosticSeverity};
use yivacy_types::ErrorCode;

/// Compiled dictionary image written by `dict build`.
const IMAGE_FILE: &str = "dictionary.bin";
/// Build manifest written next to the compiled image.
const MANIFEST_FILE: &str = "manifest.json";

/// Runs the `dict` subcommand; `args` holds the arguments after `dict`.
pub(super) fn run_dictionary(args: &[String]) -> i32 {
    match args {
        [cmd, input] if cmd == "check" && input != "--strict" => check(Path::new(input), false),
        [cmd, input, flag] if cmd == "check" && flag == "--strict" && input != "--strict" => {
            check(Path::new(input), true)
        }
        [cmd, flag, input] if cmd == "check" && flag == "--strict" && input != "--strict" => {
            check(Path::new(input), true)
        }
        [cmd, ..] if cmd == "check" => {
            eprintln!("usage: yivacy dict check <dir|file> [--strict]");
            2
        }
        [cmd, rest @ ..] if cmd == "build" => parse_build_args(rest)
            .map(|(source, out)| build(source, out))
            .unwrap_or_else(|()| {
                eprintln!("dict build requires --source <dir> --out <dir>");
                2
            }),
        _ => {
            eprintln!("usage: yivacy dict check <dir|file> [--strict] | dict build --source <dir> --out <dir>");
            2
        }
    }
}

fn parse_build_args(args: &[String]) -> Result<(&Path, &Path), ()> {
    let mut source = None;
    let mut out = None;
    let mut index = 0;
    while index < args.len() {
        let Some(value) = args.get(index + 1) else {
            return Err(());
        };
        match args[index].as_str() {
            "--source" if source.is_none() => source = Some(Path::new(value)),
            "--out" if out.is_none() => out = Some(Path::new(value)),
            _ => return Err(()),
        }
        index += 2;
    }
    match (source, out) {
        (Some(source), Some(out)) => Ok((source, out)),
        _ => Err(()),
    }
}

fn run_report(path: &Path, single_file_allowed: bool) -> Result<BuildReport, i32> {
    let report = if single_file_allowed && !path.is_dir() {
        build_file(path)
    } else {
        build_directory(path)
    }
    .map_err(|error| {
        eprintln!("dictionary build failed ({})", error.code().as_u32());
        if error.code() == ErrorCode::Io {
            4
        } else {
            3
        }
    })?;
    for diagnostic in &report.diagnostics {
        eprintln!(
            "{}:{}: {:?}: {}",
            diagnostic.file, diagnostic.line, diagnostic.severity, diagnostic.message
        );
    }
    Ok(report)
}

fn has_error(report: &BuildReport) -> bool {
    report
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
}

fn check(path: &Path, strict: bool) -> i32 {
    let report = match run_report(path, true) {
        Ok(report) => report,
        Err(code) => return code,
    };
    if has_error(&report) || (strict && !report.diagnostics.is_empty()) {
        return 3;
    }
    println!(
        "checked {} candidate rows (warnings={}, errors=0)",
        report.dictionary.candidate_count(),
        report.manifest.warnings.len()
    );
    0
}

fn build(source: &Path, out: &Path) -> i32 {
    let report = match run_report(source, false) {
        Ok(report) => report,
        Err(code) => return code,
    };
    if has_error(&report) {
        return 3;
    }
    let manifest = match serde_json::to_vec_pretty(&report.manifest) {
        Ok(manifest) => manifest,
        Err(_) => {
            eprintln!("dictionary manifest serialization failed");
            return 3;
        }
    };
    if host_file::write_atomic(&out.join(IMAGE_FILE), report.dictionary.to_image_bytes()).is_err() {
        eprintln!("dictionary image write failed");
        return 4;
    }
    if host_file::write_atomic(&out.join(MANIFEST_FILE), &manifest).is_err() {
        eprintln!("dictionary manifest write failed");
        return 4;
    }
    println!(
        "built {} candidate rows from {} source files into {}",
        report.dictionary.candidate_count(),
        report.manifest.files.len(),
        out.display()
    );
    0
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(dictionary);
}
