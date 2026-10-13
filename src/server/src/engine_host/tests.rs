//! Flat test suite for the engine host.
//!
//! One file covers the host modules — backend composition, session ownership,
//! and the projection onto the wire contract. They exercise the same fixtures,
//! so the helpers live here once instead of in three per-module test folders.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use yivacy_engine::{
    built_in_entries, Action, DataRoot, DictionaryEntry, Engine, ErrorCode, KeyStroke,
    MemoryDictionary, Modifiers,
};
use yivacy_ipc::engine::{
    error_code, AttachRequest, EditAction, EditRequest, EngineAction, EngineRequest,
    EngineResponse, ErrorResponse, HelloRequest, InputRequest, KeyModifiers, KeyStrokeView,
    RevisionRequest, SessionView, ENGINE_PROTOCOL_VERSION,
};

use super::backend::{Backend, BackendError, BackendOptions, LearningDrain};
use super::host::EngineHost;
use super::view::{action, candidate_id, session_view};

// ---------------------------------------------------------------------------
// Backend composition
// ---------------------------------------------------------------------------

/// A private directory per call, so parallel tests never share a data root.
fn temp_root(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let path = std::env::temp_dir().join(format!(
        "yivacy-engine-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn fixture_dictionary() -> MemoryDictionary {
    MemoryDictionary::new([
        DictionaryEntry::new("书", "shu", 100),
        DictionaryEntry::new("树", "shu", 80),
    ])
}

fn write_pack(path: &std::path::Path) -> &std::path::Path {
    std::fs::create_dir_all(path.parent().expect("a pack path has a parent"))
        .expect("the pack directory should exist");
    std::fs::write(path, yivacy_pack::encode(&fixture_dictionary()))
        .expect("fixture pack should write");
    path
}

fn write_correction_pack(path: &std::path::Path) -> &std::path::Path {
    std::fs::create_dir_all(path.parent().expect("a pack path has a parent"))
        .expect("the pack directory should exist");
    let dictionary = MemoryDictionary::new([DictionaryEntry::new("是", "shi", 100)]);
    std::fs::write(path, yivacy_pack::encode(&dictionary))
        .expect("correction fixture pack should write");
    path
}

fn write_octagram_fixture(root: &DataRoot, model_id: &str) {
    let path = root
        .octagram_model(model_id)
        .expect("model id should be valid");
    std::fs::create_dir_all(path.parent().expect("model path has a parent"))
        .expect("model directory should exist");
    let mut bytes = vec![0u8; 52];
    const FORMAT: &[u8] = b"Rime::Grammar/1.0";
    bytes[..FORMAT.len()].copy_from_slice(FORMAT);
    bytes[36..40].copy_from_slice(&2u32.to_le_bytes());
    bytes[40..44].copy_from_slice(&4i32.to_le_bytes());
    bytes[48..52].copy_from_slice(&1u32.to_le_bytes());
    std::fs::write(path, bytes).expect("Octagram fixture should be written");
}

fn update(response: EngineResponse) -> SessionView {
    match response {
        EngineResponse::Update(update) => update.view,
        other => panic!("expected an update, got {other:?}"),
    }
}

#[test]
fn default_options_open_the_builtin_dictionary() {
    let mut backend = Backend::open(BackendOptions::new(temp_root("builtin")))
        .expect("the built-in dictionary always loads with a fresh data root");

    assert_eq!(backend.config_generation(), 0);

    let status = backend.status();
    assert_eq!(status.profile_id, "pinyin");
    assert_eq!(status.pack_id, None);
    assert_eq!(status.engine_build, env!("CARGO_PKG_VERSION"));
    assert_eq!(status.protocol_version, ENGINE_PROTOCOL_VERSION);
    assert_eq!(status.dictionary_size, built_in_entries().entries().count());
    assert_eq!(status.session_count, 0);
    assert!(status.clients.is_empty());
    backend.handle(1, hello());
    let reported = match backend.handle(1, EngineRequest::Status) {
        EngineResponse::Status(response) => response.status,
        other => panic!("expected status, got {other:?}"),
    };
    assert_eq!(reported.started_ms, status.started_ms);
    assert_eq!(reported.dictionary_size, status.dictionary_size);
    assert_eq!(reported.protocol_version, status.protocol_version);
}

#[test]
fn backend_loads_the_configured_octagram_model_and_preserves_it_on_pipe_apply() {
    let path = temp_root("octagram");
    let root = DataRoot::from_path(&path).unwrap();
    root.ensure_layout().unwrap();
    write_octagram_fixture(&root, "import-1");
    let mut backend = Backend::open(BackendOptions {
        octagram_model_id: Some("import-1".to_owned()),
        learning_enabled: false,
        ..BackendOptions::new(path)
    })
    .expect("the selected model should load through the engine facade");

    backend.handle(1, hello());
    assert_eq!(
        backend.handle(1, EngineRequest::Apply(runtime_config(&[]))),
        EngineResponse::Applied { generation: 1 }
    );
    assert_eq!(
        root.read_runtime_config()
            .unwrap()
            .unwrap()
            .octagram_model_id
            .as_deref(),
        Some("import-1"),
        "the unchanged Named Pipe apply shape must preserve the loaded Octagram selection"
    );
}

#[test]
fn a_named_pack_replaces_the_builtin_entries_and_serves_input() {
    let root = temp_root("pack");
    let pack_path = root.join("named.yvp");
    let pack = write_pack(&pack_path);
    let mut backend = Backend::open(BackendOptions {
        pack: Some(pack.to_path_buf()),
        config_generation: 7,
        ..BackendOptions::new(root)
    })
    .expect("a verified pack loads");

    assert_eq!(backend.config_generation(), 7);
    let status = backend.status();
    assert_eq!(status.pack_id.as_deref(), Some("named"));
    assert_eq!(status.dictionary_size, 2);

    assert!(matches!(
        backend.handle(
            1,
            EngineRequest::Hello(HelloRequest {
                protocol_version: ENGINE_PROTOCOL_VERSION,
                client_id: "client-1".to_owned(),
                client_build: "test".to_owned(),
            })
        ),
        EngineResponse::Hello(_)
    ));
    let attached = update(backend.handle(
        1,
        EngineRequest::Attach(AttachRequest {
            profile_id: "pinyin".to_owned(),
        }),
    ));
    assert!(!attached.composing);
    let mut view = attached;
    for (revision, key) in ['s', 'h', 'u'].into_iter().enumerate() {
        view = update(backend.handle(
            1,
            EngineRequest::Input(InputRequest {
                revision: revision as u64,
                action: EngineAction::Key(KeyStrokeView::text(key)),
            }),
        ));
    }
    assert_eq!(view.preedit_utf16, "shu".encode_utf16().collect::<Vec<_>>());
    assert!(
        view.candidates
            .first()
            .is_some_and(|candidate| candidate.text == "书"),
        "the pack entry ranks first: {view:?}"
    );
    assert_eq!(backend.status().session_count, 1);
}

#[test]
fn a_missing_pack_reports_the_dictionary_error() {
    let root = temp_root("missing-pack");
    match Backend::open(BackendOptions {
        pack: Some(root.join("absent.yvp")),
        ..BackendOptions::new(root)
    }) {
        Err(failure) => assert!(
            matches!(failure, BackendError::Dictionary(_)),
            "{failure:?}"
        ),
        Ok(_) => panic!("an absent pack cannot load"),
    }
}

#[test]
fn an_unknown_dictionary_id_reports_the_dictionary_error() {
    match Backend::open(BackendOptions {
        dictionary_ids: vec!["not-installed".to_owned()],
        ..BackendOptions::new(temp_root("missing-dict"))
    }) {
        Err(failure) => assert!(
            matches!(failure, BackendError::Dictionary(_)),
            "{failure:?}"
        ),
        Ok(_) => panic!("an uninstalled dictionary id cannot load"),
    }
}

#[test]
fn shutdown_reports_the_sessions_it_released_and_drains_learning() {
    let root = temp_root("shutdown");
    let pack_path = root.join("named.yvp");
    write_pack(&pack_path);
    let mut backend = Backend::open(BackendOptions {
        pack: Some(pack_path),
        ..BackendOptions::new(root)
    })
    .expect("a verified pack loads");
    backend.handle(1, hello());
    update(backend.handle(1, attach()));
    assert_eq!(backend.status().session_count, 1);

    let teardown = backend.shutdown();
    assert_eq!(teardown.sessions_closed, 1);
    assert!(
        !matches!(teardown.learning, LearningDrain::Failed(_)),
        "a healthy store must drain cleanly: {:?}",
        teardown.learning
    );
}

#[test]
fn the_facade_publishes_the_data_and_pack_surface_a_front_end_needs() {
    let root_path = temp_root("facade");
    let root = DataRoot::from_path(&root_path).expect("a path is a data root");
    root.ensure_layout().expect("a fresh data root lays out");

    let path = root_path.join("facade.yvp");
    std::fs::write(
        &path,
        yivacy_pack::encode_for_profile("pinyin", &fixture_dictionary()),
    )
    .expect("the curated pack should be written");
    let loaded = yivacy_engine::load_dictionary_pack_for_profile("pinyin", &path)
        .expect("the engine facade loads the pack");
    assert_eq!(loaded.candidate_count(), 2);
}

// ---------------------------------------------------------------------------
// Session host
// ---------------------------------------------------------------------------

fn host() -> EngineHost {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("书", "shu", 100),
        DictionaryEntry::new("树", "shu", 80),
    ]);
    EngineHost::new(Engine::with_dictionary(dictionary), "pinyin", None, "test")
}

