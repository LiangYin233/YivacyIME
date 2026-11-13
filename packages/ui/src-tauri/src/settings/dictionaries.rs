//! Flat `dictionary/*.dict.yaml` import, rebuild, and removal.
//!
//! Every source file is merged into one cached image. Compilation runs while the
//! engine keeps serving; only publishing the cache stops it, because the running
//! engine maps the previous image on Windows.

use crate::error::UiError;
use crate::settings::lifecycle::with_engine_paused;
use crate::settings::persistence;
use crate::settings::SettingsState;
use std::io::Read;
use std::path::Path;
#[cfg(not(test))]
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_host::DataRoot;

pub(crate) const MAX_DICTIONARY_SOURCE_BYTES: u64 = 64 * 1024 * 1024;

/// Compiled bytes ready to publish under the data-root transaction.
pub(crate) struct BuiltDictionary {
    pub(crate) image: Vec<u8>,
    pub(crate) manifest: Vec<u8>,
}

pub(crate) fn import_dictionary_from_path(
    root: &DataRoot,
    source_path: &Path,
) -> Result<SettingsState, UiError> {
    let file = source_file_name(source_path)?;
    let target = root
        .dictionary_source_path(&file)
        .map_err(|_| UiError::new("invalid_dictionary_file"))?;
    if target.is_file() {
        return Err(UiError::new("dictionary_already_exists"));
    }
    let contents = read_source(source_path)?;
    {
        let mut transaction = root.transaction();
        let written = transaction.write_dictionary_source(&file, &contents);
        written.map_err(|error| write_error(error, &transaction))?;
    }
    match compile(root) {
        Ok(built) => publish(root, &built),
        Err(error) => {
            let mut transaction = root.transaction();
            let _ = transaction.remove_dictionary_source(&file);
            Err(error)
        }
    }
}

pub(crate) fn remove_dictionary(root: &DataRoot, file: &str) -> Result<SettingsState, UiError> {
    let source = root
        .dictionary_source_path(file)
        .map_err(|_| UiError::new("invalid_dictionary_file"))?;
    if !source.is_file() {
        return Err(UiError::new("dictionary_not_found"));
    }
    if source_count(root) <= 1 {
        return Err(UiError::new("dictionary_last_source"));
    }
    {
        let mut transaction = root.transaction();
        let removed = transaction.remove_dictionary_source(file);
        removed.map_err(|error| write_error(error, &transaction))?;
    }
    let built = compile(root)?;
    publish(root, &built)
}

pub(crate) fn rebuild_dictionary(root: &DataRoot) -> Result<SettingsState, UiError> {
    let built = compile(root)?;
    publish(root, &built)
}

/// Counts the flat `.dict.yaml` sources currently installed.
fn source_count(root: &DataRoot) -> usize {
    let Ok(entries) = std::fs::read_dir(root.dictionary_dir()) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|file_type| file_type.is_file()))
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|file| file.ends_with(DataRoot::DICTIONARY_SOURCE_SUFFIX))
        })
        .count()
}

/// Compiles one source directory through the packaged CLI.
///
/// The candidate window must not link the YAML parser, so the settings app
/// runs the CLI and publishes its output. Compilation writes only a temporary
/// directory; the engine is paused only while the cache is replaced.
#[cfg(not(test))]
pub(crate) fn build_from_directory(source: &Path) -> Result<BuiltDictionary, UiError> {
    static NEXT_BUILD: AtomicU64 = AtomicU64::new(1);
    let cli = crate::settings::lifecycle::cli_path()?;
    let directory = std::env::temp_dir().join(format!(
        "yivacy-dictionary-build-{}-{}",
        std::process::id(),
        NEXT_BUILD.fetch_add(1, Ordering::Relaxed)
    ));
    let mut command = std::process::Command::new(cli);
    command
        .arg("dict")
        .arg("build")
        .arg("--source")
        .arg(source)
        .arg("--out")
        .arg(&directory);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let status = command.status().map_err(|_| {
        let _ = std::fs::remove_dir_all(&directory);
        UiError::new("dictionary_builder_unavailable")
    })?;
    if !status.success() {
        let _ = std::fs::remove_dir_all(&directory);
        return Err(if status.code() == Some(3) {
            UiError::new("invalid_dictionary_source")
        } else {
            UiError::new("dictionary_build_failed")
        });
    }
    let built = (|| {
        let image = std::fs::read(directory.join("dictionary.bin"))
            .map_err(|_| UiError::new("dictionary_build_failed"))?;
        let manifest = std::fs::read(directory.join("manifest.json"))
            .map_err(|_| UiError::new("dictionary_build_failed"))?;
        Ok(BuiltDictionary { image, manifest })
    })();
    let _ = std::fs::remove_dir_all(&directory);
    built
}

