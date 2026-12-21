use std::path::Path;
use yivacy_dict::importer::build_source;
use yivacy_host::{
    DataRoot,
    files::{DictionaryBuildError, build_dictionary_directory, write_atomic},
};

pub(super) fn run(root: &Path, args: &[String]) -> Result<i32, String> {
    let (source, out) = match args {
        [] => ("tests/fixtures", "build"),
        [flag, source, out_flag, out] if flag == "--source" && out_flag == "--out" => {
            (source.as_str(), out.as_str())
        }
        _ => return Err("usage: build-dictionary [--source <dir|file> --out <dir>]".to_owned()),
    };
    build(&root.join(source), &root.join(out))?;
    Ok(0)
}

fn build(source: &Path, out: &Path) -> Result<(), String> {
    let report = if source.is_dir() {
        build_dictionary_directory(source).map_err(|error| match error {
            DictionaryBuildError::Read(error) => format!("{}: {error}", source.display()),
            DictionaryBuildError::Build(code) => format!("dictionary build failed ({code})"),
        })?
    } else {
        let name = source
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("invalid dictionary filename")?;
        let bytes = std::fs::read(source).map_err(|e| format!("{}: {e}", source.display()))?;
        build_source(name, &bytes)
            .map_err(|e| format!("dictionary build failed ({})", e.code().as_u32()))?
    };
    for diagnostic in &report.diagnostics {
        eprintln!(
            "{}:{}: {:?}: {}",
            diagnostic.file, diagnostic.line, diagnostic.severity, diagnostic.message
        );
    }
    if report.error_count != 0 {
        return Err("dictionary contains invalid entries".into());
    }
    let manifest = serde_json::to_vec_pretty(&report.manifest).map_err(|e| e.to_string())?;
    write_atomic(
        &out.join(DataRoot::DICTIONARY_CACHE),
        report.dictionary.to_image_bytes(),
    )
    .and_then(|()| write_atomic(&out.join(DataRoot::DICTIONARY_MANIFEST), &manifest))
    .map_err(|e| format!("{}: {e}", out.display()))?;
    println!(
        "built {} candidate rows from {} source files into {}",
        report.dictionary.candidate_count(),
        report.manifest.files.len(),
        out.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(dictionary);
}
