//! Session owner of the algorithm library.
//!
//! One host instance owns the `Engine` and every live `Session`, and is driven
//! by validated [`EngineRequest`] values handed over from the Named Pipe
//! transport. It performs no transport I/O, so the request/response contract is
//! unit-testable without a transport.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use yivacy_engine::{Engine, Session};
use yivacy_ipc::engine::{
    error_code, AttachRequest, ClientStatus, DetachRequest, EngineRequest, EngineResponse,
    EngineStatus, ErrorResponse, HelloRequest, HelloResponse, InputRequest, StatusResponse,
    UpdateResponse, ENGINE_PROTOCOL_VERSION, MAX_ENGINE_CONTEXTS,
};

use super::view;

/// Connection identifier assigned by the transport; unique per accepted pipe
/// connection for the lifetime of the process.
pub type ConnectionId = u64;

struct ClientRecord {
    client_id: String,
    client_build: String,
    contexts: HashSet<String>,
}

/// Single-threaded owner of the engine and its sessions.
pub struct EngineHost {
    engine: Engine,
    profile_id: String,
    pack_id: Option<String>,
    engine_build: String,
    started_ms: u64,
    sessions: HashMap<String, Session>,
    session_owners: HashMap<String, ConnectionId>,
    contexts: HashMap<ConnectionId, ClientRecord>,
}

impl EngineHost {
    /// Creates a host bound to one immutable engine snapshot.
    pub fn new(
        engine: Engine,
        profile_id: impl Into<String>,
        pack_id: Option<String>,
        engine_build: impl Into<String>,
    ) -> Self {
        Self {
            engine,
            profile_id: profile_id.into(),
            pack_id,
            engine_build: engine_build.into(),
            started_ms: now_ms(),
            sessions: HashMap::new(),
            session_owners: HashMap::new(),
            contexts: HashMap::new(),
        }
    }

