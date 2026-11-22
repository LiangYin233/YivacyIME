//! Single-threaded owner of the engine, sessions, persistence, and query lifecycle.
//!
//! One [`EngineHost`] instance owns one active [`Session`] and an optional
//! [`LearningStore`] at a time. It handles authentication (`HELLO_REQUIRED`),
//! synchronous key routing, and background refresh arbitration internally,
//! returning transport-neutral [`HostStep`] instructions for the IPC loop to
//! execute.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use yivacy_engine::{
    Action, CandidateQuery, CandidateQueryResult, ConfigKeyMapping, Engine, EngineOpenOptions,
    EngineOpenStage, ErrorCode, ExtensionResources, KeyInputEvent, KeyRoutingContext,
    KeyRoutingDecision, LearningSink, Session, Snapshot, YivacyError,
};
use yivacy_host::{DataRoot, DataTransaction, ExtensionConfig};
use yivacy_ipc::engine::{
    error_code, AttachRequest, ClientStatus, EngineAction, EngineRequest, EngineResponse,
    EngineStatus, HelloRequest, HelloResponse, InputRequest, KeyDecisionResponse, KeyRouteRequest,
    StatusResponse, UpdateResponse, UserDataExportRequest, UserDictionaryPageResponse,
};
use yivacy_user::LearningStore;

use super::{error_response, view};

/// Connection identifier assigned by the transport; unique per accepted pipe
/// connection for the lifetime of the process.
pub type ConnectionId = u64;

/// Host-assigned token correlating an accepted IPC request with its reply.
pub(crate) type RequestId = u64;

/// Host-assigned token identifying one prepared background or key candidate query.
pub(crate) type QueryId = u64;

/// Everything a host needs before it can answer a request.
#[derive(Clone)]
pub struct HostOptions {
    /// Compiled dictionary image explicitly selected for this server; overrides
    /// the data-root cache.
    pub dictionary: Option<PathBuf>,
    /// Data root the test entrance opens its own transaction on.
    #[cfg(test)]
    pub data_dir: PathBuf,
    /// Optional Octagram `.gram` model used for multi-word candidate reranking.
    pub octagram_model_id: Option<String>,
    pub parameters: Arc<yivacy_engine::EngineParameters>,
    /// Validated expert mappings loaded from the user runtime JSON.
    pub key_mappings: Vec<ConfigKeyMapping>,
    /// Persisted options for candidate extensions.
    pub extensions: ExtensionConfig,
    /// Immutable extension data shared by the engine's sessions.
    pub extension_resources: Option<Arc<ExtensionResources>>,
    /// Git commit embedded when the engine server was built.
    pub engine_commit: String,
}

impl Default for HostOptions {
    fn default() -> Self {
        Self {
            dictionary: None,
            #[cfg(test)]
            data_dir: PathBuf::new(),
            octagram_model_id: None,
            parameters: Arc::clone(yivacy_engine::default_engine_parameters()),
            key_mappings: Vec::new(),
            extensions: ExtensionConfig::default(),
            extension_resources: None,
            engine_commit: env!("YIVACY_ENGINE_COMMIT").to_owned(),
        }
    }
}

#[cfg(test)]
impl HostOptions {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            ..Self::default()
        }
    }
}

/// Why a host could not be opened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostError {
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
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(test)]
            Self::DataRoot => write!(f, "the data directory is not usable"),
            #[cfg(test)]
            Self::DataLayout => write!(f, "the data directory layout could not be created"),
            Self::Dictionary(code) => write!(f, "dictionary load failed ({code})"),
            Self::Octagram(code) => write!(f, "Octagram model load failed ({code})"),
            Self::EngineConfiguration(code) => write!(f, "engine configuration failed ({code})"),
        }
    }
}

impl std::error::Error for HostError {}

/// How the learning queue was left by [`EngineHost::shutdown`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LearningDrain {
    /// No learning store was attached, so there was nothing to drain.
    #[cfg_attr(not(test), allow(dead_code))]
    NotAttached,
    /// The queue drained into the store.
    Drained,
    /// The queue could not be drained; carries the stable error code.
    Failed(u32),
}

/// What one [`EngineHost::shutdown`] released.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostShutdown {
    /// Live sessions that were dropped with the state.
    pub sessions_closed: usize,
    /// How the learning queue was left.
    pub learning: LearningDrain,
}

