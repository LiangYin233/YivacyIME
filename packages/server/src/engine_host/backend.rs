//! One live engine, as the managed state a front end owns.
//!
//! [`Backend`] is the engine as a stateful value: [`Backend::open_with_lease`] builds it,
//! [`Backend::handle`] is the only mutating entry, [`Backend::status`] is the
//! only read, and [`Backend::shutdown`] is the only teardown. There is no
//! registry and no ambient lookup: exactly one front end owns exactly one value
//! on exactly one thread, and reconfiguring the engine means replacing that
//! value on the host thread.
//!
//! Nothing here performs transport I/O, spawns a thread, or calls a platform API, so
//! the whole composition is testable without a transport.

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use yivacy_engine::{
    load_dictionary_pack, ConfigKeyMapping, Engine, ErrorCode, ExtensionResources, LearningStore,
    MemoryDictionary, OctagramModel, UserDictionaryClearScope, UserDictionaryLayer, YivacyError,
};
use yivacy_ipc::engine::{
    error_code, EngineRequest, EngineResponse, EngineStatus, ErrorResponse, KeyRouteRequest,
    StatusResponse, UserDataExportRequest, UserDictionaryEntry, UserDictionaryPageResponse,
};

use super::host::{ConnectionId, EngineHost};
use yivacy_host::{DataRoot, DataTransaction, ExtensionConfig};

/// Everything a backend needs before it can answer a request.
#[derive(Clone)]
pub struct BackendOptions {
    /// Verified pack explicitly selected for this server; replaces all other dictionaries.
    pub pack: Option<PathBuf>,
    /// User data root selected and supplied by the host.
    #[cfg(test)]
    pub data_dir: PathBuf,
    /// Installed dictionary ids to load.
    pub dictionary_ids: Vec<String>,
    /// Optional Octagram `.gram` model used for multi-word candidate reranking.
    pub octagram_model_id: Option<String>,
    pub parameters: Arc<yivacy_engine::EngineParameters>,
    /// Validated expert mappings loaded from the user runtime JSON.
    pub key_mappings: Vec<ConfigKeyMapping>,
    /// Persisted options for candidate extensions.
    pub extensions: ExtensionConfig,
    /// Immutable extension data shared by the engine's sessions.
    pub extension_resources: Arc<ExtensionResources>,
    /// Git commit embedded when the engine server was built.
    pub engine_commit: String,
}

impl Default for BackendOptions {
    fn default() -> Self {
        Self {
            pack: None,
            #[cfg(test)]
            data_dir: PathBuf::new(),
            dictionary_ids: Vec::new(),
            octagram_model_id: None,
            parameters: Arc::new(yivacy_engine::EngineParameters::default()),
            key_mappings: Vec::new(),
            extensions: ExtensionConfig::default(),
            extension_resources: Arc::new(ExtensionResources::default()),
            engine_commit: env!("YIVACY_ENGINE_COMMIT").to_owned(),
        }
    }
}

#[cfg(test)]
impl BackendOptions {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            ..Self::default()
        }
    }
}

/// Why a backend could not be opened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendError {
    /// The data directory argument could not be resolved in the test entrance.
    #[cfg(test)]
    DataRoot,
    /// The data directory layout could not be created.
    #[cfg(test)]
    DataLayout,
    /// A dictionary could not be verified and loaded; carries the stable code.
    Dictionary(u32),
    /// An Octagram model could not be verified and loaded.
    Octagram(u32),
    /// Algorithm settings could not be accepted by the engine.
    EngineConfiguration(u32),
    #[cfg(test)]
    DatabaseOwner,
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(test)]
            Self::DataRoot => write!(f, "the data directory is not usable"),
            #[cfg(test)]
            Self::DataLayout => write!(f, "the data directory layout could not be created"),
            Self::Dictionary(code) => write!(f, "dictionary load failed ({code})"),
            Self::Octagram(code) => write!(f, "Octagram model load failed ({code})"),
            Self::EngineConfiguration(code) => write!(f, "engine configuration failed ({code})"),
            #[cfg(test)]
            Self::DatabaseOwner => write!(
                f,
                "the learning database is already owned or cannot be locked"
            ),
        }
    }
}

impl std::error::Error for BackendError {}

/// One live engine: the state a front end owns for the life of its process.
///
/// A `Backend` is single-threaded state. A front end owns it wherever it runs
/// the request loop, exactly as the internal host requires.
pub struct Backend {
    host: EngineHost,
    learning: Option<Arc<LearningStore>>,
    learning_enabled: bool,
    database_owner: yivacy_host::DatabaseOwner,
}