fn hello() -> EngineRequest {
    EngineRequest::Hello(HelloRequest {
        protocol_version: ENGINE_PROTOCOL_VERSION,
        client_id: "client-1".to_owned(),
        client_build: "test".to_owned(),
    })
}

fn attach() -> EngineRequest {
    EngineRequest::Attach(AttachRequest {
        profile_id: "pinyin".to_owned(),
    })
}

fn input(revision: u64, action: EngineAction) -> EngineRequest {
    EngineRequest::Input(InputRequest { revision, action })
}

fn edit(revision: u64, action: EditAction) -> EngineRequest {
    EngineRequest::Edit(EditRequest { revision, action })
}

fn refresh(revision: u64) -> EngineRequest {
    EngineRequest::RefreshCandidates(RevisionRequest { revision })
}

fn view_of(response: EngineResponse) -> SessionView {
    match response {
        EngineResponse::Update(update) => update.view,
        other => panic!("expected an update, got {other:?}"),
    }
}

fn code_of(response: EngineResponse) -> u32 {
    match response {
        EngineResponse::Error(ErrorResponse { code }) => code,
        other => panic!("expected an error, got {other:?}"),
    }
}

#[test]
fn hello_registers_the_client_and_reports_identity() {
    let mut host = host();
    match host.handle(1, hello()) {
        EngineResponse::Hello(hello) => {
            assert_eq!(hello.protocol_version, ENGINE_PROTOCOL_VERSION);
            assert_eq!(hello.engine_build, "test");
        }
        other => panic!("expected hello, got {other:?}"),
    }
    let status = host.status();
    assert_eq!(status.clients.len(), 1);
    assert_eq!(status.clients[0].client_id, "client-1");
    assert_eq!(status.protocol_version, ENGINE_PROTOCOL_VERSION);
    assert_eq!(status.profile_id, "pinyin");
    assert!(status.dictionary_size > 0);
}

