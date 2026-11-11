use crate::host_file;
use std::path::Path;
use yivacy_dict::MemoryDictionary;
use yivacy_rime_import::{dictionary_from_jsonl, import_rime_path, RimeImportReport};
use yivacy_types::ErrorCode;

/// Runs the `dict` subcommand; `args` holds the arguments after `dict`.
pub(super) fn run_dictionary(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("check") => {
            let Some(input) = args.get(1) else {
                return 2;
            };
            if !input.ends_with(".yaml") && !input.ends_with(".yml") && !Path::new(input).is_dir() {
                return check_jsonl(Path::new(input));
            }
            let strict = args.iter().any(|arg| arg == "--strict");
            check_rime(Path::new(input), strict)
        }
        Some("import-rime") => {
            let Some(input) = args.get(1) else {
                return 2;
            };
            let Some(output) = option_value(args, "--out") else {
                eprintln!("dict import-rime requires --out <pack.yvp>");
                return 2;
            };
            let allow_invalid = args.iter().any(|arg| arg == "--allow-invalid");
            import_rime(Path::new(input), Path::new(&output), allow_invalid)
        }
        Some("import-jsonl") => match args {
            [_, input, output] => import_jsonl(Path::new(input), Path::new(output)),
            _ => 2,
        },
        _ => 2,
    }
}

fn option_value(args: &[String], key: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == key)
        .map(|pair| pair[1].clone())
}

fn load_rime(path: &Path) -> Result<RimeImportReport, i32> {
    import_rime_path(path).map_err(|error| {
        eprintln!("dictionary import failed ({})", error.code().as_u32());
        if error.code() == ErrorCode::Io {
            4
        } else {
            3
        }
    })
}

fn print_rime_diagnostics(report: &RimeImportReport) {
    for diagnostic in &report.diagnostics {
        eprintln!(
            "{}:{}: {:?}: {}",
            diagnostic.file, diagnostic.line, diagnostic.severity, diagnostic.message
        );
    }
}

fn check_rime(path: &Path, strict: bool) -> i32 {
    let report = match load_rime(path) {
        Ok(report) => report,
        Err(code) => return code,
    };
    print_rime_diagnostics(&report);
    if report.has_errors(strict) {
        return 3;
    }
    let warnings = report.diagnostics.len();
    let count = report.dictionary.candidate_count();
    println!("checked {count} candidate rows (warnings={warnings}, errors=0)");
    0
}

fn import_rime(input: &Path, output: &Path, allow_invalid: bool) -> i32 {
    let report = match load_rime(input) {
        Ok(report) => report,
        Err(code) => return code,
    };
    print_rime_diagnostics(&report);
    if report.has_errors(true) && !allow_invalid {
        return 3;
    }
    write_dictionary_pack(&report.dictionary, output)
}

fn load_jsonl(path: &Path) -> Result<MemoryDictionary, i32> {
    let contents = std::fs::read_to_string(path).map_err(|_| {
        eprintln!("dictionary input could not be read");
        4
    })?;
    dictionary_from_jsonl(&contents).map_err(|error| {
        eprintln!("dictionary input is malformed ({})", error.code().as_u32());
        3
    })
}

fn check_jsonl(path: &Path) -> i32 {
    match load_jsonl(path) {
        Ok(dictionary) => {
            println!("checked {} candidate rows", dictionary.candidate_count());
            0
        }
        Err(code) => code,
    }
}

fn import_jsonl(input: &Path, output: &Path) -> i32 {
    let dictionary = match load_jsonl(input) {
        Ok(dictionary) => dictionary,
        Err(code) => return code,
    };
    write_dictionary_pack(&dictionary, output)
}

fn write_dictionary_pack(dictionary: &MemoryDictionary, output: &Path) -> i32 {
    match host_file::write_atomic(output, &yivacy_dict::pack::encode(dictionary)) {
        Ok(()) => {
            println!(
                "imported {} rows into a verified pack",
                dictionary.candidate_count()
            );
            0
        }
        Err(_) => {
            eprintln!("dictionary pack write failed");
            4
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(dictionary);
}