impl Backend {
    pub(crate) fn has_pending_text(&self, connection: ConnectionId) -> bool {
        self.host.has_pending_text(connection)
    }
    pub(crate) fn refresh_owner(
        &self,
        connection: ConnectionId,
    ) -> Result<ConnectionId, EngineResponse> {
        self.host.refresh_owner(connection)
    }
    pub(crate) fn query_owner(
        &self,
        process_id: u32,
        client_id: &str,
    ) -> Result<ConnectionId, EngineResponse> {
        self.host.query_owner(process_id, client_id)
    }
    pub(crate) fn key_requires_candidates(
        &self,
        connection: ConnectionId,
        route: &KeyRouteRequest,
    ) -> bool {
        self.host.key_requires_candidates(connection, route)
    }
    pub(crate) fn prepare_query(
        &mut self,
        owner: ConnectionId,
        cancellation: Arc<AtomicBool>,
    ) -> Result<yivacy_engine::CandidateQuery, EngineResponse> {
        self.host.prepare_query(owner, cancellation)
    }

    pub(crate) fn finish_query(
        &mut self,
        owner: ConnectionId,
        result: Result<Option<yivacy_engine::CandidateQueryResult>, YivacyError>,
    ) -> EngineResponse {
        self.host.finish_query(owner, result)
    }

    /// Builds the state from validated options.
    ///
    /// The dictionary (a verified `.yvp` pack or the configured dictionary ids)
    /// and the learning store are resolved here and never change afterwards.
    #[cfg(test)]
    pub fn open(options: BackendOptions) -> Result<Self, BackendError> {
        let root = DataRoot::from_path(&options.data_dir).map_err(|_| BackendError::DataRoot)?;
        let database_owner = yivacy_host::DatabaseOwner::acquire(&root.user_db())
            .map_err(|_| BackendError::DatabaseOwner)?
            .ok_or(BackendError::DatabaseOwner)?;
        let transaction = root.transaction().map_err(|_| BackendError::DataLayout)?;
        transaction
            .ensure_layout()
            .map_err(|_| BackendError::DataLayout)?;
        Self::open_with_lease(options, database_owner, &transaction)
    }

    /// Opens with the database lease and data transaction already acquired by
    /// the process startup path. The caller keeps the transaction alive until
    /// all configured resources have been opened, then releases it before
    /// serving requests.
    pub(crate) fn open_with_lease(
        options: BackendOptions,
        database_owner: yivacy_host::DatabaseOwner,
        transaction: &DataTransaction<'_>,
    ) -> Result<Self, BackendError> {
        let dictionary = load_dictionary(&options, transaction)?;
        let octagram_model = load_octagram_model(&options, transaction)?;
        // The state keeps its own handle on the sink, so teardown can drain it.
        let learning = open_learning(transaction, &options.parameters);
        let engine = build_engine(&options, dictionary, octagram_model, learning.as_ref())
            .map_err(|failure| BackendError::EngineConfiguration(failure.code().as_u32()))?;
        let pack_id = loaded_pack_id(&options);
        let host = EngineHost::new(engine, pack_id, &options.engine_commit)
            .with_key_mappings(options.key_mappings.clone());
        Ok(Self {
            host,
            learning,
            learning_enabled: options.parameters.learning.enabled,
            database_owner,
        })
    }

    /// Applies one validated request and produces exactly one response.
    ///
    /// This is the only way to change the state.
    #[cfg(test)]
    pub fn handle(&mut self, connection: ConnectionId, request: EngineRequest) -> EngineResponse {
        self.handle_request(connection, std::process::id(), request)
    }

