//! Discovery and validation of installed dictionaries and Octagram models.

use crate::error::UiError;
#[cfg(not(test))]
use crate::settings::lifecycle::engine_server_path;
use crate::settings::{DictionaryItem, OctagramModelItem};
use std::path::Path;
use yivacy_host::files::discover_dictionary_sources;
use yivacy_host::{BuildManifest, DataRoot, OctagramMetadata, RuntimeConfig};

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

pub(crate) fn discover_dictionaries(root: &DataRoot) -> Vec<DictionaryItem> {
    let Ok(sources) = discover_dictionary_sources(&root.dictionary_dir()) else {
        return Vec::new();
    };
    let records = manifest_for(root).and_then(|mut manifest| {
        if sources.len() != manifest.files.len() {
            return None;
        }
        // Source discovery already sorts by filename.
        manifest
            .files
            .sort_unstable_by(|left, right| left.file.cmp(&right.file));
        sources
            .iter()
            .zip(&manifest.files)
            .all(|(source, record)| {
                source.file == record.file
                    && source.bytes == record.bytes
                    && source.modified_unix_nanos == record.modified_unix_nanos
            })
            .then_some(manifest.files)
    });
    sources
        .into_iter()
        .enumerate()
        .map(|(index, source_file)| {
            let source = records.as_ref().map(|records| &records[index]);
            DictionaryItem {
                name: source.map_or(source_file.stem, |source| source.name.clone()),
                rows: source.map(|source| source.rows),
                stale: source.is_none(),
                file: source_file.file,
            }
        })
        .collect()
}

/// The cached build summary, available only alongside a built image.
fn manifest_for(root: &DataRoot) -> Option<BuildManifest> {
    if !root.dictionary_cache().is_file() {
        return None;
    }
    let bytes = std::fs::read(root.dictionary_manifest()).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn discover_octagram_model(
    root: &DataRoot,
    config: &RuntimeConfig,
) -> Option<OctagramModelItem> {
    let id = config.octagram_model_id.as_ref()?;
    let model_path = root.octagram_model(id).ok()?;
    let bytes = std::fs::metadata(&model_path)
        .ok()
        .map_or(0, |metadata| metadata.len());
    let name = root
        .octagram_model_metadata(id)
        .ok()
        .and_then(|metadata_path| std::fs::read(metadata_path).ok())
        .and_then(|bytes| serde_json::from_slice::<OctagramMetadata>(&bytes).ok())
        .map(|metadata| metadata.name)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| id.trim_start_matches("import-").to_owned());
    Some(OctagramModelItem {
        enabled: config.octagram_model_enabled,
        id: id.clone(),
        name,
        bytes,
    })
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
