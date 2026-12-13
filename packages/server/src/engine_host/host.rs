//! Single-threaded owner of the engine, sessions, UI candidate projection,
//! persistence, and background query scheduling.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use yivacy_engine::{
    Action, CandidateQuery, CandidateQueryResult, ConfigKeyMapping, Engine, EngineOpenError,
    EngineOpenOptions, EngineOpenStage, ErrorCode, ExtensionResources, KeyInputEvent,
    KeyRoutingDecision, LearningSink, NeuralRerankerInputs, Session, Snapshot, SnapshotStatus,
    YivacyError,
};
use yivacy_host::files::{mmap_file, RerankerFilePaths};
use yivacy_host::{DataRoot, DataTransaction, ExtensionConfig};
use yivacy_ipc::candidate::{key_candidate_viewport, page_for, page_starts, valid_page_starts};
use yivacy_ipc::engine::{
    error_code, CandidateAction, CandidateOverridePageResponse, ClientRole, EngineHello,
    EngineRequest, EngineResponse, EngineStatus, InputMode, KeyCandidateViewport,
    KeyDecisionResponse, KeyEffect, KeyPreflightRule, KeyRouteRequest, TextEdit,
    UserDictionaryDeleteRequest, UserDictionaryPageResponse,
};
use yivacy_ipc::{
    validate_identifier, CandidateIntent, CandidateItem, CandidateNav, CandidateSnapshot,
    CandidateStateUpdate, CandidateViewport, HostCandidateBatch, ProtocolErrorCode, ScreenRect,
    UiPush,
};
use yivacy_user::LearningStore;

use super::{error_response, view};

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

#[cfg(test)]
impl HostOptions {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostError {
    #[cfg(test)]
    DataRoot,
    #[cfg(test)]
    DataLayout,
    Open(EngineOpenError),
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(test)]
            Self::DataRoot => write!(f, "the data directory is not usable"),
            #[cfg(test)]
            Self::DataLayout => write!(f, "the data directory layout could not be created"),
            Self::Open(open) => write!(f, "{open}"),
        }
    }
}

impl std::error::Error for HostError {}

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
        push: UiPush,
    },
}

/// Target window/section requested when ensuring the UI process is visible.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UiOpenTarget {
    Settings,
    Guide,
}

impl UiOpenTarget {
    fn into_push(self) -> UiPush {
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
    pub(crate) dictionary_transfer: Option<HostDictionaryTransfer>,
    pub(crate) shutdown_connection: Option<ConnectionId>,
    pub(crate) spawn_ui: Option<UiOpenTarget>,
}

pub(crate) struct HostDictionaryTransfer {
    pub(crate) target: ReplyTarget,
    root: DataRoot,
    stage: String,
    process_id: u32,
    store: Arc<LearningStore>,
    import_engine: Option<Engine>,
}

impl HostDictionaryTransfer {
    pub(crate) fn run(self) -> (ReplyTarget, EngineResponse) {
        let target = self.target;
        let Ok(path) = self
            .root
            .user_dictionary_transfer_path(&self.stage, self.process_id)
        else {
            return (
                target,
                error_response(ProtocolErrorCode::InvalidPayload.as_u32()),
            );
        };
        if let Some(engine) = self.import_engine {
            let Ok(bytes) = std::fs::read(path) else {
                return (target, error_response(error_code::INTERNAL));
            };
            let response = self
                .store
                .import_permanent_dictionary(&bytes, move |code, text| {
                    engine.has_dictionary_entry(code, text)
                })
                .map_or_else(
                    |error| error_response(error.code().as_u32()),
                    EngineResponse::UserDictionaryImported,
                );
            return (target, response);
        }
        let response = match self.store.export_permanent_dictionary() {
            Ok(bytes) if yivacy_host::files::write_atomic(&path, &bytes).is_ok() => {
                EngineResponse::Ack
            }
            _ => error_response(error_code::INTERNAL),
        };
        (target, response)
    }
}

impl HostStep {
    fn reply(connection: ConnectionId, request_id: u64, response: EngineResponse) -> Self {
        Self {
            replies: vec![(
                ReplyTarget {
                    connection,
                    request_id,
                },
                response,
            )],
            ..Self::default()
        }
    }