    /// Handles requests on a connection with its transport-supplied process ID.
    pub fn handle_request(
        &mut self,
        connection: ConnectionId,
        process_id: u32,
        request: EngineRequest,
    ) -> EngineResponse {
        // This is the sole production entry to the private host, so it gates
        // both host requests and the settings requests handled below.
        if let EngineRequest::Probe { client_id } = &request {
            return if self.host.has_client_id(process_id, client_id) {
                EngineResponse::Ack
            } else {
                failure(error_code::HELLO_REQUIRED)
            };
        }
        if !matches!(request, EngineRequest::Hello(_)) && !self.host.has_client(connection) {
            return failure(error_code::HELLO_REQUIRED);
        }
        match request {
            EngineRequest::Status => EngineResponse::Status(StatusResponse {
                status: self.status(),
            }),
            EngineRequest::UserDictionaryPage(page) => {
                self.user_dictionary_page(page.layer, page.offset, page.page_size)
            }
            EngineRequest::UserDictionaryDelete(delete) => {
                let layer = match delete.layer {
                    yivacy_ipc::engine::UserDictionaryLayer::Frequency => {
                        UserDictionaryLayer::Frequency
                    }
                    yivacy_ipc::engine::UserDictionaryLayer::Permanent => {
                        UserDictionaryLayer::Permanent
                    }
                };
                match self
                    .learning
                    .as_ref()
                    .map(|store| store.delete_dictionary_entry(layer, delete.code, delete.text))
                {
                    Some(Ok(())) => EngineResponse::Ack,
                    Some(Err(error)) => failure(error.code().as_u32()),
                    None => failure(error_code::INTERNAL),
                }
            }
            EngineRequest::UserDictionaryClear(clear) => {
                let scope = match clear.scope {
                    yivacy_ipc::engine::UserDictionaryClearScope::Frequency => {
                        UserDictionaryClearScope::Frequency
                    }
                    yivacy_ipc::engine::UserDictionaryClearScope::Permanent => {
                        UserDictionaryClearScope::Permanent
                    }
                    yivacy_ipc::engine::UserDictionaryClearScope::All => {
                        UserDictionaryClearScope::All
                    }
                };
                match self
                    .learning
                    .as_ref()
                    .map(|store| store.clear_dictionary(scope))
                {
                    Some(Ok(())) => EngineResponse::Ack,
                    Some(Err(error)) => failure(error.code().as_u32()),
                    None => failure(error_code::INTERNAL),
                }
            }
            EngineRequest::UserDataExport(export) => self.export_user_data(export),
            EngineRequest::UserDataMerge(_) => failure(error_code::MAINTENANCE_BUSY),
            other => self
                .host
                .handle_with_refresh_cancellation(connection, process_id, other, None),
        }
    }

    fn user_dictionary_page(
        &self,
        layer: yivacy_ipc::engine::UserDictionaryLayer,
        offset: u64,
        page_size: u8,
    ) -> EngineResponse {
        let engine_layer = match layer {
            yivacy_ipc::engine::UserDictionaryLayer::Frequency => UserDictionaryLayer::Frequency,
            yivacy_ipc::engine::UserDictionaryLayer::Permanent => UserDictionaryLayer::Permanent,
        };
        match self
            .learning
            .as_ref()
            .map(|store| store.dictionary_page(engine_layer, offset, page_size))
        {
            Some(Ok(page)) => EngineResponse::UserDictionaryPage(UserDictionaryPageResponse {
                layer,
                offset,
                total_count: page.total_count,
                entries: page
                    .entries
                    .into_iter()
                    .map(|entry| UserDictionaryEntry {
                        code: entry.code,
                        text: entry.text,
                        frequency: entry.frequency,
                    })
                    .collect(),
            }),
            Some(Err(error)) => failure(error.code().as_u32()),
            None => failure(error_code::INTERNAL),
        }
    }

    fn export_user_data(&self, request: UserDataExportRequest) -> EngineResponse {
        let Some(learning) = self.learning.as_ref() else {
            return failure(error_code::INTERNAL);
        };
        let bytes = match learning.export_json() {
            Ok(bytes) => bytes,
            Err(error) => return failure(error.code().as_u32()),
        };
        match yivacy_host::files::write_atomic(std::path::Path::new(&request.path), &bytes) {
            Ok(()) => EngineResponse::Ack,
            Err(_) => failure(error_code::INTERNAL),
        }
    }

    pub(crate) fn prepare_merge(
        &self,
        connection: ConnectionId,
        request: &yivacy_ipc::engine::UserDataMergeRequest,
    ) -> Result<Arc<LearningStore>, EngineResponse> {
        if !self.host.has_client(connection) {
            return Err(failure(error_code::HELLO_REQUIRED));
        }
        if !std::path::Path::new(&request.database_path).is_absolute()
            || !std::path::Path::new(&request.input_path).is_absolute()
            || yivacy_host::database_identity(std::path::Path::new(&request.database_path))
                .ok()
                .as_deref()
                != Some(self.database_owner.identity())
        {
            return Err(failure(error_code::INVALID_INPUT));
        }
        self.learning
            .clone()
            .ok_or_else(|| failure(error_code::INTERNAL))
    }

    /// Releases sessions owned by a disconnected Named Pipe client.
    pub fn disconnect(&mut self, connection: ConnectionId) {
        self.host.disconnect(connection);
    }

    /// Reports engine identity and health without exposing user text.
    ///
    /// This is the only way to read the state: it already carries the pack,
    /// dictionary size, session count and clients, so a front end never
    /// needs a second set of accessors that could drift from it.
    pub fn status(&self) -> EngineStatus {
        let mut status = self.host.status();
        if self.learning_enabled {
            if let Some(learning) = &self.learning {
                status.learning_available = learning.is_available();
                let stats = learning.stats();
                status.learning_accepted = stats.accepted;
                status.learning_persisted = stats.persisted;
                status.learning_pending = stats.pending;
            }
        }
        status
    }

