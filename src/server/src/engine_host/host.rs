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
    ConfigKeyMapping, Engine, EngineSession, KeyCandidateViewport,
    KeyDisposition as EngineKeyDisposition, KeyEffect as EngineKeyEffect,
    KeyEventPhase as EngineKeyEventPhase, KeyInputEvent, KeyRoutingContext, PhysicalKeyStroke,
};
use yivacy_ipc::engine::{
    error_code, AttachRequest, ClientStatus, EditRequest, EngineRequest, EngineResponse,
    EngineStatus, ErrorResponse, HelloRequest, HelloResponse, InputRequest, KeyDecisionResponse,
    KeyDisposition, KeyEffect, KeyEventPhase as IpcKeyEventPhase, KeyRouteRequest, StatusResponse,
    UpdateResponse,
};

use super::view;

/// Connection identifier assigned by the transport; unique per accepted pipe
/// connection for the lifetime of the process.
pub type ConnectionId = u64;

struct ClientRecord {
    client_id: String,
}

struct ActiveSession {
    owner: ConnectionId,
    session: EngineSession,
}

/// Single-threaded owner of the engine and its active session.
pub struct EngineHost {
    engine: Engine,
    profile_id: String,
    pack_id: Option<String>,
    engine_commit: String,
    started_ms: u64,
    session: Option<ActiveSession>,
    clients: HashMap<ConnectionId, ClientRecord>,
    key_mappings: Vec<ConfigKeyMapping>,
}

