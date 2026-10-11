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