/// Test builds run in process so the suite does not need a packaged CLI.
#[cfg(test)]
pub(crate) fn build_from_directory(source: &Path) -> Result<BuiltDictionary, UiError> {
    use yivacy_rime_import::DiagnosticSeverity;

    let report = yivacy_rime_import::build_directory(source)
        .map_err(|_| UiError::new("dictionary_build_failed"))?;
    if report
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
    {
        return Err(UiError::new("invalid_dictionary_source"));
    }
    let manifest = serde_json::to_vec_pretty(&report.manifest)
        .map_err(|_| UiError::new("dictionary_build_failed"))?;
    Ok(BuiltDictionary {
        image: report.dictionary.to_image_bytes().to_vec(),
        manifest,
    })
}

fn compile(root: &DataRoot) -> Result<BuiltDictionary, UiError> {
    build_from_directory(&root.dictionary_dir())
}

/// Publishes the image before its manifest, then reports the refreshed state.
fn publish(root: &DataRoot, built: &BuiltDictionary) -> Result<SettingsState, UiError> {
    with_engine_paused(root, true, |transaction| {
        let config_path = transaction.desired_config_path();
        transaction
            .write_dictionary_build(&built.image, &built.manifest)
            .map_err(|error| {
                crate::error::config_or_operation_error(
                    error,
                    &config_path,
                    "dictionary_config",
                    "dictionary_write_failed",
                )
            })?;
        persistence::settings_for_transaction(transaction)
    })
}

fn write_error(error: yivacy_host::ConfigError, root: &DataRoot) -> UiError {
    crate::error::config_or_operation_error(
        error,
        &root.desired_config_path(),
        "dictionary_config",
        "dictionary_write_failed",
    )
}

/// Keeps only the flat file name of a `.dict.yaml` source.
fn source_file_name(path: &Path) -> Result<String, UiError> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| UiError::new("invalid_dictionary_file"))?;
    let stem = name
        .strip_suffix(DataRoot::DICTIONARY_SOURCE_SUFFIX)
        .ok_or_else(|| UiError::new("invalid_dictionary_file"))?;
    if stem.is_empty() || name.contains('/') || name.contains('\\') || name.trim() != name {
        return Err(UiError::new("invalid_dictionary_file"));
    }
    Ok(name.to_owned())
}

fn read_source(path: &Path) -> Result<Vec<u8>, UiError> {
    let metadata =
        std::fs::metadata(path).map_err(|_| UiError::new("dictionary_file_unavailable"))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_DICTIONARY_SOURCE_BYTES {
        return Err(UiError::new("dictionary_file_too_large"));
    }
    let file =
        std::fs::File::open(path).map_err(|_| UiError::new("dictionary_file_unavailable"))?;
    let mut contents = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_DICTIONARY_SOURCE_BYTES + 1)
        .read_to_end(&mut contents)
        .map_err(|_| UiError::new("dictionary_file_read_failed"))?;
    if contents.is_empty() || contents.len() as u64 > MAX_DICTIONARY_SOURCE_BYTES {
        return Err(UiError::new("dictionary_file_too_large"));
    }
    Ok(contents)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(dictionary_management);
}