    /// Number of live sessions, reported by [`EngineRequest::Status`].
    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }

    pub fn has_client(&self, connection: ConnectionId) -> bool {
        self.contexts.contains_key(&connection)
    }

    /// Applies one validated request and produces exactly one response.
    pub fn handle(&mut self, connection: ConnectionId, request: EngineRequest) -> EngineResponse {
        if !matches!(request, EngineRequest::Hello(_)) && !self.has_client(connection) {
            return error(None, error_code::HELLO_REQUIRED);
        }
        match request {
            EngineRequest::Hello(hello) => self.hello(connection, hello),
            EngineRequest::Attach(attach) => self.attach(connection, attach),
            EngineRequest::Detach(detach) => self.detach(connection, detach),
            EngineRequest::Input(input) => self.input(connection, input),
            EngineRequest::Status => EngineResponse::Status(StatusResponse {
                status: self.status(),
            }),
            EngineRequest::Shutdown if self.contexts.contains_key(&connection) => {
                EngineResponse::Shutdown
            }
            EngineRequest::Shutdown => error(None, error_code::INVALID_INPUT),
            // Configuration assembly is owned by Backend.
            EngineRequest::Apply(_) => error(None, error_code::INVALID_INPUT),
        }
    }

    /// Releases every context owned by a disconnected pipe connection.
    pub fn disconnect(&mut self, connection: ConnectionId) {
        if let Some(record) = self.contexts.remove(&connection) {
            for context_id in record.contexts {
                self.sessions.remove(&context_id);
                self.session_owners.remove(&context_id);
            }
        }
    }

    /// Reports backend identity and health without exposing user text.
    pub fn status(&self) -> EngineStatus {
        EngineStatus {
            engine_build: self.engine_build.clone(),
            started_ms: self.started_ms,
            protocol_version: ENGINE_PROTOCOL_VERSION,
            config_generation: 0,
            profile_id: self.profile_id.clone(),
            pack_id: self.pack_id.clone(),
            dictionary_size: self.engine.dictionary_size(),
            session_count: self.sessions.len(),
            clients: self
                .contexts
                .values()
                .map(|record| ClientStatus {
                    client_id: record.client_id.clone(),
                    client_build: record.client_build.clone(),
                    contexts: record.contexts.len(),
                })
                .collect(),
        }
    }

    fn hello(&mut self, connection: ConnectionId, hello: HelloRequest) -> EngineResponse {
        if hello.protocol_version != ENGINE_PROTOCOL_VERSION {
            return error(None, error_code::PROTOCOL_MISMATCH);
        }
        // A repeated hello means the client is reusing its identity after a
        // restart. Sessions never survive that, so anything still held for the
        // previous registration is released before the new one is recorded.
        if let Some(previous) = self.contexts.remove(&connection) {
            for context_id in previous.contexts {
                self.sessions.remove(&context_id);
                self.session_owners.remove(&context_id);
            }
        }
        self.contexts.insert(
            connection,
            ClientRecord {
                client_id: hello.client_id,
                client_build: hello.client_build,
                contexts: HashSet::new(),
            },
        );
        EngineResponse::Hello(HelloResponse {
            protocol_version: ENGINE_PROTOCOL_VERSION,
            engine_build: self.engine_build.clone(),
            started_ms: self.started_ms,
        })
    }

    fn attach(&mut self, connection: ConnectionId, attach: AttachRequest) -> EngineResponse {
        if !self.contexts.contains_key(&connection) {
            return error(Some(attach.context_id), error_code::INVALID_INPUT);
        }
        if let Some(owner) = self.session_owners.get(&attach.context_id) {
            if *owner != connection {
                return error(Some(attach.context_id), error_code::INVALID_INPUT);
            }
        }
        if !self.sessions.contains_key(&attach.context_id)
            && self.sessions.len() >= MAX_ENGINE_CONTEXTS
        {
            return error(Some(attach.context_id), error_code::RESOURCE_LIMIT);
        }
        let session = match self.engine.new_session(&attach.profile_id) {
            Ok(session) => session,
            Err(failure) => {
                return error(Some(attach.context_id), failure.code().as_u32());
            }
        };
        let view = view::session_view(session.snapshot());
        self.sessions.insert(attach.context_id.clone(), session);
        self.session_owners
            .insert(attach.context_id.clone(), connection);
        if let Some(record) = self.contexts.get_mut(&connection) {
            record.contexts.insert(attach.context_id.clone());
        }
        EngineResponse::Update(UpdateResponse {
            context_id: attach.context_id,
            view,
        })
    }

    fn detach(&mut self, connection: ConnectionId, detach: DetachRequest) -> EngineResponse {
        let owns_context = self
            .contexts
            .get(&connection)
            .is_some_and(|record| record.contexts.contains(&detach.context_id));
        if !owns_context || !self.sessions.contains_key(&detach.context_id) {
            return error(Some(detach.context_id), error_code::UNKNOWN_CONTEXT);
        }
        self.sessions.remove(&detach.context_id);
        self.session_owners.remove(&detach.context_id);
        if let Some(record) = self.contexts.get_mut(&connection) {
            record.contexts.remove(&detach.context_id);
        }
        EngineResponse::Ack
    }

    fn input(&mut self, connection: ConnectionId, input: InputRequest) -> EngineResponse {
        let owns_context = self
            .contexts
            .get(&connection)
            .is_some_and(|record| record.contexts.contains(&input.context_id));
        if !owns_context {
            return error(Some(input.context_id), error_code::UNKNOWN_CONTEXT);
        }
        let Some(session) = self.sessions.get_mut(&input.context_id) else {
            return error(Some(input.context_id), error_code::UNKNOWN_CONTEXT);
        };
        let result = match view::candidate_id(input.action) {
            Some(candidate_id) => session.commit_candidate(input.revision, candidate_id),
            None => match view::action(input.action) {
                Ok(action) => session.handle(input.revision, action),
                Err(failure) => Err(failure),
            },
        };
        match result {
            Ok(result) => EngineResponse::Update(UpdateResponse {
                context_id: input.context_id,
                view: view::session_view(&result.snapshot),
            }),
            Err(failure) => error(Some(input.context_id), failure.code().as_u32()),
        }
    }
}

fn error(context_id: Option<String>, code: u32) -> EngineResponse {
    EngineResponse::Error(ErrorResponse { context_id, code })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}