/// Background candidate query scheduled by the host for the worker thread.
pub(crate) struct HostWork {
    pub(crate) owner: ConnectionId,
    pub(crate) query_id: QueryId,
    pub(crate) request_id: RequestId,
    pub(crate) query: CandidateQuery,
}

/// Result of one host transition: completed replies, scheduled work, and teardown flag.
#[derive(Default)]
pub(crate) struct HostStep {
    pub(crate) replies: Vec<(RequestId, EngineResponse)>,
    pub(crate) work: Option<HostWork>,
    pub(crate) shutdown_requested: bool,
}

impl HostStep {
    fn reply(request_id: RequestId, response: EngineResponse) -> Self {
        Self {
            replies: vec![(request_id, response)],
            work: None,
            shutdown_requested: false,
        }
    }
}

struct ActiveRefresh {
    refresh_id: u64,
    query_id: QueryId,
    deferred_key: Option<(RequestId, KeyRouteRequest)>,
}

struct ActiveSession {
    owner: ConnectionId,
    session: Session,
    refresh: Option<ActiveRefresh>,
}

impl Drop for ActiveSession {
    fn drop(&mut self) {
        self.session.cancel_candidate_query();
    }
}

struct Client {
    id: String,
    process_id: u32,
}

/// Single-threaded owner of the engine, active session, learning store, and query state.
pub struct EngineHost {
    engine: Engine,
    pack_id: Option<String>,
    engine_commit: String,
    started_ms: u64,
    session: Option<ActiveSession>,
    clients: HashMap<ConnectionId, Client>,
    key_mappings: Vec<ConfigKeyMapping>,
    learning: Option<Arc<LearningStore>>,
    learning_enabled: bool,
    next_query_id: QueryId,
}

impl EngineHost {
    /// Creates a diskless host bound to one immutable engine snapshot.
    #[cfg(test)]
    pub fn new(engine: Engine, pack_id: Option<String>, engine_commit: impl Into<String>) -> Self {
        Self {
            engine,
            pack_id,
            engine_commit: engine_commit.into(),
            started_ms: now_ms(),
            session: None,
            clients: HashMap::new(),
            key_mappings: Vec::new(),
            learning: None,
            learning_enabled: false,
            next_query_id: 1,
        }
    }

    #[cfg(test)]
    pub fn with_key_mappings(mut self, mappings: Vec<ConfigKeyMapping>) -> Self {
        self.key_mappings = mappings;
        self
    }

    /// Builds a host from validated options, resolving its own data transaction.
    #[cfg(test)]
    pub fn open(options: HostOptions) -> Result<Self, HostError> {
        let root = DataRoot::from_path(&options.data_dir).map_err(|_| HostError::DataRoot)?;
        let transaction = root.transaction();
        transaction
            .ensure_layout()
            .map_err(|_| HostError::DataLayout)?;
        Self::open_with_transaction(options, &transaction)
    }

