//! Single-threaded owner of the engine, sessions, persistence, and query lifecycle.
//!
//! One [`EngineHost`] instance owns one active [`Session`] and an optional
//! [`LearningStore`] at a time. It handles authentication (`HELLO_REQUIRED`),
//! key-routing query deferral (`NeedsCandidates`), post-commit candidate queries
//! (`pending_text`), and background refresh arbitration internally, returning
//! transport-neutral [`HostStep`] instructions for the IPC loop to execute.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use yivacy_engine::{
    load_image_file, Action, CandidateQuery, CandidateQueryResult, ConfigKeyMapping, Engine,
    ErrorCode, ExtensionResources, KeyCandidateViewport, KeyDisposition as EngineKeyDisposition,
    KeyEffect as EngineKeyEffect, KeyInputEvent, KeyRouteOutcome, KeyRoutingContext,
    KeyRoutingDecision, LearningStore, MemoryDictionary, OctagramModel, Session, Snapshot,
    UserDictionaryClearScope, UserDictionaryLayer, YivacyError,
};
use yivacy_host::{DataRoot, DataTransaction, ExtensionConfig};
use yivacy_ipc::engine::{
    error_code, AttachRequest, CandidateUpdateKind, ClientStatus, EditRequest, EngineAction,
    EngineRequest, EngineResponse, EngineStatus, HelloRequest, HelloResponse, InputRequest,
    KeyDecisionResponse, KeyDisposition, KeyEffect, KeyRouteRequest, MergeCounts, SessionView,
    StatusResponse, UpdateResponse, UserDataExportRequest, UserDataMergeReport,
    UserDataMergeRequest, UserDictionaryEntry, UserDictionaryPageResponse,
};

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
    pub extension_resources: Arc<ExtensionResources>,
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
            parameters: Arc::new(yivacy_engine::EngineParameters::default()),
            key_mappings: Vec::new(),
            extensions: ExtensionConfig::default(),
            extension_resources: Arc::new(ExtensionResources::default()),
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

pub(super) enum HostKeyRoute {
    Response(EngineResponse),
    NeedsCandidates,
}

/// Off-thread work scheduled by the host for the transport loop to run.
pub(crate) enum HostWork {
    Query {
        owner: ConnectionId,
        query_id: QueryId,
        reply_to: Option<RequestId>,
        query: CandidateQuery,
    },
    Merge {
        request_id: RequestId,
        input_path: String,
        learning: Arc<LearningStore>,
    },
}

/// Result of one host transition: completed replies, scheduled work, and teardown flag.
#[derive(Default)]
pub(crate) struct HostStep {
    pub(crate) replies: Vec<(RequestId, EngineResponse)>,
    pub(crate) work: Vec<HostWork>,
    pub(crate) shutdown_requested: bool,
}

impl HostStep {
    fn reply(request_id: RequestId, response: EngineResponse) -> Self {
        Self {
            replies: vec![(request_id, response)],
            work: Vec::new(),
            shutdown_requested: false,
        }
    }

    fn extend(&mut self, other: HostStep) {
        self.replies.extend(other.replies);
        self.work.extend(other.work);
        self.shutdown_requested |= other.shutdown_requested;
    }
}

struct ActiveSession {
    owner: ConnectionId,
    session: Session,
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

struct PendingKeyRoute {
    request_id: RequestId,
    connection: ConnectionId,
    route: KeyRouteRequest,
}

struct PendingTextReply {
    request_id: RequestId,
    connection: ConnectionId,
    query_id: QueryId,
    decision: KeyDecisionResponse,
}

/// Coordinates per-connection background refresh ordering and monotonic query IDs.
struct QueryTracker {
    next_query_id: QueryId,
    refreshes: HashMap<ConnectionId, (u64, QueryId)>,
}

impl Default for QueryTracker {
    fn default() -> Self {
        Self {
            next_query_id: 1,
            refreshes: HashMap::new(),
        }
    }
}

impl QueryTracker {
    fn allocate_id(&mut self) -> QueryId {
        let id = self.next_query_id;
        self.next_query_id = self.next_query_id.wrapping_add(1).max(1);
        id
    }

    fn is_superseded(&self, owner: ConnectionId, refresh_id: u64) -> bool {
        self.refreshes
            .get(&owner)
            .is_some_and(|(current, _)| *current >= refresh_id)
    }