    fn push_reply(&mut self, connection: ConnectionId, request_id: u64, response: EngineResponse) {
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
struct PresentationState {
    anchor: ScreenRect,
    custom_ui: bool,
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

#[derive(Default)]
struct CandidateProjection {
    snapshot_revision: u64,
    generation: u64,
    candidates: Vec<CandidateItem>,
    visible: bool,
    selectable: bool,
    pages: Vec<u32>,
    page: usize,
    selection: Option<usize>,
    navigation_id: u32,
}

impl CandidateProjection {
    fn selected_id(&self) -> Option<u32> {
        self.selection
            .and_then(|index| self.candidates.get(index))
            .map(|item| item.id)
    }

    fn reset_pages(&mut self) {
        self.pages = page_starts(self.candidates.len());
        self.page = self
            .selection
            .map_or(0, |index| page_for(&self.pages, index));
    }

    fn clear(&mut self, generation: u64) {
        self.generation = generation;
        self.candidates.clear();
        self.visible = false;
        self.selectable = false;
        self.pages.clear();
        self.page = 0;
        self.selection = None;
        self.navigation_id = 0;
    }

    fn apply_snapshot(
        &mut self,
        snapshot: &Snapshot,
        candidates_changed: bool,
        candidates_current: bool,
        next_revision: &mut u64,
    ) -> bool {
        if is_composition_ended(snapshot) {
            self.clear(snapshot.generation);
            return true;
        }
        if candidates_changed {
            let items = view::candidate_items(snapshot);
            if items.is_empty() {
                self.clear(snapshot.generation);
                return false;
            }
            self.snapshot_revision = *next_revision;
            *next_revision = next_revision.wrapping_add(1).max(1);
            self.generation = snapshot.generation;
            self.candidates = items;
            self.visible = true;
            self.selectable = candidates_current;
            self.navigation_id = 0;
            self.selection = Some(0);
            self.reset_pages();
        } else {
            self.visible = !self.candidates.is_empty();
            self.selectable = candidates_current && self.visible;
        }
        false
    }

    fn to_ui_snapshot(&self, anchor: ScreenRect) -> CandidateSnapshot {
        let selected_id = self
            .selected_id()
            .or_else(|| self.candidates.first().map(|item| item.id));
        CandidateSnapshot {
            revision: self.snapshot_revision,
            generation: self.generation,
            selected_id,
            visible: self.visible,
            selectable: self.selectable,
            anchor,
            candidates: self.candidates.clone(),
        }
    }

    fn contains_candidate(&self, id: u32) -> bool {
        self.candidates.iter().any(|item| item.id == id)
    }

    fn project_navigation(&mut self, nav: CandidateNav) -> Option<CandidateIntent> {
        if self.candidates.is_empty() || !nav.is_valid() {
            return None;
        }
        let navigation_id = self.navigation_id.checked_add(1)?;
        let old_page = self.page;
        let old_selection = self.selection;
        match nav {
            CandidateNav::Page { delta } => {
                self.page = self
                    .page
                    .saturating_add_signed(isize::from(delta))
                    .min(self.pages.len().saturating_sub(1));
                self.selection = if self.page == old_page {
                    old_selection
                } else {
                    self.pages.get(self.page).map(|&start| start as usize)
                };
            }
            CandidateNav::Move { delta } => {
                let start = self.pages.get(self.page).copied().unwrap_or(0) as usize;
                let index = self
                    .selection
                    .unwrap_or(start)
                    .saturating_add_signed(isize::from(delta))
                    .min(self.candidates.len() - 1);
                self.selection = Some(index);
                self.page = page_for(&self.pages, index);
            }
        }
        self.navigation_id = navigation_id;
        Some(CandidateIntent::new(navigation_id, nav))
    }

    fn accept_viewport(&mut self, viewport: CandidateViewport) -> bool {
        if viewport.generation != self.generation || viewport.navigation_id != self.navigation_id {
            return false;
        }
        let count = self.candidates.len();
        if !valid_page_starts(&viewport.page_starts, count) {
            return false;
        }
        let page = usize::from(viewport.page_index);
        let Some(&start) = viewport.page_starts.get(page) else {
            return false;
        };
        let end = viewport
            .page_starts
            .get(page + 1)
            .map_or(count, |&next| next as usize);
        if viewport
            .selected_index
            .is_some_and(|index| index as usize >= end - start as usize)
        {
            return false;
        }
        self.pages = viewport.page_starts;
        self.page = page;
        self.selection = viewport
            .selected_index
            .map(|index| (start + index) as usize);
        true
    }

    fn key_context(
        &self,
        snapshot: &Snapshot,
        candidates_current: bool,
    ) -> Option<KeyCandidateViewport> {
        if snapshot.preedit.is_empty() || !candidates_current || !self.selectable {
            return None;
        }
        key_candidate_viewport(
            &self.pages,
            self.candidates.len(),
            self.generation,
            self.page,
            self.selection,
        )
    }
}

struct ActiveSession {
    owner: ConnectionId,
    session: Session,
    query_in_flight: Option<(QueryId, u64)>,
    deferred_key: Option<(u64, KeyRouteRequest)>,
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
            deferred_key: None,
            presentation: None,
            projection: CandidateProjection::default(),
            delivered_ui: None,
            delivered_host: None,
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
    data_root: Option<DataRoot>,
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
    #[cfg(test)]
    pub fn new(engine: Engine, pack_id: Option<String>, engine_commit: impl Into<String>) -> Self {
        Self {
            engine,
            data_root: None,
            pack_id,
            engine_commit: engine_commit.into(),
            session: None,
            clients: HashMap::new(),
            ui_connection: None,
            pending_ui_target: None,
            needs_dictionary_guide: false,
            guide_prompted: false,
            key_mappings: Vec::new(),
            key_preflight: Vec::new(),
            debug_logging: false,
            learning: None,
            learning_enabled: false,
            next_query_id: 1,
            next_snapshot_revision: 1,
        }
    }

    #[cfg(test)]
    pub fn with_key_mappings(mut self, mappings: Vec<ConfigKeyMapping>) -> Self {
        self.key_preflight = mappings
            .iter()
            .map(ConfigKeyMapping::preflight_rule)
            .collect();
        self.key_mappings = mappings;
        self
    }

    #[cfg(test)]
    pub fn with_debug_logging(mut self, debug_logging: bool) -> Self {
        self.debug_logging = debug_logging;
        self
    }

    #[cfg(test)]
    pub fn with_dictionary_guide(mut self, needs: bool) -> Self {
        self.needs_dictionary_guide = needs;
        self
    }

    #[cfg(test)]
    pub fn open(options: HostOptions) -> Result<Self, HostError> {
        let root = DataRoot::from_path(&options.data_dir).map_err(|_| HostError::DataRoot)?;
        let transaction = root.transaction();
        transaction
            .ensure_layout()
            .map_err(|_| HostError::DataLayout)?;
        Self::open_with_transaction(options, &transaction)
    }

    pub(crate) fn open_with_transaction(
        options: HostOptions,
        transaction: &DataTransaction<'_>,
    ) -> Result<Self, HostError> {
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
        let engine = Engine::open(open_options).map_err(HostError::Open)?;
        let key_preflight = options
            .key_mappings
            .iter()
            .map(ConfigKeyMapping::preflight_rule)
            .collect();
        Ok(Self {
            engine,
            data_root: Some(DataRoot::clone(transaction)),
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

    /// Synchronously drives one validated request for unit tests.
    #[cfg(test)]
    pub fn handle(&mut self, connection: ConnectionId, request: EngineRequest) -> EngineResponse {
        let mut step = self.handle_with_step(connection, request);
        if let Some(index) = step
            .replies
            .iter()
            .position(|(target, _)| target.connection == connection && target.request_id == 1)
        {
            step.replies.swap_remove(index).1
        } else {
            EngineResponse::Ack
        }
    }

    #[cfg(test)]
    pub(crate) fn handle_with_step(
        &mut self,
        connection: ConnectionId,
        request: EngineRequest,
    ) -> HostStep {
        let mut step = self.handle_request(1, connection, std::process::id(), request);
        let mut all_pushes = std::mem::take(&mut step.pushes);
        let mut all_closes = std::mem::take(&mut step.close_connections);
        let mut spawn_ui = step.spawn_ui;
        let shutdown = step.shutdown_connection;
        loop {
            if step.work.is_none() {
                if let Some(transfer) = step.dictionary_transfer.take() {
                    step.replies.push(transfer.run());
                }
                step.pushes = all_pushes;
                step.close_connections = all_closes;
                step.spawn_ui = spawn_ui;
                step.shutdown_connection = shutdown;
                return step;
            }
            let work = step.work.take().expect("work checked");
            let mut next = self.finish_query(work.owner, work.query_id, work.query.run());
            all_pushes.append(&mut next.pushes);
            all_closes.append(&mut next.close_connections);
            spawn_ui = spawn_ui.or(next.spawn_ui);
            next.replies.extend(step.replies);
            step = next;
        }
    }

    /// Applies one IPC request or notification on a connection with its transport PID.
    pub(crate) fn handle_request(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        process_id: u32,
        request: EngineRequest,
    ) -> HostStep {
        if let EngineRequest::Hello { client_id, role } = request {
            return self.hello(request_id, connection, process_id, client_id, role);
        }

        let Some(role) = self.client_role(connection) else {
            return HostStep::reply(
                connection,
                request_id,
                error_response(error_code::HELLO_REQUIRED),
            );
        };

        let imports_dictionary = matches!(request, EngineRequest::UserDictionaryImport { .. });
        match request {
            EngineRequest::Attach => self.attach(request_id, connection),
            EngineRequest::Detach => self.detach(request_id, connection),
            EngineRequest::Cancel => self.update_session_text(request_id, connection, |session| {
                session.handle(Action::Cancel)
            }),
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
            } => self.ui_select(
                request_id,
                connection,
                role,
                candidate_id,
                snapshot_revision,
            ),
            EngineRequest::UiCandidateAction(action) => self.ui_candidate_action(
                request_id,
                connection,
                role,
                action.candidate_id,
                action.snapshot_revision,
                action.action,
            ),
            EngineRequest::UiViewport(viewport) => {
                self.ui_viewport(request_id, connection, role, viewport)
            }
            EngineRequest::Status => HostStep::reply(
                connection,
                request_id,
                EngineResponse::Status(self.status()),
            ),
            EngineRequest::UserDictionaryPage(page) => HostStep::reply(
                connection,
                request_id,
                self.user_dictionary_page(
                    page.layer,
                    page.offset,
                    page.page_size,
                    page.sort,
                    page.search,
                ),
            ),
            EngineRequest::UserDictionaryDelete(delete) => HostStep::reply(
                connection,
                request_id,
                self.with_learning(|store| {
                    let UserDictionaryDeleteRequest { layer, code, text } = delete;
                    store.delete_dictionary_entry(layer, code, text)
                })
                .map_or_else(|response| response, |_| EngineResponse::Ack),
            ),
            EngineRequest::UserDictionaryClear { scope } => HostStep::reply(
                connection,
                request_id,
                self.with_learning(|store| store.clear_dictionary(scope))
                    .map_or_else(|response| response, |()| EngineResponse::Ack),
            ),
            EngineRequest::CandidateOverridePage { offset, page_size } => HostStep::reply(
                connection,
                request_id,
                self.candidate_override_page(offset, page_size),
            ),
            EngineRequest::CandidateOverrideClear { code, text } => HostStep::reply(
                connection,
                request_id,
                self.with_learning(|store| store.clear_override(code, text))
                    .map_or_else(|response| response, |()| EngineResponse::Ack),
            ),
            EngineRequest::CandidateOverrideClearAll => HostStep::reply(
                connection,
                request_id,
                self.with_learning(LearningStore::clear_all_overrides)
                    .map_or_else(|response| response, |()| EngineResponse::Ack),
            ),
            EngineRequest::UserDataExport { path } => {
                HostStep::reply(connection, request_id, self.export_user_data(&path))
            }
            EngineRequest::UserDictionaryImport { stage }
            | EngineRequest::UserDictionaryExport { stage } => {
                if role != ClientRole::Control
                    || !matches!(
                        yivacy_winpipe::is_process_app_container(process_id),
                        Ok(false)
                    )
                {
                    return HostStep::reply(
                        connection,
                        request_id,
                        error_response(ProtocolErrorCode::InvalidPayload.as_u32()),
                    );
                }
                let (Some(root), Some(store)) = (&self.data_root, &self.learning) else {
                    return HostStep::reply(
                        connection,
                        request_id,
                        error_response(error_code::INTERNAL),
                    );
                };
                if request_id == 0 {
                    return HostStep::default();
                }
                HostStep {
                    dictionary_transfer: Some(HostDictionaryTransfer {
                        target: ReplyTarget {
                            connection,
                            request_id,
                        },
                        root: root.clone(),
                        stage,
                        process_id,
                        store: Arc::clone(store),
                        import_engine: imports_dictionary.then(|| self.engine.clone()),
                    }),
                    ..HostStep::default()
                }
            }
            EngineRequest::Shutdown { include_ui } => {
                let mut step = HostStep {
                    replies: vec![(
                        ReplyTarget {
                            connection,
                            request_id,
                        },
                        EngineResponse::Shutdown,
                    )],
                    shutdown_connection: Some(connection),
                    ..HostStep::default()
                };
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
        let Some(active) = self.session.as_mut().filter(|active| active.owner == owner) else {
            return step;
        };
        let Some((in_flight_id, query_revision)) = active.query_in_flight else {
            return step;
        };
        if in_flight_id != query_id {
            return step;
        }
        active.query_in_flight = None;
        let deferred_key = active.deferred_key.take();

        let mut composition_ended = false;
        if let Ok(Some(query_result)) = result {
            if let Ok(Some(applied)) = active.session.apply_candidate_query(query_result) {
                let current = active.session.candidates_current();
                composition_ended = active.projection.apply_snapshot(
                    &applied,
                    true,
                    current,
                    &mut self.next_snapshot_revision,
                );
            }
        }

        if let Some((key_request_id, route)) = deferred_key {
            if composition_ended {
                active.presentation = None;
            }
            if !active.session.candidates_current()
                && query_revision != active.session.revision()
                && !active.session.snapshot().preedit.is_empty()
            {
                active.deferred_key = Some((key_request_id, route));
                self.reconcile_active_session(&mut step);
                return step;
            }
            let key_step = self.start_route_key(key_request_id, owner, route);
            step.replies.extend(key_step.replies);
            step.pushes.extend(key_step.pushes);
            step.spawn_ui = step.spawn_ui.or(key_step.spawn_ui);
            step.work = key_step.work;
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
        client_id: String,
        role: ClientRole,
    ) -> HostStep {
        if !validate_identifier(&client_id) {
            return HostStep::reply(
                connection,
                request_id,
                error_response(ProtocolErrorCode::InvalidPayload.as_u32()),
            );
        }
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
            if let Some((key_request_id, _)) = active.deferred_key.take() {
                step.push_reply(
                    active.owner,
                    key_request_id,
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

        let needs_query =
            !active.session.candidates_current() && !active.session.snapshot().preedit.is_empty();
        if !needs_query || active.query_in_flight.is_some() {
            return;
        }
        let cancellation = Arc::new(AtomicBool::new(false));
        let Ok(query) = active.session.prepare_candidate_query(cancellation) else {
            return;
        };
        let owner = active.owner;
        let revision = active.session.revision();
        let query_id = self.allocate_query_id();
        if let Some(active) = self.session.as_mut() {
            active.query_in_flight = Some((query_id, revision));
        }
        step.work = Some(HostWork {
            owner,
            query_id,
            query,
        });
    }

    fn start_route_key(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        mut route: KeyRouteRequest,
    ) -> HostStep {
        let Some(active) = self
            .session
            .as_mut()
            .filter(|active| active.owner == connection)
        else {
            return HostStep::reply(
                connection,
                request_id,
                error_response(error_code::NO_ACTIVE_SESSION),
            );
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
        if active.query_in_flight.is_some()
            && active.deferred_key.is_none()
            && active
                .session
                .event_requires_candidates(event, &route.context)
        {
            active.deferred_key = Some((request_id, route));
            return HostStep::default();
        }

        let custom_ui = active.custom_ui();
        let was_composing = !active.session.snapshot().preedit.is_empty();
        let decision = match active.session.route_key_event(event, &route.context) {
            Ok(decision) => decision,
            Err(failure) => {
                return HostStep::reply(
                    connection,
                    request_id,
                    error_response(failure.code().as_u32()),
                );
            }
        };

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
                    return HostStep::reply(
                        connection,
                        request_id,
                        error_response(failure.code().as_u32()),
                    );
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
                    awaits_release: decision.awaits_release,
                    guide_triggered: true,
                }),
            );
            self.reconcile_after_snapshot(composition_ended, &mut step);
            self.queue_open_ui(UiOpenTarget::Guide, &mut step);
            return step;
        }

        let mut response = key_decision_response(&active.session, &decision);
        if custom_ui {
            if let Some(KeyEffect::Navigate { nav }) = response.effect.take() {
                if let (Some(ui), Some(intent)) = (
                    self.ui_connection,
                    active.projection.project_navigation(nav),
                ) {
                    step.pushes.push(HostPush::Ui {
                        connection: ui,
                        push: UiPush::Intent(intent),
                    });
                }
            } else {
                response.effect = decision.effect;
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

        self.reconcile_after_snapshot(composition_ended, &mut step);
        step
    }

    fn update_session_text(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        operation: impl FnOnce(&mut Session) -> Result<Arc<Snapshot>, YivacyError>,
    ) -> HostStep {
        let Some(active) = self
            .session
            .as_mut()
            .filter(|active| active.owner == connection)
        else {
            return HostStep::reply(
                connection,
                request_id,
                error_response(error_code::NO_ACTIVE_SESSION),
            );
        };
        let snapshot = match operation(&mut active.session) {
            Ok(snapshot) => snapshot,
            Err(failure) => {
                return HostStep::reply(
                    connection,
                    request_id,
                    error_response(failure.code().as_u32()),
                );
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
        let Some(active) = self
            .session
            .as_mut()
            .filter(|active| active.owner == connection)
        else {
            return HostStep::reply(
                connection,
                request_id,
                error_response(error_code::NO_ACTIVE_SESSION),
            );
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

    fn ui_select(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        role: ClientRole,
        candidate_id: u32,
        snapshot_revision: u64,
    ) -> HostStep {
        let mut step = HostStep::reply(connection, request_id, EngineResponse::Ack);
        if role != ClientRole::Ui || self.ui_connection != Some(connection) {
            return step;
        }
        let Some(active) = self.session.as_mut() else {
            return step;
        };
        if !active.custom_ui()
            || !active.projection.visible
            || !active.projection.selectable
            || active.projection.snapshot_revision != snapshot_revision
            || !active.session.candidates_current()
            || !active.projection.contains_candidate(candidate_id)
        {
            return step;
        }
        let Ok(result) = active.session.select_candidate_deferred(candidate_id) else {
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

    /// Applies one user action to a displayed candidate and republishes the list.
    ///
    /// The engine recomputes the override key from the candidate itself, so the
    /// window only identifies the row. `refresh_candidates` runs synchronously
    /// here and blocks this request thread for the candidate computation.
    fn ui_candidate_action(
        &mut self,
        request_id: u64,
        connection: ConnectionId,
        role: ClientRole,
        candidate_id: u32,
        snapshot_revision: u64,
        action: CandidateAction,
    ) -> HostStep {
        let mut step = HostStep::reply(connection, request_id, EngineResponse::Ack);
        if role != ClientRole::Ui || self.ui_connection != Some(connection) {
            return step;
        }
        let Some(active) = self.session.as_mut() else {
            return step;
        };
        if !active.custom_ui()
            || !active.projection.visible
            || !active.projection.selectable
            || active.projection.snapshot_revision != snapshot_revision
            || !active.session.candidates_current()
            || !active.projection.contains_candidate(candidate_id)
        {
            return step;
        }
        if active
            .session
            .apply_candidate_action(candidate_id, action)
            .is_err()
        {
            return step;
        }
        let Ok(snapshot) = active.session.refresh_candidates() else {
            return step;
        };
        let (edit, composition_ended) =
            active.apply_text_update(&snapshot, &mut self.next_snapshot_revision);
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
        sort: yivacy_ipc::engine::UserDictionarySort,
        search: String,
    ) -> EngineResponse {
        match self
            .with_learning(|store| store.dictionary_page(layer, offset, page_size, sort, search))
        {
            Ok(page) => EngineResponse::UserDictionaryPage(UserDictionaryPageResponse {
                layer,
                offset,
                total_count: page.total_count,
                entries: page.entries,
            }),
            Err(response) => response,
        }
    }

    fn candidate_override_page(&self, offset: u64, page_size: u8) -> EngineResponse {
        match self.with_learning(|store| store.override_page(offset, page_size)) {
            Ok(page) => EngineResponse::CandidateOverridePage(CandidateOverridePageResponse {
                total_count: page.total_count,
                entries: page.entries,
            }),
            Err(response) => response,
        }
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

fn is_composition_ended(snapshot: &Snapshot) -> bool {
    matches!(snapshot.status, SnapshotStatus::Idle) || snapshot.preedit.is_empty()
}

fn key_decision_response(session: &Session, decision: &KeyRoutingDecision) -> KeyDecisionResponse {
    KeyDecisionResponse {
        disposition: decision.disposition,
        effect: decision.effect.clone(),
        edit: decision
            .snapshot
            .as_deref()
            .map(|snapshot| view::text_edit(snapshot, session.teardown_policy())),
        awaits_release: decision.awaits_release,
        guide_triggered: false,
    }
}

fn open_error(stage: EngineOpenStage, code: ErrorCode) -> HostError {
    HostError::Open(EngineOpenError {
        stage,
        error: YivacyError::new(code),
    })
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
