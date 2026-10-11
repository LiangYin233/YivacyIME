//! Composition of one live backend: the state a front end serves.
//!
//! [`Backend`] turns validated options into the algorithm state a host needs:
//! it resolves the data root, loads the dictionary (a verified `.yvp` pack, the
//! built-in entries, or both), opens the asynchronous learning store, and hands
//! the resulting engine to the single-threaded [`EngineHost`].
//!
//! Nothing here opens a socket, spawns a thread, or calls a platform API, so
//! the whole composition is testable without a transport.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use yivacy_data::DataRoot;
use yivacy_dict::{built_in_entries, MemoryDictionary};
use yivacy_ipc::engine::{EngineRequest, EngineResponse, EngineStatus};
use yivacy_runtime::Engine;
use yivacy_types::{ErrorCode, YivacyError};
use yivacy_user::{LearningSinkAdapter, LearningStore};

use crate::host::{ConnectionId, EngineHost};

/// Profile the backend serves when the caller does not name one.
const DEFAULT_PROFILE: &str = "pinyin";

/// Everything a backend needs before it can answer a request.
#[derive(Clone, Debug)]
pub struct BackendOptions {
    /// Input profile this backend serves.
    pub profile_id: String,
    /// Verified pack to load; `None` keeps the built-in exact-code entries.
    pub pack: Option<PathBuf>,
    /// User data root; `None` uses the current user's default location.
    pub data_dir: Option<PathBuf>,
    /// Installed dictionary ids to load on top of the built-in entries.
    pub dictionary_ids: Vec<String>,
    /// Generation of the settings runtime configuration this backend serves.
    pub config_generation: u64,
    /// Build string this backend reports over the engine protocol.
    pub engine_build: String,
}

impl Default for BackendOptions {
    fn default() -> Self {
        Self {
            profile_id: DEFAULT_PROFILE.to_owned(),
            pack: None,
            data_dir: None,
            dictionary_ids: Vec::new(),
            config_generation: 0,
            engine_build: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }
}

/// Why a backend could not be opened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendError {
    /// The data directory argument could not be resolved.
    DataRoot,
    /// The data directory layout could not be created.
    DataLayout,
    /// A dictionary could not be verified and loaded; carries the stable code.
    Dictionary(u32),
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DataRoot => write!(f, "the data directory is not usable"),
            Self::DataLayout => write!(f, "the data directory layout could not be created"),
            Self::Dictionary(code) => write!(f, "dictionary load failed ({code})"),
        }
    }
}

impl std::error::Error for BackendError {}

/// One live backend: the session host plus the identity it reports.
///
/// A `Backend` is single-threaded state. A front end owns it wherever it runs
/// the request loop, exactly as [`EngineHost`] requires.
pub struct Backend {
    host: EngineHost,
    profile_id: String,
    pack_id: Option<String>,
    config_generation: u64,
    dictionary_size: usize,
}

impl Backend {
    /// Loads the dictionary and returns a backend ready to answer requests.
    pub fn open(options: BackendOptions) -> Result<Self, BackendError> {
        let root = match options.data_dir.as_ref() {
            Some(path) => DataRoot::from_path(path).map_err(|_| BackendError::DataRoot)?,
            None => DataRoot::default_for_current_user(),
        };
        root.ensure_layout().map_err(|_| BackendError::DataLayout)?;
        let dictionary = load_dictionary(&options, &root)?;
        let mut engine = Engine::with_dictionary(dictionary);
        let dictionary_size = engine.dictionary_size();
        if let Some(sink) = open_learning(&root, &options.profile_id) {
            engine = engine.with_learning_sink(sink);
        }
        let pack_id = options.pack.as_ref().and_then(|path| {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        });
        let host = EngineHost::new(
            engine,
            options.profile_id.clone(),
            pack_id.clone(),
            options.engine_build,
        );
        Ok(Self {
            host,
            profile_id: options.profile_id,
            pack_id,
            config_generation: options.config_generation,
            dictionary_size,
        })
    }

    /// Applies one validated request and produces exactly one response.
    pub fn handle(&mut self, connection: ConnectionId, request: EngineRequest) -> EngineResponse {
        self.host.handle(connection, request)
    }

    /// Reports backend identity and health without exposing user text.
    pub fn status(&self) -> EngineStatus {
        self.host.status()
    }

    /// Profile this backend serves.
    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }

    /// Stem of the pack the dictionary came from, if it came from one.
    pub fn pack_id(&self) -> Option<&str> {
        self.pack_id.as_deref()
    }

    /// Settings generation this backend was started for.
    pub fn config_generation(&self) -> u64 {
        self.config_generation
    }

    /// Number of loaded dictionary entries.
    pub fn dictionary_size(&self) -> usize {
        self.dictionary_size
    }

    /// Number of live sessions, reported by [`EngineRequest::Status`].
    pub fn session_count(&self) -> usize {
        self.host.session_count()
    }
}

/// Loads the built-in entries plus every requested installed dictionary.
///
/// A named pack replaces the built-in entries entirely: the caller asked for
/// exactly that dictionary, and the pack already carries its own profile.
fn load_dictionary(
    options: &BackendOptions,
    root: &DataRoot,
) -> Result<MemoryDictionary, BackendError> {
    if let Some(path) = &options.pack {
        return yivacy_pack::load_file_for_profile(&options.profile_id, path)
            .map_err(dictionary_error);
    }
    let mut entries = built_in_entries().entries().cloned().collect::<Vec<_>>();
    for id in &options.dictionary_ids {
        let path = root
            .dictionary_pack(id)
            .map_err(|_| BackendError::Dictionary(ErrorCode::InvalidInput.as_u32()))?;
        let dictionary = yivacy_pack::load_file_for_profile(&options.profile_id, &path)
            .map_err(dictionary_error)?;
        entries.extend(dictionary.entries().cloned());
    }
    Ok(MemoryDictionary::new(entries))
}

fn dictionary_error(failure: YivacyError) -> BackendError {
    BackendError::Dictionary(failure.code().as_u32())
}

/// Opens the asynchronous learning store, or `None` when it is unavailable.
///
/// A backend that cannot open its learning store still serves input; learning
/// is additive and must never keep the algorithm from starting.
fn open_learning(root: &DataRoot, profile_id: &str) -> Option<Arc<LearningSinkAdapter>> {
    let path = root.profile_db(profile_id).ok()?;
    let store = LearningStore::open(path).ok()?;
    Some(LearningSinkAdapter::new(store))
}

#[cfg(test)]
mod tests;
