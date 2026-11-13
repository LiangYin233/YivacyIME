use crate::host_file;
use std::path::Path;
use yivacy_rime_import::{build_directory, build_file, BuildReport, DiagnosticSeverity};
use yivacy_types::{ErrorCode, YivacyError};

/// Compiled dictionary image written by `dict build`.
const IMAGE_FILE: &str = "dictionary.bin";
/// Build manifest written next to the compiled image.
const MANIFEST_FILE: &str = "manifest.json";

/// Runs the `dict` subcommand; `args` holds the arguments after `dict`.
pub(super) fn run_dictionary(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("check") => {
            let Some(input) = args.get(1) else {
                eprintln!("dict check requires a directory or a .dict.yaml file");
                return 2;
            };
            let strict = args.iter().any(|argument| argument == "--strict");
            check(Path::new(input), strict)
        }
        Some("build") => {
            let (Some(source), Some(out)) =
                (option_value(args, "--source"), option_value(args, "--out"))
            else {
                eprintln!("dict build requires --source <dir> and --out <dir>");
                return 2;
            };
            build(Path::new(&source), Path::new(&out))
        }
        _ => 2,
    }
}

fn option_value(args: &[String], key: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == key)
        .map(|pair| pair[1].clone())
}

fn load(path: &Path) -> Result<BuildReport, i32> {
    let report = if path.is_dir() {
        build_directory(path)
    } else {
        build_file(path)
    };
    report.map_err(failure)
}

fn failure(error: YivacyError) -> i32 {
    eprintln!("dictionary build failed ({})", error.code().as_u32());
    if error.code() == ErrorCode::Io {
        4
    } else {
        3
    }
}

fn print_diagnostics(report: &BuildReport) {
    for diagnostic in &report.diagnostics {
        eprintln!(
            "{}:{}: {:?}: {}",
            diagnostic.file, diagnostic.line, diagnostic.severity, diagnostic.message
        );
    }
}

fn has_error(report: &BuildReport) -> bool {
    report
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
}

fn check(path: &Path, strict: bool) -> i32 {
    let report = match load(path) {
        Ok(report) => report,
        Err(code) => return code,
    };
    print_diagnostics(&report);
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
    let report = match build_directory(source).map_err(failure) {
        Ok(report) => report,
        Err(code) => return code,
    };
    print_diagnostics(&report);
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
    include!("tests.rs");
    tests!(dictionary);
}
