//! Single-threaded owner of the engine, sessions, UI candidate projection,
//! persistence, and background query scheduling.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;

use yivacy_engine::{
    Action, CandidateQuery, CandidateQueryResult, ConfigKeyMapping, Engine, EngineOpenError,
    EngineOpenOptions, EngineOpenStage, ErrorCode, ExtensionResources, KeyInputEvent,
    KeyRoutingDecision, LearningSink, LeftContext, NeuralRerankerInputs, Session, Snapshot,
    YivacyError,
};
use yivacy_host::files::{mmap_file, RerankerFilePaths};
use yivacy_host::{DataRoot, DataTransaction, ExtensionConfig};
use yivacy_ipc::engine::{
    error_code, ClientRole, EngineHello, EngineRequest, EngineResponse, EngineStatus, InputMode,
    KeyDecisionResponse, KeyEffect, KeyEventPhase, KeyPreflightRule, KeyRouteRequest, TextEdit,
    UserDictionaryDeleteRequest, MAX_HOST_LEFT_CONTEXT_UTF16,
};
use yivacy_ipc::{
    CandidateItem, CandidateStateUpdate, CandidateViewport, HostCandidateBatch, ProtocolErrorCode,
    ScreenRect, UiPush,
};
use yivacy_user::LearningStore;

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
    pub debug_logging: bool,
    pub extensions: ExtensionConfig,
    pub extension_resources: Option<Arc<ExtensionResources>>,
    pub engine_commit: String,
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
            debug_logging: false,
            extensions: ExtensionConfig::default(),
            extension_resources: None,
            engine_commit: env!("YIVACY_ENGINE_COMMIT").to_owned(),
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
    visible: bool,
    selectable: bool,
    anchor: ScreenRect,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DeliveredHost {
    generation: u64,
    selectable: bool,
}

#[derive(Clone, Debug)]
struct InFlightQuery {
    id: QueryId,
    revision: u64,
    cancellation: Arc<AtomicBool>,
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
}

struct ActiveSession {
    owner: ConnectionId,
    session: Session,
    query_in_flight: Option<InFlightQuery>,
    failed_query_revision: Option<u64>,
    same_revision_retries: u8,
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
            failed_query_revision: None,
            same_revision_retries: 0,
            deferred_keys: VecDeque::new(),
            presentation: None,
            projection: CandidateProjection::default(),
            delivered_ui: None,
            delivered_host: None,
        }
    }

    fn reset_failure_if_revision_changed(&mut self) {
        let rev = self.session.revision();
        if self
            .failed_query_revision
            .is_some_and(|failed| failed != rev)
        {
            self.failed_query_revision = None;
            self.same_revision_retries = 0;
        }
    }

    fn custom_ui(&self) -> bool {
        self.presentation.is_none_or(|pres| pres.custom_ui)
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
        pushes: &mut Vec<HostPush>,
    ) {
        if self
            .delivered_ui
            .take()
            .is_some_and(|delivered| delivered.visible)
        {
            if let Some(ui) = ui_connection {
                pushes.push(HostPush::Ui {
                    connection: ui,
                    push: UiPush::State(CandidateStateUpdate {
                        visible: false,
                        selectable: false,
                        anchor,
                    }),
                });
            }
        }
    }

    fn clear_host_if_delivered(&mut self, pushes: &mut Vec<HostPush>) {
        if let Some(prev) = self.delivered_host.take() {
            pushes.push(HostPush::Tsf {
                connection: self.owner,
                response: EngineResponse::PushHostCandidates(HostCandidateBatch {
                    generation: prev.generation,
                    selectable: false,
                    candidates: Vec::new(),
                }),
            });
        }
    }

    fn sync_presentation(
        &mut self,
        ui_connection: Option<ConnectionId>,
        pushes: &mut Vec<HostPush>,
    ) {
        let Some(presentation) = self.presentation else {
            return;
        };
        if presentation.custom_ui {
            self.clear_host_if_delivered(pushes);
            if !self.projection.visible {
                self.hide_ui_if_delivered(ui_connection, presentation.anchor, pushes);
                return;
            }
            let Some(ui) = ui_connection else {
                self.delivered_ui = None;
                return;
            };
            let desired = DeliveredUi {
                snapshot_revision: self.projection.snapshot_revision,
                visible: true,
                selectable: self.projection.selectable,
                anchor: presentation.anchor,
            };
            if self.delivered_ui == Some(desired) {
                return;
            }
            let same_snapshot = self.delivered_ui.is_some_and(|prev| {
                prev.visible && prev.snapshot_revision == desired.snapshot_revision
            });
            let push = if same_snapshot {
                UiPush::State(CandidateStateUpdate {
                    visible: true,
                    selectable: desired.selectable,
                    anchor: desired.anchor,
                })
            } else {
                UiPush::Snapshot(self.projection.to_ui_snapshot(desired.anchor))
            };
            self.delivered_ui = Some(desired);
            pushes.push(HostPush::Ui {
                connection: ui,
                push,
            });
        } else {
            self.hide_ui_if_delivered(ui_connection, presentation.anchor, pushes);
            if !self.projection.visible {
                self.clear_host_if_delivered(pushes);
                return;
            }
            let desired = DeliveredHost {
                generation: self.projection.generation,
                selectable: self.projection.selectable,
            };
            if self.delivered_host == Some(desired) {
                return;
            }
            self.delivered_host = Some(desired);
            pushes.push(HostPush::Tsf {
                connection: self.owner,
                response: EngineResponse::PushHostCandidates(view::host_candidates(
                    &self.projection.candidates,
                    desired.generation,
                    desired.selectable,
                )),
            });
        }
    }
}

