//! Transactions for persistent state in a product data root.

use crate::{
    config_file, database_identity, files, ConfigError, DataError, DataRoot, EngineConfig,
    RuntimeConfig,
};
use garde::Validate;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    ops::Deref,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};
use yivacy_ipc::validate_identifier;

/// Display metadata published beside a staged Octagram model payload.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct OctagramMetadata {
    pub name: String,
}

/// A private resource directory staged beside its data root.
/// Dropping an unpublished stage removes only this directory.
#[derive(Debug)]
pub struct StagedResource {
    directory: PathBuf,
}

impl StagedResource {
    /// The private directory available to the resource builder.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn payload_path(&self) -> PathBuf {
        self.directory.join(DataRoot::OCTAGRAM_PAYLOAD)
    }
}

impl Drop for StagedResource {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// Source changes included in a staged dictionary build.
#[derive(Clone, Copy, Debug)]
pub enum DictionaryEdit<'a> {
    Import(&'a [String]),
    Remove(&'a [String]),
    Rebuild,
}

/// Image replacement is the commit point. Later failures do not undo the edit.
#[derive(Debug)]
pub enum DictionaryPublishError {
    Write(ConfigError),
    Rollback(ConfigError),
    Manifest(ConfigError),
    Cleanup(ConfigError),
}

impl From<ConfigError> for DictionaryPublishError {
    fn from(error: ConfigError) -> Self {
        Self::Write(error)
    }
}

/// Serializes every writer in this process for the transaction's lifetime.
pub struct DataTransaction<'a> {
    root: &'a DataRoot,
    _guard: MutexGuard<'static, ()>,
}

impl Deref for DataTransaction<'_> {
    type Target = DataRoot;

    fn deref(&self) -> &Self::Target {
        self.root
    }
}

