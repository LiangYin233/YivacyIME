//! IPC owner of engine sessions.
//!
//! One host instance owns one active [`EngineSession`] at a time. Key routing
//! decisions and physical-key state live in that engine session; this host
//! adapts requests and responses to the IPC contract. The latest
//! successful attach selects the connection that may use it; a disconnect or
//! detach from that owner releases the session.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use yivacy_engine::{
    Action, CandidateQuery, CandidateQueryResult, ConfigKeyMapping, Engine, EngineSession,
    KeyCandidateViewport, KeyDisposition as EngineKeyDisposition, KeyEffect as EngineKeyEffect,
    KeyInputEvent, KeyRoutingContext,
};
use yivacy_ipc::engine::{
    error_code, AttachRequest, ClientStatus, EditRequest, EngineAction, EngineRequest,
    EngineResponse, EngineStatus, ErrorResponse, HelloRequest, HelloResponse, InputRequest,
    KeyDecisionResponse, KeyDisposition, KeyEffect, KeyRouteRequest, StatusResponse,
    UpdateResponse,
};

use super::view;

/// Connection identifier assigned by the transport; unique per accepted pipe
/// connection for the lifetime of the process.
pub type ConnectionId = u64;

struct ActiveSession {
    owner: ConnectionId,
    session: EngineSession,
}

struct Client {
    id: String,
    process_id: u32,
}

impl Drop for ActiveSession {
    fn drop(&mut self) {
        self.session.cancel_candidate_query();
    }
}

/// Single-threaded owner of the engine and its active session.
pub struct EngineHost {
    engine: Engine,
    pack_id: Option<String>,
    engine_commit: String,
    started_ms: u64,
    session: Option<ActiveSession>,
    clients: HashMap<ConnectionId, Client>,
    key_mappings: Vec<ConfigKeyMapping>,
}

impl EngineHost {
    /// Creates a host bound to one immutable engine snapshot.
    pub fn new(engine: Engine, pack_id: Option<String>, engine_commit: impl Into<String>) -> Self {
        Self {
            engine,
            pack_id,
            engine_commit: engine_commit.into(),
            started_ms: now_ms(),
            session: None,
            clients: HashMap::new(),
            key_mappings: Vec::new(),
        }
    }

    pub fn with_key_mappings(mut self, mappings: Vec<ConfigKeyMapping>) -> Self {
        self.key_mappings = mappings;
        self
    }

    /// Number of live sessions, reported by [`EngineRequest::Status`].
    pub fn session_count(&self) -> usize {
        usize::from(self.session.is_some())
    }

    pub fn has_client(&self, connection: ConnectionId) -> bool {
        self.clients.contains_key(&connection)
    }

    pub(super) fn has_client_id(&self, process_id: u32, client_id: &str) -> bool {
        self.clients
            .values()
            .any(|client| client.process_id == process_id && client.id == client_id)
    }

    /// Applies one validated request and produces exactly one response.
    #[cfg(test)]
    pub fn handle(&mut self, connection: ConnectionId, request: EngineRequest) -> EngineResponse {
        self.handle_with_refresh_cancellation(connection, std::process::id(), request, None)
    }

    /// Applies one request with an optional cooperative refresh-cancel token.
    pub fn handle_with_refresh_cancellation(
        &mut self,
        connection: ConnectionId,
        process_id: u32,
        request: EngineRequest,
        cancellation: Option<Arc<AtomicBool>>,
    ) -> EngineResponse {
        match request {
            EngineRequest::Hello(hello) => self.hello(connection, process_id, hello),
            EngineRequest::Attach(attach) => self.attach(connection, attach),
            EngineRequest::Detach => self.detach(connection),
            EngineRequest::ResetKeyState => self.reset_key_state(connection),
            EngineRequest::Input(input) => self.input(connection, input),
            EngineRequest::Edit(edit) => self.edit(connection, edit),
            EngineRequest::RouteKeyEvent(route) => self.route_key(connection, route),
            EngineRequest::RefreshCandidates { .. } => {
                self.refresh_candidates(connection, cancellation.as_deref())
            }
            EngineRequest::Status => EngineResponse::Status(StatusResponse {
                status: self.status(),
            }),
            EngineRequest::Shutdown => EngineResponse::Shutdown,
            // Configuration assembly is owned by Backend.
            EngineRequest::Probe { .. }
            | EngineRequest::QueryCandidates { .. }
            | EngineRequest::UserDictionaryPage(_)
            | EngineRequest::UserDictionaryDelete(_)
            | EngineRequest::UserDictionaryClear(_)
            | EngineRequest::UserDataExport(_)
            | EngineRequest::UserDataMerge(_) => error(error_code::INVALID_INPUT),
        }
    }

