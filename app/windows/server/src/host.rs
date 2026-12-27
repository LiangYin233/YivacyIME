//! Single-threaded owner of the engine, sessions, UI candidate projection,
//! persistence, and background query scheduling.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use yivacy_engine::{
    Action, CandidateQuery, CandidateQueryResult, ConfigKeyMapping, Engine, EngineOpenError,
    EngineOpenOptions, EngineOpenStage, ErrorCode, ErrorDetail, ExtensionResources, IoErrorKind,
    KeyInputEvent, KeyRoutingDecision, LearningSink, LeftContext, NeuralRerankerInputs,
    ResourceKind, Session, Snapshot, YivacyError,
};
use yivacy_host::files::{RerankerFilePaths, mmap_file};
use yivacy_host::{DataRoot, DataTransaction, ExtensionConfig};
use yivacy_ipc::engine::{
    ClientRole, EngineHello, EngineRequest, EngineResponse, EngineStatus, InputMode,
    KeyDecisionResponse, KeyEffect, KeyEventPhase, KeyPreflightRule, KeyRouteRequest,
    MAX_HOST_LEFT_CONTEXT_UTF16, TextEdit, UserDictionaryDeleteRequest, error_code,
};
use yivacy_ipc::{
    CandidateItem, CandidatePresentation, CandidateStateUpdate, CandidateViewport,
    ProtocolErrorCode, ScreenRect, UiPush,
};
use yivacy_user::LearningStore;
use yivacy_winpipe::is_process_app_container;
#[cfg(not(test))]
use yivacy_winpipe::process_image_path;

mod projection;
mod view;

use projection::{CandidateProjection, PresentationState};

pub type ConnectionId = u64;
pub(crate) type QueryId = u64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ReplyTarget {
    pub(crate) connection: ConnectionId,
    pub(crate) request_id: u64,
}

#[derive(Clone)]
pub struct HostOptions {
    pub dictionary: Option<PathBuf>,
    #[cfg(test)]
    pub data_dir: PathBuf,
    pub octagram_model_id: Option<String>,
    pub reranker_paths: Option<RerankerFilePaths>,
    pub parameters: Arc<yivacy_engine::EngineParameters>,
    pub key_mappings: Vec<ConfigKeyMapping>,
    pub extensions: ExtensionConfig,
    pub extension_resources: Option<Arc<ExtensionResources>>,
}