    /// Opens with the data transaction the process startup path holds.
    pub(crate) fn open_with_transaction(
        options: HostOptions,
        transaction: &DataTransaction<'_>,
    ) -> Result<Self, HostError> {
        let octagram_path = match &options.octagram_model_id {
            Some(model_id) => Some(
                transaction
                    .octagram_model(model_id)
                    .map_err(|_| HostError::Octagram(ErrorCode::InvalidInput.as_u32()))?,
            ),
            None => None,
        };
        // The host keeps its own handle on the sink so teardown can drain it.
        let learning = open_learning(transaction, &options.parameters);
        let dictionary_path = options
            .dictionary
            .unwrap_or_else(|| transaction.dictionary_cache());
        let pack_id = dictionary_path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned());
        let mut open_options = EngineOpenOptions::new(dictionary_path);
        open_options.octagram_path = octagram_path;
        open_options.parameters = Arc::clone(&options.parameters);
        open_options.extension_config = options.extensions;
        open_options.extension_resources = options.extension_resources;
        if options.parameters.learning.enabled {
            open_options.learning_sink = learning
                .as_ref()
                .map(|store| Arc::clone(store) as Arc<dyn LearningSink>);
        }
        let engine = Engine::open(open_options).map_err(|failure| {
            let code = failure.error.code().as_u32();
            match failure.stage {
                EngineOpenStage::Dictionary => HostError::Dictionary(code),
                EngineOpenStage::Octagram => HostError::Octagram(code),
                EngineOpenStage::Parameters => HostError::EngineConfiguration(code),
            }
        })?;
        Ok(Self {
            engine,
            pack_id,
            engine_commit: options.engine_commit,
            started_ms: now_ms(),
            session: None,
            clients: HashMap::new(),
            key_mappings: options.key_mappings,
            learning,
            learning_enabled: options.parameters.learning.enabled,
            next_query_id: 1,
        })
    }

    fn allocate_query_id(&mut self) -> QueryId {
        let id = self.next_query_id;
        self.next_query_id = self.next_query_id.wrapping_add(1).max(1);
        id
    }

    /// Number of live sessions, reported by [`EngineRequest::Status`].
    pub(super) fn session_count(&self) -> usize {
        usize::from(self.session.is_some())
    }

    fn has_client(&self, connection: ConnectionId) -> bool {
        self.clients.contains_key(&connection)
    }

    fn has_client_id(&self, process_id: u32, client_id: &str) -> bool {
        self.clients
            .values()
            .any(|client| client.process_id == process_id && client.id == client_id)
    }

    /// Synchronously drives one validated request for unit tests.
    #[cfg(test)]
    pub fn handle(&mut self, connection: ConnectionId, request: EngineRequest) -> EngineResponse {
        self.handle_with_refresh_cancellation(connection, std::process::id(), request, None)
    }

    /// Synchronously drives one request with an optional cooperative refresh-cancel token.
    #[cfg(test)]
    pub fn handle_with_refresh_cancellation(
        &mut self,
        connection: ConnectionId,
        process_id: u32,
        request: EngineRequest,
        cancellation: Option<Arc<AtomicBool>>,
    ) -> EngineResponse {
        const TEST_REQUEST_ID: RequestId = 1;
        let mut step = self.handle_request(
            TEST_REQUEST_ID,
            connection,
            process_id,
            request,
            cancellation,
        );
        loop {
            if let Some(index) = step
                .replies
                .iter()
                .position(|(id, _)| *id == TEST_REQUEST_ID)
            {
                return step.replies.swap_remove(index).1;
            }
            let Some(work) = step.work.take() else {
                panic!("synchronous test driver expected a reply or query work");
            };
            step = self.finish_query(work.owner, work.query_id, work.request_id, work.query.run());
        }
    }

    /// Applies one IPC request on a connection with its transport-supplied process ID.
    pub(crate) fn handle_request(
        &mut self,
        request_id: RequestId,
        connection: ConnectionId,
        process_id: u32,
        request: EngineRequest,
        cancellation: Option<Arc<AtomicBool>>,
    ) -> HostStep {
        match request {
            EngineRequest::Probe { client_id } => {
                let response = if self.has_client_id(process_id, &client_id) {
                    EngineResponse::Ack
                } else {
                    error_response(error_code::HELLO_REQUIRED)
                };
                return HostStep::reply(request_id, response);
            }
            // Auxiliary connections query without sending `Hello`; session ownership checks `client_id`.
            EngineRequest::QueryCandidates {
                client_id,
                refresh_id,
            } => {
                return self.start_background_query(
                    request_id,
                    process_id,
                    &client_id,
                    refresh_id,
                    cancellation,
                );
            }
            EngineRequest::Hello(hello) => {
                return self.hello(request_id, connection, process_id, hello);
            }
            _ => {}
        }

        if !self.has_client(connection) {
            return HostStep::reply(request_id, error_response(error_code::HELLO_REQUIRED));
        }

        match request {
            EngineRequest::Attach(attach) => self.attach(request_id, connection, attach),
            EngineRequest::Detach => self.detach(request_id, connection),
            EngineRequest::Input(input) => {
                HostStep::reply(request_id, self.input(connection, input))
            }
            EngineRequest::RouteKeyEvent(route) => {
                self.start_route_key(request_id, connection, route)
            }
            EngineRequest::Status => HostStep::reply(
                request_id,
                EngineResponse::Status(StatusResponse {
                    status: self.status(),
                }),
            ),
            EngineRequest::UserDictionaryPage(page) => HostStep::reply(
                request_id,
                self.user_dictionary_page(page.layer, page.offset, page.page_size),
            ),
            EngineRequest::UserDictionaryDelete(delete) => HostStep::reply(
                request_id,
                self.with_learning(|store| {
                    store.delete_dictionary_entry(delete.layer, delete.code, delete.text)
                })
                .map_or_else(|response| response, |()| EngineResponse::Ack),
            ),
            EngineRequest::UserDictionaryClear(clear) => HostStep::reply(
                request_id,
                self.with_learning(|store| store.clear_dictionary(clear.scope))
                    .map_or_else(|response| response, |()| EngineResponse::Ack),
            ),
            EngineRequest::UserDataExport(export) => {
                HostStep::reply(request_id, self.export_user_data(export))
            }
            EngineRequest::Shutdown => HostStep {
                replies: vec![(request_id, EngineResponse::Shutdown)],
                work: None,
                shutdown_requested: true,
            },
            EngineRequest::Probe { .. }
            | EngineRequest::QueryCandidates { .. }
            | EngineRequest::Hello(_) => unreachable!("handled before authentication gate"),
        }
    }

    /// Completes one background candidate query and replies to its request.
    pub(crate) fn finish_query(
        &mut self,
        owner: ConnectionId,
        query_id: QueryId,
        request_id: RequestId,
        result: Result<Option<CandidateQueryResult>, YivacyError>,
    ) -> HostStep {
        let deferred_key = self
            .session
            .as_mut()
            .filter(|active| active.owner == owner)
            .and_then(|active| {
                active
                    .refresh
                    .take_if(|refresh| refresh.query_id == query_id)
            })
            .and_then(|refresh| refresh.deferred_key);
        let mut step = HostStep::reply(request_id, self.apply_query_result(owner, result));
        if let Some((key_request_id, route)) = deferred_key {
            let key_step = self.start_route_key(key_request_id, owner, route);
            step.replies.extend(key_step.replies);
            debug_assert!(key_step.work.is_none());
        }
        step
    }

    /// Releases the client and any active session owned by `connection`.
    pub(crate) fn disconnect(&mut self, connection: ConnectionId) -> HostStep {
        self.clients.remove(&connection);
        let mut step = HostStep::default();
        self.clear_session_if_owned(connection, &mut step);
        step
    }

    #[cfg(test)]
    pub(crate) fn learning_store(&self) -> Arc<LearningStore> {
        self.learning
            .clone()
            .expect("host opened with learning database")
    }

    /// Reports engine identity and health without exposing user text.
    pub fn status(&self) -> EngineStatus {
        let mut status = EngineStatus {
            engine_version: yivacy_engine::VERSION.to_owned(),
            engine_commit: self.engine_commit.clone(),
            started_ms: self.started_ms,
            learning_available: false,
            learning_accepted: 0,
            learning_persisted: 0,
            learning_pending: 0,
            pack_id: self.pack_id.clone(),
            dictionary_size: self.engine.dictionary_size(),
            session_count: self.session_count(),
            clients: self
                .clients
                .values()
                .map(|client| ClientStatus {
                    client_id: client.id.clone(),
                })
                .collect(),
        };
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

    /// Consumes the host, drains the learning queue, and reports what closed.
    pub fn shutdown(self) -> HostShutdown {
        let sessions_closed = self.session_count();
        let learning = match &self.learning {
            None => LearningDrain::NotAttached,
            Some(sink) => match sink.flush() {
                Ok(()) => LearningDrain::Drained,
                Err(failure) => LearningDrain::Failed(failure.code().as_u32()),
            },
        };
        HostShutdown {
            sessions_closed,
            learning,
        }
    }

    fn hello(
        &mut self,
        request_id: RequestId,
        connection: ConnectionId,
        process_id: u32,
        hello: HelloRequest,
    ) -> HostStep {
        // A repeated hello means the connection is reusing its identity after
        // a restart. A session never survives re-registration by its owner.
        let mut step = self.disconnect(connection);
        self.clients.insert(
            connection,
            Client {
                id: hello.client_id,
                process_id,
            },
        );
        step.replies.push((
            request_id,
            EngineResponse::Hello(HelloResponse {
                started_ms: self.started_ms,
            }),
        ));
        step
    }

    fn clear_session_if_owned(&mut self, connection: ConnectionId, step: &mut HostStep) {
        if self
            .session
            .as_ref()
            .is_some_and(|active| active.owner == connection)
        {
            self.clear_session(step);
        }
    }

    fn clear_session(&mut self, step: &mut HostStep) {
        if let Some(mut active) = self.session.take() {
            if let Some((key_request_id, _)) = active
                .refresh
                .take()
                .and_then(|refresh| refresh.deferred_key)
            {
                step.replies.push((
                    key_request_id,
                    error_response(error_code::NO_ACTIVE_SESSION),
                ));
            }
        }
    }

    fn attach(
        &mut self,
        request_id: RequestId,
        connection: ConnectionId,
        _attach: AttachRequest,
    ) -> HostStep {
        let mut step = HostStep::default();
        self.clear_session(&mut step);
        let session = self
            .engine
            .new_session_with_key_mappings(self.key_mappings.clone());
        let response = update(&session, session.snapshot());
        self.session = Some(ActiveSession {
            owner: connection,
            session,
            refresh: None,
        });
        step.replies.push((request_id, response));
        step
    }

    fn detach(&mut self, request_id: RequestId, connection: ConnectionId) -> HostStep {
        let mut step = HostStep::default();
        // Detach is idempotent. A delayed request from an old owner must not
        // clear a session that a different connection has since attached.
        self.clear_session_if_owned(connection, &mut step);
        step.replies.push((request_id, EngineResponse::Ack));
        step
    }

    fn active_session(&mut self, connection: ConnectionId) -> Option<&mut Session> {
        self.session
            .as_mut()
            .filter(|active| active.owner == connection)
            .map(|active| &mut active.session)
    }

    fn apply_query_result(
        &mut self,
        owner: ConnectionId,
        result: Result<Option<CandidateQueryResult>, YivacyError>,
    ) -> EngineResponse {
        let Some(session) = self.active_session(owner) else {
            return error_response(error_code::NO_ACTIVE_SESSION);
        };
        let applied = match result {
            Ok(Some(result)) => session.apply_candidate_query(result),
            Ok(None) => Ok(None),
            Err(failure) => Err(failure),
        };
        match applied {
            Ok(Some(result)) => update(session, &result.snapshot),
            Ok(None) => retain_candidates(session, session.snapshot()),
            Err(failure) => error_response(failure.code().as_u32()),
        }
    }

    fn start_background_query(
        &mut self,
        request_id: RequestId,
        process_id: u32,
        client_id: &str,
        refresh_id: u64,
        cancellation: Option<Arc<AtomicBool>>,
    ) -> HostStep {
        let Some(owner) = self
            .session
            .as_ref()
            .filter(|active| {
                self.clients
                    .get(&active.owner)
                    .is_some_and(|client| client.process_id == process_id && client.id == client_id)
            })
            .map(|active| active.owner)
        else {
            return HostStep::reply(request_id, error_response(error_code::NO_ACTIVE_SESSION));
        };
        let cancellation = cancellation.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        // A cancelled, superseded, or key-blocked refresh returns the retained
        // view without interrupting the in-flight query.
        let blocked = cancellation.load(Ordering::Acquire)
            || self
                .session
                .as_ref()
                .and_then(|active| active.refresh.as_ref())
                .is_some_and(|refresh| {
                    refresh.refresh_id >= refresh_id || refresh.deferred_key.is_some()
                });
        if blocked {
            return HostStep::reply(request_id, self.apply_query_result(owner, Ok(None)));
        }
        let query_id = self.allocate_query_id();
        let active = self.session.as_mut().expect("active session checked");
        let query = match active.session.prepare_candidate_query(cancellation) {
            Ok(query) => query,
            Err(failure) => {
                return HostStep::reply(request_id, error_response(failure.code().as_u32()));
            }
        };
        active.refresh = Some(ActiveRefresh {
            refresh_id,
            query_id,
            deferred_key: None,
        });
        HostStep {
            replies: Vec::new(),
            work: Some(HostWork {
                owner,
                query_id,
                request_id,
                query,
            }),
            shutdown_requested: false,
        }
    }

    fn start_route_key(
        &mut self,
        request_id: RequestId,
        connection: ConnectionId,
        route: KeyRouteRequest,
    ) -> HostStep {
        let (event, context) = key_routing_input(&route);
        let Some(active) = self
            .session
            .as_mut()
            .filter(|active| active.owner == connection)
        else {
            return HostStep::reply(request_id, error_response(error_code::NO_ACTIVE_SESSION));
        };
        if let Some(refresh) = active.refresh.as_mut().filter(|r| r.deferred_key.is_none()) {
            if active
                .session
                .can_join_pending_query_for_key(event, &context)
            {
                refresh.deferred_key = Some((request_id, route));
                return HostStep::default();
            }
        }
        match active.session.route_key_event(event, &context) {
            Ok(decision) => HostStep::reply(
                request_id,
                EngineResponse::KeyDecision(key_decision_response(&active.session, decision)),
            ),
            Err(failure) => HostStep::reply(request_id, error_response(failure.code().as_u32())),
        }
    }

    fn input(&mut self, connection: ConnectionId, input: InputRequest) -> EngineResponse {
        let Some(session) = self.active_session(connection) else {
            return error_response(error_code::NO_ACTIVE_SESSION);
        };
        let result = match input.action {
            EngineAction::Cancel => session.handle(Action::Cancel),
            EngineAction::CommitCandidateId { candidate_id } => {
                session.select_candidate_deferred(candidate_id)
            }
        };
        match result {
            Ok(result) => update(session, &result.snapshot),
            Err(failure) => error_response(failure.code().as_u32()),
        }
    }

    fn with_learning<T>(
        &self,
        operation: impl FnOnce(&LearningStore) -> Result<T, YivacyError>,
    ) -> Result<T, EngineResponse> {
        match self.learning.as_ref() {
            Some(store) => operation(store).map_err(|error| error_response(error.code().as_u32())),
            None => Err(error_response(error_code::INTERNAL)),
        }
    }

    fn user_dictionary_page(
        &self,
        layer: yivacy_ipc::engine::UserDictionaryLayer,
        offset: u64,
        page_size: u8,
    ) -> EngineResponse {
        match self.with_learning(|store| store.dictionary_page(layer, offset, page_size)) {
            Ok(page) => EngineResponse::UserDictionaryPage(UserDictionaryPageResponse {
                layer,
                offset,
                total_count: page.total_count,
                entries: page.entries,
            }),
            Err(response) => response,
        }
    }

    fn export_user_data(&self, request: UserDataExportRequest) -> EngineResponse {
        let bytes = match self.with_learning(LearningStore::export_json) {
            Ok(bytes) => bytes,
            Err(response) => return response,
        };
        match yivacy_host::files::write_atomic(std::path::Path::new(&request.path), &bytes) {
            Ok(()) => EngineResponse::Ack,
            Err(_) => error_response(error_code::INTERNAL),
        }
    }
}