#[test]
fn edit_retains_disabled_candidates_until_latest_revision_refreshes() {
    let mut host = host();
    host.handle(1, hello());
    let attached = update(host.handle(1, attach()));
    assert!(attached.candidates_selectable);
    let first = update(host.handle(
        1,
        edit(0, EditAction::Key(KeyStrokeView::text('s'))),
    ));
    assert_eq!(first.preedit_utf16, vec![u16::from(b's')]);
    assert!(!first.candidates_selectable);

    let ranked = update(host.handle(
        1,
        input(1, EngineAction::Key(KeyStrokeView::text('h'))),
    ));
    assert!(ranked.candidates_selectable);
    let stale_rows = update(host.handle(
        1,
        edit(2, EditAction::Key(KeyStrokeView::text('u'))),
    ));
    assert_eq!(stale_rows.preedit_utf16, "shu".encode_utf16().collect::<Vec<_>>());
    assert_eq!(stale_rows.candidates, ranked.candidates);
    assert!(!stale_rows.candidates_selectable);
    assert_eq!(
        code_of(host.handle(1, input(3, EngineAction::Commit))),
        error_code::STALE_REVISION
    );

    let fresh = update(host.handle(1, refresh(3)));
    assert!(fresh.candidates_selectable);
    assert_eq!(fresh.preedit_utf16, "shu".encode_utf16().collect::<Vec<_>>());
    assert_eq!(fresh.candidates[0].text, "书");
}