impl DataTransaction<'_> {
    pub fn read_or_create_runtime_config(&mut self) -> Result<RuntimeConfig, ConfigError> {
        config_file::read_or_create(&self.root.desired_config_path())
    }

    pub fn read_or_create_engine_parameters(&mut self) -> Result<EngineConfig, ConfigError> {
        config_file::read_or_create(&self.root.engine_parameters_path())
    }

    pub fn update_runtime_config<E>(
        &mut self,
        update: impl FnOnce(&mut RuntimeConfig) -> Result<(), E>,
    ) -> Result<RuntimeConfig, E>
    where
        E: From<ConfigError>,
    {
        let mut config = self.read_runtime_config()?.unwrap_or_default();
        update(&mut config)?;
        config_file::write(&self.root.desired_config_path(), &config)?;
        Ok(config)
    }

    pub fn update_engine_parameters<E>(
        &mut self,
        update: impl FnOnce(&mut EngineConfig) -> Result<(), E>,
    ) -> Result<EngineConfig, E>
    where
        E: From<ConfigError>,
    {
        let mut parameters = self.read_engine_parameters()?.unwrap_or_default();
        update(&mut parameters)?;
        config_file::write(&self.root.engine_parameters_path(), &parameters)?;
        Ok(parameters)
    }

    /// Publishes staged source changes, then replaces the image and its manifest.
    /// On failure before image replacement, attempts to restore every moved source.
    /// The manifest is published last and the engine reads only the image.
    pub fn publish_dictionary(
        &mut self,
        stage: &StagedResource,
        edit: DictionaryEdit<'_>,
    ) -> Result<(), DictionaryPublishError> {
        let dir = stage.directory();
        let mut quarantine = None;
        let moves = match edit {
            DictionaryEdit::Import(files) => files
                .iter()
                .map(|file| Ok((dir.join(file), self.dictionary_source(file)?)))
                .collect::<Result<Vec<_>, ConfigError>>()?,
            DictionaryEdit::Remove(files) => {
                // Never put originals in the auto-swept build stage: an interrupted
                // rollback must leave them recoverable outside the flat source list.
                let backup = next_staging_directory(&self.dictionary_dir(), "removed");
                let moves = files
                    .iter()
                    .map(|file| Ok((self.dictionary_source(file)?, backup.join(file))))
                    .collect::<Result<Vec<_>, ConfigError>>()?;
                fs::create_dir(&backup)
                    .map_err(|error| ConfigError::new(&backup, DataError::Io, error))?;
                quarantine = Some(backup);
                moves
            }
            DictionaryEdit::Rebuild => Vec::new(),
        };
        // Removal destinations are in a newly created, empty directory.
        if quarantine.is_none() {
            for (_, target) in &moves {
                let error = match fs::symlink_metadata(target) {
                    Ok(_) => io::ErrorKind::AlreadyExists.into(),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => error,
                };
                return Err(ConfigError::new(target, DataError::Io, error).into());
            }
        }

        let cache = self.dictionary_cache();
        let mut applied_count = 0;
        let replaced = (|| {
            for (source, target) in &moves {
                rename_dictionary_file(source, target)?;
                applied_count += 1;
            }
            rename_dictionary_file(&dir.join(DataRoot::DICTIONARY_CACHE), &cache)
        })();
        if let Err(error) = replaced {
            let mut rollback_error = None;
            for (source, target) in moves[..applied_count].iter().rev() {
                if let Err(error) = rename_dictionary_file(target, source) {
                    rollback_error.get_or_insert(error);
                }
            }
            if let Some(failure) = rollback_error {
                return Err(DictionaryPublishError::Rollback(failure));
            }
            if let Some(backup) = quarantine {
                let _ = fs::remove_dir(backup);
            }
            return Err(error.into());
        }
        let manifest = rename_dictionary_file(
            &dir.join(DataRoot::DICTIONARY_MANIFEST),
            &self.dictionary_manifest(),
        );
        let cleanup = quarantine.map_or(Ok(()), |backup| {
            // Attempt every moved file, never recursively delete unrelated contents.
            let mut result = Ok(());
            for (_, target) in &moves {
                result = result.and(fs::remove_file(target));
            }
            result.and(fs::remove_dir(&backup)).map_err(|error| {
                DictionaryPublishError::Cleanup(ConfigError::new(&backup, DataError::Io, error))
            })
        });
        manifest
            .map_err(DictionaryPublishError::Manifest)
            .and(cleanup)
    }

    /// Replaces the engine image before publishing the settings manifest.
    pub fn write_dictionary_build(
        &mut self,
        image: &[u8],
        manifest: &[u8],
    ) -> Result<(), ConfigError> {
        let cache = self.dictionary_cache();
        files::write_atomic(&cache, image)
            .map_err(|error| ConfigError::new(&cache, DataError::Io, error))?;
        let document = self.dictionary_manifest();
        files::write_atomic(&document, manifest)
            .map_err(|error| ConfigError::new(&document, DataError::Io, error))
    }

    fn dictionary_source(&self, file: &str) -> Result<PathBuf, ConfigError> {
        self.root.dictionary_source_path(file).map_err(|_| {
            ConfigError::new(
                &self.root.dictionary_dir(),
                DataError::InvalidPath,
                "invalid dictionary source name",
            )
        })
    }

    pub(crate) fn reset_installed_runtime_config(&mut self) -> Result<(), ConfigError> {
        config_file::write(&self.desired_config_path(), &RuntimeConfig::default())
    }

    pub fn reset_engine_parameters(&mut self) -> Result<(), ConfigError> {
        config_file::write(&self.engine_parameters_path(), &EngineConfig::default())
    }

    pub fn write_ui_document<T>(&mut self, value: &T) -> Result<(), ConfigError>
    where
        T: Serialize + Validate<Context = ()>,
    {
        config_file::write(&self.root.ui_preferences_path(), value)
    }

    /// Publishes and selects an Octagram model, replacing the installed one.
    ///
    /// Only one model may be installed at a time, so any previously published
    /// model directory is removed after the new model becomes the referenced one.
    pub fn replace_octagram_model(
        &mut self,
        staged: StagedResource,
    ) -> Result<RuntimeConfig, ConfigError> {
        let resource_root = self.root.octagram_models_dir();
        std::fs::create_dir_all(&resource_root)
            .map_err(|error| ConfigError::new(&resource_root, DataError::Io, error))?;

        let mut config = config_file::read::<RuntimeConfig>(&self.root.desired_config_path())?
            .unwrap_or_default();
        let id = files::next_import_id(&resource_root, &[])
            .map_err(|error| ConfigError::new(&resource_root, error, "no available import id"))?;
        let target = resource_root.join(&id);
        std::fs::rename(&staged.directory, &target)
            .map_err(|error| ConfigError::new(&target, DataError::Io, error))?;

        config.octagram_model_id = Some(id.clone());
        config.octagram_model_enabled = true;
        if let Err(error) = config_file::write(&self.root.desired_config_path(), &config) {
            let _ = std::fs::remove_dir_all(&target);
            return Err(error);
        }

        // The config now references the new model, so older imported directories
        // are unreferenced. Deletion is best-effort because a running engine may
        // still hold the previous payload open.
        if let Ok(entries) = std::fs::read_dir(&resource_root) {
            for entry in entries.flatten() {
                let is_other_import = entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with("import-") && name != id);
                if is_other_import {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
        Ok(config)
    }

    /// Removes the installed Octagram model and clears its selection.
    pub fn remove_octagram_model(&mut self) -> Result<Option<RuntimeConfig>, ConfigError> {
        let models_dir = self.root.octagram_models_dir();
        let mut config = config_file::read::<RuntimeConfig>(&self.root.desired_config_path())?;
        let Some(id) = config
            .as_ref()
            .and_then(|config| config.octagram_model_id.clone())
        else {
            return Ok(config);
        };
        if !id.starts_with("import-") || !validate_identifier(&id) {
            return Err(ConfigError::new(
                &models_dir,
                DataError::InvalidIdentifier,
                "invalid imported octagram model id",
            ));
        }
        let target = models_dir.join(&id);
        if !target.is_dir() {
            return Err(ConfigError::new(
                &target,
                DataError::Io,
                io::Error::from(io::ErrorKind::NotFound),
            ));
        }

        let staging = staging_parent(self.root)
            .map_err(|error| ConfigError::new(self.root.path(), DataError::Io, error))?;
        std::fs::create_dir_all(&staging)
            .map_err(|error| ConfigError::new(&staging, DataError::Io, error))?;

        if let Some(config_ref) = config.as_mut() {
            config_ref.octagram_model_id = None;
            config_file::write(&self.root.desired_config_path(), config_ref)?;
        }

        // A removal that crashed between the rename and the delete leaves a
        // populated directory behind for a pid that is later reused, and the
        // rename then fails because the target is not empty. Take the next name.
        let quarantine = loop {
            let candidate = next_staging_directory(&staging, "remove");
            if candidate.exists() {
                continue;
            }
            match std::fs::rename(&target, &candidate) {
                Ok(()) => break candidate,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::AlreadyExists | io::ErrorKind::DirectoryNotEmpty
                    ) =>
                {
                    continue;
                }
                Err(error) => {
                    if let Some(config_mut) = config.as_mut() {
                        config_mut.octagram_model_id = Some(id.clone());
                        config_file::write(&self.root.desired_config_path(), config_mut)?;
                    }
                    return Err(ConfigError::new(&target, DataError::Io, error));
                }
            }
        };
        let _ = std::fs::remove_dir_all(&quarantine);
        Ok(config)
    }
}

