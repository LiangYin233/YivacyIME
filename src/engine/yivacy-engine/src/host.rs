//! Session owner of the backend process.
//!
//! One host instance owns the `Engine` and every live `Session`, and is driven
//! by validated [`EngineRequest`] values. It performs no I/O, so the whole
//! request/response contract is unit-testable without a transport, and the
//! `yivacy_runtime` thread-affinity rule holds trivially: sessions are created
//! and used on the single thread that owns the host.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use yivacy_ipc::engine::{
    error_code, AttachRequest, ClientStatus, DetachRequest, EngineRequest, EngineResponse,
    EngineStatus, ErrorResponse, HelloRequest, HelloResponse, InputRequest, StatusResponse,
    UpdateResponse, ENGINE_PROTOCOL_VERSION, MAX_ENGINE_CONTEXTS,
};
use yivacy_runtime::{Engine, Session};

use crate::view;

/// Connection identifier assigned by the transport; unique per accepted HTTP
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
            contexts: HashMap::new(),
        }
    }

    /// Number of live sessions, reported by [`EngineRequest::Status`].
    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }

    /// Applies one validated request and produces exactly one response.
    pub fn handle(&mut self, connection: ConnectionId, request: EngineRequest) -> EngineResponse {
        match request {
            EngineRequest::Hello(hello) => self.hello(connection, hello),
            EngineRequest::Attach(attach) => self.attach(connection, attach),
            EngineRequest::Detach(detach) => self.detach(connection, detach),
            EngineRequest::Input(input) => self.input(connection, input),
            EngineRequest::Status => EngineResponse::Status(StatusResponse {
                status: self.status(),
            }),
            EngineRequest::Shutdown => EngineResponse::Shutdown,
        }
    }

    /// Drops every session owned by a closed connection.
    pub fn disconnect(&mut self, connection: ConnectionId) {
        if let Some(record) = self.contexts.remove(&connection) {
            for context_id in record.contexts {
                self.sessions.remove(&context_id);
            }
        }
    }

    /// Reports backend identity and health without exposing user text.
    pub fn status(&self) -> EngineStatus {
        EngineStatus {
            engine_build: self.engine_build.clone(),
            started_ms: self.started_ms,
            protocol_version: ENGINE_PROTOCOL_VERSION,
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
        if !self.sessions.contains_key(&attach.context_id) {
            if self.sessions.len() >= MAX_ENGINE_CONTEXTS {
                return error(Some(attach.context_id), error_code::RESOURCE_LIMIT);
            }
        }
        let session = match self.engine.new_session(&attach.profile_id) {
            Ok(session) => session,
            Err(failure) => {
                return error(Some(attach.context_id), failure.code().as_u32());
            }
        };
        let view = view::session_view(session.snapshot());
        self.sessions.insert(attach.context_id.clone(), session);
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

#[cfg(test)]
mod tests {
    use super::*;
    use yivacy_dict::{DictionaryEntry, MemoryDictionary};
    use yivacy_ipc::engine::{EngineAction, KeyStrokeView, ENGINE_PROTOCOL_VERSION as VERSION};

    fn host() -> EngineHost {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::new("书", "shu", 100),
            DictionaryEntry::new("树", "shu", 80),
        ]);
        EngineHost::new(Engine::with_dictionary(dictionary), "pinyin", None, "test")
    }

    fn hello() -> EngineRequest {
        EngineRequest::Hello(HelloRequest {
            protocol_version: VERSION,
            client_id: "client-1".to_owned(),
            client_build: "test".to_owned(),
        })
    }

    fn attach(context_id: &str) -> EngineRequest {
        EngineRequest::Attach(AttachRequest {
            context_id: context_id.to_owned(),
            profile_id: "pinyin".to_owned(),
        })
    }

    fn input(context_id: &str, revision: u64, action: EngineAction) -> EngineRequest {
        EngineRequest::Input(InputRequest {
            context_id: context_id.to_owned(),
            revision,
            action,
        })
    }

    fn view_of(response: EngineResponse) -> yivacy_ipc::engine::SessionView {
        match response {
            EngineResponse::Update(update) => update.view,
            other => panic!("expected an update, got {other:?}"),
        }
    }

    fn code_of(response: EngineResponse) -> u32 {
        match response {
            EngineResponse::Error(ErrorResponse { code, .. }) => code,
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[test]
    fn hello_registers_the_client_and_reports_identity() {
        let mut host = host();
        match host.handle(1, hello()) {
            EngineResponse::Hello(hello) => {
                assert_eq!(hello.protocol_version, VERSION);
                assert_eq!(hello.engine_build, "test");
            }
            other => panic!("expected hello, got {other:?}"),
        }
        let status = host.status();
        assert_eq!(status.clients.len(), 1);
        assert_eq!(status.clients[0].client_id, "client-1");
        assert_eq!(status.protocol_version, VERSION);
        assert_eq!(status.profile_id, "pinyin");
        assert!(status.dictionary_size > 0);
    }

    #[test]
    fn mismatched_protocol_version_is_rejected_without_registering() {
        let mut host = host();
        let response = host.handle(
            1,
            EngineRequest::Hello(HelloRequest {
                protocol_version: VERSION + 1,
                client_id: "client-1".to_owned(),
                client_build: "test".to_owned(),
            }),
        );
        assert_eq!(code_of(response), error_code::PROTOCOL_MISMATCH);
        assert!(host.status().clients.is_empty());
    }

    #[test]
    fn attach_then_input_advances_the_session_revision() {
        let mut host = host();
        host.handle(1, hello());
        let attached = view_of(host.handle(1, attach("ctx-1")));
        assert_eq!(attached.revision, 0);
        assert!(!attached.composing);
        assert_eq!(host.session_count(), 1);

        let mut revision = attached.revision;
        for ch in ['s', 'h', 'u'] {
            let update = view_of(host.handle(
                1,
                input(
                    "ctx-1",
                    revision,
                    EngineAction::Key(KeyStrokeView::text(ch)),
                ),
            ));
            revision = update.revision;
            assert!(update.composing);
        }
        let view = view_of(host.handle(1, input("ctx-1", revision, EngineAction::Commit)));
        assert!(view.end_composition);
        assert_eq!(
            view.commit_utf16,
            Some("书".encode_utf16().collect::<Vec<_>>())
        );
    }

    #[test]
    fn stale_revision_unknown_context_and_unknown_connection_are_reported() {
        let mut host = host();
        host.handle(1, hello());
        host.handle(1, attach("ctx-1"));

        assert_eq!(
            code_of(host.handle(3, input("ctx-1", 0, EngineAction::Commit))),
            error_code::UNKNOWN_CONTEXT
        );
        assert_eq!(
            code_of(host.handle(1, input("ctx-1", 99, EngineAction::Commit))),
            error_code::STALE_REVISION
        );
        assert_eq!(
            code_of(host.handle(1, input("ctx-2", 0, EngineAction::Commit))),
            error_code::UNKNOWN_CONTEXT
        );
    }

    #[test]
    fn reattaching_a_context_resets_it_to_an_idle_session() {
        let mut host = host();
        host.handle(1, hello());
        host.handle(1, attach("ctx-1"));
        let mut revision = 0;
        for ch in ['s', 'h', 'u'] {
            revision = view_of(host.handle(
                1,
                input(
                    "ctx-1",
                    revision,
                    EngineAction::Key(KeyStrokeView::text(ch)),
                ),
            ))
            .revision;
        }
        assert_eq!(revision, 3);
        let reattached = view_of(host.handle(1, attach("ctx-1")));
        assert_eq!(reattached.revision, 0);
        assert!(!reattached.composing);
        assert_eq!(host.session_count(), 1);
    }

    #[test]
    fn candidate_id_commit_targets_a_candidate_in_the_list() {
        let mut host = host();
        host.handle(1, hello());
        host.handle(1, attach("ctx-1"));
        let mut revision = 0;
        for ch in ['s', 'h', 'u'] {
            revision = view_of(host.handle(
                1,
                input(
                    "ctx-1",
                    revision,
                    EngineAction::Key(KeyStrokeView::text(ch)),
                ),
            ))
            .revision;
        }
        let cancelled = view_of(host.handle(1, input("ctx-1", revision, EngineAction::Cancel)));
        assert!(!cancelled.composing);

        revision = cancelled.revision;
        let mut candidates = Vec::new();
        for ch in ['s', 'h', 'u'] {
            let view = view_of(host.handle(
                1,
                input(
                    "ctx-1",
                    revision,
                    EngineAction::Key(KeyStrokeView::text(ch)),
                ),
            ));
            revision = view.revision;
            candidates = view.candidates;
        }
        // The window resolves the highlighted row to a candidate id, and the
        // bridge forwards that id; the engine accepts any candidate in the list.
        let candidate_id = candidates.first().expect("candidate list").id;
        let committed = view_of(host.handle(
            1,
            input(
                "ctx-1",
                revision,
                EngineAction::CommitCandidateId { candidate_id },
            ),
        ));
        assert!(committed.end_composition);
        assert_eq!(
            code_of(host.handle(
                1,
                input(
                    "ctx-1",
                    committed.revision,
                    EngineAction::CommitCandidateId {
                        candidate_id: 9_999
                    }
                )
            )),
            error_code::STALE_REVISION
        );
    }

    #[test]
    fn disconnect_releases_the_sessions_of_that_connection() {
        let mut host = host();
        host.handle(1, hello());
        host.handle(2, hello());
        host.handle(1, attach("ctx-1"));
        host.handle(2, attach("ctx-2"));
        assert_eq!(host.session_count(), 2);
        host.disconnect(1);
        assert_eq!(host.session_count(), 1);
        assert_eq!(
            code_of(host.handle(1, input("ctx-1", 0, EngineAction::Commit))),
            error_code::UNKNOWN_CONTEXT
        );
        let revision = view_of(host.handle(
            2,
            input("ctx-2", 0, EngineAction::Key(KeyStrokeView::text('a'))),
        ))
        .revision;
        assert_eq!(revision, 1);
        assert_eq!(host.status().clients.len(), 1);
    }

    #[test]
    fn detach_removes_the_session_once() {
        let mut host = host();
        host.handle(1, hello());
        host.handle(1, attach("ctx-1"));
        assert!(matches!(
            host.handle(
                1,
                EngineRequest::Detach(DetachRequest {
                    context_id: "ctx-1".to_owned()
                })
            ),
            EngineResponse::Ack
        ));
        assert_eq!(host.session_count(), 0);
        assert_eq!(
            code_of(host.handle(
                1,
                EngineRequest::Detach(DetachRequest {
                    context_id: "ctx-1".to_owned()
                })
            )),
            error_code::UNKNOWN_CONTEXT
        );
    }

    #[test]
    fn requests_before_hello_are_rejected() {
        let mut host = host();
        assert_eq!(
            code_of(host.handle(1, attach("ctx-1"))),
            error_code::INVALID_INPUT
        );
        assert_eq!(host.session_count(), 0);
    }
}
