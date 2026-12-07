//! Discovery and validation of installed dictionaries and Octagram models.

use crate::error::UiError;
#[cfg(not(test))]
use crate::settings::lifecycle::engine_server_path;
use crate::settings::{DictionaryItem, OctagramModelItem};
use std::path::Path;
use yivacy_host::files::{discover_dictionary_sources, DictionarySourceFile};
use yivacy_host::{BuildManifest, DataRoot, OctagramMetadata};

pub(crate) fn import_file_name<'a>(
    path: &'a Path,
    extension: &str,
    error: &str,
) -> Result<&'a str, UiError> {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|_| {
            path.extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case(extension))
        })
        .ok_or_else(|| UiError::new(error))
}

/// Imported resource directories as `(directory name, path)`.
fn imported_resource_dirs(dir: std::path::PathBuf) -> Vec<(String, std::path::PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let name = path.file_name()?.to_str()?;
            if !name.starts_with("import-") {
                return None;
            }
            let id = name.to_owned();
            Some((id, path))
        })
        .collect()
}

pub(crate) fn discover_dictionaries(root: &DataRoot) -> Vec<DictionaryItem> {
    let Ok(sources) = discover_dictionary_sources(&root.dictionary_dir()) else {
        return Vec::new();
    };
    let manifest = manifest_for(root);
    let fresh = root.dictionary_cache().is_file()
        && manifest
            .as_ref()
            .is_some_and(|manifest| manifest_matches_sources(&sources, manifest));
    sources
        .into_iter()
        .map(|source_file| {
            let source = manifest.as_ref().filter(|_| fresh).and_then(|manifest| {
                manifest
                    .files
                    .iter()
                    .find(|source| source.file == source_file.file)
            });
            DictionaryItem {
                name: source.map_or(source_file.stem, |source| source.name.clone()),
                rows: source.map(|source| source.rows),
                stale: !fresh,
                file: source_file.file,
            }
        })
        .collect()
}

/// The cached build summary, or `None` when it is missing or unreadable.
fn manifest_for(root: &DataRoot) -> Option<BuildManifest> {
    let bytes = std::fs::read(root.dictionary_manifest()).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Whether the manifest still describes every current source file.
///
/// Size plus modification time is enough to catch edits; the build itself
/// records these values for the installed copy.
fn manifest_matches_sources(sources: &[DictionarySourceFile], manifest: &BuildManifest) -> bool {
    let mut recorded: Vec<(&str, u64, u64)> = manifest
        .files
        .iter()
        .map(|source| {
            (
                source.file.as_str(),
                source.bytes,
                source.modified_unix_nanos,
            )
        })
        .collect();
    recorded.sort();
    let current: Vec<(&str, u64, u64)> = sources
        .iter()
        .map(|source| {
            (
                source.file.as_str(),
                source.bytes,
                source.modified_unix_nanos,
            )
        })
        .collect();
    current == recorded
}

pub(crate) fn discover_octagram_models(
    root: &DataRoot,
    active_id: Option<&str>,
) -> Vec<OctagramModelItem> {
    let mut models = Vec::new();
    for (id, _) in imported_resource_dirs(root.octagram_models_dir()) {
        let Ok(model_path) = root.octagram_model(&id) else {
            continue;
        };
        let metadata = std::fs::metadata(&model_path).ok();
        let name = root
            .octagram_model_metadata(&id)
            .ok()
            .and_then(|metadata_path| std::fs::read(metadata_path).ok())
            .and_then(|bytes| serde_json::from_slice::<OctagramMetadata>(&bytes).ok())
            .map(|metadata| metadata.name)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| id.trim_start_matches("import-").to_owned());
        let enabled = active_id == Some(id.as_str());
        models.push(OctagramModelItem {
            id,
            name,
            bytes: metadata.map_or(0, |metadata| metadata.len()),
            enabled,
        });
    }
    models.sort_by(|left, right| left.id.cmp(&right.id));
    models
}

#[cfg(not(test))]
pub(crate) fn validate_octagram_file(path: &Path) -> Result<(), UiError> {
    let server_path = engine_server_path()?;
    let output = yivacy_host::process::hidden_command(&server_path)
        .arg("--validate-octagram")
        .arg(path)
        .output()
        .map_err(|_| UiError::new("octagram_validator_unavailable"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(UiError::new("invalid_octagram_model"))
    }
}

#[cfg(test)]
pub(crate) fn validate_octagram_file(path: &Path) -> Result<(), UiError> {
    // Settings tests use a small fixture check so the candidate-window test
    // binary does not link the engine. Production validation runs in
    // yivacy-server through the engine facade.
    let bytes = std::fs::read(path).map_err(|_| UiError::new("invalid_octagram_model"))?;
    const FORMAT: &[u8] = b"Rime::Grammar/1.0";
    if bytes.len() == 52
        && bytes.get(..FORMAT.len()) == Some(FORMAT)
        && bytes.get(36..40) == Some(&2u32.to_le_bytes())
        && bytes.get(40..44) == Some(&4i32.to_le_bytes())
        && bytes.get(44..48) == Some(&0u32.to_le_bytes())
        && bytes.get(48..52) == Some(&1u32.to_le_bytes())
    {
        Ok(())
    } else {
        Err(UiError::new("invalid_octagram_model"))
    }
}

#[cfg(test)]
mod tests {
    crate::settings::tests::yivacy_tests!(catalog);
}