    pub(super) fn key_requires_candidates(
        &self,
        connection: ConnectionId,
        route: &KeyRouteRequest,
    ) -> bool {
        let Some(active) = self
            .session
            .as_ref()
            .filter(|active| active.owner == connection)
        else {
            return false;
        };
        let (event, context) = key_routing_input(route);
        active.session.key_requires_candidates(event, &context)
    }

    /// Releases the active session when its owning pipe connection closes.
    pub fn disconnect(&mut self, connection: ConnectionId) {
        self.clients.remove(&connection);
        if self
            .session
            .as_ref()
            .is_some_and(|active| active.owner == connection)
        {
            self.session = None;
        }
    }

    /// Reports backend identity and health without exposing user text.
    pub fn status(&self) -> EngineStatus {
        EngineStatus {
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
        }
    }

    fn hello(
        &mut self,
        connection: ConnectionId,
        process_id: u32,
        hello: HelloRequest,
    ) -> EngineResponse {
        // A repeated hello means the connection is reusing its identity after
        // a restart. A session never survives re-registration by its owner.
        self.disconnect(connection);
        self.clients.insert(
            connection,
            Client {
                id: hello.client_id,
                process_id,
            },
        );
        EngineResponse::Hello(HelloResponse {
            started_ms: self.started_ms,
        })
    }

    fn attach(&mut self, connection: ConnectionId, _attach: AttachRequest) -> EngineResponse {
        let session = self.engine.new_session();
        let session = EngineSession::new(session, self.key_mappings.clone());
        let view = view::session_view(
            session.snapshot(),
            session.candidates_current(),
            session.teardown_policy(),
        );
        self.session = Some(ActiveSession {
            owner: connection,
            session,
        });
        EngineResponse::Update(UpdateResponse { view })
    }

    fn detach(&mut self, connection: ConnectionId) -> EngineResponse {
        if self
            .session
            .as_ref()
            .is_some_and(|active| active.owner == connection)
        {
            self.session = None;
        }
        // Detach is idempotent. A delayed request from an old owner must not
        // clear a session that a different connection has since attached.
        EngineResponse::Ack
    }

    fn reset_key_state(&mut self, connection: ConnectionId) -> EngineResponse {
        if let Some(active) = self
            .session
            .as_mut()
            .filter(|active| active.owner == connection)
        {
            active.session.reset_key_state();
        }
        EngineResponse::Ack
    }

    fn active_session(&mut self, connection: ConnectionId) -> Option<&mut EngineSession> {
        self.session
            .as_mut()
            .filter(|active| active.owner == connection)
            .map(|active| &mut active.session)
    }

    pub(super) fn query_owner(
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
            .ok_or_else(|| error(error_code::NO_ACTIVE_SESSION))
    }

    pub(super) fn refresh_owner(
        &self,
        connection: ConnectionId,
    ) -> Result<ConnectionId, EngineResponse> {
        if !self.has_client(connection) {
            return Err(error(error_code::HELLO_REQUIRED));
        }
        self.session
            .as_ref()
            .filter(|active| active.owner == connection)
            .map(|active| active.owner)
            .ok_or_else(|| error(error_code::NO_ACTIVE_SESSION))
    }

    pub(super) fn has_pending_text(&self, connection: ConnectionId) -> bool {
        self.session
            .as_ref()
            .is_some_and(|active| active.owner == connection && active.session.pending_text())
    }

    pub(super) fn prepare_query(
        &mut self,
        owner: ConnectionId,
        cancellation: Arc<AtomicBool>,
    ) -> Result<CandidateQuery, EngineResponse> {
        self.active_session(owner)
            .ok_or_else(|| error(error_code::NO_ACTIVE_SESSION))?
            .prepare_candidate_query(cancellation)
            .map_err(|failure| error(failure.code().as_u32()))
    }