impl Drop for ActiveSession {
    fn drop(&mut self) {
        self.session.cancel_candidate_query();
    }
}

struct Client {
    process_id: u32,
    role: ClientRole,
}

/// Single-threaded owner of the engine, active session, UI state, learning store, and query lifecycle.
pub struct EngineHost {
    engine: Engine,
    pack_id: Option<String>,
    engine_commit: String,
    session: Option<ActiveSession>,
    clients: HashMap<ConnectionId, Client>,
    ui_connection: Option<ConnectionId>,
    pending_ui_target: Option<UiOpenTarget>,
    needs_dictionary_guide: bool,
    guide_prompted: bool,
    key_mappings: Vec<ConfigKeyMapping>,
    key_preflight: Vec<KeyPreflightRule>,
    debug_logging: bool,
    learning: Option<Arc<LearningStore>>,
    learning_enabled: bool,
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
                Some(
                    mmap_file(&path)
                        .map_err(|_| open_error(EngineOpenStage::Octagram, ErrorCode::Io))?,
                )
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
        let pack_id = dictionary_path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned());
        let dictionary_bytes = match mmap_file(&dictionary_path) {
            Ok(bytes) => Some(bytes),
            Err(error)
                if allow_missing_dictionary && error.kind() == std::io::ErrorKind::NotFound =>
            {
                None
            }
            Err(_) => return Err(open_error(EngineOpenStage::Dictionary, ErrorCode::Io)),
        };
        let reranker_inputs = if options.parameters.reranker.enabled {
            match options.reranker_paths {
                Some(paths) => Some(NeuralRerankerInputs {
                    onnx_bytes: mmap_file(&paths.onnx_path)
                        .map_err(|_| open_error(EngineOpenStage::Reranker, ErrorCode::Io))?,
                    tokenizer_bytes: Arc::new(
                        std::fs::read(&paths.tokenizer_path)
                            .map_err(|_| open_error(EngineOpenStage::Reranker, ErrorCode::Io))?,
                    ),
                    weights_bytes: Arc::new(
                        std::fs::read(&paths.weights_path)
                            .map_err(|_| open_error(EngineOpenStage::Reranker, ErrorCode::Io))?,
                    ),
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
            pack_id,
            engine_commit: options.engine_commit,
            session: None,
            clients: HashMap::new(),
            ui_connection: None,
            pending_ui_target: None,
            needs_dictionary_guide,
            guide_prompted: false,
            key_mappings: options.key_mappings,
            key_preflight,
            debug_logging: options.debug_logging,
            learning,
            learning_enabled: options.parameters.learning.enabled,
            next_query_id: 1,
            next_snapshot_revision: 1,
        })
    }

    pub fn pack_id(&self) -> Option<&str> {
        self.pack_id.as_deref()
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
        self.clients.get(&connection).map(|client| client.role)
    }

    fn ui_pid(&self) -> Option<u32> {
        self.ui_connection
            .and_then(|connection| self.clients.get(&connection))
            .map(|client| client.process_id)
    }

    /// Applies one IPC request or notification on a connection with its transport PID.
    pub(crate) fn handle_request(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        process_id: u32,
        request: EngineRequest,
    ) -> HostStep {
        if let EngineRequest::Hello { role } = request {
            return self.hello(request_id, connection, process_id, role);
        }

        let Some(role) = self.client_role(connection) else {
            return HostStep::reply(
                connection,
                request_id,
                error_response(error_code::HELLO_REQUIRED),
            );
        };

        if matches!(
            request,
            EngineRequest::UserDataImport { .. }
                | EngineRequest::UserDataExport { .. }
                | EngineRequest::UserContextBigramPage { .. }
                | EngineRequest::UserContextBigramDelete { .. }
                | EngineRequest::UserDictionaryClear { .. }
        ) && (role != ClientRole::Control
            || !matches!(
                yivacy_winpipe::is_process_app_container(process_id),
                Ok(false)
            ))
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
            EngineRequest::Cancel => self.handle_cancel(request_id, connection),
            EngineRequest::CommitCandidate { candidate_id } => {
                self.update_session_text(request_id, connection, |session| {
                    session.select_candidate_deferred(candidate_id)
                })
            }
            EngineRequest::RouteKeyEvent(route) => {
                self.start_route_key(request_id, connection, route)
            }
            EngineRequest::UpdatePresentation { anchor, custom_ui } => {
                self.update_presentation(request_id, connection, anchor, custom_ui)
            }
            EngineRequest::OpenSettings => self.open_settings(connection, request_id),
            EngineRequest::UiSelect {
                candidate_id,
                snapshot_revision,
            } => self.update_ui_candidate(
                request_id,
                connection,
                role,
                candidate_id,
                snapshot_revision,
                Session::select_candidate_deferred,
            ),
            EngineRequest::UiCandidateAction(action) => self.update_ui_candidate(
                request_id,
                connection,
                role,
                action.candidate_id,
                action.snapshot_revision,
                |session, candidate_id| {
                    session.apply_candidate_action(candidate_id, action.action)?;
                    session.refresh_candidates()
                },
            ),
            EngineRequest::UiViewport(viewport) => {
                self.ui_viewport(request_id, connection, role, viewport)
            }
            request @ (EngineRequest::Status
            | EngineRequest::UserDictionaryPage(_)
            | EngineRequest::UserDictionaryDelete(_)
            | EngineRequest::UserDictionaryClear { .. }
            | EngineRequest::CandidateOverridePage { .. }
            | EngineRequest::CandidateOverrideClear { .. }
            | EngineRequest::CandidateOverrideClearAll
            | EngineRequest::UserDataExport { .. }
            | EngineRequest::UserDataImport { .. }
            | EngineRequest::UserContextBigramPage { .. }
            | EngineRequest::UserContextBigramDelete { .. }) => {
                HostStep::reply(connection, request_id, self.handle_control_request(request))
            }
            EngineRequest::Shutdown { include_ui } => {
                let mut step = HostStep::reply(connection, request_id, EngineResponse::Shutdown);
                step.shutdown = true;
                if include_ui {
                    if let Some(ui) = self.ui_connection {
                        step.pushes.push(HostPush::Ui {
                            connection: ui,
                            push: UiPush::Shutdown,
                        });
                    }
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
                    active.failed_query_revision = None;
                    active.same_revision_retries = 0;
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
                    active.failed_query_revision = Some(query_revision);
                }
            }
        }
        if !applied_current
            && query_revision == active.session.revision()
            && active.failed_query_revision != Some(query_revision)
            && !active.session.candidates_current()
            && !active.session.snapshot().preedit.is_empty()
        {
            if active.same_revision_retries >= 1 {
                active.failed_query_revision = Some(query_revision);
            } else {
                active.same_revision_retries += 1;
            }
        }
        if composition_ended {
            active.presentation = None;
        }

        if !active.deferred_keys.is_empty() {
            let current_rev = active.session.revision();
            let waiting_for_fresh_query = !active.session.candidates_current()
                && !active.session.snapshot().preedit.is_empty()
                && active.failed_query_revision != Some(current_rev);
            if waiting_for_fresh_query {
                self.reconcile_active_session(&mut step);
                return step;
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
        self.clients.remove(&connection);
        let mut step = HostStep::default();
        if self.ui_connection == Some(connection) {
            self.ui_connection = None;
            if let Some(active) = self.session.as_mut() {
                active.delivered_ui = None;
            }
        }
        self.clear_session_if_owned(connection, &mut step);
        step
    }

    /// Reports engine identity and health without exposing user text.
    pub fn status(&self) -> EngineStatus {
        let mut status = EngineStatus {
            engine_version: yivacy_engine::VERSION.to_owned(),
            engine_commit: self.engine_commit.clone(),
            learning_available: false,
            learning_accepted: 0,
            learning_persisted: 0,
            learning_pending: 0,
            dictionary_size: self.engine.dictionary_size(),
            session_count: self.session_count(),
            ui_pid: self.ui_pid(),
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
        request_id: u64,
        connection: ConnectionId,
        process_id: u32,
        role: ClientRole,
    ) -> HostStep {
        let mut step = self.disconnect(connection);
        self.clients.insert(connection, Client { process_id, role });
        step.push_reply(
            connection,
            request_id,
            EngineResponse::Hello(EngineHello {
                debug_logging: self.debug_logging,
                key_preflight: self.key_preflight.clone(),
                needs_dictionary_guide: self.needs_dictionary_guide && !self.guide_prompted,
            }),
        );
        if role == ClientRole::Ui {
            if let Some(old_ui) = self.ui_connection.replace(connection) {
                if old_ui != connection {
                    self.clients.remove(&old_ui);
                    step.close_connections.push(old_ui);
                }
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
            if let Some(in_flight) = active.query_in_flight.take() {
                in_flight.cancellation.store(true, AtomicOrdering::Release);
            }
            while let Some(deferred) = active.deferred_keys.pop_front() {
                let request_id = match deferred {
                    DeferredRequest::Key { request_id, .. }
                    | DeferredRequest::Cancel { request_id } => request_id,
                };
                step.push_reply(
                    active.owner,
                    request_id,
                    error_response(error_code::NO_ACTIVE_SESSION),
                );
            }
            let anchor = active
                .presentation
                .map_or_else(ScreenRect::default, |pres| pres.anchor);
            active.hide_ui_if_delivered(self.ui_connection, anchor, &mut step.pushes);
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

    fn reconcile_after_snapshot(&mut self, composition_ended: bool, step: &mut HostStep) {
        self.reconcile_active_session(step);
        if composition_ended {
            if let Some(active) = self.session.as_mut() {
                active.presentation = None;
            }
        }
    }

    fn reconcile_active_session(&mut self, step: &mut HostStep) {
        let ui_connection = self.ui_connection;
        let Some(active) = self.session.as_mut() else {
            return;
        };
        active.sync_presentation(ui_connection, &mut step.pushes);

        let current_revision = active.session.revision();
        let needs_query = !active.session.candidates_current()
            && !active.session.snapshot().preedit.is_empty()
            && active.failed_query_revision != Some(current_revision);
        if !needs_query || active.query_in_flight.is_some() {
            return;
        }
        let cancellation = Arc::new(AtomicBool::new(false));
        let Ok(query) = active
            .session
            .prepare_candidate_query(Arc::clone(&cancellation))
        else {
            return;
        };
        let owner = active.owner;
        let revision = query.revision();
        let query_id = self.allocate_query_id();
        if let Some(active) = self.session.as_mut() {
            active.query_in_flight = Some(InFlightQuery {
                id: query_id,
                revision,
                cancellation,
            });
        }
        step.work = Some(HostWork {
            owner,
            query_id,
            query,
        });
    }

    fn handle_cancel(&mut self, request_id: u64, connection: ConnectionId) -> HostStep {
        let Some(active) = owned_session_mut(&mut self.session, connection) else {
            return HostStep::error(connection, request_id, error_code::NO_ACTIVE_SESSION);
        };
        if !active.deferred_keys.is_empty() {
            active
                .deferred_keys
                .push_back(DeferredRequest::Cancel { request_id });
            return HostStep::default();
        }
        self.apply_cancel(request_id, connection, true)
    }

    fn apply_cancel(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        reconcile: bool,
    ) -> HostStep {
        let Some(active) = owned_session_mut(&mut self.session, connection) else {
            return HostStep::error(connection, request_id, error_code::NO_ACTIVE_SESSION);
        };
        let snapshot = match active.session.handle(Action::Cancel) {
            Ok(snapshot) => snapshot,
            Err(failure) => {
                return HostStep::error(connection, request_id, failure.code().as_u32());
            }
        };
        active.reset_failure_if_revision_changed();
        let (edit, composition_ended) =
            active.apply_text_update(&snapshot, &mut self.next_snapshot_revision);
        let mut step = HostStep::reply(connection, request_id, EngineResponse::Update(edit));
        if reconcile {
            self.reconcile_after_snapshot(composition_ended, &mut step);
        } else if composition_ended {
            active.sync_presentation(self.ui_connection, &mut step.pushes);
            active.presentation = None;
        }
        step
    }

    fn drain_deferred_requests(&mut self, owner: ConnectionId, step: &mut HostStep) {
        while let Some(active) = owned_session_mut(&mut self.session, owner) {
            let Some(next) = active.deferred_keys.pop_front() else {
                break;
            };
            match next {
                DeferredRequest::Key {
                    request_id,
                    mut route,
                } => {
                    if route.context.viewport.is_none() && active.custom_ui() {
                        route.context.viewport = active.projection.key_context(
                            active.session.snapshot(),
                            active.session.candidates_current(),
                        );
                    }
                    let event = KeyInputEvent {
                        phase: route.phase,
                        stroke: route.stroke,
                    };
                    let current_rev = active.session.revision();
                    if active
                        .session
                        .event_requires_candidates(event, &route.context)
                        && active.failed_query_revision != Some(current_rev)
                    {
                        active
                            .deferred_keys
                            .push_front(DeferredRequest::Key { request_id, route });
                        break;
                    }
                    let mut key_step = self.apply_route_key(request_id, owner, route, false);
                    step.replies.append(&mut key_step.replies);
                    step.pushes.append(&mut key_step.pushes);
                    step.close_connections
                        .append(&mut key_step.close_connections);
                    step.spawn_ui = step.spawn_ui.or(key_step.spawn_ui);
                    step.shutdown |= key_step.shutdown;
                }
                DeferredRequest::Cancel { request_id } => {
                    let mut cancel_step = self.apply_cancel(request_id, owner, false);
                    step.replies.append(&mut cancel_step.replies);
                    step.pushes.append(&mut cancel_step.pushes);
                }
            }
        }
    }

    fn start_route_key(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        mut route: KeyRouteRequest,
    ) -> HostStep {
        // Host text describes this physical key only; never retain it on a deferred key.
        let left_context = route
            .left_context
            .take()
            .filter(|_| self.client_role(connection) == Some(ClientRole::Tsf));
        let Some(active) = owned_session_mut(&mut self.session, connection) else {
            return HostStep::error(connection, request_id, error_code::NO_ACTIVE_SESSION);
        };

        if !active.deferred_keys.is_empty() {
            active
                .deferred_keys
                .push_back(DeferredRequest::Key { request_id, route });
            return HostStep::default();
        }

        if route.context.viewport.is_none() && active.custom_ui() {
            route.context.viewport = active.projection.key_context(
                active.session.snapshot(),
                active.session.candidates_current(),
            );
        }

        let event = KeyInputEvent {
            phase: route.phase,
            stroke: route.stroke,
        };
        let current_rev = active.session.revision();
        if active
            .session
            .event_requires_candidates(event, &route.context)
            && active.failed_query_revision != Some(current_rev)
        {
            active
                .deferred_keys
                .push_back(DeferredRequest::Key { request_id, route });
            let mut step = HostStep::default();
            self.reconcile_active_session(&mut step);
            return step;
        }

        route.left_context = left_context;
        self.apply_route_key(request_id, connection, route, true)
    }

    fn apply_route_key(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        mut route: KeyRouteRequest,
        reconcile: bool,
    ) -> HostStep {
        let left_context = route
            .left_context
            .take()
            .filter(|_| self.client_role(connection) == Some(ClientRole::Tsf));
        let Some(active) = owned_session_mut(&mut self.session, connection) else {
            return HostStep::error(connection, request_id, error_code::NO_ACTIVE_SESSION);
        };

        if route.context.viewport.is_none() && active.custom_ui() {
            route.context.viewport = active.projection.key_context(
                active.session.snapshot(),
                active.session.candidates_current(),
            );
        }

        let event = KeyInputEvent {
            phase: route.phase,
            stroke: route.stroke,
        };

        let custom_ui = active.custom_ui();
        let was_composing = !active.session.snapshot().preedit.is_empty();
        if let Some(text) = left_context.as_deref().filter(|_| {
            !was_composing
                && route.phase == KeyEventPhase::Down
                && route.context.input_mode == InputMode::Chinese
        }) {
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
                return HostStep::error(connection, request_id, failure.code().as_u32());
            }
        }
        let mut decision = match active.session.route_key_event(event, &route.context) {
            Ok(decision) => decision,
            Err(failure) => {
                return HostStep::error(connection, request_id, failure.code().as_u32());
            }
        };
        active.reset_failure_if_revision_changed();

        let mut step = HostStep::default();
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
                    return HostStep::error(connection, request_id, failure.code().as_u32());
                }
            };
            active.reset_failure_if_revision_changed();
            let (edit, composition_ended) =
                active.apply_text_update(&cancelled, &mut self.next_snapshot_revision);
            step.push_reply(
                connection,
                request_id,
                EngineResponse::KeyDecision(KeyDecisionResponse {
                    disposition: decision.disposition,
                    effect: None,
                    edit: Some(edit),
                    awaits_release: decision.awaits_release,
                    guide_triggered: true,
                }),
            );
            if reconcile {
                self.reconcile_after_snapshot(composition_ended, &mut step);
            } else if composition_ended {
                active.sync_presentation(self.ui_connection, &mut step.pushes);
                active.presentation = None;
            }
            self.queue_open_ui(UiOpenTarget::Guide, &mut step);
            return step;
        }

        let mut response = key_decision_response(&active.session, &mut decision);
        if custom_ui {
            if let Some(KeyEffect::Navigate { nav }) = response.effect {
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

        if reconcile {
            self.reconcile_after_snapshot(composition_ended, &mut step);
        } else if composition_ended {
            active.sync_presentation(self.ui_connection, &mut step.pushes);
            active.presentation = None;
        }
        step
    }

    fn update_session_text(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        operation: impl FnOnce(&mut Session) -> Result<Arc<Snapshot>, YivacyError>,
    ) -> HostStep {
        let Some(active) = owned_session_mut(&mut self.session, connection) else {
            return HostStep::error(connection, request_id, error_code::NO_ACTIVE_SESSION);
        };
        let snapshot = match operation(&mut active.session) {
            Ok(snapshot) => snapshot,
            Err(failure) => {
                return HostStep::error(connection, request_id, failure.code().as_u32());
            }
        };
        let (edit, composition_ended) =
            active.apply_text_update(&snapshot, &mut self.next_snapshot_revision);
        let mut step = HostStep::reply(connection, request_id, EngineResponse::Update(edit));
        self.reconcile_after_snapshot(composition_ended, &mut step);
        step
    }

    fn update_presentation(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        anchor: ScreenRect,
        custom_ui: bool,
    ) -> HostStep {
        let Some(active) = owned_session_mut(&mut self.session, connection) else {
            return HostStep::error(connection, request_id, error_code::NO_ACTIVE_SESSION);
        };
        active.presentation = Some(PresentationState { anchor, custom_ui });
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
        role: ClientRole,
        candidate_id: u32,
        snapshot_revision: u64,
        update: impl FnOnce(&mut Session, u32) -> Result<Arc<Snapshot>, YivacyError>,
    ) -> HostStep {
        let mut step = HostStep::reply(connection, request_id, EngineResponse::Ack);
        if role != ClientRole::Ui || self.ui_connection != Some(connection) {
            return step;
        }
        let Some(active) = self.session.as_mut() else {
            return step;
        };
        if !active.custom_ui()
            || !active.deferred_keys.is_empty()
            || !active.projection.visible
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
        role: ClientRole,
        viewport: CandidateViewport,
    ) -> HostStep {
        let step = HostStep::reply(connection, request_id, EngineResponse::Ack);
        if role != ClientRole::Ui || self.ui_connection != Some(connection) {
            return step;
        }
        if let Some(active) = self.session.as_mut() {
            if active.custom_ui() && active.projection.visible {
                let _ = active.projection.accept_viewport(viewport);
            }
        }
        step
    }

    /// Handles the control and learning requests that do not touch the active composition.
    fn handle_control_request(&self, request: EngineRequest) -> EngineResponse {
        match request {
            EngineRequest::Status => EngineResponse::Status(self.status()),
            EngineRequest::UserDictionaryPage(page) => self
                .with_learning(|store| {
                    store.dictionary_page(
                        page.layer,
                        page.offset,
                        page.page_size,
                        page.sort,
                        page.search,
                    )
                })
                .map(EngineResponse::UserDictionaryPage)
                .unwrap_or_else(|response| response),
            EngineRequest::UserDictionaryDelete(delete) => self
                .with_learning(|store| {
                    let UserDictionaryDeleteRequest { layer, code, text } = delete;
                    store.delete_dictionary_entry(layer, code, text)
                })
                .map_or_else(|response| response, |_| EngineResponse::Ack),
            EngineRequest::UserDictionaryClear { scope } => self
                .with_learning(|store| store.clear_dictionary(scope))
                .map_or_else(|response| response, |()| EngineResponse::Ack),
            EngineRequest::CandidateOverridePage { offset, page_size } => self
                .with_learning(|store| store.override_page(offset, page_size))
                .map(EngineResponse::CandidateOverridePage)
                .unwrap_or_else(|response| response),
            EngineRequest::CandidateOverrideClear { code, text } => self
                .with_learning(|store| store.clear_override(code, text))
                .map_or_else(|response| response, |()| EngineResponse::Ack),
            EngineRequest::CandidateOverrideClearAll => self
                .with_learning(LearningStore::clear_all_overrides)
                .map_or_else(|response| response, |()| EngineResponse::Ack),
            EngineRequest::UserDataExport { path } => self.export_user_data(&path),
            EngineRequest::UserDataImport { path } => self.import_user_data(&path),
            EngineRequest::UserContextBigramPage {
                offset,
                page_size,
                sort,
                search,
            } => self
                .with_learning(|store| store.bigram_page(offset, page_size, sort, search))
                .map(EngineResponse::UserContextBigramPage)
                .unwrap_or_else(|response| response),
            EngineRequest::UserContextBigramDelete {
                previous_word,
                next_word,
            } => self
                .with_learning(|store| store.delete_bigram(previous_word, next_word))
                .map_or_else(|response| response, |_| EngineResponse::Ack),
            EngineRequest::Attach
            | EngineRequest::Detach
            | EngineRequest::Cancel
            | EngineRequest::CommitCandidate { .. }
            | EngineRequest::RouteKeyEvent(_)
            | EngineRequest::UpdatePresentation { .. }
            | EngineRequest::OpenSettings
            | EngineRequest::UiSelect { .. }
            | EngineRequest::UiCandidateAction(_)
            | EngineRequest::UiViewport(_)
            | EngineRequest::Shutdown { .. }
            | EngineRequest::Hello { .. } => {
                unreachable!("handled by the host's session or lifecycle dispatch")
            }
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
        awaits_release: decision.awaits_release,
        guide_triggered: false,
    }
}

fn open_error(stage: EngineOpenStage, code: ErrorCode) -> EngineOpenError {
    EngineOpenError {
        stage,
        error: YivacyError::new(code),
    }
}

fn error_response(code: u32) -> EngineResponse {
    EngineResponse::Error { code }
}

fn open_learning(root: &DataRoot) -> Option<Arc<LearningStore>> {
    let store = LearningStore::open(root.user_db()).ok()?;
    Some(Arc::new(store))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(host);
}