    /// Releases the state, drains the learning queue, and reports what closed.
    ///
    /// Teardown consumes the value, so "handled a request after shutdown" cannot
    /// be expressed at all: the compiler rejects it, instead of the engine
    /// answering with an error about state it no longer owns.
    pub fn shutdown(self) -> EngineShutdown {
        let sessions_closed = self.host.session_count();
        let learning = match &self.learning {
            None => LearningDrain::NotAttached,
            Some(sink) => match sink.flush() {
                Ok(()) => LearningDrain::Drained,
                Err(failure) => LearningDrain::Failed(failure.code().as_u32()),
            },
        };
        EngineShutdown {
            sessions_closed,
            learning,
        }
    }
}

fn build_engine(
    options: &BackendOptions,
    dictionary: MemoryDictionary,
    octagram_model: Option<OctagramModel>,
    learning: Option<&Arc<LearningStore>>,
) -> Result<Engine, YivacyError> {
    let mut engine = Engine::from_parameters(dictionary, (*options.parameters).clone())?;
    engine = engine
        .with_extension_resources(Arc::clone(&options.extension_resources), options.extensions);
    if let Some(model) = octagram_model {
        engine = engine.with_octagram_model(Arc::new(model));
    }
    if options.parameters.learning.enabled {
        if let Some(sink) = learning {
            engine = engine.with_learning_sink(Arc::clone(sink));
        }
    }
    Ok(engine)
}

fn failure(code: u32) -> EngineResponse {
    EngineResponse::Error(ErrorResponse { code })
}

/// How the learning queue was left by [`Backend::shutdown`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LearningDrain {
    /// No learning store was attached, so there was nothing to drain.
    NotAttached,
    /// The queue drained into the store.
    Drained,
    /// The queue could not be drained; carries the stable error code.
    Failed(u32),
}

/// What one [`Backend::shutdown`] released.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EngineShutdown {
    /// Live sessions that were dropped with the state.
    pub sessions_closed: usize,
    /// How the learning queue was left.
    pub learning: LearningDrain,
}

/// Loads the selected pack or the configured installed dictionaries.
///
/// An explicitly selected pack replaces all other dictionaries. The packaged
/// data directory is the only source for configured dictionary ids; an empty
/// dictionary is valid when no ids are enabled.
fn load_dictionary(
    options: &BackendOptions,
    root: &DataRoot,
) -> Result<MemoryDictionary, BackendError> {
    if let Some(path) = &options.pack {
        return load_dictionary_pack(path).map_err(dictionary_error);
    }
    let load_installed = |id: &str| {
        let path = root
            .dictionary_pack(id)
            .map_err(|_| BackendError::Dictionary(ErrorCode::InvalidInput.as_u32()))?;
        load_dictionary_pack(&path).map_err(dictionary_error)
    };
    match options.dictionary_ids.as_slice() {
        [] => Ok(MemoryDictionary::new([])),
        [id] => load_installed(id),
        ids => {
            let mut entries = Vec::new();
            for id in ids {
                let dictionary = load_installed(id)?;
                entries.extend(dictionary.entries().map(|entry| entry.to_owned()));
            }
            Ok(MemoryDictionary::new(entries))
        }
    }
}

fn loaded_pack_id(options: &BackendOptions) -> Option<String> {
    options
        .pack
        .as_ref()
        .and_then(|path| path.file_stem())
        .map(|stem| stem.to_string_lossy().into_owned())
        .or_else(|| (options.dictionary_ids.len() == 1).then(|| options.dictionary_ids[0].clone()))
}

fn dictionary_error(failure: YivacyError) -> BackendError {
    BackendError::Dictionary(failure.code().as_u32())
}

fn load_octagram_model(
    options: &BackendOptions,
    root: &DataRoot,
) -> Result<Option<OctagramModel>, BackendError> {
    let Some(model_id) = &options.octagram_model_id else {
        return Ok(None);
    };
    let path = root
        .octagram_model(model_id)
        .map_err(|_| BackendError::Octagram(ErrorCode::InvalidInput.as_u32()))?;
    OctagramModel::open(path)
        .map(Some)
        .map_err(|failure| BackendError::Octagram(failure.code().as_u32()))
}

/// Opens the asynchronous learning store, or `None` when it is unavailable.
///
/// A backend that cannot open its learning store still serves input; learning
/// is additive and must never keep the algorithm from starting.
fn open_learning(
    root: &DataRoot,
    parameters: &yivacy_engine::EngineParameters,
) -> Option<Arc<LearningStore>> {
    let store =
        LearningStore::open_with_parameters(root.user_db(), parameters.learning.clone()).ok()?;
    Some(Arc::new(store))
}
