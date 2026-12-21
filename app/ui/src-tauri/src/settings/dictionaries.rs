//! Flat dictionary imports, removals, and rebuilds.
//!
//! The UI compiles a private source snapshot while the engine serves the old image.
//! The engine is paused only for publication because it maps the image on Windows.

use crate::error::UiError;
use crate::settings::lifecycle::with_engine_paused;
use crate::settings::store;
use crate::settings::{DictionaryItem, SettingsState};
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use yivacy_host::files::discover_dictionary_sources;
use yivacy_host::ui_contracts::MAX_DICTIONARY_SOURCE_BYTES;
use yivacy_host::{
    BuildManifest, DataRoot, DictionaryEdit, DictionaryPublishError, StagedResource,
};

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

pub(crate) fn import_dictionary_from_paths<P: AsRef<Path>>(
    root: &DataRoot,
    source_paths: &[P],
    build: impl FnOnce(&Path, &Path) -> Result<(), UiError>,
) -> Result<SettingsState, UiError> {
    if source_paths.is_empty() {
        return Err(UiError::new("invalid_dictionary_file"));
    }
    let stage = stage_sources(root, &[])?;
    let mut files = Vec::with_capacity(source_paths.len());
    for source_path in source_paths {
        let source_path = source_path.as_ref();
        let name = source_path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| *name == name.trim())
            .ok_or_else(|| UiError::new("invalid_dictionary_file"))?;
        root.dictionary_source_path(name)
            .map_err(|_| UiError::new("invalid_dictionary_file"))?;
        let mut file = File::create_new(stage.directory().join(name)).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                UiError::new("dictionary_already_exists")
            } else {
                dictionary_write_failed(error)
            }
        })?;
        file.write_all(&read_source(source_path)?)
            .map_err(dictionary_write_failed)?;
        file.sync_all().map_err(dictionary_write_failed)?;
        files.push(name.to_owned());
    }
    build_and_publish(root, &stage, DictionaryEdit::Import(&files), build)
}

pub(crate) fn remove_dictionaries(
    root: &DataRoot,
    files: &[String],
    build: impl FnOnce(&Path, &Path) -> Result<(), UiError>,
) -> Result<SettingsState, UiError> {
    if files.is_empty() {
        return Err(UiError::new("invalid_dictionary_file"));
    }
    let stage = stage_sources(root, files)?;
    build_and_publish(root, &stage, DictionaryEdit::Remove(files), build)
}

pub(crate) fn rebuild_dictionary(root: &DataRoot) -> Result<SettingsState, UiError> {
    publish(root, &compile_dictionary(root)?, DictionaryEdit::Rebuild)
}

pub(crate) fn compile_dictionary(root: &DataRoot) -> Result<StagedResource, UiError> {
    let stage = root.stage_resource().map_err(dictionary_write_failed)?;
    run_builder(&root.dictionary_dir(), stage.directory())?;
    Ok(stage)
}

fn stage_sources(root: &DataRoot, files: &[String]) -> Result<StagedResource, UiError> {
    let removed: HashSet<_> = files.iter().collect();
    if removed.len() != files.len()
        || files
            .iter()
            .any(|file| root.dictionary_source_path(file).is_err())
    {
        return Err(UiError::new("invalid_dictionary_file"));
    }
    let mut sources =
        discover_dictionary_sources(&root.dictionary_dir()).map_err(dictionary_write_failed)?;
    let count = sources.len();
    sources.retain(|source| !removed.contains(&source.file));
    if count - sources.len() != files.len() {
        return Err(UiError::new("dictionary_not_found"));
    }
    let stage = root.stage_resource().map_err(dictionary_write_failed)?;
    for source in sources {
        let mut input = File::open(source.path).map_err(dictionary_write_failed)?;
        let mut copy = File::create_new(stage.directory().join(source.file))
            .map_err(dictionary_write_failed)?;
        io::copy(&mut input, &mut copy).map_err(dictionary_write_failed)?;
        // The settings manifest also describes the existing files that stay in place.
        let modified = input
            .metadata()
            .and_then(|metadata| metadata.modified())
            .map_err(dictionary_write_failed)?;
        copy.set_modified(modified)
            .map_err(dictionary_write_failed)?;
    }
    Ok(stage)
}

fn build_and_publish(
    root: &DataRoot,
    stage: &StagedResource,
    edit: DictionaryEdit<'_>,
    build: impl FnOnce(&Path, &Path) -> Result<(), UiError>,
) -> Result<SettingsState, UiError> {
    build(stage.directory(), stage.directory())?;
    publish(root, stage, edit)
}

fn publish(
    root: &DataRoot,
    stage: &StagedResource,
    edit: DictionaryEdit<'_>,
) -> Result<SettingsState, UiError> {
    let removing = matches!(edit, DictionaryEdit::Remove(_));
    let mut ready = false;
    let result = with_engine_paused(root, true, |transaction| {
        transaction
            .publish_dictionary(stage, edit)
            .map_err(|error| {
                UiError::new(match error {
                    DictionaryPublishError::Rollback(_) if removing => "dictionary_restore_failed",
                    DictionaryPublishError::Manifest(_) if removing => {
                        "dictionary_removed_manifest_failed"
                    }
                    DictionaryPublishError::Cleanup(_) => "dictionary_removed_cleanup_failed",
                    _ => "dictionary_write_failed",
                })
            })?;
        let settings = store::ensure_layout(transaction)
            .and_then(|()| store::project_state(transaction, true))
            .map_err(|error| {
                if removing {
                    UiError::new("dictionary_removed_refresh_failed")
                } else {
                    error
                }
            })?;
        ready = true;
        Ok(settings)
    });
    if removing && ready && result.is_err() {
        return Err(UiError::new("dictionary_removed_restart_failed"));
    }
    result
}

/// Compile the private snapshot and publish the image before its manifest.
pub(super) fn run_builder(source: &Path, out: &Path) -> Result<(), UiError> {
    use yivacy_host::files::{DictionaryBuildError, build_dictionary_directory, write_atomic};
    let report = build_dictionary_directory(source).map_err(|error| match error {
        DictionaryBuildError::Read(_) => UiError::new("dictionary_build_failed"),
        DictionaryBuildError::Build(_) => UiError::new("invalid_dictionary_source"),
    })?;
    if report.error_count != 0 {
        return Err(UiError::new("invalid_dictionary_source"));
    }
    let manifest = serde_json::to_vec_pretty(&report.manifest)
        .map_err(|_| UiError::new("dictionary_build_failed"))?;
    write_atomic(
        &out.join(DataRoot::DICTIONARY_CACHE),
        report.dictionary.to_image_bytes(),
    )
    .and_then(|()| write_atomic(&out.join(DataRoot::DICTIONARY_MANIFEST), &manifest))
    .map_err(|_| UiError::new("dictionary_build_failed"))
}

fn dictionary_write_failed(_error: io::Error) -> UiError {
    UiError::new("dictionary_write_failed")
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
    crate::settings::tests::yivacy_tests!(dictionaries);
}