fn key_routing_input(route: &KeyRouteRequest) -> (KeyInputEvent, KeyRoutingContext) {
    (
        KeyInputEvent {
            phase: route.phase,
            stroke: view::key_stroke(route.stroke),
        },
        KeyRoutingContext {
            input_mode: route.context.input_mode,
            viewport: route.context.viewport.clone(),
            navigation_pending: route.context.navigation_pending,
            tap_chorded: route.context.tap_chorded,
        },
    )
}

/// Maps a session key decision into an IPC key-decision response.
fn key_decision_response(session: &Session, decision: KeyRoutingDecision) -> KeyDecisionResponse {
    KeyDecisionResponse {
        disposition: decision.disposition,
        effect: decision.effect,
        view: decision.snapshot.as_ref().map(|snapshot| {
            if decision.candidates_changed {
                view::session_view(
                    snapshot,
                    decision.candidates_current,
                    session.teardown_policy(),
                )
            } else {
                view::retained_session_view(
                    snapshot,
                    decision.candidates_current,
                    session.teardown_policy(),
                )
            }
        }),
        awaits_release: decision.awaits_release,
    }
}

/// Publishes `snapshot` and its current candidate rows.
fn update(session: &Session, snapshot: &Snapshot) -> EngineResponse {
    EngineResponse::Update(UpdateResponse {
        view: view::session_view(
            snapshot,
            session.candidates_current(),
            session.teardown_policy(),
        ),
    })
}

/// Publishes `snapshot`, keeping the candidate rows.
fn retain_candidates(session: &Session, snapshot: &Snapshot) -> EngineResponse {
    EngineResponse::Update(UpdateResponse {
        view: view::retained_session_view(
            snapshot,
            session.candidates_current(),
            session.teardown_policy(),
        ),
    })
}

fn open_learning(
    root: &DataRoot,
    parameters: &yivacy_engine::EngineParameters,
) -> Option<Arc<LearningStore>> {
    let store = LearningStore::open_with_parameters(root.user_db(), parameters.learning).ok()?;
    Some(Arc::new(store))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(host);
}
