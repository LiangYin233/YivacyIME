use crate::host_file;
use clap::Subcommand;
use std::path::{Path, PathBuf};
use yivacy_rime_import::{build_source, build_sources, BuildOptions, BuildReport};
use yivacy_types::ErrorCode;

use yivacy_host::DataRoot;

/// Dictionary source commands.
#[derive(Subcommand)]
pub(super) enum DictCommand {
    /// Parse a directory or single file and report diagnostics.
    Check {
        path: PathBuf,
        /// Fail on warnings as well as errors.
        #[arg(long)]
        strict: bool,
    },
    /// Compile a source directory into a dictionary image and manifest.
    Build {
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
}

pub(super) fn run_dictionary(command: DictCommand) -> i32 {
    match command {
        DictCommand::Check { path, strict } => check(&path, strict),
        DictCommand::Build { source, out } => build(&source, &out),
    }
}

fn run_report(path: &Path, single_file_allowed: bool) -> Result<BuildReport, i32> {
    let report = if single_file_allowed && !path.is_dir() {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(3i32)?;
        let bytes = std::fs::read(path).map_err(|_| 4i32)?;
        build_source(name, &bytes)
    } else if !path.is_dir() {
        Err(yivacy_types::YivacyError::new(ErrorCode::Parse))
    } else {
        let loaded = yivacy_host::files::read_dictionary_sources(path).map_err(|_| 4i32)?;
        build_sources(
            yivacy_host::files::dictionary_source_inputs(&loaded),
            BuildOptions::default(),
        )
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

fn check(path: &Path, strict: bool) -> i32 {
    let report = match run_report(path, true) {
        Ok(report) => report,
        Err(code) => return code,
    };
    if report.error_count != 0 || (strict && report.warning_count != 0) {
        return 3;
    }
    println!(
        "checked {} candidate rows (warnings={}, errors=0)",
        report.dictionary.candidate_count(),
        report.warning_count
    );
    0
}

fn build(source: &Path, out: &Path) -> i32 {
    let report = match run_report(source, false) {
        Ok(report) => report,
        Err(code) => return code,
    };
    if report.error_count != 0 {
        return 3;
    }
    let manifest = match serde_json::to_vec_pretty(&report.manifest) {
        Ok(manifest) => manifest,
        Err(_) => {
            eprintln!("dictionary manifest serialization failed");
            return 3;
        }
    };
    if host_file::write_atomic(
        &out.join(DataRoot::DICTIONARY_CACHE),
        report.dictionary.to_image_bytes(),
    )
    .is_err()
    {
        eprintln!("dictionary image write failed");
        return 4;
    }
    if host_file::write_atomic(&out.join(DataRoot::DICTIONARY_MANIFEST), &manifest).is_err() {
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