#[test]
fn mismatched_protocol_version_is_rejected_without_registering() {
    let mut host = host();
    let response = host.handle(
        1,
        EngineRequest::Hello(HelloRequest {
            protocol_version: ENGINE_PROTOCOL_VERSION + 1,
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
    let attached = view_of(host.handle(1, attach()));
    assert_eq!(attached.revision, 0);
    assert!(!attached.composing);
    assert_eq!(host.session_count(), 1);

    let mut revision = attached.revision;
    for ch in ['s', 'h', 'u'] {
        let update = view_of(host.handle(
            1,
            input(revision, EngineAction::Key(KeyStrokeView::text(ch))),
        ));
        revision = update.revision;
        assert!(update.composing);
    }
    let view = view_of(host.handle(1, input(revision, EngineAction::Commit)));
    assert!(view.end_composition);
    assert_eq!(
        view.commit_utf16,
        Some("书".encode_utf16().collect::<Vec<_>>())
    );
}

#[test]
fn stale_revision_missing_session_and_unknown_connection_are_reported() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(1, attach());

    assert_eq!(
        code_of(host.handle(3, input(0, EngineAction::Commit))),
        error_code::HELLO_REQUIRED
    );
    assert_eq!(
        code_of(host.handle(1, input(99, EngineAction::Commit))),
        error_code::STALE_REVISION
    );
    assert_eq!(host.handle(1, EngineRequest::Detach), EngineResponse::Ack);
    assert_eq!(
        code_of(host.handle(1, input(0, EngineAction::Commit))),
        error_code::NO_ACTIVE_SESSION
    );
}

#[test]
fn reattaching_resets_the_single_active_session() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(1, attach());
    let mut revision = 0;
    for ch in ['s', 'h', 'u'] {
        revision = view_of(host.handle(
            1,
            input(revision, EngineAction::Key(KeyStrokeView::text(ch))),
        ))
        .revision;
    }
    assert_eq!(revision, 3);
    let reattached = view_of(host.handle(1, attach()));
    assert_eq!(reattached.revision, 0);
    assert!(!reattached.composing);
    assert_eq!(host.session_count(), 1);
}

#[test]
fn candidate_id_commit_targets_a_candidate_in_the_list() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(1, attach());
    let mut revision = 0;
    for ch in ['s', 'h', 'u'] {
        revision = view_of(host.handle(
            1,
            input(revision, EngineAction::Key(KeyStrokeView::text(ch))),
        ))
        .revision;
    }
    let cancelled = view_of(host.handle(1, input(revision, EngineAction::Cancel)));
    assert!(!cancelled.composing);

    revision = cancelled.revision;
    let mut candidates = Vec::new();
    for ch in ['s', 'h', 'u'] {
        let view = view_of(host.handle(
            1,
            input(revision, EngineAction::Key(KeyStrokeView::text(ch))),
        ));
        revision = view.revision;
        candidates = view.candidates;
    }
    // The window resolves the highlighted row to a candidate id, and the
    // bridge forwards that id; the engine accepts any candidate in the list.
    let candidate_id = candidates.first().expect("candidate list").id;
    let committed = view_of(host.handle(
        1,
        input(revision, EngineAction::CommitCandidateId { candidate_id }),
    ));
    assert!(committed.end_composition);
    assert_eq!(
        code_of(host.handle(
            1,
            input(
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
fn repeating_hello_releases_only_the_callers_active_session() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(2, hello());
    host.handle(1, attach());
    host.handle(2, attach());
    assert_eq!(host.session_count(), 1);

    // The second client owns the only session. Re-registering the first client
    // must not release another connection's active session.
    host.handle(1, hello());
    assert_eq!(host.session_count(), 1);
    assert_eq!(
        code_of(host.handle(1, input(0, EngineAction::Commit))),
        error_code::NO_ACTIVE_SESSION
    );
    let revision =
        view_of(host.handle(2, input(0, EngineAction::Key(KeyStrokeView::text('a'))))).revision;
    assert_eq!(revision, 1);
    assert_eq!(host.status().clients.len(), 2);
}

#[test]
fn attaching_from_another_connection_takes_over_the_single_session() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(2, hello());
    assert!(matches!(
        host.handle(1, attach()),
        EngineResponse::Update(_)
    ));
    assert!(matches!(
        host.handle(2, attach()),
        EngineResponse::Update(_)
    ));
    assert_eq!(host.session_count(), 1);
    assert_eq!(
        code_of(host.handle(1, input(0, EngineAction::Commit))),
        error_code::NO_ACTIVE_SESSION
    );
    assert!(matches!(
        host.handle(2, input(0, EngineAction::Key(KeyStrokeView::text('s')))),
        EngineResponse::Update(_)
    ));
}

#[test]
fn shutdown_requires_a_registered_client() {
    let mut host = host();
    assert_eq!(
        code_of(host.handle(1, EngineRequest::Shutdown)),
        error_code::HELLO_REQUIRED
    );
    host.handle(1, hello());
    assert!(matches!(
        host.handle(1, EngineRequest::Shutdown),
        EngineResponse::Shutdown
    ));
}

#[test]
fn detach_removes_the_session_once() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(1, attach());
    assert!(matches!(
        host.handle(1, EngineRequest::Detach),
        EngineResponse::Ack
    ));
    assert_eq!(host.session_count(), 0);
    assert_eq!(host.handle(1, EngineRequest::Detach), EngineResponse::Ack);
}

#[test]
fn requests_before_hello_are_rejected() {
    let mut host = host();
    assert_eq!(
        code_of(host.handle(1, attach())),
        error_code::HELLO_REQUIRED
    );
    assert_eq!(host.session_count(), 0);
}

fn runtime_config(ids: &[&str]) -> yivacy_ipc::engine::RuntimeConfig {
    yivacy_ipc::engine::RuntimeConfig {
        profile_id: "pinyin".to_owned(),
        dictionary_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
        learning_enabled: false,
        max_correction_edits: 1,
        log_level: "warn".to_owned(),
    }
}

#[test]
fn applying_settings_advances_generation_and_invalidates_old_connections() {
    let path = temp_root("apply");
    let root = DataRoot::from_path(&path).unwrap();
    write_correction_pack(&root.dictionary_pack("custom").unwrap());
    let mut backend = Backend::open(BackendOptions {
        learning_enabled: false,
        ..BackendOptions::new(path)
    })
    .unwrap();
    backend.handle(1, hello());
    backend.handle(2, hello());
    update(backend.handle(1, attach()));
    update(backend.handle(1, input(0, EngineAction::Key(KeyStrokeView::text('s')))));
    let config = yivacy_ipc::engine::RuntimeConfig {
        max_correction_edits: 2,
        ..runtime_config(&["custom"])
    };
    assert_eq!(
        backend.handle(2, EngineRequest::Apply(config)),
        EngineResponse::Applied { generation: 1 }
    );
    assert_eq!(backend.status().session_count, 0);
    assert_eq!(backend.status().config_generation, 1);
    assert_eq!(
        backend.status().dictionary_size,
        built_in_entries().entries().count() + 1
    );
    assert_eq!(
        code_of(backend.handle(1, EngineRequest::Status)),
        error_code::HELLO_REQUIRED
    );
    let stored = root.read_runtime_config().unwrap().unwrap();
    assert_eq!(stored.generation, 1);
    assert!(!stored.learning_enabled);
    assert_eq!(stored.max_correction_edits, 2);
    assert_eq!(stored.dictionary_ids, vec!["custom"]);
    backend.handle(2, hello());
    let mut view = update(backend.handle(2, attach()));
    for ch in "dji".chars() {
        view = update(backend.handle(
            2,
            input(view.revision, EngineAction::Key(KeyStrokeView::text(ch))),
        ));
    }
    let candidate_id = view
        .candidates
        .iter()
        .find(|candidate| candidate.annotation.as_deref() == Some("纠错"))
        .map(|candidate| candidate.id)
        .expect("applied correction setting should publish a corrected candidate");
    let corrected = update(backend.handle(
        2,
        input(
            view.revision,
            EngineAction::CommitCandidateId { candidate_id },
        ),
    ));
    assert_eq!(corrected.commit_utf16, Some("是".encode_utf16().collect()));
    backend.handle(2, EngineRequest::Detach);
    backend.handle(2, hello());
    assert_eq!(
        backend.handle(2, EngineRequest::Apply(runtime_config(&[]))),
        EngineResponse::Applied { generation: 2 }
    );
    assert_eq!(root.read_runtime_config().unwrap().unwrap().generation, 2);
}

#[test]
fn a_failed_configuration_keeps_live_sessions_and_persisted_settings() {
    let path = temp_root("apply-failure");
    let root = DataRoot::from_path(&path).unwrap();
    let mut backend = Backend::open(BackendOptions {
        learning_enabled: false,
        ..BackendOptions::new(path)
    })
    .unwrap();
    backend.handle(1, hello());
    update(backend.handle(1, attach()));
    assert!(matches!(
        backend.handle(1, EngineRequest::Apply(runtime_config(&["missing"]))),
        EngineResponse::Error(_)
    ));
    assert_eq!(backend.status().config_generation, 0);
    assert_eq!(backend.status().session_count, 1);
    assert!(root.read_runtime_config().unwrap().is_none());
    assert!(
        update(backend.handle(1, input(0, EngineAction::Key(KeyStrokeView::text('s'))))).composing
    );
    backend.handle(2, hello());
    assert_eq!(
        backend.handle(2, EngineRequest::Apply(runtime_config(&[]))),
        EngineResponse::Applied { generation: 1 }
    );
    backend.handle(2, hello());
    let stored = root.read_runtime_config().unwrap();
    assert!(matches!(
        backend.handle(2, EngineRequest::Apply(runtime_config(&["missing"]))),
        EngineResponse::Error(_)
    ));
    assert_eq!(root.read_runtime_config().unwrap(), stored);
}

#[test]
fn settings_require_hello_and_learning_can_be_disabled_at_startup() {
    let mut backend = Backend::open(BackendOptions {
        learning_enabled: false,
        ..BackendOptions::new(temp_root("apply-auth"))
    })
    .unwrap();
    assert_eq!(
        code_of(backend.handle(1, EngineRequest::Apply(runtime_config(&[])))),
        error_code::HELLO_REQUIRED
    );
    assert_eq!(backend.shutdown().learning, LearningDrain::NotAttached);
}

// ---------------------------------------------------------------------------
// Wire projection
// ---------------------------------------------------------------------------

fn test_engine() -> Engine {
    Engine::with_dictionary(MemoryDictionary::new([
        DictionaryEntry::new("书", "shu", 100),
        DictionaryEntry::new("树", "shu", 80),
    ]))
}

#[test]
fn internal_error_codes_match_the_wire_mirror() {
    assert_eq!(
        ErrorCode::StaleSnapshot.as_u32(),
        error_code::STALE_REVISION
    );
    assert_eq!(
        ErrorCode::NoComposition.as_u32(),
        error_code::NO_COMPOSITION
    );
    assert_eq!(
        ErrorCode::UnsupportedProfile.as_u32(),
        error_code::UNSUPPORTED_PROFILE
    );
    assert_eq!(
        ErrorCode::CandidateOutOfRange.as_u32(),
        error_code::CANDIDATE_OUT_OF_RANGE
    );
    assert_eq!(ErrorCode::InvalidInput.as_u32(), error_code::INVALID_INPUT);
    assert_eq!(
        ErrorCode::InvalidHandle.as_u32(),
        error_code::NO_ACTIVE_SESSION
    );
    assert_eq!(
        ErrorCode::AbiMismatch.as_u32(),
        error_code::PROTOCOL_MISMATCH
    );
    assert_eq!(
        ErrorCode::ResourceLimit.as_u32(),
        error_code::RESOURCE_LIMIT
    );
    assert_eq!(ErrorCode::Internal.as_u32(), error_code::INTERNAL);
}

#[test]
fn modifier_bits_match_the_internal_model() {
    assert_eq!(KeyModifiers::SHIFT, Modifiers::SHIFT);
    assert_eq!(KeyModifiers::CONTROL, Modifiers::CONTROL);
    assert_eq!(KeyModifiers::ALT, Modifiers::ALT);
    assert_eq!(KeyModifiers::SUPER, Modifiers::SUPER);
    assert!(KeyModifiers(Modifiers::CONTROL).has_host_shortcut());
}

#[test]
fn composed_session_projects_preedit_candidates_and_cursor() {
    let engine = test_engine();
    let mut session = engine.new_session("pinyin").expect("profile exists");
    for ch in ['s', 'h', 'u'] {
        let revision = session.snapshot().revision;
        session
            .handle(revision, Action::Key(KeyStroke::text(ch)))
            .expect("key should be accepted");
    }
    let view = session_view(session.snapshot(), session.candidates_current());
    assert!(view.validate().is_ok());
    assert!(view.composing);
    assert_eq!(view.preedit_utf16, "shu".encode_utf16().collect::<Vec<_>>());
    assert_eq!(view.cursor_utf16, 3);
    assert_eq!(view.revision, 3);
    assert!(!view.end_composition);
    assert!(!view.candidates.is_empty());
    assert_eq!(view.candidates[0].ordinal, 1);
}

#[test]
fn commit_projects_utf16_and_ends_the_composition() {
    let engine = test_engine();
    let mut session = engine.new_session("pinyin").expect("profile exists");
    for ch in ['s', 'h', 'u'] {
        let revision = session.snapshot().revision;
        session
            .handle(revision, Action::Key(KeyStroke::text(ch)))
            .expect("key should be accepted");
    }
    let revision = session.snapshot().revision;
    let result = session
        .handle(revision, Action::Commit)
        .expect("commit should be accepted");
    let view = session_view(&result.snapshot, session.candidates_current());
    assert!(view.validate().is_ok());
    assert!(!view.composing);
    assert!(view.end_composition);
    assert_eq!(
        view.commit_utf16,
        Some("书".encode_utf16().collect::<Vec<_>>())
    );
    assert!(view.candidates.is_empty());
}

#[test]
fn emoji_preedit_uses_utf16_code_units() {
    let engine = test_engine();
    let mut session = engine.new_session("pinyin").expect("profile exists");
    session
        .handle(0, Action::Key(KeyStroke::text('😀')))
        .expect("emoji should be accepted");
    let view = session_view(session.snapshot(), session.candidates_current());
    assert_eq!(view.preedit_utf16, vec![0xd83d, 0xde00]);
    assert_eq!(view.cursor_utf16, 2);
    assert!(view.validate().is_ok());
}

#[test]
fn wire_actions_map_onto_internal_actions() {
    assert_eq!(
        action(EngineAction::Cancel).expect("cancel maps"),
        Action::Cancel
    );
    let stroke = KeyStrokeView::text('a');
    match action(EngineAction::Key(stroke)).expect("key maps") {
        Action::Key(mapped) => {
            assert_eq!(mapped.unicode, Some('a'));
            assert_eq!(mapped.modifiers, Modifiers(0));
        }
        other => panic!("unexpected action {other:?}"),
    }
    assert!(action(EngineAction::CommitCandidateId { candidate_id: 4 }).is_err());
    assert_eq!(
        candidate_id(EngineAction::CommitCandidateId { candidate_id: 4 }),
        Some(4)
    );
    assert_eq!(candidate_id(EngineAction::Commit), None);
}
