//! Transactions for persistent state in a product data root.

use crate::{
    config_file, database_identity, files, ConfigError, DataError, DataRoot, EngineConfig,
    RuntimeConfig,
};
use garde::Validate;
use serde::Serialize;
use std::{
    fs::File,
    io::{self, Read, Write},
    ops::Deref,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};
use yivacy_ipc::validate_identifier;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceKind {
    Octagram,
}

impl ResourceKind {
    fn directory(self, root: &DataRoot) -> PathBuf {
        match self {
            Self::Octagram => root.octagram_models_dir(),
        }
    }

    fn payload_name(self) -> &'static str {
        match self {
            Self::Octagram => DataRoot::OCTAGRAM_PAYLOAD,
        }
    }

    /// The ids this kind's configuration field already references.
    fn reserved_ids(self, config: &RuntimeConfig) -> &[String] {
        match self {
            Self::Octagram => config.octagram_model_id.as_slice(),
        }
    }

    /// Adds `id` to this kind's configuration field.
    fn select(self, config: &mut RuntimeConfig, id: &str) {
        match self {
            Self::Octagram => config.octagram_model_id = Some(id.to_owned()),
        }
    }

    /// Removes `id` from this kind's configuration field and reports whether
    /// the configuration changed.
    fn deselect(self, config: &mut RuntimeConfig, id: &str) -> bool {
        match self {
            Self::Octagram => {
                let changed = config.octagram_model_id.as_deref() == Some(id);
                if changed {
                    config.octagram_model_id = None;
                }
                changed
            }
        }
    }
}

/// A private resource directory staged on the same volume as its data root.
/// Dropping an unpublished stage removes only this directory.
#[derive(Debug)]
pub struct StagedResource {
    directory: PathBuf,
    kind: ResourceKind,
}

impl StagedResource {
    pub fn payload_path(&self) -> PathBuf {
        self.directory.join(self.kind.payload_name())
    }
}

impl Drop for StagedResource {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PublishedResource {
    pub id: String,
    /// Present when publication also changed the active runtime configuration.
    pub config: Option<RuntimeConfig>,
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

    /// Writes one flat `*.dict.yaml` source, replacing any previous content.
    pub fn write_dictionary_source(
        &mut self,
        file: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, ConfigError> {
        let path = self.dictionary_source(file)?;
        files::write_atomic(&path, bytes)
            .map_err(|error| ConfigError::new(&path, DataError::Io, error))?;
        Ok(path)
    }

    pub fn remove_dictionary_source(&mut self, file: &str) -> Result<(), ConfigError> {
        let path = self.dictionary_source(file)?;
        std::fs::remove_file(&path).map_err(|error| ConfigError::new(&path, DataError::Io, error))
    }

    /// Publishes a compiled image before its manifest so a partially written
    /// build never pairs a new image with a stale manifest.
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

    /// Reserves IDs referenced by a readable configuration under the lock.
    /// A disabled import can publish independently of a malformed config.
    pub fn publish_resource(
        &mut self,
        staged: StagedResource,
        enable: bool,
    ) -> Result<PublishedResource, ConfigError> {
        let resource_root = staged.kind.directory(self.root);
        std::fs::create_dir_all(&resource_root)
            .map_err(|error| ConfigError::new(&resource_root, DataError::Io, error))?;

        let stored_config =
            match config_file::read::<RuntimeConfig>(&self.root.desired_config_path()) {
                Ok(config) => config,
                Err(error)
                    if !enable
                        && matches!(error.kind, DataError::Parse | DataError::InvalidConfig) =>
                {
                    None
                }
                Err(error) => return Err(error),
            };
        let reserved = stored_config
            .as_ref()
            .map(|config| staged.kind.reserved_ids(config))
            .unwrap_or(&[]);
        let id = files::next_import_id(&resource_root, reserved, u64::MAX)
            .map_err(|error| ConfigError::new(&resource_root, error, "no available import id"))?;
        let mut config = enable.then(|| stored_config.unwrap_or_default());
        let target = resource_root.join(&id);
        std::fs::rename(&staged.directory, &target)
            .map_err(|error| ConfigError::new(&target, DataError::Io, error))?;

        if let Some(config) = config.as_mut() {
            staged.kind.select(config, &id);
            if let Err(error) = config_file::write(&self.root.desired_config_path(), config) {
                let _ = std::fs::remove_dir_all(&target);
                return Err(error);
            }
        }
        Ok(PublishedResource { id, config })
    }

    pub fn remove_resource(
        &mut self,
        kind: ResourceKind,
        id: &str,
    ) -> Result<Option<RuntimeConfig>, ConfigError> {
        if !id.starts_with("import-") || !validate_identifier(id) {
            return Err(ConfigError::new(
                &kind.directory(self.root),
                DataError::InvalidIdentifier,
                "invalid imported resource id",
            ));
        }
        let target = kind.directory(self.root).join(id);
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

        let mut config = config_file::read::<RuntimeConfig>(&self.root.desired_config_path())?;
        let previous_config = config.clone();
        let changed = config
            .as_mut()
            .is_some_and(|config| kind.deselect(config, id));
        if changed {
            config_file::write(
                &self.root.desired_config_path(),
                config.as_ref().expect("changed config exists"),
            )?;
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
                    if changed {
                        let previous = previous_config.as_ref().expect("changed config exists");
                        config_file::write(&self.root.desired_config_path(), previous)?;
                    }
                    return Err(ConfigError::new(&target, DataError::Io, error));
                }
            }
        };
        let _ = std::fs::remove_dir_all(&quarantine);
        Ok(config)
    }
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

    pub fn stage_resource(
        &self,
        kind: ResourceKind,
        mut source: impl Read,
        metadata: &impl Serialize,
    ) -> io::Result<StagedResource> {
        let staged = self.create_staged_resource(kind)?;
        let mut payload = File::create_new(staged.payload_path())?;
        io::copy(&mut source, &mut payload)?;
        payload.sync_all()?;
        let bytes = serde_json::to_vec_pretty(metadata).map_err(io::Error::other)?;
        let mut document = File::create_new(staged.directory.join(DataRoot::RESOURCE_METADATA))?;
        document.write_all(&bytes)?;
        document.sync_all()?;
        Ok(staged)
    }

    fn create_staged_resource(&self, kind: ResourceKind) -> io::Result<StagedResource> {
        let staging = staging_parent(self)?;
        std::fs::create_dir_all(&staging)?;
        loop {
            let directory = next_staging_directory(&staging, "stage");
            match std::fs::create_dir(&directory) {
                Ok(()) => return Ok(StagedResource { directory, kind }),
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