impl Default for HostOptions {
    fn default() -> Self {
        Self {
            dictionary: None,
            #[cfg(test)]
            data_dir: PathBuf::new(),
            octagram_model_id: None,
            reranker_paths: None,
            parameters: Arc::clone(yivacy_engine::default_engine_parameters()),
            key_mappings: Vec::new(),
            extensions: ExtensionConfig::default(),
            extension_resources: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LearningDrain {
    #[cfg_attr(not(test), allow(dead_code))]
    NotAttached,
    Drained,
    Failed(u32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostShutdown {
    pub sessions_closed: usize,
    pub learning: LearningDrain,
}

/// Background candidate query scheduled by the host for the worker thread.
pub(crate) struct HostWork {
    pub(crate) owner: ConnectionId,
    pub(crate) query_id: QueryId,
    pub(crate) query: CandidateQuery,
}

/// Async push emitted by host transitions (`request_id == 0`).
#[derive(Debug)]
pub(crate) enum HostPush {
    Tsf {
        connection: ConnectionId,
        response: EngineResponse,
    },
    Ui {
        connection: ConnectionId,
        push: UiPush<Arc<[CandidateItem]>>,
    },
}

/// Target window/section requested when ensuring the UI process is visible.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UiOpenTarget {
    Settings,
    Guide,
}

impl UiOpenTarget {
    fn into_push(self) -> UiPush<Arc<[CandidateItem]>> {
        match self {
            Self::Settings => UiPush::OpenSettings,
            Self::Guide => UiPush::OpenGuide,
        }
    }
}

/// Result of one host transition: completed replies, async pushes, scheduled work, and lifecycle flags.
#[derive(Default)]
pub(crate) struct HostStep {
    pub(crate) replies: Vec<(ReplyTarget, EngineResponse)>,
    pub(crate) pushes: Vec<HostPush>,
    pub(crate) close_connections: Vec<ConnectionId>,
    pub(crate) close_after_write: Vec<ConnectionId>,
    pub(crate) work: Option<HostWork>,
    pub(crate) shutdown: bool,
    pub(crate) spawn_ui: Option<UiOpenTarget>,
}

impl HostStep {
    fn reply(connection: ConnectionId, request_id: u64, response: EngineResponse) -> Self {
        let mut step = Self::default();
        step.push_reply(connection, request_id, response);
        step
    }

    fn error(connection: ConnectionId, request_id: u64, code: u32) -> Self {
        Self::reply(connection, request_id, error_response(code))
    }

    fn push_reply(&mut self, connection: ConnectionId, request_id: u64, response: EngineResponse) {
        if request_id == 0 {
            return;
        }
        self.replies.push((
            ReplyTarget {
                connection,
                request_id,
            },
            response,
        ));
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DeliveredUi {
    snapshot_revision: u64,
    selectable: bool,
    anchor: ScreenRect,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DeliveredHost {
    generation: u64,
    selectable: bool,
}

#[derive(Clone, Copy, Debug)]
struct InFlightQuery {
    id: QueryId,
    revision: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QueryRetry {
    Idle,
    Retried(u64),
    Failed(u64),
}

#[derive(Debug)]
enum DeferredRequest {
    Key {
        request_id: u64,
        route: KeyRouteRequest,
    },
    Cancel {
        request_id: u64,
    },
    CommitCandidate {
        request_id: u64,
        candidate_id: u32,
    },
}

impl DeferredRequest {
    fn request_id(&self) -> u64 {
        match *self {
            Self::Key { request_id, .. }
            | Self::Cancel { request_id }
            | Self::CommitCandidate { request_id, .. } => request_id,
        }
    }
}

struct ActiveSession {
    owner: ConnectionId,
    session: Session,
    query_in_flight: Option<InFlightQuery>,
    query_retry: QueryRetry,
    deferred_keys: VecDeque<DeferredRequest>,
    presentation: Option<PresentationState>,
    projection: CandidateProjection,
    delivered_ui: Option<DeliveredUi>,
    delivered_host: Option<DeliveredHost>,
}

impl ActiveSession {
    fn new(owner: ConnectionId, session: Session) -> Self {
        Self {
            owner,
            session,
            query_in_flight: None,
            query_retry: QueryRetry::Idle,
            deferred_keys: VecDeque::new(),
            presentation: None,
            projection: CandidateProjection::default(),
            delivered_ui: None,
            delivered_host: None,
        }
    }

    fn needs_fresh_query(&self) -> bool {
        !self.session.candidates_current()
            && !self.session.snapshot().preedit.is_empty()
            && self.query_retry != QueryRetry::Failed(self.session.revision())
    }

    fn custom_ui(&self) -> bool {
        self.presentation
            .is_some_and(|pres| pres.renderer == CandidatePresentation::Custom)
    }

    fn apply_text_update(
        &mut self,
        snapshot: &Snapshot,
        next_snapshot_revision: &mut u64,
    ) -> (TextEdit, bool) {
        let edit = view::text_edit(snapshot, self.session.teardown_policy());
        let composition_ended = self.projection.apply_snapshot(
            snapshot,
            true,
            self.session.candidates_current(),
            next_snapshot_revision,
        );
        (edit, composition_ended)
    }

    fn hide_ui_if_delivered(
        &mut self,
        ui_connection: Option<ConnectionId>,
        anchor: ScreenRect,
        immediate: bool,
        pushes: &mut Vec<HostPush>,
    ) {
        if self.delivered_ui.take().is_some()
            && let Some(ui) = ui_connection
        {
            pushes.push(HostPush::Ui {
                connection: ui,
                push: UiPush::State(CandidateStateUpdate {
                    immediate,
                    visible: false,
                    selectable: false,
                    anchor,
                }),
            });
        }
    }

    fn sync_presentation(
        &mut self,
        ui_connection: Option<ConnectionId>,
        pushes: &mut Vec<HostPush>,
    ) {
        let Some(PresentationState { anchor, renderer }) = self.presentation else {
            return;
        };
        match renderer {
            CandidatePresentation::Custom => {
                self.delivered_host = None;
                self.sync_custom_ui(ui_connection, anchor, pushes);
            }
            CandidatePresentation::Host => {
                self.hide_ui_if_delivered(ui_connection, anchor, true, pushes);
                self.sync_host_candidates(pushes);
            }
            CandidatePresentation::Hidden => {
                self.hide_ui_if_delivered(ui_connection, anchor, true, pushes);
                self.delivered_host = None;
            }
        }
    }

    fn sync_custom_ui(
        &mut self,
        ui_connection: Option<ConnectionId>,
        anchor: ScreenRect,
        pushes: &mut Vec<HostPush>,
    ) {
        if !self.projection.visible() {
            self.hide_ui_if_delivered(ui_connection, anchor, false, pushes);
            return;
        }
        let Some(connection) = ui_connection else {
            self.delivered_ui = None;
            return;
        };
        let desired = DeliveredUi {
            snapshot_revision: self.projection.snapshot_revision,
            selectable: self.projection.selectable,
            anchor,
        };
        let push = match self.delivered_ui {
            Some(prev) if prev == desired => return,
            Some(prev) if prev.snapshot_revision == desired.snapshot_revision => {
                UiPush::State(CandidateStateUpdate {
                    immediate: false,
                    visible: true,
                    selectable: desired.selectable,
                    anchor,
                })
            }
            _ => UiPush::Snapshot(self.projection.to_ui_snapshot(anchor)),
        };
        self.delivered_ui = Some(desired);
        pushes.push(HostPush::Ui { connection, push });
    }

    fn sync_host_candidates(&mut self, pushes: &mut Vec<HostPush>) {
        let desired = self.projection.visible().then_some(DeliveredHost {
            generation: self.projection.generation,
            selectable: self.projection.selectable,
        });
        let batch = match (self.delivered_host, desired) {
            (previous, Some(next)) if previous != desired => view::host_candidates(
                &self.projection.candidates,
                next.generation,
                next.selectable,
            ),
            (Some(previous), None) => view::host_candidates(&[], previous.generation, false),
            _ => return,
        };
        self.delivered_host = desired;
        pushes.push(HostPush::Tsf {
            connection: self.owner,
            response: EngineResponse::PushHostCandidates(batch),
        });
    }
}

impl Drop for ActiveSession {
    fn drop(&mut self) {
        self.session.cancel_candidate_query();
    }
}

struct ClientAuth {
    role: ClientRole,
    is_app_container: bool,
}

struct Connection {
    pid: u32,
    auth: Option<ClientAuth>,
}

/// Single-threaded owner of the engine, active session, UI state, learning store, and query lifecycle.
pub struct EngineHost {
    engine: Engine,
    session: Option<ActiveSession>,
    connections: HashMap<ConnectionId, Connection>,
    ui_connection: Option<ConnectionId>,
    pending_ui_target: Option<UiOpenTarget>,
    needs_dictionary_guide: bool,
    guide_prompted: bool,
    key_mappings: Vec<ConfigKeyMapping>,
    key_preflight: Vec<KeyPreflightRule>,
    learning: Option<Arc<LearningStore>>,
    next_query_id: QueryId,
    next_snapshot_revision: u64,
}

impl EngineHost {
    pub(crate) fn open_with_transaction(
        options: HostOptions,
        transaction: &DataTransaction<'_>,
    ) -> Result<Self, EngineOpenError> {
        let octagram_bytes = match &options.octagram_model_id {
            Some(model_id) => {
                let path = transaction
                    .octagram_model(model_id)
                    .map_err(|_| open_error(EngineOpenStage::Octagram, ErrorCode::InvalidInput))?;
                Some(mmap_file(&path).map_err(|error| {
                    open_io_error(EngineOpenStage::Octagram, ResourceKind::Octagram, &error)
                })?)
            }
            None => None,
        };
        let learning = open_learning(transaction);
        let allow_missing_dictionary = options.dictionary.is_none();
        let needs_dictionary_guide = allow_missing_dictionary
            && !yivacy_host::files::has_dictionary_sources(&transaction.dictionary_dir());
        let dictionary_path = options
            .dictionary
            .unwrap_or_else(|| transaction.dictionary_cache());
        let dictionary_bytes = match mmap_file(&dictionary_path) {
            Ok(bytes) => Some(bytes),
            Err(error)
                if allow_missing_dictionary && error.kind() == std::io::ErrorKind::NotFound =>
            {
                None
            }
            Err(error) => {
                return Err(open_io_error(
                    EngineOpenStage::Dictionary,
                    ResourceKind::Dictionary,
                    &error,
                ));
            }
        };
        let reranker_inputs = if options.parameters.reranker.enabled {
            match options.reranker_paths {
                Some(paths) => Some(NeuralRerankerInputs {
                    onnx_bytes: mmap_file(&paths.onnx_path).map_err(|error| {
                        open_io_error(
                            EngineOpenStage::Reranker,
                            ResourceKind::RerankerOnnx,
                            &error,
                        )
                    })?,
                    tokenizer_bytes: Arc::new(std::fs::read(&paths.tokenizer_path).map_err(
                        |error| {
                            open_io_error(
                                EngineOpenStage::Reranker,
                                ResourceKind::RerankerTokenizer,
                                &error,
                            )
                        },
                    )?),
                    weights_bytes: Arc::new(std::fs::read(&paths.weights_path).map_err(
                        |error| {
                            open_io_error(
                                EngineOpenStage::Reranker,
                                ResourceKind::RerankerWeights,
                                &error,
                            )
                        },
                    )?),
                    dylib_path: paths.dylib_path,
                }),
                None => None,
            }
        } else {
            None
        };
        let mut open_options = EngineOpenOptions::new();
        open_options.dictionary_bytes = dictionary_bytes;
        open_options.octagram_bytes = octagram_bytes;
        open_options.reranker_inputs = reranker_inputs;
        open_options.parameters = Arc::clone(&options.parameters);
        open_options.extension_config = options.extensions;
        open_options.extension_resources = options.extension_resources;
        open_options.learning_sink = learning
            .as_ref()
            .map(|store| Arc::clone(store) as Arc<dyn LearningSink>);
        let engine = Engine::open(open_options)?;
        let key_preflight = options
            .key_mappings
            .iter()
            .map(ConfigKeyMapping::preflight_rule)
            .collect();
        Ok(Self {
            engine,
            session: None,
            connections: HashMap::new(),
            ui_connection: None,
            pending_ui_target: None,
            needs_dictionary_guide,
            guide_prompted: false,
            key_mappings: options.key_mappings,
            key_preflight,
            learning,
            next_query_id: 1,
            next_snapshot_revision: 1,
        })
    }

    pub fn learning_available(&self) -> bool {
        self.learning
            .as_ref()
            .is_some_and(|store| store.is_available())
    }

    pub fn learning_pending(&self) -> u64 {
        self.learning
            .as_ref()
            .map_or(0, |store| store.stats().pending)
    }

    pub(crate) fn connect(&mut self, connection: ConnectionId, pid: u32) {
        self.connections
            .insert(connection, Connection { pid, auth: None });
    }

    fn allocate_query_id(&mut self) -> QueryId {
        let id = self.next_query_id;
        self.next_query_id = self.next_query_id.wrapping_add(1).max(1);
        id
    }

    pub(super) fn session_count(&self) -> usize {
        usize::from(self.session.is_some())
    }

    fn client_role(&self, connection: ConnectionId) -> Option<ClientRole> {
        self.connections
            .get(&connection)
            .and_then(|conn| conn.auth.as_ref())
            .map(|auth| auth.role)
    }

    fn ui_pid(&self) -> Option<u32> {
        self.ui_connection
            .and_then(|connection| self.connections.get(&connection))
            .map(|conn| conn.pid)
    }

    /// Applies one IPC request or notification on a connected client.
    pub(crate) fn handle_request(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        request: EngineRequest,
    ) -> HostStep {
        if let EngineRequest::Hello { role } = request {
            return self.hello(request_id, connection, role);
        }

        let Some(auth) = self
            .connections
            .get(&connection)
            .and_then(|conn| conn.auth.as_ref())
        else {
            let mut step = HostStep::reply(
                connection,
                request_id,
                error_response(error_code::HELLO_REQUIRED),
            );
            step.close_after_write.push(connection);
            return step;
        };
        let role = auth.role;
        let is_app_container = auth.is_app_container;

        if matches!(
            request,
            EngineRequest::UserDataImport { .. }
                | EngineRequest::UserDataExport { .. }
                | EngineRequest::UserContextBigramPage { .. }
                | EngineRequest::UserContextBigramDelete { .. }
                | EngineRequest::UserDictionaryClear { .. }
        ) && (role != ClientRole::Control || is_app_container)
        {
            return HostStep::reply(
                connection,
                request_id,
                error_response(ProtocolErrorCode::InvalidPayload.as_u32()),
            );
        }

        match request {
            EngineRequest::Attach => self.attach(request_id, connection),
            EngineRequest::Detach => self.detach(request_id, connection),
            EngineRequest::Cancel => {
                self.enqueue_session_request(connection, DeferredRequest::Cancel { request_id })
            }
            EngineRequest::CommitCandidate { candidate_id } => self.enqueue_session_request(
                connection,
                DeferredRequest::CommitCandidate {
                    request_id,
                    candidate_id,
                },
            ),
            EngineRequest::RouteKeyEvent(route) => {
                self.enqueue_session_request(connection, DeferredRequest::Key { request_id, route })
            }
            EngineRequest::UpdatePresentation {
                anchor,
                presentation,
            } => self.update_presentation(request_id, connection, anchor, presentation),
            EngineRequest::OpenSettings => self.open_settings(connection, request_id),
            EngineRequest::UiSelect {
                candidate_id,
                snapshot_revision,
            } => self.update_ui_candidate(
                request_id,
                connection,
                candidate_id,
                snapshot_revision,
                Session::select_candidate_deferred,
            ),
            EngineRequest::UiCandidateAction(action) => self.update_ui_candidate(
                request_id,
                connection,
                action.candidate_id,
                action.snapshot_revision,
                |session, candidate_id| {
                    session.apply_candidate_action(candidate_id, action.action)?;
                    session.refresh_candidates()
                },
            ),
            EngineRequest::UiViewport(viewport) => {
                self.ui_viewport(request_id, connection, viewport)
            }
            EngineRequest::Status => HostStep::reply(
                connection,
                request_id,
                EngineResponse::Status(self.status()),
            ),
            EngineRequest::UserDictionaryPage(page) => HostStep::reply(
                connection,
                request_id,
                self.learning_reply(
                    |store| {
                        store.dictionary_page(
                            page.layer,
                            page.offset,
                            page.page_size,
                            page.sort,
                            page.search,
                        )
                    },
                    EngineResponse::UserDictionaryPage,
                ),
            ),
            EngineRequest::UserDictionaryDelete(delete) => HostStep::reply(
                connection,
                request_id,
                self.learning_ack(|store| {
                    let UserDictionaryDeleteRequest { layer, code, text } = delete;
                    store.delete_dictionary_entry(layer, code, text)
                }),
            ),
            EngineRequest::UserDictionaryClear { scope } => HostStep::reply(
                connection,
                request_id,
                self.learning_ack(|store| store.clear_dictionary(scope)),
            ),
            EngineRequest::CandidateOverridePage { offset, page_size } => HostStep::reply(
                connection,
                request_id,
                self.learning_reply(
                    |store| store.override_page(offset, page_size),
                    EngineResponse::CandidateOverridePage,
                ),
            ),
            EngineRequest::CandidateOverrideClear { code, text } => HostStep::reply(
                connection,
                request_id,
                self.learning_ack(|store| store.clear_override(code, text)),
            ),
            EngineRequest::CandidateOverrideClearAll => HostStep::reply(
                connection,
                request_id,
                self.learning_ack(LearningStore::clear_all_overrides),
            ),
            EngineRequest::UserDataExport { path } => {
                HostStep::reply(connection, request_id, self.export_user_data(&path))
            }
            EngineRequest::UserDataImport { path } => {
                HostStep::reply(connection, request_id, self.import_user_data(&path))
            }
            EngineRequest::UserContextBigramPage {
                offset,
                page_size,
                sort,
                search,
            } => HostStep::reply(
                connection,
                request_id,
                self.learning_reply(
                    |store| store.bigram_page(offset, page_size, sort, search),
                    EngineResponse::UserContextBigramPage,
                ),
            ),
            EngineRequest::UserContextBigramDelete {
                previous_word,
                next_word,
            } => HostStep::reply(
                connection,
                request_id,
                self.learning_ack(|store| store.delete_bigram(previous_word, next_word)),
            ),
            EngineRequest::Shutdown { include_ui } => {
                let mut step = HostStep::reply(connection, request_id, EngineResponse::Shutdown);
                step.shutdown = true;
                if include_ui && let Some(ui) = self.ui_connection {
                    step.pushes.push(HostPush::Ui {
                        connection: ui,
                        push: UiPush::Shutdown,
                    });
                }
                step
            }
            EngineRequest::Hello { .. } => {
                unreachable!("handled before authentication gate")
            }
        }
    }

    /// Completes one self-scheduled background candidate query.
    pub(crate) fn finish_query(
        &mut self,
        owner: ConnectionId,
        query_id: QueryId,
        result: Result<Option<CandidateQueryResult>, YivacyError>,
    ) -> HostStep {
        let mut step = HostStep::default();
        let Some(active) = owned_session_mut(&mut self.session, owner) else {
            return step;
        };
        let Some(in_flight) = active.query_in_flight.as_ref() else {
            return step;
        };
        if in_flight.id != query_id {
            return step;
        }
        let query_revision = in_flight.revision;
        active.query_in_flight = None;

        let mut composition_ended = false;
        let mut applied_current = false;
        match result {
            Ok(Some(query_result)) => {
                if let Ok(Some(applied)) = active.session.apply_candidate_query(query_result) {
                    applied_current = true;
                    active.query_retry = QueryRetry::Idle;
                    let current = active.session.candidates_current();
                    composition_ended = active.projection.apply_snapshot(
                        &applied,
                        true,
                        current,
                        &mut self.next_snapshot_revision,
                    );
                }
            }
            Ok(None) => {}
            Err(_) => {
                if query_revision == active.session.revision() {
                    active.query_retry = QueryRetry::Failed(query_revision);
                }
            }
        }
        if !applied_current
            && query_revision == active.session.revision()
            && active.query_retry != QueryRetry::Failed(query_revision)
            && !active.session.candidates_current()
            && !active.session.snapshot().preedit.is_empty()
        {
            active.query_retry = match active.query_retry {
                QueryRetry::Retried(rev) if rev == query_revision => {
                    QueryRetry::Failed(query_revision)
                }
                _ => QueryRetry::Retried(query_revision),
            };
        }

        if !active.deferred_keys.is_empty() {
            if active.needs_fresh_query() {
                self.reconcile_after_snapshot(composition_ended, &mut step);
                return step;
            }
            if composition_ended {
                self.flush_composition_end(&mut step);
            }
            self.drain_deferred_requests(owner, &mut step);
            self.reconcile_active_session(&mut step);
            return step;
        }

        self.reconcile_after_snapshot(composition_ended, &mut step);
        step
    }

    /// Releases the client and any session or UI role owned by `connection`.
    pub(crate) fn disconnect(&mut self, connection: ConnectionId) -> HostStep {
        self.connections.remove(&connection);
        let mut step = HostStep::default();
        self.release_connection_ownership(connection, &mut step);
        step
    }

    fn release_connection_ownership(&mut self, connection: ConnectionId, step: &mut HostStep) {
        if self.ui_connection == Some(connection) {
            self.ui_connection = None;
            if let Some(active) = self.session.as_mut() {
                active.delivered_ui = None;
            }
        }
        self.clear_session_if_owned(connection, step);
    }

    /// Reports engine identity and health without exposing user text.
    pub fn status(&self) -> EngineStatus {
        EngineStatus {
            engine_version: yivacy_engine::VERSION.to_owned(),
            dictionary_size: self.engine.dictionary_size(),
            ui_pid: self.ui_pid(),
        }
    }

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

    fn hello(&mut self, request_id: u64, connection: ConnectionId, role: ClientRole) -> HostStep {
        let Some(process_id) = self.connections.get(&connection).map(|conn| conn.pid) else {
            let mut step = HostStep::reply(
                connection,
                request_id,
                error_response(error_code::HELLO_REQUIRED),
            );
            step.close_after_write.push(connection);
            return step;
        };
        if role == ClientRole::Ui && !verify_ui_client_identity(process_id) {
            log::warn!("rejected UI handshake connection={connection} client_pid={process_id}");
            let mut step = self.disconnect(connection);
            step.push_reply(
                connection,
                request_id,
                error_response(ProtocolErrorCode::InvalidPayload.as_u32()),
            );
            step.close_after_write.push(connection);
            return step;
        }
        let mut step = HostStep::default();
        self.release_connection_ownership(connection, &mut step);
        let is_app_container = role == ClientRole::Control
            && !matches!(is_process_app_container(process_id), Ok(false));
        if let Some(conn) = self.connections.get_mut(&connection) {
            conn.auth = Some(ClientAuth {
                role,
                is_app_container,
            });
        }
        step.push_reply(
            connection,
            request_id,
            EngineResponse::Hello(EngineHello {
                key_preflight: self.key_preflight.clone(),
                needs_dictionary_guide: self.needs_dictionary_guide && !self.guide_prompted,
            }),
        );
        if role == ClientRole::Ui {
            if let Some(old_ui) = self.ui_connection.replace(connection)
                && old_ui != connection
            {
                self.connections.remove(&old_ui);
                step.close_connections.push(old_ui);
            }
            if let Some(active) = self.session.as_mut() {
                active.delivered_ui = None;
                active.sync_presentation(self.ui_connection, &mut step.pushes);
            }
            if let Some(target) = self.pending_ui_target.take() {
                step.pushes.push(HostPush::Ui {
                    connection,
                    push: target.into_push(),
                });
            }
        }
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
            while let Some(deferred) = active.deferred_keys.pop_front() {
                step.push_reply(
                    active.owner,
                    deferred.request_id(),
                    error_response(error_code::NO_ACTIVE_SESSION),
                );
            }
            let anchor = active
                .presentation
                .map_or_else(ScreenRect::default, |pres| pres.anchor);
            active.hide_ui_if_delivered(self.ui_connection, anchor, true, &mut step.pushes);
        }
    }

    fn attach(&mut self, request_id: u64, connection: ConnectionId) -> HostStep {
        let mut step = HostStep::default();
        self.clear_session(&mut step);
        let session = self
            .engine
            .new_session_with_key_mappings(self.key_mappings.clone());
        let edit = view::text_edit(session.snapshot(), session.teardown_policy());
        self.session = Some(ActiveSession::new(connection, session));
        step.push_reply(connection, request_id, EngineResponse::Update(edit));
        step
    }

    fn detach(&mut self, request_id: u64, connection: ConnectionId) -> HostStep {
        let mut step = HostStep::default();
        self.clear_session_if_owned(connection, &mut step);
        step.push_reply(connection, request_id, EngineResponse::Ack);
        step
    }

    fn flush_composition_end(&mut self, step: &mut HostStep) {
        if let Some(active) = self.session.as_mut() {
            active.sync_presentation(self.ui_connection, &mut step.pushes);
            active.presentation = None;
        }
    }

    fn reconcile_after_snapshot(&mut self, composition_ended: bool, step: &mut HostStep) {
        self.reconcile_active_session(step);
        if composition_ended && let Some(active) = self.session.as_mut() {
            active.presentation = None;
        }
    }

    fn reconcile_active_session(&mut self, step: &mut HostStep) {
        let ui_connection = self.ui_connection;
        let Some(active) = self.session.as_mut() else {
            return;
        };
        active.sync_presentation(ui_connection, &mut step.pushes);

        if !active.needs_fresh_query() || active.query_in_flight.is_some() {
            return;
        }
        let current_revision = active.session.revision();
        let owner = active.owner;
        let cancellation = Arc::new(AtomicBool::new(false));
        let Ok(query) = active.session.prepare_candidate_query(cancellation) else {
            active.query_retry = QueryRetry::Failed(current_revision);
            if !active.deferred_keys.is_empty() {
                self.drain_deferred_requests(owner, step);
                self.reconcile_active_session(step);
            }
            return;
        };
        let revision = query.revision();
        let query_id = self.allocate_query_id();
        if let Some(active) = self.session.as_mut() {
            active.query_in_flight = Some(InFlightQuery {
                id: query_id,
                revision,
            });
        }
        step.work = Some(HostWork {
            owner,
            query_id,
            query,
        });
    }

    fn enqueue_session_request(
        &mut self,
        connection: ConnectionId,
        mut request: DeferredRequest,
    ) -> HostStep {
        let Some(active) = owned_session_mut(&mut self.session, connection) else {
            return HostStep::error(
                connection,
                request.request_id(),
                error_code::NO_ACTIVE_SESSION,
            );
        };
        let was_queued = !active.deferred_keys.is_empty();
        if was_queued && let DeferredRequest::Key { route, .. } = &mut request {
            route.left_context = None;
        }
        active.deferred_keys.push_back(request);
        if was_queued {
            return HostStep::default();
        }
        let mut step = HostStep::default();
        self.drain_deferred_requests(connection, &mut step);
        self.reconcile_active_session(&mut step);
        step
    }

    fn drain_deferred_requests(&mut self, owner: ConnectionId, step: &mut HostStep) {
        let role = self.client_role(owner);
        while let Some(active) = owned_session_mut(&mut self.session, owner) {
            let Some(next) = active.deferred_keys.pop_front() else {
                break;
            };
            let composition_ended = match next {
                DeferredRequest::Key {
                    request_id,
                    mut route,
                } => {
                    let (left_context, event) = prepare_route_key(active, role, &mut route);
                    if active
                        .session
                        .event_requires_candidates(event, &route.context)
                        && active.query_retry != QueryRetry::Failed(active.session.revision())
                    {
                        active
                            .deferred_keys
                            .push_front(DeferredRequest::Key { request_id, route });
                        break;
                    }
                    self.apply_route_key(request_id, owner, route, event, left_context, step)
                }
                DeferredRequest::Cancel { request_id } => {
                    self.apply_text_action(request_id, owner, step, |session| {
                        session.handle(Action::Cancel)
                    })
                }
                DeferredRequest::CommitCandidate {
                    request_id,
                    candidate_id,
                } => self.apply_text_action(request_id, owner, step, |session| {
                    session.select_candidate_deferred(candidate_id)
                }),
            };
            if composition_ended == Some(true) {
                self.flush_composition_end(step);
            }
        }
    }

    fn apply_route_key(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        route: KeyRouteRequest,
        event: KeyInputEvent,
        left_context: Option<String>,
        step: &mut HostStep,
    ) -> Option<bool> {
        let Some(active) = owned_session_mut(&mut self.session, connection) else {
            step.push_reply(
                connection,
                request_id,
                error_response(error_code::NO_ACTIVE_SESSION),
            );
            return None;
        };

        let custom_ui = active.custom_ui();
        let was_composing = !active.session.snapshot().preedit.is_empty();
        if let Some(text) = left_context
            .as_deref()
            .filter(|_| !was_composing && route.context.input_mode == InputMode::Chinese)
        {
            let text = if text
                .encode_utf16()
                .take(MAX_HOST_LEFT_CONTEXT_UTF16 + 1)
                .count()
                > MAX_HOST_LEFT_CONTEXT_UTF16
            {
                ""
            } else {
                text
            };
            if let Err(failure) = active.session.set_left_context(LeftContext::Host(text)) {
                step.push_reply(
                    connection,
                    request_id,
                    error_response(failure.code().as_u32()),
                );
                return None;
            }
        }
        let mut decision = match active.session.route_key_event(event, &route.context) {
            Ok(decision) => decision,
            Err(failure) => {
                step.push_reply(
                    connection,
                    request_id,
                    error_response(failure.code().as_u32()),
                );
                return None;
            }
        };

        let entered_composition = self.needs_dictionary_guide
            && !self.guide_prompted
            && !was_composing
            && route.context.input_mode == InputMode::Chinese
            && decision.snapshot.as_deref().is_some_and(|snapshot| {
                !snapshot.preedit.is_empty() && snapshot.committed.is_none()
            });
        if entered_composition {
            self.guide_prompted = true;
            let cancelled = match active.session.handle(Action::Cancel) {
                Ok(result) => result,
                Err(failure) => {
                    step.push_reply(
                        connection,
                        request_id,
                        error_response(failure.code().as_u32()),
                    );
                    return None;
                }
            };
            let (edit, composition_ended) =
                active.apply_text_update(&cancelled, &mut self.next_snapshot_revision);
            step.push_reply(
                connection,
                request_id,
                EngineResponse::KeyDecision(KeyDecisionResponse {
                    disposition: decision.disposition,
                    effect: None,
                    edit: Some(edit),
                    guide_triggered: true,
                }),
            );
            self.queue_open_ui(UiOpenTarget::Guide, step);
            return Some(composition_ended);
        }

        let mut response = key_decision_response(&active.session, &mut decision);
        if custom_ui && let Some(KeyEffect::Navigate { nav }) = response.effect {
            response.effect = None;
            if let (Some(ui), Some(intent)) = (
                self.ui_connection,
                active.projection.project_navigation(nav),
            ) {
                step.pushes.push(HostPush::Ui {
                    connection: ui,
                    push: UiPush::Intent(intent),
                });
            }
        }
        step.push_reply(
            connection,
            request_id,
            EngineResponse::KeyDecision(response),
        );

        let composition_ended = decision.snapshot.as_deref().is_some_and(|snapshot| {
            active.projection.apply_snapshot(
                snapshot,
                decision.candidates_changed,
                decision.candidates_current,
                &mut self.next_snapshot_revision,
            )
        });
        Some(composition_ended)
    }

    fn apply_text_action(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        step: &mut HostStep,
        operation: impl FnOnce(&mut Session) -> Result<Arc<Snapshot>, YivacyError>,
    ) -> Option<bool> {
        let Some(active) = owned_session_mut(&mut self.session, connection) else {
            step.push_reply(
                connection,
                request_id,
                error_response(error_code::NO_ACTIVE_SESSION),
            );
            return None;
        };
        let snapshot = match operation(&mut active.session) {
            Ok(snapshot) => snapshot,
            Err(failure) => {
                step.push_reply(
                    connection,
                    request_id,
                    error_response(failure.code().as_u32()),
                );
                return None;
            }
        };
        let (edit, composition_ended) =
            active.apply_text_update(&snapshot, &mut self.next_snapshot_revision);
        step.push_reply(connection, request_id, EngineResponse::Update(edit));
        Some(composition_ended)
    }

    fn update_presentation(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        anchor: ScreenRect,
        renderer: CandidatePresentation,
    ) -> HostStep {
        let Some(active) = owned_session_mut(&mut self.session, connection) else {
            return HostStep::error(connection, request_id, error_code::NO_ACTIVE_SESSION);
        };
        active.presentation = Some(PresentationState { anchor, renderer });
        let mut step = HostStep::reply(connection, request_id, EngineResponse::Ack);
        self.reconcile_active_session(&mut step);
        step
    }

    fn open_settings(&mut self, connection: ConnectionId, request_id: u64) -> HostStep {
        let mut step = HostStep::reply(connection, request_id, EngineResponse::Ack);
        self.queue_open_ui(UiOpenTarget::Settings, &mut step);
        step
    }

    fn queue_open_ui(&mut self, target: UiOpenTarget, step: &mut HostStep) {
        if let Some(ui) = self.ui_connection {
            self.pending_ui_target = None;
            step.pushes.push(HostPush::Ui {
                connection: ui,
                push: target.into_push(),
            });
        } else {
            self.pending_ui_target = Some(target);
            step.spawn_ui = Some(target);
        }
    }

    fn update_ui_candidate(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        candidate_id: u32,
        snapshot_revision: u64,
        update: impl FnOnce(&mut Session, u32) -> Result<Arc<Snapshot>, YivacyError>,
    ) -> HostStep {
        let mut step = HostStep::reply(connection, request_id, EngineResponse::Ack);
        if self.ui_connection != Some(connection) {
            return step;
        }
        let Some(active) = self.session.as_mut() else {
            return step;
        };
        if !active.custom_ui()
            || !active.deferred_keys.is_empty()
            || !active.projection.selectable
            || active.projection.snapshot_revision != snapshot_revision
            || !active.session.candidates_current()
            || !active.projection.contains_candidate(candidate_id)
        {
            return step;
        }
        let Ok(result) = update(&mut active.session, candidate_id) else {
            return step;
        };
        let (edit, composition_ended) =
            active.apply_text_update(&result, &mut self.next_snapshot_revision);
        step.pushes.push(HostPush::Tsf {
            connection: active.owner,
            response: EngineResponse::PushEdit(edit),
        });
        self.reconcile_after_snapshot(composition_ended, &mut step);
        step
    }

    fn ui_viewport(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        viewport: CandidateViewport,
    ) -> HostStep {
        let step = HostStep::reply(connection, request_id, EngineResponse::Ack);
        if self.ui_connection != Some(connection) {
            return step;
        }
        if let Some(active) = self.session.as_mut()
            && active.custom_ui()
            && active.projection.visible()
        {
            let _ = active.projection.accept_viewport(viewport);
        }
        step
    }

    fn learning_reply<T>(
        &self,
        operation: impl FnOnce(&LearningStore) -> Result<T, YivacyError>,
        wrap: impl FnOnce(T) -> EngineResponse,
    ) -> EngineResponse {
        self.with_learning(operation).map_or_else(|r| r, wrap)
    }

    fn learning_ack<T>(
        &self,
        operation: impl FnOnce(&LearningStore) -> Result<T, YivacyError>,
    ) -> EngineResponse {
        self.learning_reply(operation, |_| EngineResponse::Ack)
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

    const MAX_IMPORT_BYTES: u64 = 256 * 1024 * 1024;

    fn import_user_data(&self, path: &str) -> EngineResponse {
        use std::io::Read;
        let io_error = |_| YivacyError::new(ErrorCode::Io);
        self.with_learning(|store| {
            let file = std::fs::File::open(path).map_err(io_error)?;
            let size = file.metadata().map_err(io_error)?.len();
            if size > Self::MAX_IMPORT_BYTES {
                return Err(YivacyError::new(ErrorCode::ResourceLimit));
            }
            let mut bytes = Vec::with_capacity(size as usize);
            file.take(Self::MAX_IMPORT_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(io_error)?;
            if bytes.len() as u64 > Self::MAX_IMPORT_BYTES {
                return Err(YivacyError::new(ErrorCode::ResourceLimit));
            }
            store.merge_json(&bytes)
        })
        .map_or_else(|response| response, EngineResponse::UserDataImported)
    }

    fn export_user_data(&self, path: &str) -> EngineResponse {
        let bytes = match self.with_learning(LearningStore::export_json) {
            Ok(bytes) => bytes,
            Err(response) => return response,
        };
        match yivacy_host::files::write_atomic(std::path::Path::new(path), &bytes) {
            Ok(()) => EngineResponse::Ack,
            Err(_) => error_response(error_code::INTERNAL),
        }
    }
}

fn prepare_route_key(
    active: &ActiveSession,
    role: Option<ClientRole>,
    route: &mut KeyRouteRequest,
) -> (Option<String>, KeyInputEvent) {
    // Host text describes this physical key only; never retain it on a deferred key.
    let left_context = route
        .left_context
        .take()
        .filter(|_| role == Some(ClientRole::Tsf));
    if route.context.viewport.is_none() && active.custom_ui() {
        route.context.viewport = active.projection.key_context(
            active.session.snapshot(),
            active.session.candidates_current(),
        );
    }
    // Visibility controls only dual-purpose punctuation. Keep the viewport
    // intact for ordinal selection and committing the highlighted candidate.
    route.context.candidate_page_visible = match active.presentation.map(|state| state.renderer) {
        Some(CandidatePresentation::Custom) => active.delivered_ui.is_some_and(|ui| {
            ui.selectable && ui.snapshot_revision == active.projection.snapshot_revision
        }),
        Some(CandidatePresentation::Host) => active
            .delivered_host
            .is_some_and(|host| host.selectable && host.generation == active.projection.generation),
        Some(CandidatePresentation::Hidden) | None => false,
    };
    let event = KeyInputEvent {
        phase: KeyEventPhase::Down,
        stroke: route.stroke,
    };
    (left_context, event)
}

fn owned_session_mut(
    session: &mut Option<ActiveSession>,
    connection: ConnectionId,
) -> Option<&mut ActiveSession> {
    session.as_mut().filter(|active| active.owner == connection)
}

fn key_decision_response(
    session: &Session,
    decision: &mut KeyRoutingDecision,
) -> KeyDecisionResponse {
    KeyDecisionResponse {
        disposition: decision.disposition,
        effect: decision.effect.take(),
        edit: decision
            .snapshot
            .as_deref()
            .map(|snapshot| view::text_edit(snapshot, session.teardown_policy())),
        guide_triggered: false,
    }
}

fn open_error(stage: EngineOpenStage, code: ErrorCode) -> EngineOpenError {
    EngineOpenError {
        stage,
        error: YivacyError::new(code),
    }
}

fn open_io_error(
    stage: EngineOpenStage,
    resource: ResourceKind,
    error: &std::io::Error,
) -> EngineOpenError {
    EngineOpenError {
        stage,
        error: YivacyError::with_detail(
            ErrorCode::Io,
            ErrorDetail::Io {
                resource,
                kind: IoErrorKind::from_io_error_kind(error.kind()),
            },
        ),
    }
}

fn error_response(code: u32) -> EngineResponse {
    EngineResponse::Error { code }
}

fn verify_ui_client_identity(pid: u32) -> bool {
    if !matches!(is_process_app_container(pid), Ok(false)) {
        return false;
    }
    #[cfg(not(test))]
    {
        let Ok(client_path) = process_image_path(pid) else {
            return false;
        };
        let Some(expected) = crate::sibling_ui_executable() else {
            return false;
        };
        paths_match(&client_path, &expected)
    }
    #[cfg(test)]
    true
}

#[cfg(not(test))]
fn paths_match(left: &std::path::Path, right: &std::path::Path) -> bool {
    let left_canon = std::fs::canonicalize(left);
    let right_canon = std::fs::canonicalize(right);
    match (left_canon, right_canon) {
        (Ok(a), Ok(b)) => a
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy()),
        _ => left
            .to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy()),
    }
}

fn open_learning(root: &DataRoot) -> Option<Arc<LearningStore>> {
    let store = LearningStore::open(root.user_db()).ok()?;
    Some(Arc::new(store))
}

#[cfg(test)]
mod tests {
    include!("host/tests.rs");
    yivacy_tests!(host);
}
