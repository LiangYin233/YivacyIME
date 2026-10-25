//! One live engine, as the managed state a front end owns.
//!
//! [`Backend`] is the engine as a stateful value: [`Backend::open`] builds it,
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
    built_in_entries, load_dictionary_pack, ConfigKeyMapping, Engine, EngineConfig, ErrorCode,
    LearningSinkAdapter, LearningStore, MemoryDictionary, OctagramModel, UserDictionaryClearScope,
    UserDictionaryLayer, YivacyError,
};
use yivacy_ipc::engine::{
    error_code, EngineRequest, EngineResponse, EngineStatus, ErrorResponse, RuntimeConfig,
    StatusResponse, UserDataExportRequest, UserDictionaryEntry, UserDictionaryPageResponse,
};

use super::host::{ConnectionId, EngineHost};
use yivacy_host::{DataRoot, RuntimeConfig as StoredConfig, RUNTIME_CONFIG_VERSION};

/// Everything a backend needs before it can answer a request.
#[derive(Clone, Debug)]
pub struct BackendOptions {
    /// Verified pack explicitly selected for this server; replaces all other dictionaries.
    pub pack: Option<PathBuf>,
    /// Product pack loaded by default and retained when settings are applied.
    pub default_pack: Option<PathBuf>,
    /// Whether the packaged product dictionary participates in ordinary config.
    pub default_dictionary_enabled: bool,
    /// User data root selected and supplied by the host.
    pub data_dir: PathBuf,
    /// Installed dictionary ids to load on top of the built-in entries.
    pub dictionary_ids: Vec<String>,
    /// Optional Octagram `.gram` model used for multi-word candidate reranking.
    pub octagram_model_id: Option<String>,
    /// Generation of the settings runtime configuration this backend serves.
    pub config_generation: u64,
    pub learning_enabled: bool,
    pub user_context_weight_percent: u8,
    pub boundary_penalty_units: u8,
    /// Maximum adjacent-key corrections allowed for one input.
    pub max_correction_edits: u8,
    /// Validated expert mappings loaded from the user runtime JSON.
    pub key_mappings: Vec<ConfigKeyMapping>,
    /// Git commit embedded when the engine server was built.
    pub engine_commit: String,
}

impl BackendOptions {
    /// Creates options with the host-selected user data directory.
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            pack: None,
            default_pack: None,
            default_dictionary_enabled: true,
            data_dir,
            dictionary_ids: Vec::new(),
            octagram_model_id: None,
            config_generation: 0,
            learning_enabled: true,
            user_context_weight_percent: 20,
            boundary_penalty_units: 32,
            max_correction_edits: 1,
            key_mappings: Vec::new(),
            engine_commit: env!("YIVACY_ENGINE_COMMIT").to_owned(),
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
    /// An Octagram model could not be verified and loaded.
    Octagram(u32),
    /// Algorithm settings could not be accepted by the engine.
    EngineConfiguration(u32),
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DataRoot => write!(f, "the data directory is not usable"),
            Self::DataLayout => write!(f, "the data directory layout could not be created"),
            Self::Dictionary(code) => write!(f, "dictionary load failed ({code})"),
            Self::Octagram(code) => write!(f, "Octagram model load failed ({code})"),
            Self::EngineConfiguration(code) => write!(f, "engine configuration failed ({code})"),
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
    learning: Option<Arc<LearningSinkAdapter>>,
    config_generation: u64,
    root: DataRoot,
    options: BackendOptions,
}

impl Backend {
    pub(crate) fn pending_text_client(&self, connection: ConnectionId) -> Option<String> {
        self.host.pending_text_client(connection)
    }
    pub(crate) fn refresh_client(
        &self,
        connection: ConnectionId,
    ) -> Result<String, EngineResponse> {
        self.host.refresh_client(connection)
    }
    pub(crate) fn has_client(&self, connection: ConnectionId) -> bool {
        self.host.has_client(connection)
    }
    pub(crate) fn deferred_key_client(
        &self,
        connection: ConnectionId,
        request: &EngineRequest,
    ) -> Option<String> {
        self.host.deferred_key_client(connection, request)
    }

    pub(crate) fn query_pending(&mut self, client_id: &str) -> bool {
        self.host.query_pending(client_id)
    }
    pub(crate) fn prepare_query(
        &mut self,
        client_id: &str,
        cancellation: Arc<AtomicBool>,
    ) -> Result<yivacy_engine::CandidateQuery, EngineResponse> {
        self.host.prepare_query(client_id, cancellation)
    }

