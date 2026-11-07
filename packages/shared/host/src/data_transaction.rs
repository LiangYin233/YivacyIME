//! Transactions for persistent state in a product data root.

use crate::{
    config_file, database_identity, files, ConfigError, DataError, DataRoot, EngineParameters,
    RuntimeConfig, MAX_DICTIONARY_IDS,
};
use garde::Validate;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    ops::Deref,
    path::PathBuf,
    sync::{Mutex, MutexGuard},
};
use yivacy_ipc::validate_identifier;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceKind {
    Dictionary,
    Octagram,
}

impl ResourceKind {
    fn directory(self, root: &DataRoot) -> PathBuf {
        match self {
            Self::Dictionary => root.dictionaries_dir(),
            Self::Octagram => root.octagram_models_dir(),
        }
    }

    fn payload_name(self) -> &'static str {
        match self {
            Self::Dictionary => "pack.yvp",
            Self::Octagram => "model.gram",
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

    pub fn read_or_create_engine_parameters(&mut self) -> Result<EngineParameters, ConfigError> {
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
        update: impl FnOnce(&mut EngineParameters) -> Result<(), E>,
    ) -> Result<EngineParameters, E>
    where
        E: From<ConfigError>,
    {
        let mut parameters = self.read_engine_parameters()?.unwrap_or_default();
        update(&mut parameters)?;
        config_file::write(&self.root.engine_parameters_path(), &parameters)?;
        Ok(parameters)
    }

    pub(crate) fn reset_installed_runtime_config(&mut self) -> Result<(), ConfigError> {
        config_file::write(
            &self.desired_config_path(),
            &crate::installed_runtime_config(),
        )
    }

    pub fn reset_engine_parameters(&mut self) -> Result<(), ConfigError> {
        config_file::write(&self.engine_parameters_path(), &EngineParameters::default())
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
            .map(|config| match staged.kind {
                ResourceKind::Dictionary => config.dictionary_ids.as_slice(),
                ResourceKind::Octagram => config.octagram_model_id.as_slice(),
            })
            .unwrap_or(&[]);
        if enable && staged.kind == ResourceKind::Dictionary && reserved.len() >= MAX_DICTIONARY_IDS
        {
            return Err(ConfigError::new(
                &self.root.desired_config_path(),
                DataError::DictionaryLimit,
                "dictionary limit reached",
            ));
        }
        let id = files::next_import_id(&resource_root, reserved, u64::MAX)
            .map_err(|error| ConfigError::new(&resource_root, error, "no available import id"))?;
        let mut config = enable.then(|| stored_config.unwrap_or_default());
        let target = resource_root.join(&id);
        std::fs::rename(&staged.directory, &target)
            .map_err(|error| ConfigError::new(&target, DataError::Io, error))?;

        if let Some(config) = config.as_mut() {
            match staged.kind {
                ResourceKind::Dictionary => config.dictionary_ids.push(id.clone()),
                ResourceKind::Octagram => config.octagram_model_id = Some(id.clone()),
            }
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
        let changed = match (kind, config.as_mut()) {
            (ResourceKind::Dictionary, Some(config)) => {
                let previous = config.dictionary_ids.len();
                config.dictionary_ids.retain(|current| current != id);
                previous != config.dictionary_ids.len()
            }
            (ResourceKind::Octagram, Some(config)) => {
                let changed = config.octagram_model_id.as_deref() == Some(id);
                if changed {
                    config.octagram_model_id = None;
                }
                changed
            }
            (_, None) => false,
        };
        if changed {
            config_file::write(
                &self.root.desired_config_path(),
                config.as_ref().expect("changed config exists"),
            )?;
        }

        let quarantine = staging.join(format!(
            "remove-{}-{}",
            std::process::id(),
            NEXT_STAGE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        if let Err(error) = std::fs::rename(&target, &quarantine) {
            if changed {
                if let Some(previous) = previous_config.as_ref() {
                    config_file::write(&self.root.desired_config_path(), previous)?;
                }
            }
            return Err(ConfigError::new(&target, DataError::Io, error));
        }
        let _ = std::fs::remove_dir_all(&quarantine);
        Ok(config)
    }
}

static NEXT_STAGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Serializes the writers that share this process. Cross-process exclusion is
/// the job of the per-endpoint process mutexes, not of this token.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

impl DataRoot {
    /// The only way to write this data root: holds the process writer lock for
    /// as long as the token lives.
    pub fn transaction(&self) -> DataTransaction<'_> {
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
        let mut document = File::create_new(staged.directory.join("metadata.json"))?;
        document.write_all(&bytes)?;
        document.sync_all()?;
        Ok(staged)
    }

    fn create_staged_resource(&self, kind: ResourceKind) -> io::Result<StagedResource> {
        let staging = staging_parent(self)?;
        std::fs::create_dir_all(&staging)?;
        loop {
            let directory = staging.join(format!(
                "stage-{}-{}",
                std::process::id(),
                NEXT_STAGE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            match std::fs::create_dir(&directory) {
                Ok(()) => return Ok(StagedResource { directory, kind }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

fn staging_parent(root: &DataRoot) -> io::Result<PathBuf> {
    let identity = database_identity(root.path())?;
    let parent = identity
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let leaf = identity
        .file_name()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let digest = Sha256::digest(identity.as_os_str().as_encoded_bytes());
    Ok(parent.join(format!(
        ".yivacy-staging-{}-{digest:x}",
        leaf.to_string_lossy()
    )))
}