    pub(super) fn finish_query(
        &mut self,
        owner: ConnectionId,
        result: Result<Option<CandidateQueryResult>, yivacy_engine::YivacyError>,
    ) -> EngineResponse {
        let Some(session) = self.active_session(owner) else {
            return error(error_code::NO_ACTIVE_SESSION);
        };
        let applied = match result {
            Ok(Some(result)) => session.complete_candidate_query(result),
            Ok(None) => Ok(None),
            Err(failure) => Err(failure),
        };
        match applied {
            Ok(Some(result)) => EngineResponse::Update(UpdateResponse {
                view: view::session_view(
                    &result.snapshot,
                    session.candidates_current(),
                    session.teardown_policy(),
                ),
            }),
            Ok(None) => EngineResponse::Update(UpdateResponse {
                view: view::retained_session_view(
                    session.snapshot(),
                    session.candidates_current(),
                    session.teardown_policy(),
                ),
            }),
            Err(failure) => error(failure.code().as_u32()),
        }
    }

    fn input(&mut self, connection: ConnectionId, input: InputRequest) -> EngineResponse {
        let Some(session) = self.active_session(connection) else {
            return error(error_code::NO_ACTIVE_SESSION);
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
            Ok(result) => EngineResponse::Update(UpdateResponse {
                view: view::session_view(
                    &result.snapshot,
                    session.candidates_current(),
                    session.teardown_policy(),
                ),
            }),
            Err(failure) => error(failure.code().as_u32()),
        }
    }

    fn edit(&mut self, connection: ConnectionId, edit: EditRequest) -> EngineResponse {
        let Some(session) = self.active_session(connection) else {
            return error(error_code::NO_ACTIVE_SESSION);
        };
        let was_extension_mode = session.is_extension_mode();
        let action = view::edit_action(edit.action);
        match session.edit(action) {
            Ok(result) => {
                let extension_mode_changed = was_extension_mode != session.is_extension_mode();
                EngineResponse::Update(UpdateResponse {
                    view: if result.snapshot.preedit.is_empty() || extension_mode_changed {
                        view::session_view(
                            &result.snapshot,
                            session.candidates_current(),
                            session.teardown_policy(),
                        )
                    } else {
                        view::retained_session_view(
                            &result.snapshot,
                            session.candidates_current(),
                            session.teardown_policy(),
                        )
                    },
                })
            }
            Err(failure) => error(failure.code().as_u32()),
        }
    }

    fn route_key(&mut self, connection: ConnectionId, route: KeyRouteRequest) -> EngineResponse {
        let Some(session) = self.active_session(connection) else {
            return error(error_code::NO_ACTIVE_SESSION);
        };
        let (event, context) = key_routing_input(&route);
        match session.route_key_event(event, &context) {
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
                })
            }
            Err(failure) => error(failure.code().as_u32()),
        }
    }

    fn refresh_candidates(
        &mut self,
        connection: ConnectionId,
        cancellation: Option<&AtomicBool>,
    ) -> EngineResponse {
        let Some(session) = self.active_session(connection) else {
            return error(error_code::NO_ACTIVE_SESSION);
        };
        let refreshed = match cancellation {
            Some(token) => match session.refresh_candidates_cancellable(token) {
                Ok(result) => result,
                Err(failure) => return error(failure.code().as_u32()),
            },
            None => match session.refresh_candidates() {
                Ok(result) => Some(result),
                Err(failure) => return error(failure.code().as_u32()),
            },
        };
        match refreshed {
            Some(result) => EngineResponse::Update(UpdateResponse {
                view: view::session_view(
                    &result.snapshot,
                    session.candidates_current(),
                    session.teardown_policy(),
                ),
            }),
            None => EngineResponse::Update(UpdateResponse {
                view: view::retained_session_view(
                    session.snapshot(),
                    false,
                    session.teardown_policy(),
                ),
            }),
        }
    }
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

fn error(code: u32) -> EngineResponse {
    EngineResponse::Error(ErrorResponse { code })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}