    fn begin_refresh(&mut self, owner: ConnectionId, refresh_id: u64) -> QueryId {
        let query_id = self.allocate_id();
        self.refreshes.insert(owner, (refresh_id, query_id));
        query_id
    }

    fn finish_refresh(&mut self, owner: ConnectionId, query_id: QueryId) {
        if self
            .refreshes
            .get(&owner)
            .is_some_and(|(_, current)| *current == query_id)
        {
            self.refreshes.remove(&owner);
        }
    }

    fn drop_connection(&mut self, connection: ConnectionId) {
        self.refreshes.remove(&connection);
    }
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
    database: Option<PathBuf>,
    queries: QueryTracker,
    pending_keys: HashMap<QueryId, PendingKeyRoute>,
    pending_texts: Vec<PendingTextReply>,
    maintenance_running: bool,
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
            database: None,
            queries: QueryTracker::default(),
            pending_keys: HashMap::new(),
            pending_texts: Vec::new(),
            maintenance_running: false,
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
        let dictionary = load_dictionary(&options, transaction)?;
        let octagram_model = load_octagram_model(&options, transaction)?;
        // The host keeps its own handle on the sink so teardown can drain it.
        let learning = open_learning(transaction, &options.parameters);
        let engine = build_engine(&options, dictionary, octagram_model, learning.as_ref())
            .map_err(|failure| HostError::EngineConfiguration(failure.code().as_u32()))?;
        let pack_id = loaded_pack_id(&options, transaction);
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
            database: Some(transaction.user_db()),
            queries: QueryTracker::default(),
            pending_keys: HashMap::new(),
            pending_texts: Vec::new(),
            maintenance_running: false,
        })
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
            let Some(HostWork::Query {
                owner,
                query_id,
                reply_to,
                query,
            }) = step.work.pop()
            else {
                panic!("synchronous test driver expected a reply or query work");
            };
            step = self.finish_query(owner, query_id, reply_to, query.run());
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
                    self.query_owner(process_id, &client_id),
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
        if self.maintenance_running && is_management_request(&request) {
            return HostStep::reply(request_id, error_response(error_code::MAINTENANCE_BUSY));
        }

        match request {
            EngineRequest::Attach(attach) => {
                HostStep::reply(request_id, self.attach(connection, attach))
            }
            EngineRequest::Detach => HostStep::reply(request_id, self.detach(connection)),
            EngineRequest::ResetKeyState => {
                HostStep::reply(request_id, self.reset_key_state(connection))
            }
            EngineRequest::Input(input) => {
                HostStep::reply(request_id, self.input(connection, input))
            }
            EngineRequest::Edit(edit) => HostStep::reply(request_id, self.edit(connection, edit)),
            EngineRequest::RouteKeyEvent(route) => {
                self.start_route_key(request_id, connection, route)
            }
            EngineRequest::RefreshCandidates { refresh_id } => self.start_background_query(
                request_id,
                self.refresh_owner(connection),
                refresh_id,
                cancellation,
            ),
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
                    store.delete_dictionary_entry(
                        engine_layer(delete.layer),
                        delete.code,
                        delete.text,
                    )
                })
                .map_or_else(|response| response, |()| EngineResponse::Ack),
            ),
            EngineRequest::UserDictionaryClear(clear) => HostStep::reply(
                request_id,
                self.with_learning(|store| store.clear_dictionary(engine_scope(clear.scope)))
                    .map_or_else(|response| response, |()| EngineResponse::Ack),
            ),
            EngineRequest::UserDataExport(export) => {
                HostStep::reply(request_id, self.export_user_data(export))
            }
            EngineRequest::UserDataMerge(merge) => self.start_merge(request_id, connection, merge),
            EngineRequest::Shutdown => HostStep {
                replies: vec![(request_id, EngineResponse::Shutdown)],
                work: Vec::new(),
                shutdown_requested: true,
            },
            EngineRequest::Probe { .. }
            | EngineRequest::QueryCandidates { .. }
            | EngineRequest::Hello(_) => unreachable!("handled before authentication gate"),
        }
    }

    /// Completes one background or deferred candidate query and drives any resumed key or reply.
    pub(crate) fn finish_query(
        &mut self,
        owner: ConnectionId,
        query_id: QueryId,
        reply_to: Option<RequestId>,
        result: Result<Option<CandidateQueryResult>, YivacyError>,
    ) -> HostStep {
        self.queries.finish_refresh(owner, query_id);
        let response = self.apply_query_result(owner, result);
        let mut step = HostStep::default();

        if let Some(index) = self
            .pending_texts
            .iter()
            .position(|entry| entry.query_id == query_id)
        {
            let pending = self.pending_texts.swap_remove(index);
            step.replies.push((
                pending.request_id,
                deferred_text_reply(&response, pending.decision),
            ));
        }

        if let Some(pending_key) = self.pending_keys.remove(&query_id) {
            let key_response = match &response {
                EngineResponse::Update(update)
                    if update.view.candidate_update == CandidateUpdateKind::Replace
                        && update.view.candidates_selectable =>
                {
                    self.route_key(pending_key.connection, pending_key.route)
                }
                EngineResponse::Error(_) => response.clone(),
                _ => stale_key_response(),
            };
            step.extend(self.finish_key_decision(
                pending_key.request_id,
                pending_key.connection,
                key_response,
            ));
        }

        if let Some(request_id) = reply_to {
            step.replies.push((request_id, response));
        }

        step
    }

    /// Completes one off-thread user data merge and clears the maintenance lock.
    pub(crate) fn finish_merge(
        &mut self,
        request_id: RequestId,
        response: EngineResponse,
    ) -> HostStep {
        self.maintenance_running = false;
        HostStep::reply(request_id, response)
    }

    /// Releases the client, active session, and any deferred requests owned by `connection`.
    pub(crate) fn disconnect(&mut self, connection: ConnectionId) -> HostStep {
        self.clients.remove(&connection);
        self.release_session(connection);
        self.queries.drop_connection(connection);

        let mut replies = Vec::new();
        let disconnected_keys: Vec<QueryId> = self
            .pending_keys
            .iter()
            .filter_map(|(query_id, pending)| {
                (pending.connection == connection).then_some(*query_id)
            })
            .collect();
        for query_id in disconnected_keys {
            if let Some(pending) = self.pending_keys.remove(&query_id) {
                replies.push((
                    pending.request_id,
                    error_response(error_code::NO_ACTIVE_SESSION),
                ));
            }
        }
        for pending in std::mem::take(&mut self.pending_texts) {
            if pending.connection == connection {
                replies.push((
                    pending.request_id,
                    error_response(error_code::NO_ACTIVE_SESSION),
                ));
            } else {
                self.pending_texts.push(pending);
            }
        }

        HostStep {
            replies,
            work: Vec::new(),
            shutdown_requested: false,
        }
    }

    #[cfg(test)]
    pub(super) fn try_route_key(
        &mut self,
        connection: ConnectionId,
        route: &KeyRouteRequest,
    ) -> HostKeyRoute {
        if !self.has_client(connection) {
            return HostKeyRoute::Response(error_response(error_code::HELLO_REQUIRED));
        }
        self.try_route_key_inner(connection, route)
    }

    #[cfg(test)]
    pub(crate) fn prepare_merge_for_test(
        &self,
        connection: ConnectionId,
        request: &UserDataMergeRequest,
    ) -> Result<Arc<LearningStore>, EngineResponse> {
        self.prepare_merge(connection, request)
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

    fn attach(&mut self, connection: ConnectionId, _attach: AttachRequest) -> EngineResponse {
        let session = self
            .engine
            .new_session_with_key_mappings(self.key_mappings.clone());
        let response = update(&session, session.snapshot());
        self.session = Some(ActiveSession {
            owner: connection,
            session,
        });
        response
    }

    fn detach(&mut self, connection: ConnectionId) -> EngineResponse {
        self.release_session(connection);
        // Detach is idempotent. A delayed request from an old owner must not
        // clear a session that a different connection has since attached.
        EngineResponse::Ack
    }

    fn reset_key_state(&mut self, connection: ConnectionId) -> EngineResponse {
        if let Some(session) = self.active_session(connection) {
            session.reset_key_state();
        }
        EngineResponse::Ack
    }

    fn session_owned(&self, connection: ConnectionId) -> Option<&Session> {
        self.session
            .as_ref()
            .filter(|active| active.owner == connection)
            .map(|active| &active.session)
    }

    fn release_session(&mut self, connection: ConnectionId) {
        if self.session_owned(connection).is_some() {
            self.session = None;
        }
    }

    fn active_session(&mut self, connection: ConnectionId) -> Option<&mut Session> {
        self.session
            .as_mut()
            .filter(|active| active.owner == connection)
            .map(|active| &mut active.session)
    }

    fn key_query_active(&self, owner: ConnectionId) -> bool {
        self.pending_keys
            .values()
            .any(|pending| pending.connection == owner)
            || self
                .pending_texts
                .iter()
                .any(|pending| pending.connection == owner)
    }

    fn query_owner(
        &self,
        process_id: u32,
        client_id: &str,
    ) -> Result<ConnectionId, EngineResponse> {
        self.session
            .as_ref()
            .filter(|active| {
                self.clients
                    .get(&active.owner)
                    .is_some_and(|client| client.process_id == process_id && client.id == client_id)
            })
            .map(|active| active.owner)
            .ok_or_else(|| error_response(error_code::NO_ACTIVE_SESSION))
    }

    fn refresh_owner(&self, connection: ConnectionId) -> Result<ConnectionId, EngineResponse> {
        self.session_owned(connection)
            .map(|_| connection)
            .ok_or_else(|| error_response(error_code::NO_ACTIVE_SESSION))
    }

    fn prepare_query(
        &mut self,
        owner: ConnectionId,
        cancellation: Arc<AtomicBool>,
    ) -> Result<CandidateQuery, EngineResponse> {
        self.active_session(owner)
            .ok_or_else(|| error_response(error_code::NO_ACTIVE_SESSION))?
            .prepare_candidate_query(cancellation)
            .map_err(|failure| error_response(failure.code().as_u32()))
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
        owner: Result<ConnectionId, EngineResponse>,
        refresh_id: u64,
        cancellation: Option<Arc<AtomicBool>>,
    ) -> HostStep {
        let owner = match owner {
            Ok(owner) => owner,
            Err(response) => return HostStep::reply(request_id, response),
        };
        let cancellation = cancellation.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        // Keys take priority over background refreshes, and superseded or cancelled refreshes
        // return the existing retained view without interrupting an active query.
        if self.key_query_active(owner)
            || cancellation.load(Ordering::Acquire)
            || self.queries.is_superseded(owner, refresh_id)
        {
            return HostStep::reply(request_id, self.apply_query_result(owner, Ok(None)));
        }
        let query = match self.prepare_query(owner, cancellation) {
            Ok(query) => query,
            Err(response) => return HostStep::reply(request_id, response),
        };
        let query_id = self.queries.begin_refresh(owner, refresh_id);
        HostStep {
            replies: Vec::new(),
            work: vec![HostWork::Query {
                owner,
                query_id,
                reply_to: Some(request_id),
                query,
            }],
            shutdown_requested: false,
        }
    }

    fn start_route_key(
        &mut self,
        request_id: RequestId,
        connection: ConnectionId,
        route: KeyRouteRequest,
    ) -> HostStep {
        match self.try_route_key_inner(connection, &route) {
            HostKeyRoute::NeedsCandidates => {
                let query = match self.prepare_query(connection, Arc::new(AtomicBool::new(false))) {
                    Ok(query) => query,
                    Err(response) => return HostStep::reply(request_id, response),
                };
                let query_id = self.queries.allocate_id();
                self.pending_keys.insert(
                    query_id,
                    PendingKeyRoute {
                        request_id,
                        connection,
                        route,
                    },
                );
                HostStep {
                    replies: Vec::new(),
                    work: vec![HostWork::Query {
                        owner: connection,
                        query_id,
                        reply_to: None,
                        query,
                    }],
                    shutdown_requested: false,
                }
            }
            HostKeyRoute::Response(response) => {
                self.finish_key_decision(request_id, connection, response)
            }
        }
    }

    fn try_route_key_inner(
        &mut self,
        connection: ConnectionId,
        route: &KeyRouteRequest,
    ) -> HostKeyRoute {
        let Some(session) = self.active_session(connection) else {
            return HostKeyRoute::Response(error_response(error_code::NO_ACTIVE_SESSION));
        };
        let (event, context) = key_routing_input(route);
        match session.try_route_key_event(event, &context) {
            Ok(KeyRouteOutcome::NeedsCandidates) => HostKeyRoute::NeedsCandidates,
            Ok(KeyRouteOutcome::Decision(decision)) => {
                HostKeyRoute::Response(key_decision_response(session, Ok(decision)))
            }
            Err(failure) => HostKeyRoute::Response(key_decision_response(session, Err(failure))),
        }
    }

    fn finish_key_decision(
        &mut self,
        request_id: RequestId,
        connection: ConnectionId,
        response: EngineResponse,
    ) -> HostStep {
        let EngineResponse::KeyDecision(decision) = &response else {
            return HostStep::reply(request_id, response);
        };
        if !self
            .session_owned(connection)
            .is_some_and(|session| session.pending_text())
        {
            return HostStep::reply(request_id, response);
        }
        let query = match self.prepare_query(connection, Arc::new(AtomicBool::new(false))) {
            Ok(query) => query,
            Err(err_response) => return HostStep::reply(request_id, err_response),
        };
        let query_id = self.queries.allocate_id();
        self.pending_texts.push(PendingTextReply {
            request_id,
            connection,
            query_id,
            decision: decision.clone(),
        });
        HostStep {
            replies: Vec::new(),
            work: vec![HostWork::Query {
                owner: connection,
                query_id,
                reply_to: None,
                query,
            }],
            shutdown_requested: false,
        }
    }

    fn input(&mut self, connection: ConnectionId, input: InputRequest) -> EngineResponse {
        let Some(session) = self.active_session(connection) else {
            return error_response(error_code::NO_ACTIVE_SESSION);
        };
        let result = match input.action {
            EngineAction::Key(stroke) => session.handle(Action::Key(view::key_stroke(stroke))),
            EngineAction::Backspace => session.handle(Action::Backspace),
            EngineAction::Delete => session.handle(Action::Delete),
            EngineAction::Cancel => session.handle(Action::Cancel),
            EngineAction::Commit => session.handle(Action::Commit),
            EngineAction::CommitCandidateId { candidate_id } => {
                session.select_candidate_deferred(candidate_id)
            }
        };
        match result {
            Ok(result) => update(session, &result.snapshot),
            Err(failure) => error_response(failure.code().as_u32()),
        }
    }

    fn edit(&mut self, connection: ConnectionId, edit: EditRequest) -> EngineResponse {
        let Some(session) = self.active_session(connection) else {
            return error_response(error_code::NO_ACTIVE_SESSION);
        };
        let action = view::edit_action(edit.action);
        match session.edit_with_change(action) {
            Ok(outcome) if outcome.candidates_changed => update(session, &outcome.snapshot),
            Ok(outcome) => retain_candidates(session, &outcome.snapshot),
            Err(failure) => error_response(failure.code().as_u32()),
        }
    }

    fn route_key(&mut self, connection: ConnectionId, route: KeyRouteRequest) -> EngineResponse {
        let Some(session) = self.active_session(connection) else {
            return error_response(error_code::NO_ACTIVE_SESSION);
        };
        let (event, context) = key_routing_input(&route);
        let decision = session.route_key_event(event, &context);
        key_decision_response(session, decision)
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
        match self
            .with_learning(|store| store.dictionary_page(engine_layer(layer), offset, page_size))
        {
            Ok(page) => EngineResponse::UserDictionaryPage(UserDictionaryPageResponse {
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
            Err(response) => response,
        }
    }

    fn export_user_data(&self, request: UserDataExportRequest) -> EngineResponse {
        let Some(learning) = self.learning.as_ref() else {
            return error_response(error_code::INTERNAL);
        };
        let bytes = match learning.export_json() {
            Ok(bytes) => bytes,
            Err(error) => return error_response(error.code().as_u32()),
        };
        match yivacy_host::files::write_atomic(std::path::Path::new(&request.path), &bytes) {
            Ok(()) => EngineResponse::Ack,
            Err(_) => error_response(error_code::INTERNAL),
        }
    }

    fn start_merge(
        &mut self,
        request_id: RequestId,
        connection: ConnectionId,
        merge: UserDataMergeRequest,
    ) -> HostStep {
        match self.prepare_merge(connection, &merge) {
            Ok(learning) => {
                self.maintenance_running = true;
                HostStep {
                    replies: Vec::new(),
                    work: vec![HostWork::Merge {
                        request_id,
                        input_path: merge.input_path,
                        learning,
                    }],
                    shutdown_requested: false,
                }
            }
            Err(response) => HostStep::reply(request_id, response),
        }
    }

    fn prepare_merge(
        &self,
        connection: ConnectionId,
        request: &UserDataMergeRequest,
    ) -> Result<Arc<LearningStore>, EngineResponse> {
        if !self.has_client(connection) {
            return Err(error_response(error_code::HELLO_REQUIRED));
        }
        let Some(database) = self.database.as_deref() else {
            return Err(error_response(error_code::INTERNAL));
        };
        let requested =
            yivacy_host::database_identity(std::path::Path::new(&request.database_path)).ok();
        let expected = yivacy_host::database_identity(database).ok();
        if !std::path::Path::new(&request.database_path).is_absolute()
            || !std::path::Path::new(&request.input_path).is_absolute()
            || requested.is_none()
            || requested != expected
        {
            return Err(error_response(error_code::INVALID_INPUT));
        }
        self.learning
            .clone()
            .ok_or_else(|| error_response(error_code::INTERNAL))
    }
}

/// Executes one off-thread user-data merge and maps the result to the wire response.
pub(crate) fn run_merge(learning: &LearningStore, input_path: &str) -> EngineResponse {
    let result = std::fs::read(input_path)
        .map_err(|_| YivacyError::new(ErrorCode::Io))
        .and_then(|bytes| learning.merge_json(&bytes));
    match result {
        Ok(report) => {
            let counts = |value: yivacy_engine::MergeCounts| MergeCounts {
                added: value.added,
                updated: value.updated,
                unchanged: value.unchanged,
            };
            EngineResponse::UserDataMerged(UserDataMergeReport {
                permanent: counts(report.permanent),
                frequency: counts(report.frequency),
                context_unigrams: counts(report.context_unigrams),
                context_bigrams: counts(report.context_bigrams),
                reading_conflicts: report.reading_conflicts,
            })
        }
        Err(error) => error_response(error.code().as_u32()),
    }
}

fn is_management_request(request: &EngineRequest) -> bool {
    matches!(
        request,
        EngineRequest::UserDataMerge(_)
            | EngineRequest::UserDataExport(_)
            | EngineRequest::UserDictionaryPage(_)
            | EngineRequest::UserDictionaryDelete(_)
            | EngineRequest::UserDictionaryClear(_)
            | EngineRequest::Shutdown
    )
}

/// Shapes a deferred text reply once its candidate query settled.
fn deferred_text_reply(
    response: &EngineResponse,
    mut decision: KeyDecisionResponse,
) -> EngineResponse {
    match response {
        EngineResponse::Update(update) => {
            decision.view = Some(update.view.clone());
            EngineResponse::KeyDecision(decision)
        }
        // The partial selection was accepted before the suffix failed.
        EngineResponse::Error(error) if error.code == error_code::RESOURCE_LIMIT => {
            EngineResponse::KeyDecision(decision)
        }
        response => response.clone(),
    }
}

fn stale_key_response() -> EngineResponse {
    EngineResponse::KeyDecision(KeyDecisionResponse {
        disposition: KeyDisposition::Consume,
        effect: None,
        view: None,
    })
}

fn key_routing_input(route: &KeyRouteRequest) -> (KeyInputEvent, KeyRoutingContext) {
    (
        KeyInputEvent {
            phase: route.phase,
            stroke: view::to_engine_physical_key_stroke(route.stroke),
        },
        KeyRoutingContext {
            input_mode: route.context.input_mode,
            viewport: route
                .context
                .viewport
                .as_ref()
                .map(|viewport| KeyCandidateViewport {
                    visible_ids: viewport.visible_ids.clone(),
                    selected_id: viewport.selected_id,
                }),
            navigation_pending: route.context.navigation_pending,
        },
    )
}

/// Maps a session key decision or error into an IPC key-decision response.
fn key_decision_response(
    session: &Session,
    result: Result<KeyRoutingDecision, YivacyError>,
) -> EngineResponse {
    match result {
        Ok(decision) => {
            let disposition = match decision.disposition {
                EngineKeyDisposition::Consume => KeyDisposition::Consume,
                EngineKeyDisposition::PassThrough => KeyDisposition::PassThrough,
            };
            let effect = decision.effect.map(|effect| match effect {
                EngineKeyEffect::ToggleInputMode => KeyEffect::ToggleInputMode,
                EngineKeyEffect::Navigate { nav } => KeyEffect::Navigate { nav },
            });
            EngineResponse::KeyDecision(KeyDecisionResponse {
                disposition,
                effect,
                view: decision.snapshot.as_ref().map(|snapshot| {
                    projected_view(
                        session,
                        snapshot,
                        decision.candidates_current,
                        decision.candidates_changed,
                    )
                }),
            })
        }
        Err(failure) => error_response(failure.code().as_u32()),
    }
}

/// Projects one snapshot onto the wire contract, replacing or retaining candidates.
fn projected_view(
    session: &Session,
    snapshot: &Snapshot,
    candidates_selectable: bool,
    replace: bool,
) -> SessionView {
    if replace {
        view::session_view(snapshot, candidates_selectable, session.teardown_policy())
    } else {
        view::retained_session_view(snapshot, candidates_selectable, session.teardown_policy())
    }
}

/// Publishes `snapshot` and its current candidate rows.
fn update(session: &Session, snapshot: &Snapshot) -> EngineResponse {
    EngineResponse::Update(UpdateResponse {
        view: projected_view(session, snapshot, session.candidates_current(), true),
    })
}

/// Publishes `snapshot`, keeping the candidate rows.
fn retain_candidates(session: &Session, snapshot: &Snapshot) -> EngineResponse {
    EngineResponse::Update(UpdateResponse {
        view: projected_view(session, snapshot, session.candidates_current(), false),
    })
}

fn build_engine(
    options: &HostOptions,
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

fn engine_layer(layer: yivacy_ipc::engine::UserDictionaryLayer) -> UserDictionaryLayer {
    match layer {
        yivacy_ipc::engine::UserDictionaryLayer::Frequency => UserDictionaryLayer::Frequency,
        yivacy_ipc::engine::UserDictionaryLayer::Permanent => UserDictionaryLayer::Permanent,
    }
}

fn engine_scope(scope: yivacy_ipc::engine::UserDictionaryClearScope) -> UserDictionaryClearScope {
    match scope {
        yivacy_ipc::engine::UserDictionaryClearScope::Frequency => {
            UserDictionaryClearScope::Frequency
        }
        yivacy_ipc::engine::UserDictionaryClearScope::Permanent => {
            UserDictionaryClearScope::Permanent
        }
        yivacy_ipc::engine::UserDictionaryClearScope::All => UserDictionaryClearScope::All,
    }
}

fn dictionary_image_path(options: &HostOptions, root: &DataRoot) -> PathBuf {
    options
        .dictionary
        .clone()
        .unwrap_or_else(|| root.dictionary_cache())
}

fn load_dictionary(options: &HostOptions, root: &DataRoot) -> Result<MemoryDictionary, HostError> {
    load_image_file(&dictionary_image_path(options, root)).map_err(dictionary_error)
}

fn loaded_pack_id(options: &HostOptions, root: &DataRoot) -> Option<String> {
    dictionary_image_path(options, root)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
}

fn dictionary_error(failure: YivacyError) -> HostError {
    HostError::Dictionary(failure.code().as_u32())
}

fn load_octagram_model(
    options: &HostOptions,
    root: &DataRoot,
) -> Result<Option<OctagramModel>, HostError> {
    let Some(model_id) = &options.octagram_model_id else {
        return Ok(None);
    };
    let path = root
        .octagram_model(model_id)
        .map_err(|_| HostError::Octagram(ErrorCode::InvalidInput.as_u32()))?;
    OctagramModel::open(path)
        .map(Some)
        .map_err(|failure| HostError::Octagram(failure.code().as_u32()))
}

fn open_learning(
    root: &DataRoot,
    parameters: &yivacy_engine::EngineParameters,
) -> Option<Arc<LearningStore>> {
    let store =
        LearningStore::open_with_parameters(root.user_db(), parameters.learning.clone()).ok()?;
    Some(Arc::new(store))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}