    pub(crate) fn finish_query(
        &mut self,
        client_id: &str,
        result: Result<Option<yivacy_engine::CandidateQueryResult>, YivacyError>,
    ) -> EngineResponse {
        self.host.finish_query(client_id, result)
    }

    /// Builds the state from validated options.
    ///
    /// The dictionary (a verified `.yvp` pack, the built-in entries, or both)
    /// and the learning store are resolved here and never change afterwards.
    pub fn open(options: BackendOptions) -> Result<Self, BackendError> {
        let root = DataRoot::from_path(&options.data_dir).map_err(|_| BackendError::DataRoot)?;
        root.ensure_layout().map_err(|_| BackendError::DataLayout)?;
        let dictionary = load_dictionary(&options, &root)?;
        let octagram_model = load_octagram_model(&options, &root)?;
        // The state keeps its own handle on the sink, so teardown can drain it.
        let learning = open_learning(&root);
        let engine = build_engine(&options, dictionary, octagram_model, learning.as_ref())
            .map_err(|failure| BackendError::EngineConfiguration(failure.code().as_u32()))?;
        let pack_id = loaded_pack_id(&options);
        let host = EngineHost::new(engine, pack_id, &options.engine_commit)
            .with_key_mappings(options.key_mappings.clone());
        Ok(Self {
            host,
            learning,
            config_generation: options.config_generation,
            root,
            options,
        })
    }

    /// Applies one validated request and produces exactly one response.
    ///
    /// This is the only way to change the state.
    #[cfg(test)]
    pub fn handle(&mut self, connection: ConnectionId, request: EngineRequest) -> EngineResponse {
        self.handle_with_refresh_cancellation(connection, request, None)
    }

