//! Discovery and validation of installed dictionaries and Octagram models.

use crate::error::UiError;
#[cfg(not(test))]
use crate::settings::lifecycle::engine_server_path;
use crate::settings::{DictionaryItem, OctagramMetadata, OctagramModelItem};
use serde::Deserialize;
use std::path::Path;
use std::time::UNIX_EPOCH;
use yivacy_host::DataRoot;

/// The subset of `build/manifest.json` the settings page needs.
#[derive(Deserialize)]
struct BuildManifest {
    files: Vec<SourceFile>,
}

#[derive(Deserialize)]
struct SourceFile {
    file: String,
    name: String,
    rows: usize,
    bytes: u64,
    modified_unix_nanos: u64,
}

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
    let manifest = manifest_for(root);
    let fresh = root.dictionary_cache().is_file()
        && manifest
            .as_ref()
            .is_some_and(|manifest| manifest_matches_sources(root, manifest));
    let Ok(entries) = std::fs::read_dir(root.dictionary_dir()) else {
        return Vec::new();
    };
    let mut dictionaries: Vec<DictionaryItem> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|file_type| file_type.is_file()))
        .filter_map(|entry| {
            let file = entry.file_name().to_str()?.to_owned();
            let stem = file.strip_suffix(DataRoot::DICTIONARY_SOURCE_SUFFIX)?;
            if stem.is_empty() {
                return None;
            }
            let source = manifest
                .as_ref()
                .filter(|_| fresh)
                .and_then(|manifest| manifest.files.iter().find(|source| source.file == file));
            Some(DictionaryItem {
                name: source.map_or_else(|| stem.to_owned(), |source| source.name.clone()),
                rows: source.map(|source| source.rows),
                stale: !fresh,
                file,
            })
        })
        .collect();
    dictionaries.sort_by(|left, right| left.file.cmp(&right.file));
    dictionaries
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
fn manifest_matches_sources(root: &DataRoot, manifest: &BuildManifest) -> bool {
    let mut recorded: Vec<(String, u64, u64)> = manifest
        .files
        .iter()
        .map(|source| {
            (
                source.file.clone(),
                source.bytes,
                source.modified_unix_nanos,
            )
        })
        .collect();
    recorded.sort();
    let Ok(entries) = std::fs::read_dir(root.dictionary_dir()) else {
        return false;
    };
    let mut current = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|file_type| file_type.is_file()) {
            continue;
        }
        let Some(file) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !file.ends_with(DataRoot::DICTIONARY_SOURCE_SUFFIX) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            return false;
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_nanos() as u64);
        current.push((file, metadata.len(), modified));
    }
    current.sort();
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
    let mut command = std::process::Command::new(server_path);
    command.arg("--validate-octagram").arg(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command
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