impl EngineHost {
    /// Creates a host bound to one immutable engine snapshot.
    pub fn new(
        engine: Engine,
        profile_id: impl Into<String>,
        pack_id: Option<String>,
        engine_commit: impl Into<String>,
    ) -> Self {
        Self {
            engine,
            profile_id: profile_id.into(),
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

    /// Applies one validated request and produces exactly one response.
    #[cfg(test)]
    pub fn handle(&mut self, connection: ConnectionId, request: EngineRequest) -> EngineResponse {
        self.handle_with_refresh_cancellation(connection, request, None)
    }

    /// Applies one request with an optional cooperative refresh-cancel token.
    pub fn handle_with_refresh_cancellation(
        &mut self,
        connection: ConnectionId,
        request: EngineRequest,
        cancellation: Option<Arc<AtomicBool>>,
    ) -> EngineResponse {
        if !matches!(request, EngineRequest::Hello(_)) && !self.has_client(connection) {
            return error(error_code::HELLO_REQUIRED);
        }
        match request {
            EngineRequest::Hello(hello) => self.hello(connection, hello),
            EngineRequest::Attach(attach) => self.attach(connection, attach),
            EngineRequest::Detach => self.detach(connection),
            EngineRequest::ResetKeyState => self.reset_key_state(connection),
            EngineRequest::Input(input) => self.input(connection, input),
            EngineRequest::Edit(edit) => self.edit(connection, edit),
            EngineRequest::RouteKey(mut route) => {
                route.phase = IpcKeyEventPhase::Down;
                self.route_key(connection, route)
            }
            EngineRequest::RouteKeyEvent(route) => self.route_key(connection, route),
            EngineRequest::RefreshCandidates { .. } => {
                self.refresh_candidates(connection, cancellation.as_deref())
            }
            EngineRequest::InputInterrupt(_) => error(error_code::INVALID_INPUT),
            EngineRequest::Status => EngineResponse::Status(StatusResponse {
                status: self.status(),
            }),
            EngineRequest::Shutdown if self.clients.contains_key(&connection) => {
                EngineResponse::Shutdown
            }
            EngineRequest::Shutdown => error(error_code::INVALID_INPUT),
            // Configuration assembly is owned by Backend.
            EngineRequest::Apply(_) => error(error_code::INVALID_INPUT),
        }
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
            engine_commit: self.engine_commit.clone(),
            started_ms: self.started_ms,
            config_generation: 0,
            profile_id: self.profile_id.clone(),
            pack_id: self.pack_id.clone(),
            dictionary_size: self.engine.dictionary_size(),
            session_count: self.session_count(),
            clients: self
                .clients
                .values()
                .map(|record| ClientStatus {
                    client_id: record.client_id.clone(),
                })
                .collect(),
        }
    }

    fn hello(&mut self, connection: ConnectionId, hello: HelloRequest) -> EngineResponse {
        // A repeated hello means the connection is reusing its identity after
        // a restart. A session never survives re-registration by its owner.
        self.disconnect(connection);
        self.clients.insert(
            connection,
            ClientRecord {
                client_id: hello.client_id,
            },
        );
        EngineResponse::Hello(HelloResponse {
            started_ms: self.started_ms,
        })
    }

    fn attach(&mut self, connection: ConnectionId, attach: AttachRequest) -> EngineResponse {
        if !self.clients.contains_key(&connection) {
            return error(error_code::INVALID_INPUT);
        }
        let session = match self.engine.new_session(&attach.profile_id) {
            Ok(session) => session,
            Err(failure) => return error(failure.code().as_u32()),
        };
        let session = EngineSession::new(session, self.key_mappings.clone());
        let view = view::session_view(session.snapshot(), session.candidates_current());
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

    fn input(&mut self, connection: ConnectionId, input: InputRequest) -> EngineResponse {
        let Some(active) = self
            .session
            .as_mut()
            .filter(|active| active.owner == connection)
        else {
            return error(error_code::NO_ACTIVE_SESSION);
        };
        let result = match view::candidate_id(input.action) {
            Some(candidate_id) => active.session.commit_candidate(candidate_id),
            None => match view::action(input.action) {
                Ok(action) => active.session.handle(action),
                Err(failure) => Err(failure),
            },
        };
        match result {
            Ok(result) => EngineResponse::Update(UpdateResponse {
                view: view::session_view(&result.snapshot, active.session.candidates_current()),
            }),
            Err(failure) => error(failure.code().as_u32()),
        }
    }

    fn edit(&mut self, connection: ConnectionId, edit: EditRequest) -> EngineResponse {
        let Some(active) = self
            .session
            .as_mut()
            .filter(|active| active.owner == connection)
        else {
            return error(error_code::NO_ACTIVE_SESSION);
        };
        let action = view::edit_action(edit.action);
        match active.session.edit(action) {
            Ok(result) => EngineResponse::Update(UpdateResponse {
                view: view::session_view(&result.snapshot, active.session.candidates_current()),
            }),
            Err(failure) => error(failure.code().as_u32()),
        }
    }

    fn route_key(&mut self, connection: ConnectionId, route: KeyRouteRequest) -> EngineResponse {
        let Some(active) = self
            .session
            .as_mut()
            .filter(|active| active.owner == connection)
        else {
            return error(error_code::NO_ACTIVE_SESSION);
        };
        let event = KeyInputEvent {
            phase: match route.phase {
                IpcKeyEventPhase::Down => EngineKeyEventPhase::Down,
                IpcKeyEventPhase::Up => EngineKeyEventPhase::Up,
            },
            stroke: PhysicalKeyStroke {
                virtual_key: route.stroke.virtual_key,
                scan_code: route.stroke.scan_code,
                extended: route.stroke.extended,
                repeat: route.stroke.repeat,
                caps_lock: route.stroke.caps_lock,
                unicode: route.stroke.unicode,
                modifiers: route.stroke.modifiers.0,
                timestamp_ms: route.stroke.timestamp_ms,
            },
        };
        let context = KeyRoutingContext {
            input_mode: match route.context.input_mode {
                yivacy_ipc::engine::InputMode::Chinese => yivacy_engine::ConfigInputMode::Chinese,
                yivacy_ipc::engine::InputMode::English => yivacy_engine::ConfigInputMode::English,
            },
            viewport: route.context.viewport.map(|viewport| KeyCandidateViewport {
                visible_ids: viewport.visible_ids,
                selected_id: viewport.selected_id,
            }),
            navigation_pending: route.context.navigation_pending,
        };
        match active.session.route_key_event(event, &context) {
            Ok(decision) => {
                let disposition = match decision.disposition {
                    EngineKeyDisposition::Consume => KeyDisposition::Consume,
                    EngineKeyDisposition::PassThrough => KeyDisposition::PassThrough,
                };
                let effect = decision.effect.map(|effect| match effect {
                    EngineKeyEffect::ToggleInputMode => KeyEffect::ToggleInputMode,
                    EngineKeyEffect::Navigate { nav } => KeyEffect::Navigate {
                        nav: match nav {
                            yivacy_engine::ConfigCandidateNav::Move { delta } => {
                                yivacy_ipc::CandidateNav::Move { delta }
                            }
                            yivacy_engine::ConfigCandidateNav::Page { delta } => {
                                yivacy_ipc::CandidateNav::Page { delta }
                            }
                        },
                    },
                });
                EngineResponse::KeyDecision(KeyDecisionResponse {
                    disposition,
                    effect,
                    view: decision
                        .snapshot
                        .as_ref()
                        .map(|snapshot| view::session_view(snapshot, decision.candidates_current)),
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
        let Some(active) = self
            .session
            .as_mut()
            .filter(|active| active.owner == connection)
        else {
            return error(error_code::NO_ACTIVE_SESSION);
        };
        let refreshed = match cancellation {
            Some(token) => match active.session.refresh_candidates_cancellable(token) {
                Ok(result) => result,
                Err(failure) => return error(failure.code().as_u32()),
            },
            None => match active.session.refresh_candidates() {
                Ok(result) => Some(result),
                Err(failure) => return error(failure.code().as_u32()),
            },
        };
        match refreshed {
            Some(result) => EngineResponse::Update(UpdateResponse {
                view: view::session_view(&result.snapshot, active.session.candidates_current()),
            }),
            None => EngineResponse::Update(UpdateResponse {
                view: view::session_view(active.session.snapshot(), false),
            }),
        }
    }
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