    /// Handles a request with the matching candidate refresh cancellation flag.
    pub fn handle_with_refresh_cancellation(
        &mut self,
        connection: ConnectionId,
        request: EngineRequest,
        cancellation: Option<Arc<AtomicBool>>,
    ) -> EngineResponse {
        // This is the sole production entry to the private host, so it gates
        // both host requests and the settings requests handled below.
        if let EngineRequest::Probe { client_id } = &request {
            return if self.host.has_client_id(client_id) {
                EngineResponse::Ack
            } else {
                failure(error_code::HELLO_REQUIRED)
            };
        }
        if !matches!(request, EngineRequest::Hello(_)) && !self.host.has_client(connection) {
            return failure(error_code::HELLO_REQUIRED);
        }
        match request {
            EngineRequest::Apply(config) => self.apply(config),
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
            other => self
                .host
                .handle_with_refresh_cancellation(connection, other, cancellation),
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

    /// Returns the live key mappings for the server's out-of-queue classifier.
    pub fn key_mappings(&self) -> &[ConfigKeyMapping] {
        &self.options.key_mappings
    }

    pub(crate) fn prepare_apply(
        &self,
        config: RuntimeConfig,
    ) -> Result<ConfigTask, EngineResponse> {
        if config.validate().is_err() {
            return Err(failure(error_code::INVALID_INPUT));
        }
        let generation = self
            .config_generation
            .checked_add(1)
            .ok_or_else(|| failure(error_code::RESOURCE_LIMIT))?;
        let options = BackendOptions {
            pack: None,
            default_pack: self.options.default_pack.clone(),
            default_dictionary_enabled: config.default_dictionary_enabled,
            data_dir: self.options.data_dir.clone(),
            dictionary_ids: config.dictionary_ids.clone(),
            octagram_model_id: self.options.octagram_model_id.clone(),
            config_generation: generation,
            learning_enabled: config.learning_enabled,
            user_context_weight_percent: self.options.user_context_weight_percent,
            boundary_penalty_units: self.options.boundary_penalty_units,
            max_correction_edits: config.max_correction_edits,
            key_mappings: config.key_mappings.iter().map(wire_key_mapping).collect(),
            engine_commit: self.options.engine_commit.clone(),
        };
        Ok(ConfigTask {
            options,
            root: self.root.clone(),
            learning: self.learning.clone(),
            config,
        })
    }

    pub(crate) fn finish_apply(&mut self, prepared: PreparedConfig) -> EngineResponse {
        self.learning = prepared.learning;
        self.options = prepared.options;
        self.host = EngineHost::new(
            prepared.engine,
            loaded_pack_id(&self.options),
            &self.options.engine_commit,
        )
        .with_key_mappings(self.options.key_mappings.clone());
        self.config_generation = self.options.config_generation;
        EngineResponse::Applied {
            generation: self.config_generation,
        }
    }

    fn apply(&mut self, config: RuntimeConfig) -> EngineResponse {
        match self.prepare_apply(config).and_then(ConfigTask::run) {
            Ok(prepared) => self.finish_apply(prepared),
            Err(response) => response,
        }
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
        status.config_generation = self.config_generation;
        if self.options.learning_enabled {
            if let Some(learning) = &self.learning {
                status.learning_available = learning.is_available();
                if let Ok(stats) = learning.stats() {
                    status.learning_accepted = stats.accepted;
                    status.learning_persisted = stats.persisted;
                    status.learning_pending = stats.pending;
                }
            }
        }
        status
    }

    /// Settings generation this state was created for.
    ///
    /// Each successful configuration replacement advances this value.
    pub fn config_generation(&self) -> u64 {
        self.config_generation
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
    learning: Option<&Arc<LearningSinkAdapter>>,
) -> Result<Engine, YivacyError> {
    let config = EngineConfig {
        max_correction_edits: options.max_correction_edits,
        user_context_weight_percent: options.user_context_weight_percent,
        boundary_penalty_units: options.boundary_penalty_units,
    };
    let mut engine = Engine::from_config(dictionary, config)?;
    if let Some(model) = octagram_model {
        engine = engine.with_octagram_model(Arc::new(model));
    }
    if options.learning_enabled {
        if let Some(sink) = learning {
            engine = engine.with_learning_sink(Arc::clone(sink));
        }
    }
    Ok(engine)
}

pub(crate) fn wire_key_mapping(mapping: &yivacy_ipc::engine::KeyMapping) -> ConfigKeyMapping {
    use yivacy_engine::{
        ConfigCandidateNav as StoredNav, ConfigInputMode as StoredMode,
        ConfigKeyMappingTrigger as StoredTrigger, ConfigKeyModifiers as StoredModifiers,
        ConfigKeyOutput as StoredOutput, ConfigKeyPattern as StoredPattern,
    };
    use yivacy_ipc::engine::{InputMode, KeyMappingTrigger, KeyOutput};
    let key = &mapping.key;
    ConfigKeyMapping {
        key: StoredPattern {
            virtual_key: key.virtual_key,
            scan_code: key.scan_code,
            extended: key.extended,
            unicode: key.unicode,
            when_composing: key.when_composing,
            modifiers: StoredModifiers(key.modifiers.0),
            input_mode: key.input_mode.map(|mode| match mode {
                InputMode::Chinese => StoredMode::Chinese,
                InputMode::English => StoredMode::English,
            }),
        },
        trigger: match mapping.trigger {
            KeyMappingTrigger::Down => StoredTrigger::Down,
            KeyMappingTrigger::Tap => StoredTrigger::Tap,
        },
        output: match &mapping.output {
            KeyOutput::InsertCode { text } => StoredOutput::InsertCode { text: text.clone() },
            KeyOutput::CommitText { text } => StoredOutput::CommitText { text: text.clone() },
            KeyOutput::CommitTextAfterComposition { text } => {
                StoredOutput::CommitTextAfterComposition { text: text.clone() }
            }
            KeyOutput::AlternateTextAfterComposition { first, second } => {
                StoredOutput::AlternateTextAfterComposition {
                    first: first.clone(),
                    second: second.clone(),
                }
            }
            KeyOutput::MoveCursor { delta } => StoredOutput::MoveCursor { delta: *delta },
            KeyOutput::Backspace => StoredOutput::Backspace,
            KeyOutput::Delete => StoredOutput::Delete,
            KeyOutput::Cancel => StoredOutput::Cancel,
            KeyOutput::Commit => StoredOutput::Commit,
            KeyOutput::SelectCandidate => StoredOutput::SelectCandidate,
            KeyOutput::SelectCandidateAt { ordinal } => {
                StoredOutput::SelectCandidateAt { ordinal: *ordinal }
            }
            KeyOutput::Navigate { nav } => StoredOutput::Navigate {
                nav: match nav {
                    yivacy_ipc::CandidateNav::Move { delta } => StoredNav::Move { delta: *delta },
                    yivacy_ipc::CandidateNav::Page { delta } => StoredNav::Page { delta: *delta },
                },
            },
            KeyOutput::ToggleInputMode => StoredOutput::ToggleInputMode,
            KeyOutput::Consume => StoredOutput::Consume,
            KeyOutput::PassThrough => StoredOutput::PassThrough,
        },
    }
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

/// Loads the selected pack, or the enabled product default plus installed dictionaries.
///
/// An explicitly selected pack replaces all other dictionaries. The packaged
/// default is included as the base only while enabled; an empty dictionary is
/// valid when the default and every installed dictionary are disabled.
fn load_dictionary(
    options: &BackendOptions,
    root: &DataRoot,
) -> Result<MemoryDictionary, BackendError> {
    if let Some(path) = &options.pack {
        return load_dictionary_pack(path).map_err(dictionary_error);
    }
    let base = if options.default_dictionary_enabled {
        match &options.default_pack {
            Some(path) => load_dictionary_pack(path).map_err(dictionary_error)?,
            None => built_in_entries(),
        }
    } else {
        MemoryDictionary::new([])
    };
    if options.dictionary_ids.is_empty() {
        return Ok(base);
    }
    let mut entries: Vec<_> = base.entries().map(|entry| entry.to_owned()).collect();
    for id in &options.dictionary_ids {
        let path = root
            .dictionary_pack(id)
            .map_err(|_| BackendError::Dictionary(ErrorCode::InvalidInput.as_u32()))?;
        let dictionary = load_dictionary_pack(&path).map_err(dictionary_error)?;
        entries.extend(dictionary.entries().map(|entry| entry.to_owned()));
    }
    Ok(MemoryDictionary::new(entries))
}

fn loaded_pack_id(options: &BackendOptions) -> Option<String> {
    let default_pack = if options.default_dictionary_enabled {
        options.default_pack.as_ref()
    } else {
        None
    };
    options
        .pack
        .as_ref()
        .or(default_pack)
        .and_then(|path| path.file_stem())
        .map(|stem| stem.to_string_lossy().into_owned())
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
fn open_learning(root: &DataRoot) -> Option<Arc<LearningSinkAdapter>> {
    let store = LearningStore::open(root.user_db()).ok()?;
    Some(LearningSinkAdapter::new(store))
}

pub(crate) struct ConfigTask {
    options: BackendOptions,
    root: DataRoot,
    learning: Option<Arc<LearningSinkAdapter>>,
    config: RuntimeConfig,
}

pub(crate) struct PreparedConfig {
    options: BackendOptions,
    engine: Engine,
    learning: Option<Arc<LearningSinkAdapter>>,
}

impl ConfigTask {
    pub(crate) fn run(self) -> Result<PreparedConfig, EngineResponse> {
        let options = self.options;
        let dictionary = load_dictionary(&options, &self.root).map_err(|error| match error {
            BackendError::Dictionary(code) => failure(code),
            _ => failure(error_code::INTERNAL),
        })?;
        let octagram_model =
            load_octagram_model(&options, &self.root).map_err(|error| match error {
                BackendError::Octagram(code) => failure(code),
                _ => failure(error_code::INTERNAL),
            })?;
        let learning = if self.learning.is_none() && options.learning_enabled {
            open_learning(&self.root)
        } else {
            self.learning
        };
        let engine = build_engine(&options, dictionary, octagram_model, learning.as_ref())
            .map_err(|error| failure(error.code().as_u32()))?;
        let stored = StoredConfig {
            protocol_version: RUNTIME_CONFIG_VERSION,
            generation: options.config_generation,
            dictionary_ids: options.dictionary_ids.clone(),
            default_dictionary_enabled: options.default_dictionary_enabled,
            octagram_model_id: options.octagram_model_id.clone(),
            learning_enabled: options.learning_enabled,
            max_correction_edits: options.max_correction_edits,
            user_context_weight_percent: options.user_context_weight_percent,
            boundary_penalty_units: options.boundary_penalty_units,
            log_level: self.config.log_level,
            key_mappings: self.config.key_mappings,
        };
        self.root
            .write_runtime_config(&stored)
            .map_err(|_| failure(error_code::INTERNAL))?;
        Ok(PreparedConfig {
            options,
            engine,
            learning,
        })
    }
}