fn rename_dictionary_file(source: &Path, target: &Path) -> Result<(), ConfigError> {
    fs::rename(source, target).map_err(|error| ConfigError::new(target, DataError::Io, error))
}

static NEXT_STAGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Serializes the writers that share this process. Cross-process exclusion is
/// the job of the per-endpoint process mutexes, not of this token.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Guards the one staging sweep a process performs, so the sweep costs a single
/// directory read per run instead of one per transaction.
static STAGING_SWEPT: std::sync::Once = std::sync::Once::new();

impl DataRoot {
    /// The only way to write this data root: holds the process writer lock for
    /// as long as the token lives.
    pub fn transaction(&self) -> DataTransaction<'_> {
        STAGING_SWEPT.call_once(|| self.sweep_stale_staging());
        let guard = WRITE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        DataTransaction {
            root: self,
            _guard: guard,
        }
    }

    pub fn stage_octagram_model(
        &self,
        mut source: impl Read,
        metadata: &impl Serialize,
    ) -> io::Result<StagedResource> {
        let staged = self.stage_resource()?;
        let mut payload = File::create_new(staged.payload_path())?;
        io::copy(&mut source, &mut payload)?;
        payload.sync_all()?;
        let bytes = serde_json::to_vec_pretty(metadata).map_err(io::Error::other)?;
        let mut document = File::create_new(staged.directory.join(DataRoot::RESOURCE_METADATA))?;
        document.write_all(&bytes)?;
        document.sync_all()?;
        Ok(staged)
    }

    /// Creates an unreferenced directory for a resource on the data root's volume.
    pub fn stage_resource(&self) -> io::Result<StagedResource> {
        let staging = staging_parent(self)?;
        std::fs::create_dir_all(&staging)?;
        loop {
            let directory = next_staging_directory(&staging, "stage");
            match std::fs::create_dir(&directory) {
                Ok(()) => return Ok(StagedResource { directory }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }

    /// Removes staging directories whose owning process is gone.
    ///
    /// [`StagedResource::drop`] is the only other cleanup, and a crash, a forced
    /// termination, or a power loss never reaches it. The sweep runs on the
    /// first transaction of a process and skips its own owner id, so a stage
    /// this process created earlier is left alone. A recycled owner id reads as
    /// live, which delays cleanup but never deletes an active stage.
    fn sweep_stale_staging(&self) {
        let Ok(staging) = staging_parent(self) else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(&staging) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(owner) = name.to_str().and_then(staging_owner) else {
                continue;
            };
            if owner != std::process::id() && !process_is_running(owner) {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
}

/// Names the next staging entry for this process. The owner id in the name is
/// what lets a later process tell whether the directory is still in use.
fn next_staging_directory(staging: &Path, kind: &str) -> PathBuf {
    staging.join(format!(
        "{kind}-{}-{}",
        std::process::id(),
        NEXT_STAGE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ))
}

fn staging_parent(root: &DataRoot) -> io::Result<PathBuf> {
    let identity = database_identity(root.path())?;
    let parent = identity
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let leaf = identity
        .file_name()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let digest = files::sha256_bytes(identity.as_os_str().as_encoded_bytes());
    Ok(parent.join(format!(
        ".yivacy-staging-{}-{digest}",
        leaf.to_string_lossy()
    )))
}

/// Reads the owning process from a `stage-<pid>-<serial>` or
/// `remove-<pid>-<serial>` staging entry, and rejects anything else so the
/// sweep only removes directories this module created.
fn staging_owner(name: &str) -> Option<u32> {
    let mut parts = name.split('-');
    let kind = parts.next()?;
    if kind != "stage" && kind != "remove" {
        return None;
    }
    let owner = parts.next()?.parse().ok()?;
    parts.next()?.parse::<u64>().ok()?;
    Some(owner)
}

#[cfg(windows)]
fn process_is_running(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    // SAFETY: OpenProcess only consults the process table, and the handle it
    // returns is closed here without ever being dereferenced.
    match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(handle) => {
            let _ = unsafe { CloseHandle(handle) };
            true
        }
        // A process the sweep may not open still exists; only an unused id is gone.
        Err(error) => (error.code().0 as u32) & 0xffff != ERROR_INVALID_PARAMETER.0,
    }
}

#[cfg(not(windows))]
fn process_is_running(_pid: u32) -> bool {
    // Windows is the only place a stage is written, so an unknown owner is
    // treated as live here rather than risking an in-flight import.
    true
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(data_transaction);
}
